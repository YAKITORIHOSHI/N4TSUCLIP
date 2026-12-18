use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use image::ImageFormat;
use rusqlite::Connection;
use serde::Serialize;
use uuid::Uuid;

use super::{delivery_state, message_time, thread_id};
use crate::{
    Device, Item, Peer, TransferState,
    store::{optional_uuid, parse, read_state},
};

pub(crate) struct Entry {
    row: i64,
    id: Uuid,
    message_group: Option<Uuid>,
    outgoing: bool,
    created_at_unix: i64,
    state: TransferState,
    my_reaction: Option<String>,
    peer_reaction: Option<String>,
}

pub(crate) fn snapshot(db: &Connection, peer: &Peer) -> Result<Vec<Entry>> {
    let Some(id) = thread_id(db, peer)? else {
        return Ok(Vec::new());
    };
    let mut statement = db.prepare(
        "SELECT a.row, a.id, a.message_group, a.direction, a.state, coalesce(s.dispatched, 0),
             coalesce(s.seen, 0), s.my_reaction, s.peer_reaction
         FROM visible_activity a LEFT JOIN conversation_status s ON s.message_row=a.row
         WHERE a.conversation_id=?1
         ORDER BY coalesce(a.message_group, a.id), a.direction, a.id, a.row",
    )?;
    let mut rows = statement.query([id])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let id = parse(row, 1)?;
        let outgoing = row.get::<_, u8>(3)? == 2;
        entries.push(Entry {
            row: row.get(0)?,
            id,
            message_group: optional_uuid(row, 2)?,
            outgoing,
            created_at_unix: message_time(id)?,
            state: delivery_state(read_state(row, 4)?, row.get(5)?, outgoing && row.get(6)?),
            my_reaction: row.get(7)?,
            peer_reaction: row.get(8)?,
        });
    }
    Ok(entries)
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Content<'a> {
    Text {
        text: &'a str,
    },
    File {
        name: &'a str,
        path: String,
        size: usize,
    },
}

#[derive(Serialize)]
struct Message<'a> {
    id: Uuid,
    message_group: Option<Uuid>,
    sender: Uuid,
    created_at_unix: i64,
    state: &'static str,
    my_reaction: Option<String>,
    peer_reaction: Option<String>,
    #[serde(flatten)]
    content: Content<'a>,
}

pub(crate) fn write(
    destination: &Path,
    local: &Device,
    peer: &Device,
    entries: Vec<Entry>,
    read_item: impl Fn(i64) -> Result<Item>,
) -> Result<PathBuf> {
    let folder = tempfile::Builder::new()
        .prefix("BACKUP-")
        .tempdir_in(destination)
        .context("Create backup folder in the selected location")?;
    fs::create_dir(folder.path().join("imgs"))?;
    let mut json = BufWriter::new(File::create(folder.path().join("conversation.json"))?);
    json.write_all(b"{\"version\":1,\"local_device\":")?;
    serde_json::to_writer(&mut json, local)?;
    json.write_all(b",\"peer\":")?;
    serde_json::to_writer(&mut json, peer)?;
    json.write_all(b",\"messages\":[")?;
    // Snapshot the row metadata first. Conversation bodies are immutable and can be read one at a time.
    for (index, entry) in entries.into_iter().enumerate() {
        let item = read_item(entry.row)?;
        let content = if let Some(name) = item.file_name() {
            let path = save_file(folder.path(), entry.row, name, item.data())
                .with_context(|| format!("Back up attachment {name}"))?;
            Content::File {
                name,
                path,
                size: item.data().len(),
            }
        } else {
            Content::Text {
                text: std::str::from_utf8(item.data())?,
            }
        };
        if index > 0 {
            json.write_all(b",")?;
        }
        json.write_all(b"\n")?;
        serde_json::to_writer(
            &mut json,
            &Message {
                id: entry.id,
                message_group: entry.message_group,
                sender: if entry.outgoing { local.id } else { peer.id },
                created_at_unix: entry.created_at_unix,
                state: match entry.state {
                    TransferState::Saved => "received",
                    TransferState::Queued => "queued",
                    TransferState::Sent => "sent",
                    TransferState::Delivered => "delivered",
                    TransferState::Seen => "seen",
                    TransferState::Cancelled => "cancelled",
                },
                my_reaction: entry.my_reaction,
                peer_reaction: entry.peer_reaction,
                content,
            },
        )?;
    }
    json.write_all(b"\n]}\n")?;
    json.flush()?;
    json.get_ref().sync_all()?;
    drop(json);
    Ok(folder.keep())
}

fn save_file(folder: &Path, row: i64, name: &str, bytes: &[u8]) -> Result<String> {
    let extension = match image::guess_format(bytes).ok() {
        Some(ImageFormat::Png) => Some("png"),
        Some(ImageFormat::Jpeg) => Some("jpg"),
        Some(ImageFormat::WebP) => Some("webp"),
        Some(ImageFormat::Gif) => Some("gif"),
        Some(ImageFormat::Bmp) => Some("bmp"),
        _ => None,
    };
    let (directory, extension) = if let Some(extension) = extension {
        ("imgs", extension)
    } else {
        fs::create_dir_all(folder.join("files"))?;
        let extension = Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| {
                !ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .unwrap_or("bin");
        ("files", extension)
    };
    let relative = format!("{directory}/{row}.{extension}");
    let mut file = File::create(folder.join(&relative))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(relative)
}
