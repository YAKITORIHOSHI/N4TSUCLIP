use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};
#[cfg(not(target_os = "linux"))]
use clipboard_rs::{RustImageData, common::RustImage};
use eframe::egui;
#[cfg(not(target_os = "linux"))]
use n4tsuclip_core::MAX_PIXELS;
use n4tsuclip_core::{
    Event, Item, Kind, Lan, MAX_IMAGE_BYTES, MAX_TEXT_BYTES, Store, decode_attachment, decode_png,
};
use uuid::Uuid;

use crate::{
    app::image_texture,
    desktop::{DesktopEvent, Notifier, signal},
};

type Fingerprint = (Kind, [u8; 32]);
#[cfg(target_os = "linux")]
const GNOME_FILES: &str = "x-special/gnome-copied-files";

pub enum Job {
    CopyItem(i64),
    CopyText(String),
    CopyAttachmentImage(i64),
    Share(Uuid),
    StageImage(Uuid),
}

#[derive(Clone)]
pub struct ClipboardStatus {
    pub backend: String,
    pub issue: Option<String>,
}

pub struct ClipboardAgent {
    jobs: mpsc::SyncSender<Job>,
    status: Arc<Mutex<ClipboardStatus>>,
    watch_images: Arc<AtomicBool>,
}

impl ClipboardAgent {
    pub fn start(
        store: Arc<Store>,
        lan: &Lan,
        ctx: egui::Context,
        ui: mpsc::Sender<DesktopEvent>,
        reopen: PathBuf,
    ) -> Result<Self> {
        let (jobs, work) = mpsc::sync_channel(24);
        let status = Arc::new(Mutex::new(ClipboardStatus {
            backend: "Starting clipboard…".into(),
            issue: None,
        }));
        let agent_status = Arc::clone(&status);
        let watch_images = Arc::new(AtomicBool::new(false));
        let watcher_active = Arc::clone(&watch_images);
        let mut events = lan.subscribe();
        thread::Builder::new().name("n4tsuclip-clipboard".to_owned()).spawn(move || {
            let mut state = Watcher::new();
            let notifications = Notifier::new(&ui, &ctx);
            let mut next_poll = Instant::now();
            let mut next_init = Instant::now();
            loop {
                if std::fs::remove_file(&reopen).is_ok() {
                    signal(&ui, &ctx, DesktopEvent::Open);
                }
                if state.backend.is_none() && Instant::now() >= next_init {
                    match SystemClipboard::new() {
                        Ok(backend) => {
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
                let settings = store.settings().ok();
                while let Ok(event) = events.try_recv() {
                    match event {
                        Event::Incoming { row, peer, name, kind } => {
                            if settings.is_some_and(|settings| settings.notifications) {
                                notifications.show("Item received", format!("{name} shared {}.", match kind {
                                    Kind::Image => "an image",
                                    Kind::Text => "clipboard text",
                                    Kind::Message | Kind::Chat => "a message",
                                    Kind::File => "a file",
                                }));
                            }
                            if kind.is_clipboard() && settings.is_some_and(|settings| settings.sync)
                                && store.peers().is_ok_and(|peers| peers.iter().any(|saved| saved.device.id == peer && saved.apply_copies))
                            {
                                let result = store.item(row).and_then(|item| state.write(&item));
                                if let Err(error) = result {
                                    signal(&ui, &ctx, DesktopEvent::Feedback(format!("Received item saved. Clipboard write failed · {error}"), true));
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
                    let mode = settings.filter(|settings| settings.sync).map(|settings| settings.share_all);
                    let watch = watcher_active.load(Ordering::Relaxed);
                    let issue = state.poll(&store, mode, watch, |item| {
                        stage_image(&ui, &ctx, None, item)
                    }).err().map(|error| error.to_string());
                    if state.backend.is_some() {
                        agent_status.lock().expect("clipboard status").issue = issue.clone();
                    }
                    if let Some(issue) = issue {
                        state.report_issue(&ui, &ctx, issue);
                    } else {
                        state.last_issue = None;
                    }
                    next_poll = Instant::now() + Duration::from_millis(650);
                }
                match work.recv_timeout(Duration::from_millis(160)) {
                    Ok(Job::CopyItem(row)) => {
                        feedback(&ui, &ctx, store.item(row).and_then(|item| state.write(&item)), "Copied to clipboard");
                    }
                    Ok(Job::CopyText(value)) => {
                        feedback(&ui, &ctx, Item::text(Kind::Text, value).and_then(|item| state.write(&item)), "Copied to clipboard");
                    }
                    Ok(Job::CopyAttachmentImage(row)) => {
                        let result = store.item(row).and_then(|file| {
                            ensure!(file.kind() == Kind::File, "Attachment is unavailable");
                            let mut png = Cursor::new(Vec::new());
                            decode_attachment(file.data())?.write_to(&mut png, image::ImageFormat::Png)?;
                            state.write(&Item::png(png.into_inner())?)
                        });
                        feedback(&ui, &ctx, result, "Image copied to clipboard");
                    }
                    Ok(Job::Share(peer)) => {
                        let result = state.read_for_share().and_then(|item| store.queue(peer, &item)).map(|_| ());
                        feedback(&ui, &ctx, result, "Clipboard item queued");
                    }
                    Ok(Job::StageImage(peer)) => {
                        if let Ok(item) = state.read_for_share()
                            && item.kind() == Kind::Image
                            && let Err(error) = stage_image(&ui, &ctx, Some(peer), &item)
                        {
                            feedback(&ui, &ctx, Err(error), "");
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })?;
        Ok(Self {
            jobs,
            status,
            watch_images,
        })
    }

    pub fn send(&self, job: Job) -> Result<()> {
        self.jobs
            .try_send(job)
            .map_err(|_| anyhow!("Clipboard agent is busy or unavailable"))
    }

    pub fn status(&self) -> ClipboardStatus {
        self.status.lock().expect("clipboard status").clone()
    }

    pub fn watch_images(&self, active: bool) {
        self.watch_images.store(active, Ordering::Relaxed);
    }
}

fn stage_image(
    ui: &mpsc::Sender<DesktopEvent>,
    ctx: &egui::Context,
    peer: Option<Uuid>,
    item: &Item,
) -> Result<()> {
    let preview = decode_png(item.data())?;
    let file = Item::file("clipboard.png", item.data().to_vec())?;
    let texture = image_texture(ctx, "clipboard-draft".into(), preview);
    signal(
        ui,
        ctx,
        DesktopEvent::DraftImage {
            peer,
            file,
            texture,
        },
    );
    Ok(())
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

struct Clip {
    kind: Kind,
    bytes: Vec<u8>,
}

impl Clip {
    fn fingerprint(&self) -> Fingerprint {
        (self.kind, *blake3::hash(&self.bytes).as_bytes())
    }

    fn item(self) -> Result<Item> {
        match self.kind {
            Kind::Image => Item::png(self.bytes),
            Kind::Text | Kind::Message | Kind::Chat => {
                Item::text(self.kind, String::from_utf8(self.bytes)?)
            }
            Kind::File => bail!("Files are shared in Conversations"),
        }
    }
}

enum Snapshot {
    Empty,
    Sensitive,
    Content(Clip),
    File(PathBuf),
}

#[derive(PartialEq, Eq)]
enum ClipboardValue {
    Content(Fingerprint),
    File(PathBuf),
}

impl Snapshot {
    fn value(&self) -> Option<ClipboardValue> {
        match self {
            Self::Content(clip) => Some(ClipboardValue::Content(clip.fingerprint())),
            Self::File(path) => Some(ClipboardValue::File(path.clone())),
            Self::Empty | Self::Sensitive => None,
        }
    }
}

trait ClipboardBackend {
    fn label(&self) -> &'static str;
    fn sequence(&self) -> Option<u64>;
    fn read(&self, include_files: bool) -> Result<Snapshot>;
    fn write(&self, item: &Item) -> Result<()>;
}

struct SystemClipboard {
    clipboard: ClipboardContext,
    #[cfg(target_os = "windows")]
    exclude: u32,
    #[cfg(target_os = "windows")]
    history: u32,
}

impl SystemClipboard {
    fn new() -> Result<Self> {
        Ok(Self {
            clipboard: clipboard_result(ClipboardContext::new())?,
            #[cfg(target_os = "windows")]
            exclude: register_format("ExcludeClipboardContentFromMonitorProcessing")?,
            #[cfg(target_os = "windows")]
            history: register_format("CanIncludeInClipboardHistory")?,
        })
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
        let formats = clipboard_result(self.clipboard.available_formats())?;
        Ok(formats.iter().any(|format| {
            matches!(
                format.as_str(),
                "org.nspasteboard.ConcealedType"
                    | "org.nspasteboard.TransientType"
                    | "x-kde-passwordManagerHint"
            )
        }))
    }

    #[cfg(target_os = "linux")]
    fn read_file_selection(&self, gnome: bool) -> Result<Option<PathBuf>> {
        let format = if gnome { GNOME_FILES } else { "text/uri-list" };
        let bytes = clipboard_result(self.clipboard.get_buffer(format))?;
        Ok(parse_file_selection(std::str::from_utf8(&bytes)?, gnome))
    }

    #[cfg(not(target_os = "linux"))]
    fn read_file_selection(&self, _: bool) -> Result<Option<PathBuf>> {
        let files = clipboard_result(self.clipboard.get_files())?;
        Ok(match files.as_slice() {
            [path] if Path::new(path).is_absolute() => Some(PathBuf::from(path)),
            _ => None,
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
            None
        }
    }

    fn read(&self, include_files: bool) -> Result<Snapshot> {
        let sequence = self.sequence();
        #[cfg(target_os = "windows")]
        ensure!(
            sequence.is_some(),
            "Windows clipboard access is unavailable"
        );

        #[cfg(target_os = "linux")]
        let gnome_files =
            include_files && self.clipboard.has(ContentFormat::Other(GNOME_FILES.into()));
        #[cfg(not(target_os = "linux"))]
        let gnome_files = false;
        let files = include_files && (gnome_files || self.clipboard.has(ContentFormat::Files));
        #[cfg(target_os = "linux")]
        let image_mime = if files {
            None
        } else {
            let formats = self.clipboard.available_formats().unwrap_or_default();
            [
                "image/png",
                "image/jpeg",
                "image/webp",
                "image/gif",
                "image/bmp",
            ]
            .into_iter()
            .find(|mime| formats.iter().any(|format| format == mime))
        };
        #[cfg(target_os = "linux")]
        let png = image_mime.is_some();
        #[cfg(not(target_os = "linux"))]
        let png = !files && self.clipboard.has(ContentFormat::Image);
        let text = !files && !png && self.clipboard.has(ContentFormat::Text);
        if !files && !png && !text {
            return Ok(Snapshot::Empty);
        }
        if self.sensitive()? {
            return Ok(Snapshot::Sensitive);
        }
        let snapshot = if files {
            self.read_file_selection(gnome_files)?
                .map_or(Snapshot::Empty, Snapshot::File)
        } else if png {
            #[cfg(target_os = "linux")]
            let bytes = {
                let mime = image_mime.context("Clipboard image format is unavailable")?;
                let bytes = clipboard_result(self.clipboard.get_buffer(mime))?;
                if mime == "image/png" {
                    bytes
                } else {
                    let mut png = Cursor::new(Vec::new());
                    decode_attachment(&bytes)?.write_to(&mut png, image::ImageFormat::Png)?;
                    png.into_inner()
                }
            };
            #[cfg(not(target_os = "linux"))]
            let bytes = {
                let image = clipboard_result(self.clipboard.get_image())?;
                let (width, height) = image.get_size();
                ensure!(
                    u64::from(width) * u64::from(height) <= MAX_PIXELS,
                    "Image exceeds 12 megapixels"
                );
                clipboard_result(image.to_png())?.get_bytes().to_vec()
            };
            ensure!(bytes.len() <= MAX_IMAGE_BYTES, "PNG exceeds 20 MiB");
            Snapshot::Content(Clip {
                kind: Kind::Image,
                bytes,
            })
        } else {
            let text = clipboard_result(self.clipboard.get_text())?;
            ensure!(text.len() <= MAX_TEXT_BYTES, "Clipboard text exceeds 1 MiB");
            if text.is_empty() {
                return Ok(Snapshot::Empty);
            }
            Snapshot::Content(Clip {
                kind: Kind::Text,
                bytes: text.into_bytes(),
            })
        };
        ensure!(
            sequence == self.sequence() && !self.sensitive()?,
            "Clipboard changed while it was being read"
        );
        Ok(snapshot)
    }

    fn write(&self, item: &Item) -> Result<()> {
        match item.kind() {
            Kind::Text | Kind::Message | Kind::Chat => clipboard_result(
                self.clipboard
                    .set_text(std::str::from_utf8(item.data())?.to_owned()),
            ),
            Kind::Image => {
                #[cfg(target_os = "linux")]
                {
                    clipboard_result(self.clipboard.set_buffer("image/png", item.data().to_vec()))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let image = decode_png(item.data())?;
                    clipboard_result(
                        self.clipboard
                            .set_image(RustImageData::from_dynamic_image(image)),
                    )
                }
            }
            Kind::File => bail!("Use Save as to download this file"),
        }
    }
}

#[cfg(target_os = "linux")]
fn parse_file_selection(selection: &str, gnome: bool) -> Option<PathBuf> {
    let mut lines = selection
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    if gnome && !matches!(lines.next(), Some("copy" | "cut")) {
        return None;
    }
    let url = url::Url::parse(lines.next()?).ok()?;
    if lines.next().is_some()
        || url.scheme() != "file"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.to_file_path().ok()
}

fn is_shareable_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| Item::can_broadcast_file(&name.to_string_lossy()))
        && path.is_file()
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

struct Watcher {
    backend: Option<SystemClipboard>,
    mode: Option<bool>,
    last_sequence: Option<u64>,
    last_seen: Option<ClipboardValue>,
    last_draft: Option<Fingerprint>,
    watching_images: bool,
    last_issue: Option<String>,
}

impl Watcher {
    fn new() -> Self {
        Self {
            backend: None,
            mode: None,
            last_sequence: None,
            last_seen: None,
            last_draft: None,
            watching_images: false,
            last_issue: None,
        }
    }

    fn poll(
        &mut self,
        store: &Store,
        mode: Option<bool>,
        watch_images: bool,
        stage: impl FnOnce(&Item) -> Result<()>,
    ) -> Result<()> {
        if mode.is_none() && !watch_images {
            self.mode = None;
            self.watching_images = false;
            self.last_sequence = None;
            self.last_seen = None;
            return Ok(());
        }
        let Some(backend) = &self.backend else {
            return Ok(());
        };
        let before = backend.sequence();
        if self.mode == mode
            && self.watching_images == watch_images
            && before.is_some()
            && before == self.last_sequence
        {
            return Ok(());
        }
        let snapshot = backend.read(mode == Some(true))?;
        if before != backend.sequence() {
            return Ok(());
        }
        let value = snapshot.value();
        let capture = mode.is_some() && self.mode == mode && self.last_seen != value;
        let image = match &value {
            Some(ClipboardValue::Content(fingerprint @ (Kind::Image, _))) => Some(*fingerprint),
            _ => None,
        };
        if self.last_draft != image {
            self.last_draft = None;
        }
        let stage_image = watch_images && image.is_some() && self.last_draft.is_none();
        self.last_seen = value;
        self.mode = mode;
        self.watching_images = watch_images;
        self.last_sequence = before;
        if !capture && !stage_image {
            return Ok(());
        }
        let item = match snapshot {
            Snapshot::Content(clip) => clip.item()?,
            Snapshot::File(path) if is_shareable_file(&path) => {
                let item = Item::read_file(&path)?;
                if before != backend.sequence() || backend.sensitive()? {
                    return Ok(());
                }
                item
            }
            _ => return Ok(()),
        };
        let staged = if stage_image {
            self.last_draft = image;
            stage(&item)
        } else {
            Ok(())
        };
        if capture {
            let (_, skipped) = store.capture_if_mode(&item, mode)?;
            ensure!(
                skipped == 0,
                "Outbox full · {skipped} device(s) missed the latest clipboard change"
            );
        }
        staged?;
        Ok(())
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
        backend.write(item)?;
        let kind = if matches!(item.kind(), Kind::Message | Kind::Chat) {
            Kind::Text
        } else {
            item.kind()
        };
        self.last_seen = Some(ClipboardValue::Content((kind, item.digest())));
        self.last_draft = (kind == Kind::Image).then_some((kind, item.digest()));
        self.last_sequence = backend.sequence();
        Ok(())
    }

    fn read_for_share(&self) -> Result<Item> {
        let backend = self
            .backend
            .as_ref()
            .context("Clipboard access is unavailable")?;
        match backend.read(false)? {
            Snapshot::Content(clip) => clip.item(),
            Snapshot::Sensitive => bail!("This item is marked as sensitive and was skipped"),
            Snapshot::Empty | Snapshot::File(_) => bail!("Copy text or a PNG image first"),
        }
    }
}

#[cfg(test)]
mod tests {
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

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_one_local_file_from_linux_clipboard_formats() {
        let expected = Some(PathBuf::from("/tmp/file with spaces.txt"));
        assert_eq!(
            parse_file_selection("copy\nfile:///tmp/file%20with%20spaces.txt\n", true),
            expected
        );
        assert_eq!(
            parse_file_selection("# files\r\nfile:///tmp/file%20with%20spaces.txt\r\n", false),
            expected
        );
        assert!(parse_file_selection("file:///tmp/a\nfile:///tmp/b", false).is_none());
        assert!(parse_file_selection("file://other-host/tmp/a", false).is_none());
        assert!(parse_file_selection("https://example.invalid/tmp/a", false).is_none());
    }
}
