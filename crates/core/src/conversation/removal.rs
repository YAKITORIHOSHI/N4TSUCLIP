use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{mark_dirty, register, thread_id};
use crate::{Peer, store::parse, wire::Header};

const REMOVAL_BATCH: usize = 8;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct Removal {
    id: Uuid,
    grouped: bool,
}

pub(crate) fn unsend(conn: &Connection, row: i64, for_all: bool) -> Result<()> {
    let target = conn
        .query_row(
            "SELECT conversation_id, coalesce(message_group, id), message_group IS NOT NULL, direction
             FROM activity WHERE row=?1 AND conversation_id!='' AND state!=3",
            [row],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Removal { id: parse(row, 1)?, grouped: row.get(2)? },
                    row.get::<_, u8>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((thread, removal, direction)) = target else {
        return Ok(());
    };
    ensure!(
        direction == 2 || !for_all,
        "You can only unsend your own messages for all."
    );
    remove(conn, &thread, removal, direction, for_all)?;
    Ok(())
}

fn remove(
    conn: &Connection,
    thread: &str,
    removal: Removal,
    direction: u8,
    pending: bool,
) -> Result<bool> {
    let id = removal.id.to_string();
    // Record the target even if the original message hasn't arrived.
    conn.execute(
        "INSERT INTO conversation_removals (conversation_id, message_id, grouped, direction, pending)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO UPDATE SET pending=1 WHERE excluded.pending=1",
        params![thread, id, removal.grouped, direction, pending],
    )?;
    // A local-only removal must still let an outgoing transfer reach its recipient.
    let deleted = conn.execute(
        "DELETE FROM activity WHERE conversation_id=?1 AND coalesce(message_group, id)=?2
         AND (message_group IS NOT NULL)=?3 AND direction=?4 AND (?5 OR direction=1 OR state!=1)",
        params![thread, id, removal.grouped, direction, pending],
    )? != 0;
    if deleted {
        mark_dirty(conn, thread)?;
    }
    Ok(deleted)
}

pub(crate) fn was_removed(conn: &Connection, peer: &Peer, header: &Header) -> Result<bool> {
    let id = header.message_group.unwrap_or(header.id).to_string();
    Ok(conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM conversation_removals r JOIN conversations c ON c.id=r.conversation_id
             WHERE c.peer_id=?1 AND c.public_key=?2 AND r.message_id=?3 AND r.grouped=?4 AND r.direction=1
         )",
        params![peer.device.id.to_string(), peer.public_key, id, header.message_group.is_some()],
        |row| row.get(0),
    )?)
}

pub(crate) fn pending(conn: &Connection, peer: &Peer) -> Result<Vec<Removal>> {
    let Some(thread) = thread_id(conn, peer)? else {
        return Ok(Vec::new());
    };
    let mut statement = conn.prepare(
        "SELECT message_id, grouped FROM conversation_removals
         WHERE conversation_id=?1 AND direction=2 AND pending=1 AND retry_at<=?2
         ORDER BY retry_at, message_id LIMIT ?3",
    )?;
    let ready = if peer.is_online_peer() {
        crate::now()
    } else {
        i64::MAX
    };
    Ok(statement
        .query_map(params![thread, ready, REMOVAL_BATCH as i64], |row| {
            Ok(Removal {
                id: parse(row, 0)?,
                grouped: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn acknowledge(conn: &Connection, peer: &Peer, removals: &[Removal]) -> Result<()> {
    let Some(thread) = thread_id(conn, peer)? else {
        return Ok(());
    };
    let mut statement = conn.prepare(
        "UPDATE conversation_removals SET pending=0 WHERE conversation_id=?1
         AND message_id=?2 AND grouped=?3 AND direction=2",
    )?;
    for removal in removals {
        statement.execute(params![thread, removal.id.to_string(), removal.grouped])?;
    }
    Ok(())
}

pub(crate) fn claim_online(conn: &Connection, peer: &Peer, removal: Removal) -> Result<bool> {
    let Some(thread) = thread_id(conn, peer)? else {
        return Ok(false);
    };
    let now = crate::now();
    // Give new commands a turn while earlier ones wait for a receipt.
    Ok(conn.execute(
        "UPDATE conversation_removals SET retry_at=?4 WHERE conversation_id=?1
         AND message_id=?2 AND grouped=?3 AND direction=2 AND pending=1 AND retry_at<=?5",
        params![
            thread,
            removal.id.to_string(),
            removal.grouped,
            now + 30,
            now
        ],
    )? != 0)
}

pub(crate) fn receive(conn: &Connection, peer: &Peer, removals: &[Removal]) -> Result<bool> {
    ensure!(
        removals.len() <= REMOVAL_BATCH
            && removals
                .iter()
                .all(|removal| removal.id.get_version_num() == 7),
        "Invalid message removal"
    );
    if removals.is_empty() {
        return Ok(false);
    }
    let thread = register(conn, peer)?;
    let mut changed = false;
    for &removal in removals {
        changed |= remove(conn, &thread, removal, 1, false)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, Item, Kind, Store};

    #[test]
    fn removals_block_late_group_parts_and_are_scoped_to_the_sender() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path(), "Local", &[1; 32])?;
        let device = Device {
            id: Uuid::new_v4(),
            name: "Peer".into(),
            platform: "linux".into(),
        };
        let key = [2; 32];
        store.trust(&device, &key, "127.0.0.1:47473".parse()?, None)?;
        let peer = store.authenticate(device.id, &key)?;
        let text = Item::text(Kind::Chat, "A late message")?;
        let file = Item::file("late.bin", vec![1, 2, 3])?;
        let row = store.queue_items(device.id, &[&text, &file])?;
        let (file_header, _) = store.outgoing_payload(row)?.unwrap();
        let text_row = store.conversation(device.id, 1)?[0].row;
        let (text_header, _) = store.outgoing_payload(text_row)?.unwrap();
        let removal = Removal {
            id: file_header.message_group.unwrap(),
            grouped: true,
        };
        assert!(!store.receive_removals(&peer, &[removal])?);
        drop(store);

        let store = Store::open(profile.path(), "Local", &[1; 32])?;
        for (header, item) in [(&text_header, &text), (&file_header, &file)] {
            assert!(store.already_received(&peer, header)?);
            assert!(store.record_incoming(&peer, header, item)?.is_none());
        }
        let remaining = store.conversation(device.id, 10)?;
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|entry| entry.outgoing));
        Ok(())
    }
}
