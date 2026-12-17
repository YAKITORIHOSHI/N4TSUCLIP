use std::{
    fs::DirBuilder,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params, types::Type};
use uuid::Uuid;

use crate::{
    conversation,
    model::{
        Check, ConversationEntry, Device, Direction, HistoryEntry, Item, Kind, Peer, Settings,
        Stats, TransferState, now, valid_name,
    },
    storage,
    wire::{Header, noise_builder},
};

const OUTBOX_ROWS: usize = 128;
const OUTBOX_BYTES: usize = 128 * 1024 * 1024;
const RETAIN_ROWS: usize = 250;
const RETAIN_BYTES: usize = 160 * 1024 * 1024;
pub(crate) const RETAIN_CHECKS: usize = 24;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    private_key BLOB NOT NULL CHECK (length(private_key) = 32)
);
CREATE TABLE IF NOT EXISTS settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    sync INTEGER NOT NULL DEFAULT 0,
    notifications INTEGER NOT NULL DEFAULT 1,
    close_to_tray INTEGER NOT NULL DEFAULT 1
);
INSERT OR IGNORE INTO settings (singleton) VALUES (1);
CREATE TABLE IF NOT EXISTS peers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    public_key BLOB NOT NULL UNIQUE CHECK (length(public_key) = 32),
    address TEXT NOT NULL,
    send_copies INTEGER NOT NULL DEFAULT 0,
    apply_copies INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS activity (
    row INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL,
    peer_id TEXT NOT NULL DEFAULT '',
    peer_name TEXT NOT NULL DEFAULT '',
    direction INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    preview TEXT NOT NULL,
    data BLOB NOT NULL,
    digest BLOB NOT NULL,
    at INTEGER NOT NULL,
    state INTEGER NOT NULL DEFAULT 0,
    automatic INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    conversation_id TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS activity_queue ON activity (state, peer_id, row);
CREATE TABLE IF NOT EXISTS receipts (
    peer_id TEXT NOT NULL,
    id TEXT NOT NULL,
    digest BLOB NOT NULL,
    PRIMARY KEY (peer_id, id)
);
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    peer_id TEXT NOT NULL,
    public_key BLOB NOT NULL CHECK (length(public_key) = 32),
    dirty INTEGER NOT NULL DEFAULT 0,
    UNIQUE (peer_id, public_key)
);
CREATE TABLE IF NOT EXISTS connection_checks (
    target TEXT NOT NULL,
    message TEXT NOT NULL,
    success INTEGER NOT NULL,
    at INTEGER NOT NULL
);";

pub struct Store {
    connection: Mutex<Connection>,
    directory: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Outgoing {
    pub row: i64,
    pub peer: Uuid,
    pub attempts: u32,
    pub kind: Kind,
}

impl Store {
    pub fn open(directory: &Path, default_name: &str, key: &[u8; 32]) -> Result<Self> {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(directory)
            .context("Create application data directory")?;
        let connection = storage::open(directory, key)?;
        connection.execute_batch(SCHEMA)?;
        let has_conversation: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('activity') WHERE name='conversation_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_conversation {
            connection.execute_batch(
                "ALTER TABLE activity ADD COLUMN conversation_id TEXT NOT NULL DEFAULT '';",
            )?;
        }
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS activity_conversation ON activity (conversation_id, id, direction)
             WHERE conversation_id != '';",
        )?;
        conversation::recover_missing(&connection, directory)?;
        let store = Self {
            connection: Mutex::new(connection),
            directory: directory.to_owned(),
        };

        if store.device().is_err_and(|error| {
            matches!(
                error.downcast_ref(),
                Some(rusqlite::Error::QueryReturnedNoRows)
            )
        }) {
            let key = noise_builder()?.generate_keypair()?.private;
            let name = if valid_name(default_name) {
                default_name
            } else {
                "This device"
            };
            store.db()?.execute(
                "INSERT OR IGNORE INTO identity (singleton, id, name, private_key) VALUES (1, ?1, ?2, ?3)",
                params![Uuid::new_v4().to_string(), name, key],
            )?;
        }
        store.device()?;
        Ok(store)
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Local storage is unavailable"))
    }

    pub fn device(&self) -> Result<Device> {
        Ok(self.db()?.query_row(
            "SELECT id, name FROM identity WHERE singleton = 1",
            [],
            |row| {
                Ok(Device {
                    id: parse(row, 0)?,
                    name: row.get(1)?,
                    platform: std::env::consts::OS.to_owned(),
                })
            },
        )?)
    }

    pub fn rename(&self, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(valid_name(name), "Enter a device name up to 96 bytes");
        self.db()?
            .execute("UPDATE identity SET name = ?1 WHERE singleton = 1", [name])?;
        Ok(())
    }

    pub(crate) fn private_key(&self) -> Result<[u8; 32]> {
        Ok(self.db()?.query_row(
            "SELECT private_key FROM identity WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn settings(&self) -> Result<Settings> {
        Ok(self.db()?.query_row(
            "SELECT sync, notifications, close_to_tray FROM settings",
            [],
            |row| {
                Ok(Settings {
                    sync: row.get(0)?,
                    notifications: row.get(1)?,
                    close_to_tray: row.get(2)?,
                })
            },
        )?)
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        self.db()?.execute(
            "UPDATE settings SET sync=?1, notifications=?2, close_to_tray=?3 WHERE singleton=1",
            params![
                settings.sync,
                settings.notifications,
                settings.close_to_tray
            ],
        )?;
        Ok(())
    }

    pub fn peers(&self) -> Result<Vec<Peer>> {
        let connection = self.db()?;
        let mut query = connection.prepare(
            "SELECT id, name, platform, public_key, address, send_copies, apply_copies
             FROM peers ORDER BY name COLLATE NOCASE, id",
        )?;
        Ok(query
            .query_map([], read_peer)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn peer(&self, id: Uuid) -> Result<Option<Peer>> {
        let db = self.db()?;
        Ok(read_peer_by_id(&db, id)?)
    }

    pub(crate) fn authenticate(&self, id: Uuid, key: &[u8; 32]) -> Result<Peer> {
        self.peer(id)?
            .filter(|peer| &peer.public_key == key)
            .context("This device must be paired first")
    }

    pub(crate) fn trust(
        &self,
        device: &Device,
        key: &[u8; 32],
        address: SocketAddrV4,
    ) -> Result<()> {
        let conn = self.db()?;
        let conflicting: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM peers
             WHERE (id=?1 AND public_key != ?2) OR (id != ?1 AND public_key=?2))",
            params![device.id.to_string(), key],
            |row| row.get(0),
        )?;
        ensure!(
            !conflicting,
            "A saved device uses a different identity. Remove it before pairing again."
        );
        conn.execute(
            "INSERT INTO peers (id, name, platform, public_key, address) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, platform=excluded.platform, address=excluded.address
             WHERE peers.public_key=excluded.public_key",
            params![device.id.to_string(), device.name, device.platform, key, address.to_string()],
        )?;
        Ok(())
    }

    pub(crate) fn note_address(&self, peer: &Peer, address: SocketAddrV4) -> Result<()> {
        if peer.address != address {
            self.db()?.execute(
                "UPDATE peers SET address=?1 WHERE id=?2 AND public_key=?3",
                params![
                    address.to_string(),
                    peer.device.id.to_string(),
                    peer.public_key
                ],
            )?;
        }
        Ok(())
    }

    pub(crate) fn recent_checks(&self) -> Result<Vec<Check>> {
        let conn = self.db()?;
        let mut statement = conn.prepare(
            "SELECT target, message, success, at FROM connection_checks ORDER BY rowid DESC LIMIT ?1",
        )?;
        Ok(statement
            .query_map([RETAIN_CHECKS as i64], |row| {
                Ok(Check {
                    target: parse(row, 0)?,
                    message: row.get(1)?,
                    success: row.get(2)?,
                    at: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn record_check(&self, check: &Check) -> Result<()> {
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO connection_checks (target, message, success, at) VALUES (?1, ?2, ?3, ?4)",
            params![
                check.target.to_string(),
                check.message,
                check.success,
                check.at
            ],
        )?;
        tx.execute(
            "DELETE FROM connection_checks WHERE rowid IN (
            SELECT rowid FROM connection_checks ORDER BY rowid DESC LIMIT -1 OFFSET ?1
        )",
            [RETAIN_CHECKS as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_peer_sync(&self, id: Uuid, send: bool, apply: bool) -> Result<()> {
        ensure!(
            self.db()?.execute(
                "UPDATE peers SET send_copies=?1, apply_copies=?2 WHERE id=?3",
                params![send, apply, id.to_string()],
            )? == 1,
            "Device is no longer paired"
        );
        Ok(())
    }

    pub fn forget(&self, id: Uuid) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute("DELETE FROM peers WHERE id=?1", [id.to_string()])?;
        tx.execute(
            "UPDATE activity SET state=3, last_error=NULL WHERE state=1 AND peer_id=?1",
            [id.to_string()],
        )?;
        trim_history(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn queue(&self, id: Uuid, item: &Item) -> Result<i64> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let peer = read_peer_by_id(&tx, id)?.context("Pair a device before sending")?;
        let (rows, bytes) = queue_usage(&tx)?;
        ensure!(
            rows < OUTBOX_ROWS && bytes + item.data.len() <= OUTBOX_BYTES,
            "Outbox is full. Deliver or cancel queued items first."
        );
        let row = insert_item(&tx, item, Uuid::now_v7(), Entry::Outgoing(&peer, false))?;
        tx.commit()?;
        Ok(row)
    }

    /// Returns the number queued and the number skipped because the outbox filled.
    pub fn capture(&self, item: &Item) -> Result<(usize, usize)> {
        ensure!(
            item.kind.is_clipboard(),
            "Only clipboard items sync automatically"
        );
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if !tx.query_row("SELECT sync FROM settings", [], |row| row.get::<_, bool>(0))? {
            return Ok((0, 0));
        }
        let id = Uuid::now_v7();
        insert_item(&tx, item, id, Entry::Local)?;
        let eligible = {
            let mut statement = tx.prepare(
                "SELECT id, name, platform, public_key, address, send_copies, apply_copies
                 FROM peers WHERE send_copies=1 ORDER BY name, id",
            )?;
            statement
                .query_map([], read_peer)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let (rows, bytes) = queue_usage(&tx)?;
        let limit = (OUTBOX_ROWS - rows).min((OUTBOX_BYTES - bytes) / item.data.len());
        let queued = eligible.len().min(limit);
        for peer in eligible.iter().take(queued) {
            insert_item(&tx, item, id, Entry::Outgoing(peer, true))?;
        }
        trim_history(&tx)?;
        tx.commit()?;
        Ok((queued, eligible.len() - queued))
    }

    pub(crate) fn due(&self) -> Result<Vec<Outgoing>> {
        let conn = self.db()?;
        let mut statement = conn.prepare(
            "WITH eligible AS (
                SELECT a.row, a.peer_id, a.attempts, a.retry_at, a.kind FROM activity a
                JOIN peers p ON p.id=a.peer_id
                WHERE a.state=1 AND (a.automatic=0 OR (p.send_copies=1 AND (SELECT sync FROM settings)))
                AND (a.conversation_id='' OR EXISTS(SELECT 1 FROM conversations c
                    WHERE c.id=a.conversation_id AND c.peer_id=p.id AND c.public_key=p.public_key))
            )
            SELECT e.row, e.peer_id, e.attempts, e.kind FROM eligible e
            WHERE e.retry_at<=?1 AND e.row = (SELECT min(prev.row) FROM eligible prev WHERE prev.peer_id=e.peer_id)
            ORDER BY e.row LIMIT 4",
        )?;
        Ok(statement
            .query_map([now()], |row| {
                Ok(Outgoing {
                    row: row.get(0)?,
                    peer: parse(row, 1)?,
                    attempts: row.get(2)?,
                    kind: read_kind(row, 3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn outgoing_payload(&self, row: i64) -> Result<Option<(Header, Vec<u8>)>> {
        Ok(self.db()?.query_row(
            "SELECT a.id, a.kind, a.digest, a.data, a.preview FROM activity a JOIN peers p ON a.peer_id=p.id
             WHERE a.row=?1 AND a.state=1 AND (a.automatic=0 OR (p.send_copies=1 AND (SELECT sync FROM settings)))
             AND (a.conversation_id='' OR EXISTS(SELECT 1 FROM conversations c
                WHERE c.id=a.conversation_id AND c.peer_id=p.id AND c.public_key=p.public_key))",
            [row], |row| {
                let bytes: Vec<u8> = row.get(3)?;
                let kind = read_kind(row, 1)?;
                let header = Header {
                    id: parse(row, 0)?, kind, digest: row.get(2)?, size: bytes.len(),
                    file_name: if kind == Kind::File { Some(row.get(4)?) } else { None },
                };
                Ok((header, bytes))
            }
        ).optional()?)
    }

    pub(crate) fn acknowledge(&self, row: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let conversation: Option<String> = tx.query_row(
            "UPDATE activity SET state=2, last_error=NULL, at=?2
             WHERE row=?1 AND (state=1 OR (state=3 AND conversation_id!='')) RETURNING conversation_id",
            params![row, now()],
            |row| row.get(0),
        ).optional()?;
        match conversation.as_deref() {
            Some("") => trim_history(&tx)?,
            Some(id) => conversation::mark_dirty(&tx, id)?,
            None => {}
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn retry_later(&self, delivery: &Outgoing, error: &str) -> Result<()> {
        let delay = (2_i64 << delivery.attempts.min(5)).min(60);
        self.db()?.execute(
            "UPDATE activity SET attempts=attempts+1, retry_at=?1, last_error=?2 WHERE row=?3 AND state=1",
            params![now() + delay, error, delivery.row],
        )?;
        Ok(())
    }

    pub fn retry_queued(&self) -> Result<()> {
        self.db()?.execute(
            "UPDATE activity SET retry_at=0, attempts=0 WHERE state=1",
            [],
        )?;
        Ok(())
    }

    pub fn cancel(&self, row: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE activity SET state=3, last_error=NULL WHERE row=?1 AND state=1",
            [row],
        )?;
        trim_history(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn already_received(&self, peer: &Peer, header: &Header) -> Result<bool> {
        let db = self.db()?;
        check_receipt(&db, peer, header)
    }

    pub(crate) fn record_incoming(
        &self,
        peer: &Peer,
        header: &Header,
        item: &Item,
    ) -> Result<Option<i64>> {
        ensure!(
            item.digest == header.digest
                && item.kind == header.kind
                && item.data.len() == header.size
                && (item.kind != Kind::File
                    || header.file_name.as_deref() == Some(item.preview.as_str())),
            "Payload did not match the transfer offer"
        );
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let id = peer.device.id;
        let peer = read_peer_by_id(&tx, id)?
            .filter(|saved| saved.public_key == peer.public_key)
            .context("Device is no longer paired")?;
        if check_receipt(&tx, &peer, header)? {
            return Ok(None);
        }
        let row = insert_item(&tx, item, header.id, Entry::Incoming(&peer))?;
        if !item.kind.is_conversation() {
            tx.execute(
                "INSERT INTO receipts (peer_id, id, digest) VALUES (?1, ?2, ?3)",
                params![id.to_string(), header.id.to_string(), header.digest],
            )?;
            tx.execute("DELETE FROM receipts WHERE rowid IN (SELECT rowid FROM receipts ORDER BY rowid DESC LIMIT -1 OFFSET 20000)", [])?;
            trim_history(&tx)?;
        }
        tx.commit()?;
        Ok(Some(row))
    }

    pub fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT row, direction, kind, preview, peer_name, at, length(data), state, last_error
             FROM activity WHERE conversation_id='' ORDER BY at DESC, row DESC LIMIT ?1",
        )?;
        Ok(query
            .query_map([limit.min(RETAIN_ROWS + OUTBOX_ROWS) as i64], |row| {
                Ok(HistoryEntry {
                    row: row.get(0)?,
                    direction: match row.get::<_, i64>(1)? {
                        0 => Direction::Local,
                        1 => Direction::Incoming,
                        _ => Direction::Outgoing,
                    },
                    kind: read_kind(row, 2)?,
                    preview: row.get(3)?,
                    peer_name: row.get(4)?,
                    at: row.get(5)?,
                    size: row.get::<_, i64>(6)? as usize,
                    state: read_state(row, 7)?,
                    last_error: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn item(&self, row: i64) -> Result<Item> {
        self.db()?
            .query_row(
                "SELECT kind, data, digest, preview FROM activity WHERE row=?1",
                [row],
                |row| {
                    Ok(Item {
                        kind: read_kind(row, 0)?,
                        data: row.get(1)?,
                        digest: row.get(2)?,
                        preview: row.get(3)?,
                    })
                },
            )
            .optional()?
            .context("This item is no longer in history")
    }

    pub fn clear_history(&self) -> Result<()> {
        self.db()?.execute(
            "DELETE FROM activity WHERE conversation_id='' AND state!=1",
            [],
        )?;
        Ok(())
    }

    pub fn conversation(&self, id: Uuid, limit: usize) -> Result<Vec<ConversationEntry>> {
        let db = self.db()?;
        let peer = read_peer_by_id(&db, id)?.context("Device is no longer paired")?;
        conversation::messages(&db, &peer, limit)
    }

    pub fn conversation_archive(&self, id: Uuid) -> Result<Option<PathBuf>> {
        let db = self.db()?;
        let peer = read_peer_by_id(&db, id)?.context("Device is no longer paired")?;
        conversation::archive(&db, &self.directory, &peer)
    }

    pub(crate) fn flush_archives(&self) -> Result<()> {
        let db = self.db()?;
        conversation::flush(&db, &self.directory)
    }

    pub fn stats(&self) -> Result<Stats> {
        Ok(self.db()?.query_row(
            "SELECT count(DISTINCT id) FILTER (WHERE kind IN (0, 1)),
             count(*) FILTER (WHERE state=2), count(*) FILTER (WHERE direction=1),
             count(*) FILTER (WHERE state=1) FROM activity",
            [],
            |row| {
                Ok(Stats {
                    clips: row.get::<_, i64>(0)? as u64,
                    sent: row.get::<_, i64>(1)? as u64,
                    received: row.get::<_, i64>(2)? as u64,
                    queued: row.get::<_, i64>(3)? as u64,
                })
            },
        )?)
    }
}

pub(crate) fn parse<T: std::str::FromStr>(row: &Row<'_>, index: usize) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, String>(index)?.parse().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
    })
}

pub(crate) fn read_kind(row: &Row<'_>, index: usize) -> rusqlite::Result<Kind> {
    match row.get(index)? {
        0 => Ok(Kind::Text),
        1 => Ok(Kind::Image),
        2 => Ok(Kind::Message),
        3 => Ok(Kind::Chat),
        4 => Ok(Kind::File),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(crate) fn read_state(row: &Row<'_>, index: usize) -> rusqlite::Result<TransferState> {
    Ok(match row.get::<_, i64>(index)? {
        1 => TransferState::Queued,
        2 => TransferState::Sent,
        3 => TransferState::Cancelled,
        _ => TransferState::Saved,
    })
}

fn read_peer(row: &Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        device: Device {
            id: parse(row, 0)?,
            name: row.get(1)?,
            platform: row.get(2)?,
        },
        public_key: row.get(3)?,
        address: parse(row, 4)?,
        send_copies: row.get(5)?,
        apply_copies: row.get(6)?,
    })
}

fn read_peer_by_id(conn: &Connection, id: Uuid) -> rusqlite::Result<Option<Peer>> {
    conn.query_row(
        "SELECT id, name, platform, public_key, address, send_copies, apply_copies FROM peers WHERE id=?1",
        [id.to_string()], read_peer,
    ).optional()
}

enum Entry<'a> {
    Local,
    Incoming(&'a Peer),
    Outgoing(&'a Peer, bool),
}

fn insert_item(tx: &Transaction<'_>, item: &Item, id: Uuid, entry: Entry<'_>) -> Result<i64> {
    let (direction, state, peer, automatic) = match entry {
        Entry::Local => (0, 0, None, false),
        Entry::Incoming(peer) => (1, 0, Some(peer), false),
        Entry::Outgoing(peer, automatic) => (2, 1, Some(peer), automatic),
    };
    let kind = match item.kind {
        Kind::Text => 0,
        Kind::Image => 1,
        Kind::Message => 2,
        Kind::Chat => 3,
        Kind::File => 4,
    };
    let conversation = if item.kind.is_conversation() {
        let peer = peer.context("Conversations require a paired device")?;
        let conversation = conversation::register(tx, peer)?;
        if direction == 1 {
            conversation::mark_dirty(tx, &conversation)?;
        }
        conversation
    } else {
        String::new()
    };
    tx.execute(
        "INSERT INTO activity (id, peer_id, peer_name, direction, kind, preview, data, digest, at, state, automatic, conversation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            id.to_string(), peer.map(|peer| peer.device.id.to_string()).unwrap_or_default(),
            peer.map_or("", |peer| peer.device.name.as_str()), direction, kind, item.preview,
            item.data, item.digest, now(), state, automatic, conversation,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn queue_usage(conn: &Connection) -> Result<(usize, usize)> {
    Ok(conn.query_row(
        "SELECT count(*), coalesce(sum(length(data)), 0) FROM activity WHERE state=1",
        [],
        |row| {
            Ok((
                row.get::<_, i64>(0)? as usize,
                row.get::<_, i64>(1)? as usize,
            ))
        },
    )?)
}

fn check_receipt(conn: &Connection, peer: &Peer, header: &Header) -> Result<bool> {
    if header.kind.is_conversation() {
        return conversation::already_received(conn, peer, header);
    }
    let digest: Option<[u8; 32]> = conn
        .query_row(
            "SELECT digest FROM receipts WHERE peer_id=?1 AND id=?2",
            params![peer.device.id.to_string(), header.id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    match digest {
        Some(digest) if digest == header.digest => Ok(true),
        Some(_) => bail!("Transfer ID was already used with different data"),
        None => Ok(false),
    }
}

fn trim_history(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM activity WHERE row IN (
            SELECT row FROM (
                SELECT row, row_number() OVER (ORDER BY at DESC, row DESC) AS position,
                    sum(length(data)) OVER (ORDER BY at DESC, row DESC) AS bytes
                FROM activity WHERE conversation_id='' AND state != 1
            ) WHERE position > ?1 OR bytes > ?2
        )",
        params![RETAIN_ROWS as i64, RETAIN_BYTES as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_keys_addresses_and_history_into_the_encrypted_cache() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let path = profile.path().join("n4tsuclip.sqlite3");
        let local = Uuid::new_v4();
        let peer = Uuid::new_v4();
        let endpoint = "192.168.237.172:47473";
        let message = "Legacy clipboard message with a private value";
        let private = [0xa7u8; 32];
        {
            let legacy = Connection::open(&path)?;
            legacy.execute_batch(
                &SCHEMA.replace(",\n    conversation_id TEXT NOT NULL DEFAULT ''", ""),
            )?;
            legacy.execute(
                "INSERT INTO identity VALUES (1, ?1, 'Legacy', ?2)",
                params![local.to_string(), private],
            )?;
            legacy.execute(
                "INSERT INTO peers (id, name, platform, public_key, address) VALUES (?1, 'Peer', 'linux', ?2, ?3)",
                params![peer.to_string(), [0xb3u8; 32], endpoint],
            )?;
            legacy.execute(
                "INSERT INTO activity (id, direction, kind, preview, data, digest, at)
                 VALUES (?1, 0, 0, ?2, ?3, ?4, 0)",
                params![
                    Uuid::now_v7().to_string(),
                    message,
                    message.as_bytes(),
                    blake3::hash(message.as_bytes()).as_bytes()
                ],
            )?;
        }

        assert!(std::fs::read(&path)?.starts_with(b"SQLite format 3\0"));
        let key = [0xc8; 32];
        let store = Store::open(profile.path(), "New name", &key)?;
        assert_eq!(store.device()?.id, local);
        assert_eq!(store.private_key()?, private);
        assert_eq!(store.peers()?[0].address.to_string(), endpoint);
        assert_eq!(store.history(10)?[0].preview, message);
        store.record_check(&Check {
            target: endpoint.parse()?,
            message: format!("Reached {endpoint}"),
            success: true,
            at: now(),
        })?;
        for filename in std::fs::read_dir(profile.path())? {
            let disk = std::fs::read(filename?.path())?;
            for secret in [endpoint.as_bytes(), message.as_bytes(), &private] {
                assert!(!disk.windows(secret.len()).any(|window| window == secret));
            }
        }
        drop(store);

        assert!(crate::has_encrypted_cache(profile.path())?);
        assert!(Store::open(profile.path(), "Wrong key", &[0x03; 32]).is_err());
        let reopened = Store::open(profile.path(), "Unused", &key)?;
        assert_eq!(reopened.device()?.id, local);
        assert_eq!(reopened.recent_checks()?[0].target.to_string(), endpoint);
        Ok(())
    }

    #[test]
    fn a_retried_acknowledged_transfer_does_not_recreate_history() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path(), "Receiver", &[7; 32])?;
        let sender = Device {
            id: Uuid::new_v4(),
            name: "Sender".into(),
            platform: "linux".into(),
        };
        let key: [u8; 32] = noise_builder()?
            .generate_keypair()?
            .public
            .try_into()
            .map_err(|_| anyhow::anyhow!("Unexpected Noise key size"))?;
        store.trust(&sender, &key, "127.0.0.1:47473".parse()?)?;
        let peer = store.authenticate(sender.id, &key)?;
        let item = Item::text(Kind::Message, "A transfer with a lost acknowledgment")?;
        let mut header = Header {
            id: Uuid::now_v7(),
            kind: Kind::Message,
            size: item.data.len(),
            digest: item.digest,
            file_name: None,
        };

        assert!(store.record_incoming(&peer, &header, &item)?.is_some());
        assert!(store.record_incoming(&peer, &header, &item)?.is_none());
        assert_eq!(store.history(10)?.len(), 1);

        store.clear_history()?;
        assert!(store.already_received(&peer, &header)?);
        assert!(store.history(10)?.is_empty());
        header.digest[0] ^= 1;
        assert!(store.already_received(&peer, &header).is_err());
        Ok(())
    }
}
