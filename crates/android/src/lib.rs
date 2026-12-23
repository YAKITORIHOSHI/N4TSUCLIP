mod document;

use std::{
    fs::{self, File},
    io::{Cursor, Read},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::{Context, Result, bail, ensure};
use jni::{
    EnvUnowned,
    errors::ThrowRuntimeExAndDefault,
    objects::{JByteArray, JObject, JString},
    sys::jboolean,
};
use n4tsuclip_core::{
    ConversationContent, DEFAULT_PORT, Direction, Event, Item, Kind, Lan, MAX_FILE_BYTES,
    OnlineAction, REACTIONS, Store, check_for_update, decode_attachment, decode_png,
    download_update, is_svg, parse_endpoint, preview_text, render_svg,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use uuid::Uuid;
use zeroize::Zeroizing;

struct Session {
    store: Arc<Store>,
    lan: Lan,
    events: Receiver<Event>,
    pending_clip: Option<(i64, Uuid)>,
    lan_allowed: bool,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn session() -> Result<MutexGuard<'static, Option<Session>>> {
    SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("App session is unavailable"))
}

#[derive(Deserialize)]
struct Attachment {
    path: PathBuf,
    name: String,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Poll {
        peer: Option<Uuid>,
        history: bool,
        focused: bool,
    },
    Pair {
        address: String,
    },
    Online {
        command: OnlineAction,
    },
    Confirm {
        id: Uuid,
        accepted: bool,
    },
    Sync {
        enabled: bool,
    },
    PeerSync {
        peer: Uuid,
        send: bool,
        apply: bool,
    },
    Forget {
        peer: Uuid,
    },
    ReceivedMediaSources,
    DeleteReceivedMedia {
        peer: Uuid,
    },
    Send {
        peer: Uuid,
        text: String,
        attachment: Option<Attachment>,
    },
    Clip {
        peer: Option<Uuid>,
        text: Option<String>,
        path: Option<PathBuf>,
    },
    ReadText {
        row: i64,
    },
    Applied {
        row: i64,
    },
    Export {
        row: i64,
        path: PathBuf,
        png: bool,
    },
    Seen {
        rows: Vec<i64>,
    },
    React {
        row: i64,
        emoji: String,
    },
    Cancel {
        row: i64,
    },
    Unsend {
        row: i64,
        for_all: bool,
    },
    Retry,
    Document {
        row: i64,
    },
    Reconnect,
    AutoUpdate {
        enabled: bool,
    },
}

impl Session {
    fn request(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Poll {
                peer,
                history,
                focused,
            } => return self.poll(peer, history, focused),
            Request::Pair { address } => self.lan.pair_endpoint(parse_endpoint(&address)?)?,
            Request::Online { command } => {
                return Ok(serde_json::to_value(
                    self.lan.online_action_blocking(command)?,
                )?);
            }
            Request::Confirm { id, accepted } => self.lan.answer_pair(id, accepted)?,
            Request::Sync { enabled } => {
                let mut settings = self.store.settings()?;
                settings.sync = enabled;
                self.store.set_settings(settings)?;
                self.lan.wake_outbox();
            }
            Request::PeerSync { peer, send, apply } => {
                self.store.set_peer_sync(peer, send, apply)?;
                self.lan.wake_outbox();
            }
            Request::Forget { peer } => self.store.forget(peer)?,
            Request::ReceivedMediaSources => {
                let sources = self
                    .store
                    .received_media_sources()?
                    .into_iter()
                    .map(|(id, name)| json!({"id": id, "name": name}))
                    .collect::<Vec<_>>();
                return Ok(json!({"sources": sources}));
            }
            Request::DeleteReceivedMedia { peer } => self.store.delete_received_media(peer)?,
            Request::Send {
                peer,
                text,
                attachment,
            } => {
                let mut items = Vec::with_capacity(2);
                if !text.trim().is_empty() {
                    items.push(Item::text(Kind::Chat, text)?);
                }
                if let Some(file) = attachment {
                    items.push(Item::file(&file.name, read_file(&file.path)?)?);
                }
                self.store
                    .queue_items(peer, &items.iter().collect::<Vec<_>>())?;
                self.lan.wake_outbox();
            }
            Request::Clip { peer, text, path } => {
                let item = if let Some(path) = path {
                    Item::png(as_png(&read_file(&path)?)?)?
                } else {
                    Item::text(Kind::Text, text.context("Copy text or an image first")?)?
                };
                if let Some(peer) = peer {
                    self.store.queue(peer, &item)?;
                } else {
                    let (_, skipped) = self.store.capture(&item)?;
                    ensure!(skipped == 0, "The outbox is full");
                }
                self.lan.wake_outbox();
            }
            Request::ReadText { row } => {
                let item = self.store.item(row)?;
                ensure!(
                    matches!(item.kind(), Kind::Text | Kind::Chat | Kind::Message),
                    "This item is not text"
                );
                return Ok(json!({ "text": std::str::from_utf8(item.data())? }));
            }
            Request::Applied { row } => {
                if self.pending_clip.is_some_and(|(pending, _)| pending == row) {
                    self.pending_clip = None;
                }
            }
            Request::Export { row, path, png } => {
                let item = self.store.item(row)?;
                if png && item.kind() != Kind::Image {
                    fs::write(path, as_png(item.data())?)?;
                } else {
                    fs::write(path, item.data())?;
                }
            }
            Request::Seen { rows } => {
                ensure!(rows.len() <= 40, "Too many messages");
                if self.store.mark_seen(&rows)? {
                    self.lan.wake_conversations();
                }
            }
            Request::React { row, emoji } => {
                self.store.react(row, &emoji)?;
                self.lan.wake_conversations();
            }
            Request::Cancel { row } => {
                self.store.cancel(row)?;
                self.lan.wake_outbox();
            }
            Request::Unsend { row, for_all } => {
                self.store.unsend(row, for_all)?;
                self.lan.wake_outbox();
                if for_all {
                    self.lan.wake_conversations();
                }
            }
            Request::Retry => {
                self.store.retry_queued()?;
                self.lan.wake_outbox();
            }
            Request::Document { row } => {
                let item = self.store.item(row)?;
                ensure!(item.kind() == Kind::File, "Attachment is unavailable");
                return Ok(document::blocks(&preview_text(item.data())));
            }
            Request::Reconnect => self.lan.reconnect(),
            Request::AutoUpdate { enabled } => {
                let mut settings = self.store.settings()?;
                settings.auto_update = enabled;
                self.store.set_settings(settings)?;
            }
        }
        Ok(json!({}))
    }

    fn poll(&mut self, peer: Option<Uuid>, history: bool, focused: bool) -> Result<Value> {
        let settings = self.store.settings()?;
        let peers = self.store.peers()?;
        let mut notice = None;
        loop {
            match self.events.try_recv() {
                Ok(Event::Incoming {
                    row, peer, kind, ..
                }) if kind.is_clipboard() && settings.sync => {
                    if peers
                        .iter()
                        .any(|saved| saved.device.id == peer && saved.apply_copies)
                    {
                        self.pending_clip = Some((row, peer));
                    }
                }
                Ok(Event::Paired(name)) => notice = Some(format!("Paired with {name}")),
                Ok(Event::PairFailed(message) | Event::ServiceError(message)) => {
                    notice = Some(message)
                }
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        let addresses = self.lan.status();
        let endpoints = addresses
            .interfaces
            .into_iter()
            .filter(|interface| interface.address.is_ipv4() || addresses.ipv6)
            .map(|interface| SocketAddr::new(interface.address, self.lan.port()).to_string())
            .collect::<Vec<_>>();
        if focused && let Some(peer) = peer {
            self.store.mark_reactions_seen(peer)?;
        }
        let summaries = self.store.conversation_summaries()?;
        let devices = peers.iter().map(|saved| {
            let id = saved.device.id;
            let summary = summaries.iter().find(|entry| entry.peer == id);
            json!({
                "id": id, "name": saved.device.name, "platform": saved.device.platform,
                "online": self.lan.presence(id).is_some_and(|status| status.reachable),
                "cloud_route": saved.is_online_peer(),
                "send": saved.send_copies, "apply": saved.apply_copies,
                "preview": summary.map(|entry| entry.preview.as_str()),
                "unread": summary.is_some_and(|entry| entry.unread),
                "status": summary.filter(|entry| entry.outgoing).map(|entry| format!("{:?}", entry.state)),
            })
        }).collect::<Vec<_>>();
        let requests = self.lan.pair_requests().into_iter().map(|request| {
            json!({
                "id": request.id, "name": request.device.name, "address": request.address.to_string(),
                "code": request.code, "confirmed": request.confirmed,
            })
        }).collect::<Vec<_>>();
        let mut messages = Vec::new();
        if let Some(peer) = peer.filter(|id| peers.iter().any(|saved| saved.device.id == *id)) {
            for entry in self.store.conversation(peer, 40)? {
                let (text, is_file, size) = match entry.content {
                    ConversationContent::Text(text) => {
                        (text.chars().take(4096).collect::<String>(), false, 0)
                    }
                    ConversationContent::File { name, size } => (name, true, size),
                };
                messages.push(json!({
                    "row": entry.row, "text": text, "file": is_file, "size": size, "outgoing": entry.outgoing,
                    "state": format!("{:?}", entry.state), "seen": entry.seen, "at": entry.at,
                    "mine": entry.my_reaction, "theirs": entry.peer_reaction, "error": entry.last_error,
                }));
            }
        }
        let mut clips = Vec::new();
        if history {
            for entry in self
                .store
                .history(378)?
                .into_iter()
                .filter(|entry| entry.kind.is_clipboard())
            {
                clips.push(json!({
                    "row": entry.row, "text": entry.preview, "image": entry.kind == Kind::Image,
                    "owner": entry.peer, "device": entry.peer_name, "at": entry.at,
                    "direction": match entry.direction {
                        Direction::Local => "local",
                        Direction::Incoming => "incoming",
                        Direction::Outgoing => "outgoing",
                    },
                }));
            }
        }
        let mut apply = None;
        if let Some((row, peer)) = self.pending_clip {
            let enabled = settings.sync
                && peers
                    .iter()
                    .any(|saved| saved.device.id == peer && saved.apply_copies);
            if !enabled {
                self.pending_clip = None;
            } else if focused {
                match self.store.item(row) {
                    Ok(item) => {
                        apply = Some(json!({"row": row, "image": item.kind() == Kind::Image}))
                    }
                    Err(_) => self.pending_clip = None,
                }
            }
        }
        Ok(json!({
            "devices": devices, "endpoints": endpoints, "requests": requests, "peer": peer, "messages": messages,
            "clips": clips, "sync": settings.sync, "auto_update": settings.auto_update, "notice": notice, "apply": apply,
            "account": self.lan.online_status(),
            "reactions": REACTIONS,
        }))
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_FILE_BYTES, "File exceeds 64 MiB");
    Ok(bytes)
}

fn as_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    decode_attachment(bytes)?.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

fn reply(result: Result<Value>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => json!({ "error": format!("{error:#}") }).to_string(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_n4tsu_clip_Native_start<'a>(
    mut env: EnvUnowned<'a>,
    _: JObject<'a>,
    path: JString<'a>,
    name: JString<'a>,
    key: JByteArray<'a>,
    lan_allowed: jboolean,
) -> JString<'a> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let path = PathBuf::from(path.try_to_string(env)?);
        let name = name.try_to_string(env)?;
        let key = Zeroizing::new(env.convert_byte_array(&key)?);
        let result = (|| {
            let mut session = session()?;
            if session
                .as_ref()
                .is_none_or(|session| session.lan_allowed != lan_allowed)
            {
                *session = None;
                let key = key.as_slice().try_into().context("Invalid cache key")?;
                let store = Arc::new(Store::open(&path, &name, key)?);
                let lan = if lan_allowed {
                    Lan::start_near(Arc::clone(&store), DEFAULT_PORT, true)?
                } else {
                    Lan::start_online_only(Arc::clone(&store))?
                };
                let events = lan.subscribe();
                *session = Some(Session {
                    store,
                    lan,
                    events,
                    pending_clip: None,
                    lan_allowed,
                });
            }
            Ok(json!({}))
        })();
        env.new_string(reply(result))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_n4tsu_clip_Native_request<'a>(
    mut env: EnvUnowned<'a>,
    _: JObject<'a>,
    command: JString<'a>,
) -> JString<'a> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let command = command.try_to_string(env)?;
        let result = (|| {
            session()?
                .as_mut()
                .context("App session is starting")?
                .request(serde_json::from_str(&command)?)
        })();
        env.new_string(reply(result))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_n4tsu_clip_Native_thumbnail<'a>(
    mut env: EnvUnowned<'a>,
    _: JObject<'a>,
    row: i64,
) -> JByteArray<'a> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let result = (|| {
            let store = Arc::clone(
                &session()?
                    .as_ref()
                    .context("App session is starting")?
                    .store,
            );
            let item = store.item(row)?;
            let image = match item.kind() {
                Kind::Image => decode_png(item.data())?,
                Kind::File if item.file_name().is_some_and(is_svg) => {
                    image::DynamicImage::ImageRgba8(render_svg(item.data())?)
                }
                Kind::File => decode_attachment(item.data())?,
                _ => bail!("This item has no image"),
            };
            let mut png = Cursor::new(Vec::new());
            image
                .thumbnail(620, 440)
                .write_to(&mut png, image::ImageFormat::Png)?;
            Ok(png.into_inner())
        })();
        env.byte_array_from_slice(&result.unwrap_or_else(|_: anyhow::Error| Vec::new()))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Finds a newer release and downloads its checked package. Runs apart from the session, so chats
/// keep working during the download.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_n4tsu_clip_Native_update<'a>(
    mut env: EnvUnowned<'a>,
    _: JObject<'a>,
    folder: JString<'a>,
) -> JString<'a> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let folder = PathBuf::from(folder.try_to_string(env)?);
        let result = (|| {
            let Some(release) = check_for_update()? else {
                return Ok(json!({}));
            };
            let package =
                download_update(&release, &release.android_package(), &folder, |_, _| {})?;
            Ok(json!({ "version": release.version, "path": package }))
        })();
        env.new_string(reply(result))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
