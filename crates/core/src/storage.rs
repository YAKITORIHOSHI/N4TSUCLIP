use std::{
    fmt::Write as _,
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
    sync::Mutex,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

const DATABASE: &str = "n4tsuclip.sqlite3";
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";

pub(crate) fn connect(path: &Path) -> Result<Connection> {
    // Serialize opens because SQLite can report ready before SQLCipher finishes process initialization.
    static OPEN_LOCK: Mutex<()> = Mutex::new(());
    let _lock = OPEN_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Local storage initialization is unavailable"))?;
    Connection::open(path).context("Open local database")
}

enum Format {
    Empty,
    Plaintext,
    Encrypted,
}

fn format(path: &Path) -> Result<Format> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Format::Empty),
        Err(error) => return Err(error.into()),
    };
    let mut header = Vec::with_capacity(SQLITE_HEADER.len());
    file.take(SQLITE_HEADER.len() as u64)
        .read_to_end(&mut header)?;
    Ok(if header.is_empty() {
        Format::Empty
    } else if header == SQLITE_HEADER {
        Format::Plaintext
    } else {
        Format::Encrypted
    })
}

pub fn has_encrypted_cache(directory: &Path) -> Result<bool> {
    Ok(matches!(
        format(&directory.join(DATABASE))?,
        Format::Encrypted
    ))
}

pub(crate) fn open(directory: &Path, key: &[u8; 32]) -> Result<Connection> {
    let path = directory.join(DATABASE);
    let mut raw_key = Zeroizing::new(String::with_capacity(67));
    raw_key.push_str("x'");
    for byte in key {
        write!(*raw_key, "{byte:02x}")?;
    }
    raw_key.push('\'');

    match format(&path)? {
        Format::Plaintext => migrate(directory, &path, &raw_key)?,
        Format::Empty => {
            let mut options = OpenOptions::new();
            options.create(true).write(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(&path).context("Create encrypted cache")?;
        }
        Format::Encrypted => {}
    }

    let connection = open_keyed(&path, &raw_key)?;
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA secure_delete=ON;")?;
    Ok(connection)
}

fn open_keyed(path: &Path, key: &str) -> Result<Connection> {
    let connection = connect(path)?;
    let version: String = connection
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .context("SQLCipher is required for local storage")?;
    ensure!(
        !version.is_empty(),
        "SQLCipher is required for local storage"
    );
    connection
        .key::<&str, _>(None, key.as_bytes(), false)
        .context("Set the local database encryption key")?;
    connection.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA cipher_memory_security=ON;")?;
    connection
        .query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        .context("Could not unlock the encrypted cache")?;
    Ok(connection)
}

fn migrate(directory: &Path, path: &Path, key: &str) -> Result<()> {
    let staged = NamedTempFile::new_in(directory)?;
    let target = staged
        .path()
        .to_str()
        .context("Invalid cache migration path")?;
    {
        let source = connect(path)?;
        source.execute_batch("PRAGMA temp_store=MEMORY;")?;
        let mode: String = source.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
        ensure!(
            mode == "delete",
            "Close other instances before encrypting the cache"
        );
        source.execute(
            "ATTACH DATABASE ?1 AS encrypted KEY ?2",
            params![target, key],
        )?;
        source.query_row("SELECT sqlcipher_export('encrypted')", [], |_| Ok(()))?;
        let version: i64 = source.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        source.pragma_update(Some("encrypted"), "user_version", version)?;
        source.execute_batch("DETACH DATABASE encrypted;")?;
    }

    let check = open_keyed(staged.path(), key)?;
    let integrity: String = check.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    ensure!(
        integrity == "ok",
        "Encrypted cache did not pass its integrity check"
    );
    drop(check);
    staged.as_file().sync_all()?;
    staged
        .persist(path)
        .context("Replace the legacy cache with its encrypted copy")?;
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}
