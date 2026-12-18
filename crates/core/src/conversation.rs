use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use aes_siv::{KeyInit, siv::Aes256Siv};
use anyhow::{Context, Result, anyhow, ensure};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use curve25519_dalek::montgomery::MontgomeryPoint;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    ConversationContent, ConversationEntry, ConversationSummary, EMOJI_CATALOG, Kind, Peer,
    REACTIONS, TransferState, wire::Header,
};

pub(crate) mod backup;
pub(crate) mod removal;

const ARCHIVE_FORMAT: &[u8] = b"N4TSUCLIP conversation archive v1";
const ARCHIVE_DIRECTORY: &str = "conversations";
const UPDATE_BATCH: usize = 24;
const SEND_UPDATE_BATCH: usize = 20;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Update {
    id: Uuid,
    outgoing: bool,
    revision: i64,
    seen: bool,
    reaction: Option<String>,
    // Older clients still acknowledge updates with reactions outside the original palette.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unicode_reaction: Option<String>,
}

struct ConversationKey {
    id: String,
    local: Uuid,
    peer: Uuid,
    secret: Zeroizing<[u8; 64]>,
}

impl ConversationKey {
    fn derive(conn: &Connection, peer: Uuid, public_key: [u8; 32]) -> Result<Self> {
        let (local, private_key): (String, [u8; 32]) = conn.query_row(
            "SELECT id, private_key FROM identity WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let local: Uuid = local.parse()?;
        let private_key = Zeroizing::new(private_key);
        let local_public = MontgomeryPoint::mul_base_clamped(*private_key);
        let agreement = MontgomeryPoint(public_key).mul_clamped(*private_key);
        let shared = Zeroizing::new(agreement.to_bytes());
        ensure!(
            shared.iter().any(|byte| *byte != 0),
            "Invalid conversation identity"
        );

        let mut parties = [(local, local_public.to_bytes()), (peer, public_key)];
        parties.sort_unstable();
        let mut derivation = blake3::Hasher::new_derive_key("N4TSUCLIP conversation keys v1");
        derivation.update(shared.as_ref());
        for (id, public) in parties {
            derivation.update(id.as_bytes());
            derivation.update(&public);
        }
        let mut derived = derivation.finalize_xof();
        let mut secret = Zeroizing::new([0; 64]);
        let mut identifier = [0; 16];
        derived.fill(secret.as_mut());
        derived.fill(&mut identifier);
        Ok(Self {
            id: URL_SAFE_NO_PAD.encode(identifier),
            local,
            peer,
            secret,
        })
    }
}

fn path(directory: &Path, id: &str) -> PathBuf {
    directory.join(ARCHIVE_DIRECTORY).join(format!("{id}.json"))
}

pub(crate) fn register(conn: &Connection, peer: &Peer) -> Result<String> {
    if let Some(id) = thread_id(conn, peer)? {
        return Ok(id);
    }
    let key = ConversationKey::derive(conn, peer.device.id, peer.public_key)?;
    conn.execute(
        "INSERT INTO conversations (id, peer_id, public_key) VALUES (?1, ?2, ?3)",
        params![key.id, peer.device.id.to_string(), peer.public_key],
    )?;
    Ok(key.id)
}

fn thread_id(conn: &Connection, peer: &Peer) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT id FROM conversations WHERE peer_id=?1 AND public_key=?2",
            params![peer.device.id.to_string(), peer.public_key],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn already_received(conn: &Connection, peer: &Peer, header: &Header) -> Result<bool> {
    let saved = conn
        .query_row(
            "SELECT a.digest, a.kind, a.preview, length(a.data)
         FROM activity a JOIN conversations c ON a.conversation_id=c.id
         WHERE c.peer_id=?1 AND c.public_key=?2 AND a.id=?3 AND a.direction=1",
            params![
                peer.device.id.to_string(),
                peer.public_key,
                header.id.to_string()
            ],
            |row| {
                Ok((
                    row.get::<_, [u8; 32]>(0)?,
                    crate::store::read_kind(row, 1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? as usize,
                ))
            },
        )
        .optional()?;
    let Some((digest, kind, name, size)) = saved else {
        return Ok(false);
    };
    ensure!(
        digest == header.digest
            && kind == header.kind
            && size == header.size
            && (kind != Kind::File || header.file_name.as_deref() == Some(name.as_str())),
        "Transfer ID was already used with different data"
    );
    Ok(true)
}

pub(crate) fn mark_dirty(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("UPDATE conversations SET dirty=1 WHERE id=?1", [id])?;
    Ok(())
}

pub(crate) fn archive(conn: &Connection, directory: &Path, peer: &Peer) -> Result<Option<PathBuf>> {
    let ready: Option<String> = conn
        .query_row(
            "SELECT id FROM conversations WHERE peer_id=?1 AND public_key=?2 AND dirty=0",
            params![peer.device.id.to_string(), peer.public_key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(ready
        .map(|id| path(directory, &id))
        .filter(|file| file.is_file()))
}

fn content(row: &Row<'_>) -> rusqlite::Result<ConversationContent> {
    match crate::store::read_kind(row, 3)? {
        Kind::Chat => Ok(ConversationContent::Text(row.get(4)?)),
        Kind::File => Ok(ConversationContent::File {
            name: row.get(5)?,
            size: row.get::<_, i64>(6)? as usize,
        }),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(crate) fn messages(
    conn: &Connection,
    peer: &Peer,
    limit: usize,
) -> Result<Vec<ConversationEntry>> {
    let Some(id) = thread_id(conn, peer)? else {
        return Ok(Vec::new());
    };
    let mut statement = conn.prepare(
        "WITH page AS (
            SELECT coalesce(message_group, id) AS message_id, direction, message_group IS NOT NULL AS grouped
            FROM visible_activity WHERE conversation_id=?1 GROUP BY 1, 2, 3
            ORDER BY 1 DESC, 2 DESC, 3 DESC LIMIT ?2
         )
         SELECT a.row, a.id, a.direction, a.kind, CASE WHEN a.kind=3 THEN CAST(a.payload AS TEXT) END,
            a.preview, a.payload_size, a.state, a.last_error,
            coalesce(s.dispatched, 0), coalesce(s.seen, 0), s.my_reaction, s.peer_reaction, a.message_group
         FROM page JOIN activity_payloads a ON a.conversation_id=?1 AND a.state!=3
            AND coalesce(a.message_group, a.id)=page.message_id AND a.direction=page.direction
            AND (a.message_group IS NOT NULL)=page.grouped
         LEFT JOIN conversation_status s ON s.message_row=a.row
         ORDER BY page.message_id, page.direction, page.grouped, a.id, a.row",
    )?;
    let mut entries = Vec::new();
    let mut rows = statement.query(params![id, limit as i64])?;
    while let Some(row) = rows.next()? {
        let outgoing = row.get::<_, u8>(2)? == 2;
        let seen = row.get(10)?;
        entries.push(ConversationEntry {
            row: row.get(0)?,
            message_group: crate::store::optional_uuid(row, 13)?,
            outgoing,
            content: content(row)?,
            at: message_time(crate::store::parse(row, 1)?)?,
            state: delivery_state(
                crate::store::read_state(row, 7)?,
                row.get(9)?,
                outgoing && seen,
            ),
            last_error: row.get(8)?,
            seen,
            my_reaction: row.get(11)?,
            peer_reaction: row.get(12)?,
        });
    }
    Ok(entries)
}

fn message_time(id: Uuid) -> Result<i64> {
    Ok(id
        .get_timestamp()
        .context("Invalid conversation timestamp")?
        .to_unix()
        .0 as i64)
}

fn delivery_state(state: TransferState, dispatched: bool, seen: bool) -> TransferState {
    match state {
        TransferState::Queued if dispatched => TransferState::Sent,
        TransferState::Delivered if seen => TransferState::Seen,
        _ => state,
    }
}

pub(crate) fn summaries(conn: &Connection) -> Result<Vec<ConversationSummary>> {
    let mut statement = conn.prepare(
        "SELECT c.peer_id, a.id, a.direction, a.kind, a.preview, a.state,
            coalesce(s.dispatched, 0), coalesce(s.seen, 0),
            EXISTS (SELECT 1 FROM visible_activity other LEFT JOIN conversation_status status
                ON status.message_row=other.row WHERE other.conversation_id=c.id
                AND other.direction=1 AND coalesce(status.seen, 0)=0),
            reaction.peer_reaction, reaction.unread_reaction_at, target.direction
         FROM conversations c JOIN peers p ON p.id=c.peer_id AND p.public_key=c.public_key
         JOIN activity a ON a.row=(SELECT row FROM visible_activity WHERE conversation_id=c.id
             ORDER BY id DESC, row DESC LIMIT 1)
         LEFT JOIN conversation_status s ON s.message_row=a.row
         LEFT JOIN conversation_status reaction ON reaction.message_row=(
             SELECT item.row FROM visible_activity item JOIN conversation_status status ON status.message_row=item.row
             WHERE item.conversation_id=c.id AND status.unread_reaction_at IS NOT NULL
             ORDER BY status.unread_reaction_at DESC, item.row DESC LIMIT 1
         )
         LEFT JOIN activity target ON target.row=reaction.message_row",
    )?;
    let mut rows = statement.query([])?;
    let mut summaries = Vec::new();
    while let Some(row) = rows.next()? {
        let outgoing = row.get::<_, u8>(2)? == 2;
        let preview: String = row.get(4)?;
        let reaction_at: Option<i64> = row.get(10)?;
        let mut summary = ConversationSummary {
            peer: crate::store::parse(row, 0)?,
            at: message_time(crate::store::parse(row, 1)?)?,
            outgoing,
            preview: if crate::store::read_kind(row, 3)? == Kind::File {
                format!("Attachment · {preview}")
            } else {
                preview
            },
            state: delivery_state(
                crate::store::read_state(row, 5)?,
                row.get(6)?,
                outgoing && row.get::<_, bool>(7)?,
            ),
            unread: row.get::<_, bool>(8)? || reaction_at.is_some(),
            unread_reaction: reaction_at.is_some(),
        };
        if let Some(at) = reaction_at.filter(|at| *at >= summary.at)
            && let Some(symbol) = row.get::<_, Option<String>>(9)?
        {
            summary.at = at;
            summary.outgoing = false;
            summary.preview = if row.get::<_, u8>(11)? == 2 {
                format!("Reacted {symbol} to your message")
            } else {
                format!("Reacted {symbol}")
            };
        }
        summaries.push(summary);
    }
    Ok(summaries)
}

pub(crate) fn mark_dispatched(conn: &Connection, row: i64) -> Result<bool> {
    Ok(conn.execute(
        "INSERT INTO conversation_status (message_row, dispatched)
         SELECT row, 1 FROM activity WHERE row=?1 AND state=1
         ON CONFLICT(message_row) DO UPDATE SET dispatched=1 WHERE dispatched=0",
        [row],
    )? != 0)
}

pub(crate) fn mark_seen(conn: &Connection, rows: &[i64]) -> Result<bool> {
    let mut statement = conn.prepare(
        "INSERT INTO conversation_status (message_row, seen, revision)
         SELECT a.row, 1, 1 FROM activity a JOIN conversations c ON c.id=a.conversation_id
         JOIN peers p ON p.id=c.peer_id AND p.public_key=c.public_key
         WHERE a.row=?1 AND a.direction=1
         ON CONFLICT(message_row) DO UPDATE SET seen=1, revision=revision+1 WHERE seen=0",
    )?;
    let mut changed = false;
    for row in rows {
        changed |= statement.execute([row])? != 0;
    }
    Ok(changed)
}

fn original_reaction(emoji: &str) -> bool {
    REACTIONS.iter().any(|(symbol, _)| *symbol == emoji)
}

fn valid_reaction(emoji: &str) -> bool {
    static EMOJI: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        EMOJI_CATALOG
            .lines()
            .filter_map(|entry| entry.split_once('\t').map(|(value, _)| value))
            .collect()
    });
    original_reaction(emoji) || EMOJI.contains(emoji)
}

pub(crate) fn react(conn: &Connection, row: i64, emoji: &str) -> Result<()> {
    ensure!(valid_reaction(emoji), "Invalid reaction");
    let changed = conn.execute(
        "INSERT INTO conversation_status (message_row, my_reaction, revision)
         SELECT a.row, ?2, 1 FROM activity a JOIN conversations c ON c.id=a.conversation_id
         JOIN peers p ON p.id=c.peer_id AND p.public_key=c.public_key
         WHERE a.row=?1 AND a.state IN (0, 2)
         ON CONFLICT(message_row) DO UPDATE SET
             my_reaction=CASE WHEN my_reaction=?2 THEN NULL ELSE ?2 END, revision=revision+1",
        params![row, emoji],
    )?;
    ensure!(changed != 0, "Message is unavailable for reactions");
    Ok(())
}

pub(crate) fn pending_updates(conn: &Connection, peer: &Peer) -> Result<Vec<Update>> {
    let Some(id) = thread_id(conn, peer)? else {
        return Ok(Vec::new());
    };
    let mut statement = conn.prepare(
        "SELECT a.id, a.direction, s.seen, s.my_reaction, s.revision
         FROM activity a JOIN conversation_status s ON s.message_row=a.row
         WHERE a.conversation_id=?1 AND s.revision>s.acknowledged_revision
         ORDER BY a.row LIMIT ?2",
    )?;
    Ok(statement
        .query_map(params![id, SEND_UPDATE_BATCH as i64], |row| {
            let outgoing = row.get::<_, u8>(1)? == 2;
            let reaction: Option<String> = row.get(3)?;
            let (reaction, unicode_reaction) = if reaction.as_deref().is_none_or(original_reaction)
            {
                (reaction, None)
            } else {
                (None, reaction)
            };
            Ok(Update {
                id: crate::store::parse(row, 0)?,
                outgoing,
                seen: !outgoing && row.get::<_, bool>(2)?,
                reaction,
                unicode_reaction,
                revision: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn acknowledge_updates(
    conn: &Connection,
    peer: &Peer,
    updates: &[Update],
) -> Result<()> {
    let Some(id) = thread_id(conn, peer)? else {
        return Ok(());
    };
    let mut statement = conn.prepare(
        "UPDATE conversation_status SET acknowledged_revision=max(acknowledged_revision, ?4)
         WHERE message_row=(SELECT row FROM activity WHERE conversation_id=?1 AND id=?2 AND direction=?3)",
    )?;
    for update in updates {
        statement.execute(params![
            id,
            update.id.to_string(),
            if update.outgoing { 2 } else { 1 },
            update.revision
        ])?;
    }
    Ok(())
}

pub(crate) fn receive_updates(conn: &Connection, peer: &Peer, updates: &[Update]) -> Result<bool> {
    ensure!(
        updates.len() <= UPDATE_BATCH,
        "Too many conversation updates"
    );
    let Some(id) = thread_id(conn, peer)? else {
        return Ok(false);
    };
    let mut statement = conn.prepare(
        "INSERT INTO conversation_status (message_row, seen, peer_reaction, peer_revision, unread_reaction_at)
         SELECT a.row, ?4, ?5, ?6, CASE WHEN ?5 IS NOT NULL THEN ?7 END
         FROM activity a JOIN conversations c ON c.id=a.conversation_id
         JOIN peers p ON p.id=c.peer_id AND p.public_key=c.public_key
         WHERE a.conversation_id=?1 AND a.id=?2 AND a.direction=?3 AND a.state!=3
         ON CONFLICT(message_row) DO UPDATE SET seen=max(seen, excluded.seen),
             unread_reaction_at=CASE WHEN peer_reaction IS NOT excluded.peer_reaction
                 THEN excluded.unread_reaction_at ELSE unread_reaction_at END,
             peer_reaction=excluded.peer_reaction, peer_revision=excluded.peer_revision
         WHERE peer_revision<excluded.peer_revision",
    )?;
    let mut changed = false;
    for update in updates {
        ensure!(
            update.id.get_version_num() == 7
                && update.revision > 0
                && (!update.seen || !update.outgoing)
                && update.reaction.as_deref().is_none_or(original_reaction)
                && (update.reaction.is_none() || update.unicode_reaction.is_none())
                && update
                    .unicode_reaction
                    .as_deref()
                    .is_none_or(valid_reaction),
            "Invalid conversation update"
        );
        changed |= statement.execute(params![
            id,
            update.id.to_string(),
            if update.outgoing { 1 } else { 2 },
            update.seen,
            update
                .reaction
                .as_ref()
                .or(update.unicode_reaction.as_ref()),
            update.revision,
            crate::now(),
        ])? != 0;
    }
    Ok(changed)
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ArchiveContent {
    Text {
        text: String,
    },
    File {
        name: String,
        size: usize,
        digest: String,
    },
}

#[derive(Serialize)]
struct ArchiveEntry {
    id: Uuid,
    sender: Uuid,
    #[serde(flatten)]
    content: ArchiveContent,
}

#[derive(Serialize)]
struct Envelope {
    version: u8,
    cipher: &'static str,
    ciphertext: String,
}

fn write_archive(conn: &Connection, destination: &Path, key: &ConversationKey) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT row, id, direction, kind, CASE WHEN kind=3 THEN CAST(payload AS TEXT) END,
            preview, payload_size, digest
         FROM activity_payloads
         WHERE conversation_id=?1 AND state IN (0, 2)
         ORDER BY id, CASE WHEN direction=1 THEN ?2 ELSE ?3 END",
    )?;
    let mut rows = statement.query(params![key.id, key.peer.to_string(), key.local.to_string()])?;
    let mut plain = Zeroizing::new(vec![b'[']);
    while let Some(row) = rows.next()? {
        if plain.len() > 1 {
            plain.push(b',');
        }
        let entry = ArchiveEntry {
            id: crate::store::parse(row, 1)?,
            sender: if row.get::<_, u8>(2)? == 1 {
                key.peer
            } else {
                key.local
            },
            content: match content(row)? {
                ConversationContent::Text(text) => ArchiveContent::Text { text },
                ConversationContent::File { name, size } => ArchiveContent::File {
                    name,
                    size,
                    digest: STANDARD.encode(row.get::<_, [u8; 32]>(7)?),
                },
            },
        };
        serde_json::to_writer(&mut *plain, &entry)?;
    }
    plain.push(b']');
    let ciphertext = Aes256Siv::new_from_slice(key.secret.as_ref())
        .map_err(|_| anyhow!("Invalid conversation encryption key"))?
        .encrypt([ARCHIVE_FORMAT, key.id.as_bytes()], &plain)
        .map_err(|_| anyhow!("Encrypt conversation archive"))?;
    let folder = destination
        .parent()
        .context("Missing conversation archive directory")?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(folder)?;
    let mut staged = NamedTempFile::new_in(folder)?;
    serde_json::to_writer(
        staged.as_file_mut(),
        &Envelope {
            version: 1,
            cipher: "AES-256-SIV",
            ciphertext: STANDARD.encode(ciphertext),
        },
    )?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(destination)?;
    #[cfg(unix)]
    fs::File::open(folder)?.sync_all()?;
    Ok(())
}

pub(crate) fn flush(conn: &Connection, directory: &Path) -> Result<()> {
    let mut statement =
        conn.prepare("SELECT id, peer_id, public_key FROM conversations WHERE dirty=1")?;
    let pending = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                crate::store::parse(row, 1)?,
                row.get::<_, [u8; 32]>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut failure = None;
    for (id, peer, public_key) in pending {
        let result = (|| {
            let key = ConversationKey::derive(conn, peer, public_key)?;
            ensure!(key.id == id, "Conversation identity changed");
            write_archive(conn, &path(directory, &id), &key)?;
            conn.execute("UPDATE conversations SET dirty=0 WHERE id=?1", [id])?;
            Ok(())
        })();
        if let Err(error) = result {
            failure = Some(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

pub(crate) fn recover_missing(conn: &Connection, directory: &Path) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT id FROM conversations c WHERE dirty=0 AND EXISTS (
            SELECT 1 FROM activity a WHERE a.conversation_id=c.id AND a.state IN (0, 2)
         )",
    )?;
    for id in statement.query_map([], |row| row.get::<_, String>(0))? {
        let id = id?;
        if !path(directory, &id).is_file() {
            mark_dirty(conn, &id)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, Item, Store, storage, wire::noise_builder};

    #[test]
    fn saved_archive_contains_the_message_and_rejects_modified_ciphertext() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let cache_key = [0x31; 32];
        let store = Store::open(profile.path(), "Sender", &cache_key)?;
        let peer = Device {
            id: Uuid::new_v4(),
            name: "Peer".into(),
            platform: "linux".into(),
        };
        let public_key: [u8; 32] = noise_builder()?
            .generate_keypair()?
            .public
            .try_into()
            .map_err(|_| anyhow!("Unexpected Noise key length"))?;
        store.trust(&peer, &public_key, "127.0.0.1:47473".parse()?, None)?;
        let row = store.queue(
            peer.id,
            &Item::text(Kind::Chat, "Encrypted archive message")?,
        )?;
        store.acknowledge(row)?;
        store.flush_archives()?;

        let archive = store
            .conversation_archive(peer.id)?
            .context("Missing archive")?;
        let envelope: serde_json::Value = serde_json::from_slice(&fs::read(archive)?)?;
        let mut data = STANDARD.decode(
            envelope["ciphertext"]
                .as_str()
                .context("Missing ciphertext")?,
        )?;
        let conn = storage::open(profile.path(), &cache_key)?;
        let key = ConversationKey::derive(&conn, peer.id, public_key)?;
        let mut cipher = Aes256Siv::new_from_slice(key.secret.as_ref())
            .map_err(|_| anyhow!("Invalid archive key"))?;
        let headers = [ARCHIVE_FORMAT, key.id.as_bytes()];
        let plaintext = cipher
            .decrypt(headers, &data)
            .map_err(|_| anyhow!("Archive authentication failed"))?;
        let content: serde_json::Value = serde_json::from_slice(&plaintext)?;
        assert_eq!(content[0]["text"], "Encrypted archive message");
        assert_eq!(content[0]["sender"], store.device()?.id.to_string());

        data[0] ^= 1;
        assert!(cipher.decrypt(headers, &data).is_err());
        Ok(())
    }
}
