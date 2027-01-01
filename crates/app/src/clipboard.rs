use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};
#[cfg(not(target_os = "linux"))]
use clipboard_rs::{ContentFormat, RustImageData, common::RustImage};
use eframe::egui;
use image::DynamicImage;
use n4tsuclip_core::{
    Event, Item, Kind, Lan, MAX_FILE_BYTES, MAX_TEXT_BYTES, SENT_IMAGE_BYTES, Store,
    decode_picture, decode_png, now, picture_digest,
};
use uuid::Uuid;

#[cfg(target_os = "linux")]
use crate::x11::X11Clipboard;

use crate::{
    app::image_texture,
    desktop::{DesktopEvent, Notifier, PANEL_REQUEST, signal},
    hotkey,
    paste::{self, Target},
};

type Digest = [u8; 32];
/// macOS has no signal for a new copy, but its counter is cheap to read. Elsewhere this only
/// backs up the signal, except on Wayland compositors with data control.
const POLL_EVERY: Duration =
    Duration::from_millis(if cfg!(target_os = "macos") { 200 } else { 650 });
const RECEIVED_FOLDER: &str = "clipboard";
const RECEIVED_FILES: usize = 3;
const RECEIVED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// How long the path of a received file can still come in as text.
const ECHO_FOR: Duration = Duration::from_secs(10);
#[cfg(target_os = "linux")]
const GNOME_FILES: &str = "x-special/gnome-copied-files";

pub enum Insert {
    Saved(i64),
    Text(String),
    /// Typed into the target, so the clipboard keeps its content.
    Typed(String),
    Gif {
        path: PathBuf,
        page: String,
    },
}

pub enum Job {
    /// Another program copied something.
    Changed,
    CopyItem(i64),
    CopyText(String),
    CopyAttachmentImage(i64),
    /// Copies a panel choice, then pastes it when there is a target.
    Insert {
        insert: Insert,
        target: Option<Target>,
    },
    /// Reads the clipboard now. GNOME hands it over when the panel gets the keyboard.
    Look,
    Share(Uuid),
    StageImage {
        peer: Uuid,
        explicit: bool,
    },
}

#[derive(Clone)]
pub struct ClipboardStatus {
    pub backend: String,
    pub issue: Option<String>,
}

pub struct ClipboardAgent {
    jobs: mpsc::SyncSender<Job>,
    status: Arc<Mutex<ClipboardStatus>>,
    stop: Arc<AtomicBool>,
}

impl Drop for ClipboardAgent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl ClipboardAgent {
    pub fn start(
        store: Arc<Store>,
        lan: &Lan,
        ctx: egui::Context,
        ui: mpsc::Sender<DesktopEvent>,
        directory: &Path,
    ) -> Result<Self> {
        let reopen = directory.join("show-request");
        let open_panel = directory.join(PANEL_REQUEST);
        let received = std::path::absolute(directory)?.join(RECEIVED_FOLDER);
        clean_received(&received, RECEIVED_FILES, RECEIVED_FOR);
        let (jobs, work) = mpsc::sync_channel(24);
        let status = Arc::new(Mutex::new(ClipboardStatus {
            backend: "Starting clipboard…".into(),
            issue: None,
        }));
        let agent_status = Arc::clone(&status);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let changes = jobs.clone();
        let waker = lan.waker();
        let mut events = lan.subscribe();
        thread::Builder::new().name("n4tsuclip-clipboard".to_owned()).spawn(move || {
            let mut state = Watcher::new();
            let notifications = Notifier::new(&ui, &ctx);
            let mut next_poll = Instant::now();
            let mut next_init = Instant::now();
            while !stopped.load(Ordering::Relaxed) {
                if std::fs::remove_file(&reopen).is_ok() {
                    signal(&ui, &ctx, DesktopEvent::Open);
                }
                if std::fs::remove_file(&open_panel).is_ok() {
                    hotkey::open(ui.clone(), ctx.clone());
                }
                if state.backend.is_none() && Instant::now() >= next_init {
                    match SystemClipboard::new(received.clone()) {
                        Ok(backend) => {
                            backend.watch(changes.clone());
                            *agent_status.lock().expect("clipboard status") = ClipboardStatus {
                                backend: backend.label().into(), issue: None,
                            };
                            state.backend = Some(backend);
                        }
                        Err(error) => {
                            *agent_status.lock().expect("clipboard status") = ClipboardStatus {
                                backend: "Clipboard unavailable".into(), issue: Some(error.to_string()),
                            };
                        }
                    }
                    next_init = Instant::now() + Duration::from_secs(5);
                }
                let mut settings = store.settings().ok();
                if settings.is_some_and(|settings| settings.paused_until > 0 && settings.paused_until <= now())
                    && store.resume_sync_if_due().unwrap_or(false)
                {
                    settings = store.settings().ok();
                    signal(&ui, &ctx, DesktopEvent::SyncResumed);
                }
                while let Ok(event) = events.try_recv() {
                    match event {
                        Event::Incoming { row, peer, name, kind, clipboard } => {
                            if settings.is_some_and(|settings| settings.notifications) {
                                notifications.show("Item received", format!("{name} shared {}.", match kind {
                                    Kind::Image => "an image",
                                    Kind::Text => "clipboard text",
                                    Kind::Message | Kind::Chat => "a message",
                                    Kind::File => "a file",
                                }));
                            }
                            if clipboard {
                                match state.apply(&store, row, peer, kind) {
                                    Ok(true) => waker.statuses(),
                                    Ok(false) => {}
                                    Err(error) => signal(&ui, &ctx, DesktopEvent::Feedback(format!("Received item saved. Clipboard write failed · {error}"), true)),
                                }
                            }
                        }
                        Event::PairRequested => {
                            if settings.is_some_and(|settings| settings.notifications) {
                                notifications.show("Pairing request", "Open N4TSUCLIP to compare the code on both devices.".into());
                            }
                        }
                        Event::Paired(name) if settings.is_some_and(|settings| settings.notifications) => {
                            notifications.show("Device paired", format!("{name} can now exchange items over LAN."));
                        }
                        _ => {}
                    }
                }
                if Instant::now() >= next_poll {
                    let started = Instant::now();
                    let mode = settings
                        .filter(|settings| settings.sync || settings.keep_history)
                        .map(|settings| settings.sync && settings.share_all);
                    let captured = || {
                        waker.outbox();
                        signal(&ui, &ctx, DesktopEvent::Captured);
                    };
                    let issue = state.poll(&store, mode, &captured).err().map(|error| error.to_string());
                    if state.backend.is_some() {
                        agent_status.lock().expect("clipboard status").issue = issue.clone();
                    }
                    let mut pause = POLL_EVERY;
                    if let Some(issue) = issue {
                        state.report_issue(&ui, &ctx, issue);
                        // A program that hangs must not hold up received copies.
                        pause = pause.max(started.elapsed() * 3);
                    } else {
                        state.last_issue = None;
                    }
                    next_poll = Instant::now() + pause;
                }
                let wait = next_poll.saturating_duration_since(Instant::now());
                match work.recv_timeout(wait.min(Duration::from_millis(160))) {
                    Ok(Job::Changed) => {
                        // Some programs take the clipboard several times for one copy.
                        next_poll = next_poll.min(Instant::now() + Duration::from_millis(20));
                    }
                    Ok(Job::CopyItem(row)) => {
                        feedback(&ui, &ctx, store.item(row).and_then(|item| state.write(&item)), "Copied to clipboard");
                    }
                    Ok(Job::CopyText(value)) => {
                        feedback(&ui, &ctx, Item::text(Kind::Text, value).and_then(|item| state.write(&item)), "Copied to clipboard");
                    }
                    Ok(Job::CopyAttachmentImage(row)) => {
                        let result = store.item(row).and_then(|file| {
                            ensure!(file.kind() == Kind::File, "Attachment is unavailable");
                            state.write(&Item::picture(decode_picture(file.data())?)?)
                        });
                        feedback(&ui, &ctx, result, "Image copied to clipboard");
                    }
                    Ok(Job::Look) => next_poll = Instant::now(),
                    Ok(Job::Insert { insert, target }) => {
                        if let Err(error) = state.insert(&store, insert, target) {
                            signal(&ui, &ctx, DesktopEvent::Feedback(format!("{error:#}"), true));
                        }
                    }
                    Ok(Job::Share(peer)) => {
                        let result = state.read_for_share(true).and_then(|item| store.queue(peer, &item)).map(|_| ());
                        feedback(&ui, &ctx, result, "Clipboard item queued");
                    }
                    Ok(Job::StageImage { peer, explicit }) => {
                        let image = match state.read_for_share(explicit) {
                            Ok(item) if item.kind() == Kind::Image => (|| {
                                let preview = decode_png(item.data())?;
                                let file = Item::file("clipboard.png", item.data().to_vec())?;
                                let texture = image_texture(&ctx, "clipboard-draft".into(), preview);
                                Ok(Some((file, texture)))
                            })(),
                            Ok(_) if explicit => Err(anyhow!("Copy an image to the clipboard first")),
                            Err(error) if explicit => Err(error),
                            _ => Ok(None),
                        };
                        let image = match image {
                            Ok(image) => image,
                            Err(error) => {
                                feedback(&ui, &ctx, Err(error), "");
                                None
                            }
                        };
                        signal(&ui, &ctx, DesktopEvent::DraftImage { peer, image });
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })?;
        Ok(Self { jobs, status, stop })
    }

    pub fn send(&self, job: Job) -> Result<()> {
        self.jobs
            .try_send(job)
            .map_err(|_| anyhow!("Clipboard agent is busy or unavailable"))
    }

    pub fn sender(&self) -> mpsc::SyncSender<Job> {
        self.jobs.clone()
    }

    pub fn status(&self) -> ClipboardStatus {
        self.status.lock().expect("clipboard status").clone()
    }
}

fn feedback(
    ui: &mpsc::Sender<DesktopEvent>,
    ctx: &egui::Context,
    result: Result<()>,
    success: &str,
) {
    let event = match result {
        Ok(()) => DesktopEvent::Feedback(success.into(), false),
        Err(error) => DesktopEvent::Feedback(error.to_string(), true),
    };
    signal(ui, ctx, event);
}

enum Snapshot {
    Empty,
    Sensitive,
    Text(String),
    Picture(Picture),
    PictureFile(PathBuf),
    File(PathBuf),
}

enum Picture {
    #[cfg(target_os = "linux")]
    Encoded(Vec<u8>),
    #[cfg(not(target_os = "linux"))]
    Decoded(DynamicImage),
}

impl Picture {
    /// Identifies the exact bytes, so an unchanged picture is not decoded again.
    fn bytes_digest(&self) -> Option<Digest> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Encoded(bytes) => Some(*blake3::hash(bytes).as_bytes()),
            #[cfg(not(target_os = "linux"))]
            Self::Decoded(_) => None,
        }
    }

    /// Returns the picture and, when it was copied as a file format, its bytes.
    fn open(self) -> Result<(DynamicImage, Option<Vec<u8>>)> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Encoded(bytes) => Ok((decode_picture(&bytes)?, Some(bytes))),
            #[cfg(not(target_os = "linux"))]
            Self::Decoded(image) => Ok((image, None)),
        }
    }
}

#[derive(PartialEq, Eq)]
enum ClipboardValue {
    Text(Digest),
    Picture(Digest),
    PictureFile(PathBuf, Option<SystemTime>, u64),
    File(PathBuf),
}

impl ClipboardValue {
    fn picture_file(path: &Path) -> Self {
        let metadata = path.metadata().ok();
        Self::PictureFile(
            path.to_owned(),
            metadata.as_ref().and_then(|file| file.modified().ok()),
            metadata.map_or(0, |file| file.len()),
        )
    }
}

trait ClipboardBackend {
    fn label(&self) -> &'static str;
    fn sequence(&self) -> Option<u64>;
    fn sensitive(&self) -> Result<bool>;
    fn read(&self) -> Result<Snapshot>;
    /// The text that goes with any kind of copy, such as the path of a file.
    fn current_text(&self) -> Option<String>;
    /// Returns what the clipboard now holds.
    fn write(&self, item: &Item) -> Result<Written>;
    fn write_gif(&self, path: &Path, page: &str) -> Result<()>;
    /// Puts a file on the clipboard that is already in the folder for received files.
    fn put_back(&self, path: &Path) -> Result<()>;
}

struct Written {
    value: ClipboardValue,
    bytes: Option<Digest>,
    /// The picture that came along with a file.
    picture: Option<Digest>,
}

struct SystemClipboard {
    clipboard: ClipboardContext,
    /// Where received files are kept for pasting. Files in it are never shared again.
    received: PathBuf,
    #[cfg(target_os = "linux")]
    x11: Option<X11Clipboard>,
    #[cfg(target_os = "windows")]
    exclude: u32,
    #[cfg(target_os = "windows")]
    history: u32,
}

impl SystemClipboard {
    fn new(received: PathBuf) -> Result<Self> {
        let clipboard = clipboard_result(ClipboardContext::new())?;
        Ok(Self {
            #[cfg(target_os = "linux")]
            x11: match clipboard {
                ClipboardContext::X11(_) => Some(X11Clipboard::new()?),
                ClipboardContext::Wayland(_) => None,
            },
            clipboard,
            received,
            #[cfg(target_os = "windows")]
            exclude: register_format("ExcludeClipboardContentFromMonitorProcessing")?,
            #[cfg(target_os = "windows")]
            history: register_format("CanIncludeInClipboardHistory")?,
        })
    }

    /// Reports new copies as they happen, where the system can.
    fn watch(&self, changes: mpsc::SyncSender<Job>) {
        let changed = move || match changes.try_send(Job::Changed) {
            Err(mpsc::TrySendError::Disconnected(_)) => false,
            // With a full queue, the next poll is close.
            _ => true,
        };
        #[cfg(target_os = "linux")]
        if self.x11.is_some() {
            thread::spawn(move || crate::x11::watch(changed));
        }
        #[cfg(target_os = "windows")]
        thread::spawn(move || {
            use clipboard_rs::{ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext};
            struct Handler<F>(F);
            impl<F: FnMut() -> bool + Send> ClipboardHandler for Handler<F> {
                fn on_clipboard_change(&mut self) {
                    (self.0)();
                }
            }
            if let Ok(mut watcher) = ClipboardWatcherContext::new() {
                watcher.add_handler(Handler(changed)).start_watch();
            }
        });
        #[cfg(target_os = "macos")]
        drop(changed);
    }

    /// Puts a received file on the clipboard, together with its picture when it is one.
    fn write_file(&self, item: &Item) -> Result<Written> {
        let name = item.file_name().context("Missing file name")?;
        let path = save_received(&self.received, name, item)?;
        let picture = is_picture_file(&path)
            .then(|| decode_picture(item.data()).ok())
            .flatten();
        let digest = picture.as_ref().map(picture_digest);
        self.set_file(&path, picture)?;
        Ok(Written {
            value: ClipboardValue::File(path),
            bytes: None,
            picture: digest,
        })
    }

    #[cfg(target_os = "linux")]
    fn set_file(&self, path: &Path, picture: Option<DynamicImage>) -> Result<()> {
        let url = url::Url::from_file_path(path)
            .map_err(|()| anyhow!("Received file has no absolute path"))?;
        let other = |format: &str, text: String| {
            ClipboardContent::Other(format.to_owned(), text.into_bytes())
        };
        // Without the path as text. A clipboard that is shared with a virtual machine passes only
        // that on, and it would replace the copied file there.
        let mut contents = vec![
            other("text/uri-list", format!("{url}\r\n")),
            other(GNOME_FILES, format!("copy\n{url}")),
        ];
        if let Some(picture) = picture {
            contents.push(ClipboardContent::Other(
                "image/png".into(),
                Item::picture(picture)?.data().to_vec(),
            ));
        }
        clipboard_result(self.clipboard.set(contents))
    }

    #[cfg(target_os = "macos")]
    fn set_file(&self, path: &Path, picture: Option<DynamicImage>) -> Result<()> {
        let mut contents = vec![ClipboardContent::Files(vec![
            path.to_str()
                .context("File path is not Unicode")?
                .to_owned(),
        ])];
        if let Some(picture) = picture {
            contents.push(ClipboardContent::Image(RustImageData::from_dynamic_image(
                picture,
            )));
        }
        clipboard_result(self.clipboard.set(contents))
    }

    #[cfg(target_os = "windows")]
    fn set_file(&self, path: &Path, picture: Option<DynamicImage>) -> Result<()> {
        use clipboard_win::{Clipboard, formats, options::NoClear, raw};
        let mut formats_to_add = Vec::new();
        if let Some(picture) = picture {
            let picture = Item::picture(picture)?;
            let mut bitmap = std::io::Cursor::new(Vec::new());
            decode_png(picture.data())?
                .to_rgb8()
                .write_to(&mut bitmap, image::ImageFormat::Bmp)?;
            // The clipboard format leaves out the 14-byte file header.
            let bitmap = bitmap.into_inner().split_off(14);
            formats_to_add.push((register_format("PNG")?, picture.data().to_vec()));
            formats_to_add.push((formats::CF_DIB, bitmap));
        }
        let path = path.to_str().context("File path is not Unicode")?;
        let failed = |error| anyhow!("Could not write to the clipboard ({error})");
        let _open = Clipboard::new_attempts(10).map_err(failed)?;
        raw::empty().map_err(failed)?;
        raw::set_file_list_with(&[path], NoClear).map_err(failed)?;
        for (format, data) in formats_to_add {
            raw::set_without_clear(format, &data).map_err(failed)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn formats(&self) -> Result<Vec<String>> {
        match &self.x11 {
            Some(x11) => x11.formats(),
            None => Ok(self.clipboard.available_formats().unwrap_or_default()),
        }
    }

    #[cfg(target_os = "macos")]
    fn formats(&self) -> Result<Vec<String>> {
        clipboard_result(self.clipboard.available_formats())
    }

    #[cfg(target_os = "linux")]
    fn buffer(&self, format: &str) -> Result<Vec<u8>> {
        match &self.x11 {
            Some(x11) => x11.read(format),
            None => clipboard_result(self.clipboard.get_buffer(format)),
        }
    }

    #[cfg(target_os = "linux")]
    fn text(&self) -> Result<String> {
        match &self.x11 {
            Some(x11) => Ok(String::from_utf8_lossy(&x11.read("UTF8_STRING")?).into_owned()),
            None => clipboard_result(self.clipboard.get_text()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn text(&self) -> Result<String> {
        clipboard_result(self.clipboard.get_text())
    }

    #[cfg(target_os = "linux")]
    fn picture(&self, format: Option<&str>) -> Result<Picture> {
        let format = format.context("Clipboard image format is unavailable")?;
        self.buffer(format).map(Picture::Encoded)
    }

    #[cfg(not(target_os = "linux"))]
    fn picture(&self, _: Option<&str>) -> Result<Picture> {
        let image = clipboard_result(self.clipboard.get_image())?;
        clipboard_result(image.get_dynamic_image()).map(Picture::Decoded)
    }

    #[cfg(target_os = "linux")]
    fn read_file_selection(&self, gnome: bool) -> Result<Selection> {
        let format = if gnome { GNOME_FILES } else { "text/uri-list" };
        let bytes = self.buffer(format)?;
        Ok(parse_file_selection(std::str::from_utf8(&bytes)?, gnome))
    }

    #[cfg(not(target_os = "linux"))]
    fn read_file_selection(&self, _: bool) -> Result<Selection> {
        let files = clipboard_result(self.clipboard.get_files())?;
        Ok(match files.as_slice() {
            [path] if Path::new(path).is_absolute() => Selection::File(PathBuf::from(path)),
            _ => Selection::Several,
        })
    }
}

impl ClipboardBackend for SystemClipboard {
    fn label(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        {
            if matches!(self.clipboard, ClipboardContext::Wayland(_)) {
                return "Wayland data control";
            }
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                return "XWayland clipboard bridge";
            }
            "X11 clipboard"
        }
        #[cfg(target_os = "macos")]
        {
            "macOS pasteboard"
        }
        #[cfg(target_os = "windows")]
        {
            "Windows clipboard"
        }
    }

    fn sequence(&self) -> Option<u64> {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
            // The OS clipboard sequence call takes no pointers or handles.
            let count = unsafe { GetClipboardSequenceNumber() };
            (count != 0).then_some(u64::from(count))
        }
        #[cfg(target_os = "macos")]
        {
            Some(objc2::rc::autoreleasepool(|_| {
                objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() as u64
            }))
        }
        #[cfg(target_os = "linux")]
        {
            self.x11.as_ref()?.sequence().ok()
        }
    }

    #[cfg(target_os = "windows")]
    fn sensitive(&self) -> Result<bool> {
        use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
        // Both registered IDs remain valid for the user session.
        if unsafe { IsClipboardFormatAvailable(self.exclude) } != 0 {
            return Ok(true);
        }
        if unsafe { IsClipboardFormatAvailable(self.history) } == 0 {
            return Ok(false);
        }
        let flag = clipboard_result(self.clipboard.get_buffer("CanIncludeInClipboardHistory"))?;
        Ok(flag.get(..4) != Some(1u32.to_le_bytes().as_slice()))
    }

    #[cfg(not(target_os = "windows"))]
    fn sensitive(&self) -> Result<bool> {
        let formats = self.formats()?;
        Ok(formats.iter().any(|format| {
            matches!(
                format.as_str(),
                "org.nspasteboard.ConcealedType"
                    | "org.nspasteboard.TransientType"
                    | "x-kde-passwordManagerHint"
            )
        }))
    }

    fn read(&self) -> Result<Snapshot> {
        let sequence = self.sequence();
        #[cfg(target_os = "windows")]
        ensure!(
            sequence.is_some(),
            "Windows clipboard access is unavailable"
        );

        #[cfg(target_os = "linux")]
        let (gnome_files, files, picture, text) = {
            let formats = self.formats()?;
            let has = |name: &str| formats.iter().any(|format| format == name);
            let gnome_files = has(GNOME_FILES);
            let picture = [
                "image/png",
                "image/jpeg",
                "image/webp",
                "image/gif",
                "image/bmp",
            ]
            .into_iter()
            .find(|name| has(name));
            let text = if self.x11.is_some() {
                has("UTF8_STRING")
            } else {
                formats
                    .iter()
                    .any(|format| format.starts_with("text/plain"))
            };
            (
                gnome_files,
                gnome_files || has("text/uri-list"),
                picture,
                text,
            )
        };
        #[cfg(not(target_os = "linux"))]
        let (gnome_files, files, picture, text) = (
            false,
            self.clipboard.has(ContentFormat::Files),
            self.clipboard.has(ContentFormat::Image).then_some(""),
            self.clipboard.has(ContentFormat::Text),
        );
        if !files && picture.is_none() && !text {
            return Ok(Snapshot::Empty);
        }
        if self.sensitive()? {
            return Ok(Snapshot::Sensitive);
        }
        // Finder adds the file's icon as a picture.
        let other_picture = picture.is_some() && !cfg!(target_os = "macos");
        let file = if files {
            match self.read_file_selection(gnome_files)? {
                Selection::File(path) if path.starts_with(&self.received) => Some(Snapshot::Empty),
                Selection::File(path) if is_picture_file(&path) => {
                    Some(Snapshot::PictureFile(path))
                }
                Selection::File(path) if path.exists() => Some(Snapshot::File(path)),
                Selection::File(_) | Selection::Several if !other_picture => Some(Snapshot::Empty),
                _ => None,
            }
        } else {
            None
        };
        let snapshot = if let Some(file) = file {
            file
        } else if picture.is_some() {
            Snapshot::Picture(self.picture(picture)?)
        } else if text {
            let text = self.text()?;
            ensure!(text.len() <= MAX_TEXT_BYTES, "Clipboard text exceeds 1 MiB");
            if text.is_empty() {
                return Ok(Snapshot::Empty);
            }
            Snapshot::Text(text)
        } else {
            Snapshot::Empty
        };
        ensure!(
            sequence == self.sequence() && !self.sensitive()?,
            "Clipboard changed while it was being read"
        );
        Ok(snapshot)
    }

    fn current_text(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        let text = self.formats().ok()?.iter().any(|format| {
            if self.x11.is_some() {
                format == "UTF8_STRING"
            } else {
                format.starts_with("text/plain")
            }
        });
        #[cfg(not(target_os = "linux"))]
        let text = self.clipboard.has(ContentFormat::Text);
        text.then(|| self.text().ok()).flatten()
    }

    fn put_back(&self, path: &Path) -> Result<()> {
        let picture = is_picture_file(path)
            .then(|| read_picture_file(path).and_then(|bytes| decode_picture(&bytes)))
            .and_then(Result::ok);
        self.set_file(path, picture)
    }

    fn write(&self, item: &Item) -> Result<Written> {
        match item.kind() {
            Kind::Text | Kind::Message | Kind::Chat => {
                clipboard_result(
                    self.clipboard
                        .set_text(std::str::from_utf8(item.data())?.to_owned()),
                )?;
                Ok(Written {
                    value: ClipboardValue::Text(item.digest()),
                    bytes: None,
                    picture: None,
                })
            }
            Kind::Image => {
                let image = decode_png(item.data())?;
                #[cfg(target_os = "linux")]
                {
                    // Version 0.2.0 sends images that do not fit in one X11 request.
                    if self.x11.is_some() && item.data().len() > SENT_IMAGE_BYTES {
                        return self.write(&Item::picture(image)?);
                    }
                    clipboard_result(self.clipboard.set_buffer("image/png", item.data().to_vec()))?;
                    Ok(Written {
                        value: ClipboardValue::Picture(picture_digest(&image)),
                        bytes: Some(item.digest()),
                        picture: None,
                    })
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let value = ClipboardValue::Picture(picture_digest(&image));
                    clipboard_result(
                        self.clipboard
                            .set_image(RustImageData::from_dynamic_image(image)),
                    )?;
                    Ok(Written {
                        value,
                        bytes: None,
                        picture: None,
                    })
                }
            }
            Kind::File => self.write_file(item),
        }
    }

    /// Chats take the animated file, and plain text fields take the link.
    fn write_gif(&self, path: &Path, page: &str) -> Result<()> {
        #[cfg(target_os = "linux")]
        let mut contents = {
            let address = url::Url::from_file_path(path)
                .map_err(|()| anyhow!("The GIF has no usable path"))?;
            vec![
                ClipboardContent::Other(GNOME_FILES.into(), format!("copy\n{address}").into()),
                ClipboardContent::Other("text/uri-list".into(), format!("{address}\r\n").into()),
            ]
        };
        #[cfg(not(target_os = "linux"))]
        let mut contents = vec![ClipboardContent::Files(vec![
            path.to_string_lossy().into_owned(),
        ])];
        if !page.is_empty() {
            contents.push(ClipboardContent::Text(page.to_owned()));
        }
        clipboard_result(self.clipboard.set(contents))
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum Selection {
    File(PathBuf),
    Several,
    /// A web address or another list that names no local file.
    #[cfg(target_os = "linux")]
    Other,
}

#[cfg(target_os = "linux")]
fn parse_file_selection(selection: &str, gnome: bool) -> Selection {
    let mut lines = selection
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    if gnome && !matches!(lines.next(), Some("copy" | "cut")) {
        return Selection::Other;
    }
    let path = lines
        .next()
        .and_then(|line| url::Url::parse(line).ok())
        .filter(|url| url.scheme() == "file" && url.query().is_none() && url.fragment().is_none())
        .and_then(|url| url.to_file_path().ok());
    match path {
        Some(_) if lines.next().is_some() => Selection::Several,
        Some(path) => Selection::File(path),
        None => Selection::Other,
    }
}

/// Whether a text is the full path of a file with the same name, on any system.
fn names_file(text: &str, path: &Path) -> bool {
    let text = text.trim_end_matches(['\r', '\n']);
    let full = text.starts_with(['/', '\\']) || text.as_bytes().get(1..3) == Some(b":\\");
    full && !text.contains('\n')
        && text.rsplit(['/', '\\']).next().is_some_and(|name| {
            path.file_name()
                .is_some_and(|file| file == local_name(name).as_str())
        })
}

fn same_text(left: &str, right: &str) -> bool {
    left == right || left.lines().eq(right.lines())
}

fn is_shareable_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| Item::can_broadcast_file(&name.to_string_lossy()))
        && path.is_file()
}

fn is_picture_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| has_picture_name(&name.to_string_lossy()))
        && path.is_file()
}

fn has_picture_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["png", "jpg", "jpeg", "jfif", "webp", "gif", "bmp"]
                .iter()
                .any(|format| extension.eq_ignore_ascii_case(format))
        })
}

/// Saves a received file for pasting and returns its path.
fn save_received(folder: &Path, name: &str, item: &Item) -> Result<PathBuf> {
    let mut id = String::new();
    for byte in &item.digest()[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    let directory = folder.join(id);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&directory)?;
    let path = directory.join(local_name(name));
    let mut file = tempfile::NamedTempFile::new_in(&directory)?;
    std::io::Write::write_all(&mut file, item.data())?;
    file.persist(&path)?;
    clean_received(folder, RECEIVED_FILES, RECEIVED_FOR);
    Ok(path)
}

/// Windows refuses some names that other systems allow.
fn local_name(name: &str) -> String {
    if !cfg!(target_os = "windows") {
        return name.to_owned();
    }
    let name: String = name
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
        || stem.len() == 4
            && stem.is_ascii()
            && ["COM", "LPT"]
                .iter()
                .any(|port| stem[..3].eq_ignore_ascii_case(port));
    if name.is_empty() || reserved {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

/// Keeps the newest received files and removes the rest.
fn clean_received(folder: &Path, keep: usize, age: Duration) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut saved: Vec<_> = entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    saved.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (index, (modified, path)) in saved.into_iter().enumerate() {
        if index >= keep || modified.elapsed().is_ok_and(|passed| passed > age) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn read_picture_file(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_FILE_BYTES, "File exceeds 64 MiB");
    Ok(bytes)
}

/// Sends a copied PNG as it is when it fits, and otherwise makes one that does.
fn picture_item(image: DynamicImage, bytes: Option<Vec<u8>>) -> Result<Item> {
    match bytes
        .filter(|bytes| bytes.len() <= SENT_IMAGE_BYTES)
        .map(Item::png)
    {
        Some(Ok(item)) => Ok(item),
        _ => Item::picture(image),
    }
}

#[cfg(target_os = "windows")]
fn register_format(name: &str) -> Result<u32> {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // The Windows API reads the null-terminated UTF-16 format name for this call.
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    ensure!(format != 0, "Could not register clipboard privacy formats");
    Ok(format)
}

fn clipboard_result<T>(result: clipboard_rs::Result<T>) -> Result<T> {
    result.map_err(|error| anyhow!("{error}"))
}

enum Copied {
    Text(String),
    Picture(DynamicImage, Option<Vec<u8>>),
    PictureFile(PathBuf),
    File(PathBuf),
}

struct Watcher<B> {
    backend: Option<B>,
    mode: Option<bool>,
    last_sequence: Option<u64>,
    last_seen: Option<ClipboardValue>,
    /// The bytes behind `last_seen`, when it is a picture.
    last_bytes: Option<Digest>,
    /// How the last copied picture looks as sent. A shared clipboard, like the one of a virtual
    /// machine, can hand it back.
    last_sent: Option<Digest>,
    /// The latest received file and when it went on the clipboard.
    last_file: Option<(PathBuf, Instant)>,
    last_issue: Option<String>,
}

impl<B: ClipboardBackend> Watcher<B> {
    fn new() -> Self {
        Self {
            backend: None,
            mode: None,
            last_sequence: None,
            last_seen: None,
            last_bytes: None,
            last_sent: None,
            last_file: None,
            last_issue: None,
        }
    }

    /// Calls `captured` for each copy that is ready to go out.
    fn poll(&mut self, store: &Store, mode: Option<bool>, captured: &dyn Fn()) -> Result<()> {
        if mode.is_none() {
            self.mode = None;
            self.last_sequence = None;
            self.last_seen = None;
            self.last_bytes = None;
            self.last_sent = None;
            return Ok(());
        }
        let Some(backend) = &self.backend else {
            return Ok(());
        };
        let before = backend.sequence();
        if self.mode == mode && before.is_some() && before == self.last_sequence {
            return Ok(());
        }
        let snapshot = backend.read();
        if before != backend.sequence() {
            // Something newer was copied during the read. The next poll reads that.
            return Ok(());
        }
        let snapshot = snapshot?;
        let watching = self.mode == mode;
        self.mode = mode;
        self.last_sequence = before;

        let mut bytes = None;
        let (value, copied) = match snapshot {
            Snapshot::Empty | Snapshot::Sensitive => (None, None),
            Snapshot::Text(text) => (
                Some(ClipboardValue::Text(
                    *blake3::hash(text.as_bytes()).as_bytes(),
                )),
                Some(Copied::Text(text)),
            ),
            Snapshot::Picture(source) => {
                bytes = source.bytes_digest();
                if watching && bytes.is_some() && bytes == self.last_bytes {
                    return Ok(());
                }
                match source.open() {
                    Ok((image, original)) => (
                        Some(ClipboardValue::Picture(picture_digest(&image))),
                        Some(Copied::Picture(image, original)),
                    ),
                    Err(error) => {
                        self.remember(None, bytes);
                        return Err(error);
                    }
                }
            }
            Snapshot::PictureFile(path) => (
                Some(ClipboardValue::picture_file(&path)),
                Some(Copied::PictureFile(path)),
            ),
            Snapshot::File(path) => (
                Some(ClipboardValue::File(path.clone())),
                is_shareable_file(&path).then_some(Copied::File(path)),
            ),
        };
        let returned = watching
            && matches!(&value, Some(ClipboardValue::Picture(digest)) if self.last_sent == Some(*digest));
        if returned || watching && self.last_seen == value {
            self.last_bytes = bytes;
            return Ok(());
        }
        if let Some(Copied::Text(text)) = &copied
            && let Some(path) = self.echoed_file(text)
        {
            // Once is enough. A program that insists on the text gets its way.
            self.last_file = None;
            backend.put_back(&path)?;
            self.last_sequence = backend.sequence();
            return Ok(());
        }
        self.remember(value, bytes);
        let (Some(copied), Some(backend)) = (copied.filter(|_| watching), &self.backend) else {
            return Ok(());
        };

        let unchanged =
            || -> Result<bool> { Ok(before == backend.sequence() && !backend.sensitive()?) };
        let mut missed = 0;
        let mut share = |item: &Item, from_file: bool| -> Result<()> {
            let (_, skipped) = if from_file {
                store.capture_file_picture(item, mode)?
            } else {
                store.capture_if_mode(item, mode)?
            };
            missed = missed.max(skipped);
            captured();
            Ok(())
        };
        match copied {
            Copied::Text(text) => share(&Item::text(Kind::Text, text)?, false)?,
            Copied::Picture(image, original) => {
                let item = picture_item(image, original)?;
                self.last_sent = Some(picture_digest(&decode_png(item.data())?));
                share(&item, false)?;
            }
            Copied::PictureFile(path) => {
                // Devices that take files get the original and make their own picture of it.
                let files = store.sends(Kind::File)?;
                if files {
                    let item = Item::read_file(&path)?;
                    if !unchanged()? {
                        return Ok(());
                    }
                    share(&item, false)?;
                }
                let picture = read_picture_file(&path)
                    .and_then(|bytes| picture_item(decode_picture(&bytes)?, Some(bytes)));
                match picture {
                    Ok(item) if unchanged()? => {
                        self.last_sent = Some(picture_digest(&decode_png(item.data())?));
                        share(&item, true)?;
                    }
                    Err(error) if !files => return Err(error),
                    _ => {}
                }
            }
            Copied::File(path) => {
                if store.sends(Kind::File)? {
                    let item = Item::read_file(&path)?;
                    if unchanged()? {
                        share(&item, false)?;
                    }
                }
            }
        }
        ensure!(
            missed == 0,
            "Outbox full · {missed} device(s) missed the latest clipboard change"
        );
        Ok(())
    }

    /// The received file that a text only names. A clipboard that is shared with a virtual machine
    /// hands a copied file on as its path, right before or after the file itself arrives.
    fn echoed_file(&self, text: &str) -> Option<PathBuf> {
        let (path, at) = self.last_file.as_ref()?;
        let held = matches!(&self.last_seen, Some(ClipboardValue::File(seen)) if seen == path);
        (held && at.elapsed() < ECHO_FOR && names_file(text, path)).then(|| path.clone())
    }

    fn remember(&mut self, value: Option<ClipboardValue>, bytes: Option<Digest>) {
        self.last_seen = value;
        self.last_bytes = bytes;
        self.last_sent = None;
    }

    fn report_issue(
        &mut self,
        ui: &mpsc::Sender<DesktopEvent>,
        ctx: &egui::Context,
        issue: String,
    ) {
        if self.last_issue.as_ref() != Some(&issue) {
            signal(ui, ctx, DesktopEvent::Feedback(issue.clone(), true));
            self.last_issue = Some(issue);
        }
    }

    fn write(&mut self, item: &Item) -> Result<()> {
        let backend = self
            .backend
            .as_ref()
            .context("Clipboard access is unavailable")?;
        let mut written = backend.write(item);
        // Another program can hold the clipboard open for a moment.
        for _ in 0..4 {
            if written.is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(120));
            written = backend.write(item);
        }
        let Written {
            value,
            bytes,
            picture,
        } = written?;
        self.last_sequence = backend.sequence();
        self.last_file = match &value {
            ClipboardValue::File(path) => Some((path.clone(), Instant::now())),
            _ => None,
        };
        self.remember(Some(value), bytes);
        self.last_sent = picture;
        Ok(())
    }

    fn insert(&mut self, store: &Store, insert: Insert, target: Option<Target>) -> Result<()> {
        match insert {
            Insert::Saved(row) => self.write(&store.item(row)?)?,
            Insert::Text(text) => self.write(&Item::text(Kind::Text, text)?)?,
            #[cfg(target_os = "windows")]
            Insert::Typed(text) => {
                return match target {
                    Some(target) => paste::type_text(target, &text),
                    None => self.write(&Item::text(Kind::Text, text)?),
                };
            }
            #[cfg(not(target_os = "windows"))]
            Insert::Typed(text) => self.write(&Item::text(Kind::Text, text)?)?,
            Insert::Gif { path, page } => {
                let backend = self
                    .backend
                    .as_ref()
                    .context("Clipboard access is unavailable")?;
                backend.write_gif(&path, &page)?;
                // A GIF picked for one chat is not shared with the paired devices.
                self.last_sequence = backend.sequence();
                self.remember(Some(ClipboardValue::picture_file(&path)), None);
            }
        }
        match target {
            Some(target) => paste::paste(target, store).context("Copied, but not pasted"),
            None => Ok(()),
        }
    }

    /// Puts a received copy on the clipboard when the settings allow it.
    fn apply(&mut self, store: &Store, row: i64, peer: Uuid, kind: Kind) -> Result<bool> {
        if store.applies(peer, kind)? {
            let item = store.item(row)?;
            if kind == Kind::Text {
                let text = std::str::from_utf8(item.data())?;
                if self.echoed_file(text).is_some() {
                    return Ok(false);
                }
                // The other device can share this clipboard and send back what was copied here.
                // Writing that again would leave only the text of a copied file or web page.
                let here = self.backend.as_ref().and_then(B::current_text);
                if here.is_some_and(|here| same_text(&here, text)) {
                    store.mark_applied(row)?;
                    return Ok(true);
                }
            }
            self.write(&item)?;
        } else if kind == Kind::File && store.applies(peer, Kind::Image)? {
            // This device takes pictures but no files.
            let file = store.item(row)?;
            if !file.file_name().is_some_and(has_picture_name) {
                return Ok(false);
            }
            self.write(&Item::picture(decode_picture(file.data())?)?)?;
        } else {
            return Ok(false);
        }
        store.mark_applied(row)?;
        Ok(true)
    }

    /// `files` also accepts an image copied in a file manager.
    fn read_for_share(&self, files: bool) -> Result<Item> {
        let backend = self
            .backend
            .as_ref()
            .context("Clipboard access is unavailable")?;
        match backend.read()? {
            Snapshot::Text(text) => Item::text(Kind::Text, text),
            Snapshot::Picture(source) => {
                let (image, original) = source.open()?;
                picture_item(image, original)
            }
            Snapshot::PictureFile(path) if files => {
                let bytes = read_picture_file(&path)?;
                picture_item(decode_picture(&bytes)?, Some(bytes))
            }
            Snapshot::Sensitive => bail!("This item is marked as sensitive and was skipped"),
            Snapshot::Empty | Snapshot::PictureFile(_) | Snapshot::File(_) => {
                bail!("Copy text or an image first")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn clipboard_file_filter_skips_folders_and_zip_names() -> Result<()> {
        let path = tempfile::tempdir()?;
        let document = path.path().join("regular.docx");
        let zip = path.path().join("archive.ZIP");
        std::fs::write(&document, b"regular file")?;
        std::fs::write(&zip, b"zip file")?;
        assert!(is_shareable_file(&document));
        assert!(!is_shareable_file(&zip));
        assert!(!is_shareable_file(path.path()));
        Ok(())
    }

    #[test]
    fn received_files_keep_their_name_and_only_the_newest_stay() -> Result<()> {
        let root = tempfile::tempdir()?;
        let folder = root.path().join("clipboard");
        let mut last = PathBuf::new();
        for index in 0..5u8 {
            let item = Item::file("report 1.pdf", vec![index; 10])?;
            last = save_received(&folder, "report 1.pdf", &item)?;
            assert!(last.ends_with("report 1.pdf"));
            assert_eq!(std::fs::read(&last)?, item.data());
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(std::fs::read_dir(&folder)?.count(), RECEIVED_FILES);
        assert!(last.is_file());
        #[cfg(target_os = "windows")]
        assert_eq!(local_name("con.txt:x?"), "_con.txt_x_");
        Ok(())
    }

    /// A clipboard that other programs change through `copy`.
    struct Fake {
        held: RefCell<Option<Held>>,
        changes: Cell<u64>,
    }

    #[derive(Clone)]
    enum Held {
        Text(String),
        Picture(DynamicImage),
        PictureFile(PathBuf),
        /// A file together with the text that a file manager adds.
        File(PathBuf, String),
    }

    impl Fake {
        fn copy(&self, held: Held) {
            *self.held.borrow_mut() = Some(held);
            self.changes.set(self.changes.get() + 1);
        }
    }

    impl ClipboardBackend for Fake {
        fn label(&self) -> &'static str {
            "Test clipboard"
        }

        fn sequence(&self) -> Option<u64> {
            Some(self.changes.get())
        }

        fn sensitive(&self) -> Result<bool> {
            Ok(false)
        }

        fn read(&self) -> Result<Snapshot> {
            Ok(match self.held.borrow().clone() {
                None => Snapshot::Empty,
                Some(Held::Text(text)) => Snapshot::Text(text),
                Some(Held::PictureFile(path)) => Snapshot::PictureFile(path),
                Some(Held::File(path, _)) => Snapshot::File(path),
                #[cfg(not(target_os = "linux"))]
                Some(Held::Picture(image)) => Snapshot::Picture(Picture::Decoded(image)),
                #[cfg(target_os = "linux")]
                Some(Held::Picture(image)) => {
                    let mut bmp = std::io::Cursor::new(Vec::new());
                    image.write_to(&mut bmp, image::ImageFormat::Bmp)?;
                    Snapshot::Picture(Picture::Encoded(bmp.into_inner()))
                }
            })
        }

        fn current_text(&self) -> Option<String> {
            match self.held.borrow().as_ref()? {
                Held::Text(text) | Held::File(_, text) => Some(text.clone()),
                _ => None,
            }
        }

        fn put_back(&self, path: &Path) -> Result<()> {
            self.copy(Held::File(path.to_owned(), String::new()));
            Ok(())
        }

        fn write(&self, item: &Item) -> Result<Written> {
            if let Some(name) = item.file_name() {
                let path = Path::new("/received").join(name);
                self.put_back(&path)?;
                return Ok(Written {
                    value: ClipboardValue::File(path),
                    bytes: None,
                    picture: None,
                });
            }
            if item.kind() == Kind::Text {
                let text = std::str::from_utf8(item.data())?;
                self.copy(Held::Text(text.to_owned()));
                return Ok(Written {
                    value: ClipboardValue::Text(item.digest()),
                    bytes: None,
                    picture: None,
                });
            }
            let image = decode_png(item.data())?;
            let value = ClipboardValue::Picture(picture_digest(&image));
            self.copy(Held::Picture(image));
            Ok(Written {
                value,
                bytes: None,
                picture: None,
            })
        }

        fn write_gif(&self, path: &Path, _: &str) -> Result<()> {
            self.copy(Held::PictureFile(path.to_owned()));
            Ok(())
        }
    }

    fn watcher() -> Result<(tempfile::TempDir, Store, Watcher<Fake>)> {
        let root = tempfile::tempdir()?;
        let store = Store::open(&root.path().join("profile"), "Test device", &[7; 32])?;
        let mut settings = store.settings()?;
        settings.sync = true;
        store.set_settings(settings)?;
        let mut state = Watcher::new();
        state.backend = Some(Fake {
            held: RefCell::new(None),
            changes: Cell::new(1),
        });
        state.poll(&store, Some(false), &|| {})?;
        Ok((root, store, state))
    }

    fn copy(state: &mut Watcher<Fake>, store: &Store, held: Held) -> Result<usize> {
        state.backend.as_ref().context("No clipboard")?.copy(held);
        state.poll(store, Some(false), &|| {})?;
        Ok(store.history(50)?.len())
    }

    #[test]
    fn a_gif_from_the_panel_is_not_shared() -> Result<()> {
        let (root, store, mut state) = watcher()?;
        let path = root.path().join("cat.gif");
        picture(20, 20).save(&path)?;
        let insert = Insert::Gif {
            path: path.clone(),
            page: "https://giphy.com/gifs/cat".into(),
        };
        state.insert(&store, insert, None)?;
        state.poll(&store, Some(false), &|| {})?;
        assert_eq!(store.history(50)?.len(), 0);
        assert_eq!(copy(&mut state, &store, Held::Text("next".into()))?, 1);
        Ok(())
    }

    #[test]
    fn paused_sync_keeps_copies_only_when_asked() -> Result<()> {
        let (_root, store, mut state) = watcher()?;
        let mut settings = store.settings()?;
        settings.sync = false;
        store.set_settings(settings)?;
        assert_eq!(copy(&mut state, &store, Held::Text("lost".into()))?, 0);
        settings.keep_history = true;
        store.set_settings(settings)?;
        assert_eq!(copy(&mut state, &store, Held::Text("kept".into()))?, 1);
        assert_eq!(copy(&mut state, &store, Held::Picture(picture(9, 9)))?, 2);
        Ok(())
    }

    fn picture(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([x as u8, y as u8, (x / 256) as u8])
        }))
    }

    #[test]
    fn a_copied_image_file_becomes_a_clipboard_picture() -> Result<()> {
        let (root, store, mut state) = watcher()?;
        let path = root.path().join("Photo.JPG");
        picture(320, 200).save(&path)?;
        assert!(is_picture_file(&path));
        assert_eq!(copy(&mut state, &store, Held::PictureFile(path))?, 1);
        let saved = &store.history(1)?[0];
        assert_eq!(saved.kind, Kind::Image);
        let image = decode_png(store.item(saved.row)?.data())?;
        assert_eq!((image.width(), image.height()), (320, 200));
        Ok(())
    }

    #[test]
    fn a_picture_handed_back_by_a_shared_clipboard_is_not_sent_again() -> Result<()> {
        let (_root, store, mut state) = watcher()?;
        // Over 12 megapixels, so the sent copy has other pixels than the original.
        let large = picture(4032, 3024);
        assert_eq!(copy(&mut state, &store, Held::Picture(large.clone()))?, 1);
        let sent = store.item(store.history(1)?[0].row)?;
        let returned = decode_png(sent.data())?;
        assert_ne!(picture_digest(&returned), picture_digest(&large));
        assert_eq!(copy(&mut state, &store, Held::Picture(returned))?, 1);
        assert_eq!(copy(&mut state, &store, Held::Picture(large.clone()))?, 1);

        // A received picture comes back too.
        let received = Item::picture(picture(64, 48))?;
        state.write(&received)?;
        assert_eq!(copy(&mut state, &store, Held::Picture(picture(64, 48)))?, 1);

        // Copying the first one again after something else is a new copy.
        assert_eq!(copy(&mut state, &store, Held::Text("between".into()))?, 2);
        assert_eq!(copy(&mut state, &store, Held::Picture(large))?, 3);
        Ok(())
    }

    #[test]
    fn a_received_file_is_not_replaced_by_its_path() -> Result<()> {
        let (_root, store, mut state) = watcher()?;
        let on_clipboard = |state: &Watcher<Fake>| {
            let held = state.backend.as_ref().unwrap().held.borrow().clone();
            matches!(held, Some(Held::File(path, _)) if path == Path::new("/received/my notes.pdf"))
        };
        // A virtual machine's clipboard gives the path first, then the file arrives.
        let path = "/home/me/my notes.pdf";
        copy(&mut state, &store, Held::Text(path.into()))?;
        state.write(&Item::file("my notes.pdf", vec![1, 2, 3])?)?;
        assert!(state.echoed_file(path).is_some());
        assert!(state.echoed_file("/home/me/other.pdf").is_none());
        assert!(state.echoed_file("my notes.pdf").is_none());
        // The path comes again, and the file goes back without another copy going out.
        let before = store.history(50)?.len();
        assert_eq!(copy(&mut state, &store, Held::Text(path.into()))?, before);
        assert!(on_clipboard(&state));
        // Only once, so a path that someone copies on purpose stays.
        assert_eq!(
            copy(&mut state, &store, Held::Text(path.into()))?,
            before + 1
        );
        assert!(!on_clipboard(&state));
        Ok(())
    }

    #[test]
    fn paths_from_any_system_name_a_file() {
        let file = Path::new("folder").join("report.docx");
        for text in [
            "/home/me/report.docx",
            "C:\\Users\\me\\report.docx\r\n",
            "\\\\server\\share\\report.docx",
        ] {
            assert!(names_file(text, &file), "{text}");
        }
        for text in [
            "report.docx",
            "/a/report.docx\n/b/report.docx",
            "/a/report.doc",
        ] {
            assert!(!names_file(text, &file), "{text}");
        }
        assert!(same_text("/a/b.txt\n/a/c.txt", "/a/b.txt\r\n/a/c.txt"));
        assert!(!same_text("a", "a b"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_one_local_file_from_linux_clipboard_formats() {
        let expected = Selection::File(PathBuf::from("/tmp/file with spaces.txt"));
        assert_eq!(
            parse_file_selection("copy\nfile:///tmp/file%20with%20spaces.txt\n", true),
            expected
        );
        assert_eq!(
            parse_file_selection("# files\r\nfile:///tmp/file%20with%20spaces.txt\r\n", false),
            expected
        );
        for (selection, expected) in [
            ("file:///tmp/a\nfile:///tmp/b", Selection::Several),
            ("file://other-host/tmp/a", Selection::Other),
            ("https://example.invalid/tmp/a", Selection::Other),
        ] {
            assert_eq!(parse_file_selection(selection, false), expected);
        }
    }
}
