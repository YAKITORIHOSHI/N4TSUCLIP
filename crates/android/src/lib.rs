mod document;

use std::{
    fs::{self, File},
    io::{Cursor, Read},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use jni::{
    EnvUnowned,
    errors::ThrowRuntimeExAndDefault,
    objects::{JByteArray, JObject, JString},
    sys::jboolean,
};
use n4tsuclip_core::{
    ClipKinds, ConversationContent, DEFAULT_PORT, Direction, Event, Item, Kind, Lan,
    MAX_FILE_BYTES, OnlineAction, REACTIONS, Store, check_for_update, decode_attachment,
    decode_picture, decode_png, download_update, is_svg, now, parse_endpoint, preview_text,
    render_svg,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::{
    Receiver,
    error::{RecvError, TryRecvError},
};
use uuid::Uuid;
use zeroize::Zeroizing;

struct Session {
    store: Arc<Store>,
    lan: Lan,
    events: Receiver<Event>,
    pending_clip: Option<PendingClip>,
    notice: Option<String>,
    lan_allowed: bool,
}

#[derive(Clone, Copy)]
struct PendingClip {
    row: i64,
    peer: Uuid,
    kind: Kind,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Counts what the background service should look at, so it can sleep in between.
static NEWS: (Mutex<i64>, Condvar) = (Mutex::new(0), Condvar::new());

fn announce() {
    *NEWS.0.lock().expect("news count") += 1;
    NEWS.1.notify_all();
}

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
    PeerClips {
        peer: Uuid,
        text: bool,
        images: bool,
        files: bool,
    },
    Pause {
        seconds: i64,
    },
    /// What the background service needs while the app is closed.
    Background,
    /// Nobody looks at the app, so connections need less attention.
    Rest,
    Clip {
        peer: Option<Uuid>,
        text: Option<String>,
        path: Option<PathBuf>,
        /// The name of a copied file. Pictures go without one.
        name: Option<String>,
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
                announce();
            }
            Request::PeerSync { peer, send, apply } => {
                self.store.set_peer_sync(peer, send, apply)?;
                self.lan.wake_outbox();
            }
            Request::PeerClips {
                peer,
                text,
                images,
                files,
            } => {
                let clips = ClipKinds {
                    text,
                    images,
                    files,
                };
                self.store.set_peer_clips(peer, clips)?;
                self.lan.wake_outbox();
            }
            Request::Pause { seconds } => {
                self.store.pause_sync(seconds)?;
                announce();
            }
            Request::Rest => self.lan.rest(true),
            Request::Background => return self.background(),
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
            Request::Clip {
                peer,
                text,
                path,
                name,
            } => {
                let item = if let (Some(path), Some(name)) = (&path, &name) {
                    Item::file(name, read_file(path)?)?
                } else if let Some(path) = path {
                    Item::picture(decode_picture(&read_file(&path)?)?)?
                } else {
                    Item::text(Kind::Text, text.context("Copy text or an image first")?)?
                };
                let devices = if let Some(peer) = peer {
                    self.store.queue(peer, &item)?;
                    1
                } else {
                    let (queued, skipped) = self.store.capture(&item)?;
                    ensure!(skipped == 0, "The outbox is full");
                    queued
                };
                self.lan.wake_outbox();
                return Ok(json!({ "devices": devices, "sync": self.store.settings()?.sync }));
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
                if self.pending_clip.is_some_and(|clip| clip.row == row) {
                    self.pending_clip = None;
                    self.store.mark_applied(row)?;
                    self.lan.waker().statuses();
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
            Request::Reconnect => {
                self.lan.rest(false);
                self.lan.reconnect();
            }
            Request::AutoUpdate { enabled } => {
                let mut settings = self.store.settings()?;
                settings.auto_update = enabled;
                self.store.set_settings(settings)?;
            }
        }
        Ok(json!({}))
    }

    fn read_events(&mut self) -> Result<()> {
        if self.store.resume_sync_if_due()? {
            self.lan.wake_outbox();
        }
        loop {
            match self.events.try_recv() {
                Ok(Event::Incoming {
                    row,
                    peer,
                    kind,
                    clipboard: true,
                    ..
                }) => {
                    let clip = PendingClip { row, peer, kind };
                    if self.clip_form(clip)?.is_some() {
                        self.pending_clip = Some(clip);
                    }
                }
                Ok(Event::Paired(name)) => self.notice = Some(format!("Paired with {name}")),
                Ok(Event::PairFailed(message) | Event::ServiceError(message)) => {
                    self.notice = Some(message)
                }
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        Ok(())
    }

    /// Describes how a received copy goes on the clipboard, or nothing when it may not.
    fn clip_form(&self, clip: PendingClip) -> Result<Option<Value>> {
        let PendingClip { row, peer, kind } = clip;
        if self.store.applies(peer, kind)? {
            let name = if kind == Kind::File {
                self.store.item(row)?.file_name().map(str::to_owned)
            } else {
                None
            };
            return Ok(Some(
                json!({ "row": row, "image": kind == Kind::Image, "file": name }),
            ));
        }
        // This device takes pictures from the other one but no files.
        if kind == Kind::File && self.store.applies(peer, Kind::Image)? {
            let file = self.store.item(row)?;
            if decode_attachment(file.data()).is_ok() {
                return Ok(Some(json!({ "row": row, "image": true, "file": null })));
            }
        }
        Ok(None)
    }

    fn next_clip(&mut self) -> Option<Value> {
        let form = self.clip_form(self.pending_clip?).ok().flatten();
        if form.is_none() {
            self.pending_clip = None;
        }
        form
    }

    fn background(&mut self) -> Result<Value> {
        self.lan.rest(true);
        self.read_events()?;
        let settings = self.store.settings()?;
        let sources = self
            .store
            .peers()?
            .into_iter()
            .filter(|peer| peer.apply_copies)
            .map(|peer| peer.device.name)
            .collect::<Vec<_>>();
        Ok(json!({
            "apply": self.next_clip(), "sync": settings.sync, "paused_until": settings.paused_until,
            "sources": sources, "queued": self.store.stats()?.queued,
        }))
    }

    fn poll(&mut self, peer: Option<Uuid>, history: bool, focused: bool) -> Result<Value> {
        self.read_events()?;
        let settings = self.store.settings()?;
        let peers = self.store.peers()?;
        let notice = self.notice.take();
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
                "text": saved.clips.text, "images": saved.clips.images, "files": saved.clips.files,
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
        let apply = if focused { self.next_clip() } else { None };
        let last_copy = self
            .store
            .last_copy()?
            .filter(|copy| now() - copy.at < 24 * 3600)
            .map(|copy| {
                let devices = copy.devices.iter().map(|device| {
                    json!({
                        "name": device.name, "delivered": device.delivered, "applied": device.applied,
                    })
                });
                json!({ "text": copy.preview, "at": copy.at, "devices": devices.collect::<Vec<_>>() })
            });
        Ok(json!({
            "devices": devices, "endpoints": endpoints, "requests": requests, "peer": peer, "messages": messages,
            "clips": clips, "sync": settings.sync, "auto_update": settings.auto_update, "notice": notice, "apply": apply,
            "paused_until": settings.paused_until, "last_copy": last_copy,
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
    decode_picture(bytes)?.write_to(&mut png, image::ImageFormat::Png)?;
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
                let mut arrivals = lan.subscribe();
                // Ends together with the session.
                std::thread::spawn(move || {
                    loop {
                        match arrivals.blocking_recv() {
                            Ok(Event::Incoming {
                                clipboard: true, ..
                            })
                            | Err(RecvError::Lagged(_)) => announce(),
                            Ok(_) => {}
                            Err(RecvError::Closed) => break,
                        }
                    }
                });
                *session = Some(Session {
                    store,
                    lan,
                    events,
                    pending_clip: None,
                    notice: None,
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

/// Blocks until the count of news differs from `seen`, or the time is up. Returns the count.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_n4tsu_clip_Native_await<'a>(
    _: EnvUnowned<'a>,
    _: JObject<'a>,
    seen: i64,
    seconds: i64,
) -> i64 {
    let time = Duration::from_secs(seconds.max(1) as u64);
    let news = NEWS.0.lock().expect("news count");
    let (news, _) = NEWS
        .1
        .wait_timeout_while(news, time, |count| *count == seen)
        .expect("news count");
    *news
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
