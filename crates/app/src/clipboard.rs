use std::{
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};
#[cfg(not(target_os = "linux"))]
use clipboard_rs::{RustImageData, common::RustImage};
use eframe::egui;
use n4tsuclip_core::{Event, Item, Kind, Lan, MAX_IMAGE_BYTES, MAX_TEXT_BYTES, Store};
#[cfg(not(target_os = "linux"))]
use n4tsuclip_core::{MAX_PIXELS, decode_png};
use uuid::Uuid;

use crate::desktop::{DesktopEvent, Notifier, signal};

type Fingerprint = (Kind, [u8; 32]);

pub enum Job {
    CopyItem(i64),
    CopyText(String),
    Share(Uuid),
}

#[derive(Clone)]
pub struct ClipboardStatus {
    pub backend: String,
    pub issue: Option<String>,
}

pub struct ClipboardAgent {
    jobs: mpsc::SyncSender<Job>,
    status: Arc<Mutex<ClipboardStatus>>,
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
        let mut events = lan.subscribe();
        thread::Builder::new().name("n4tsuclip-clipboard".to_owned()).spawn(move || {
            let mut state = Watcher::new();
            let notifications = Notifier::new();
            let mut next_poll = Instant::now();
            let mut next_init = Instant::now();
            loop {
                if reopen.exists() && std::fs::remove_file(&reopen).is_ok() {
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
                    let issue = state.poll(&store, settings.is_some_and(|settings| settings.sync)).err().map(|error| error.to_string());
                    if state.backend.is_some() {
                        agent_status.lock().expect("clipboard status").issue = issue;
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
                    Ok(Job::Share(peer)) => {
                        let result = state.read_for_share().and_then(|item| store.queue(peer, &item)).map(|_| ());
                        feedback(&ui, &ctx, result, "Clipboard item queued");
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })?;
        Ok(Self { jobs, status })
    }

    pub fn send(&self, job: Job) -> Result<()> {
        self.jobs
            .try_send(job)
            .map_err(|_| anyhow!("Clipboard agent is busy or unavailable"))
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
}

trait ClipboardBackend {
    fn label(&self) -> &'static str;
    fn sequence(&self) -> Option<u64>;
    fn read(&self) -> Result<Snapshot>;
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

    fn read(&self) -> Result<Snapshot> {
        let sequence = self.sequence();
        #[cfg(target_os = "windows")]
        ensure!(
            sequence.is_some(),
            "Windows clipboard access is unavailable"
        );

        let png = self.clipboard.has(ContentFormat::Image);
        let text = self.clipboard.has(ContentFormat::Text);
        if !png && !text {
            return Ok(Snapshot::Empty);
        }
        if self.sensitive()? {
            return Ok(Snapshot::Sensitive);
        }
        let clip = if png {
            #[cfg(target_os = "linux")]
            let bytes = clipboard_result(self.clipboard.get_buffer("image/png"))?;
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
            Clip {
                kind: Kind::Image,
                bytes,
            }
        } else {
            let text = clipboard_result(self.clipboard.get_text())?;
            ensure!(text.len() <= MAX_TEXT_BYTES, "Clipboard text exceeds 1 MiB");
            if text.is_empty() {
                return Ok(Snapshot::Empty);
            }
            Clip {
                kind: Kind::Text,
                bytes: text.into_bytes(),
            }
        };
        ensure!(
            sequence == self.sequence() && !self.sensitive()?,
            "Clipboard changed while it was being read"
        );
        Ok(Snapshot::Content(clip))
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
    tracking: bool,
    last_sequence: Option<u64>,
    last_seen: Option<Fingerprint>,
}

impl Watcher {
    fn new() -> Self {
        Self {
            backend: None,
            tracking: false,
            last_sequence: None,
            last_seen: None,
        }
    }

    fn poll(&mut self, store: &Store, enabled: bool) -> Result<()> {
        if !enabled {
            self.tracking = false;
            self.last_sequence = None;
            self.last_seen = None;
            return Ok(());
        }
        let Some(backend) = &self.backend else {
            return Ok(());
        };
        let before = backend.sequence();
        if self.tracking && before.is_some() && before == self.last_sequence {
            return Ok(());
        }
        let snapshot = backend.read()?;
        if before != backend.sequence() {
            return Ok(());
        }
        if let Snapshot::Content(clip) = snapshot {
            let fingerprint = clip.fingerprint();
            if self.tracking && Some(fingerprint) != self.last_seen {
                let item = clip.item()?;
                let (_, skipped) = store.capture(&item)?;
                self.last_seen = Some(fingerprint);
                self.last_sequence = before;
                ensure!(
                    skipped == 0,
                    "Outbox full · {skipped} device(s) missed the latest clipboard change"
                );
            }
            self.last_seen = Some(fingerprint);
        } else {
            self.last_seen = None;
        }
        self.tracking = true;
        self.last_sequence = before;
        Ok(())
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
        self.last_seen = Some((kind, item.digest()));
        self.last_sequence = backend.sequence();
        Ok(())
    }

    fn read_for_share(&self) -> Result<Item> {
        let backend = self
            .backend
            .as_ref()
            .context("Clipboard access is unavailable")?;
        match backend.read()? {
            Snapshot::Content(clip) => clip.item(),
            Snapshot::Sensitive => bail!("This item is marked as sensitive and was skipped"),
            Snapshot::Empty => bail!("Copy text or a PNG image first"),
        }
    }
}
