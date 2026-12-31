use std::{
    fs::File,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use eframe::egui::{
    self, Align, Align2, Color32, Layout, Rect, Sense, Shape, Stroke, StrokeKind, TextureHandle,
    Ui, pos2, vec2,
};
use n4tsuclip_core::{
    CURRENT_VERSION, Device, Direction, Event, HistoryEntry, Item, Kind, Lan, LanStatus, LastCopy,
    MAX_IMAGE_BYTES, Peer, RELEASES_PAGE, Release, Settings, Stats, Store, TransferState,
    decode_png, is_svg, now, parse_endpoint,
};
use uuid::Uuid;

mod conversations;
mod online;

pub(crate) use conversations::emoji;

use crate::{
    Options,
    clipboard::{ClipboardAgent, Job},
    dashboard::{self, Metric, Window},
    desktop::{self, APP_NAME, DesktopEvent, Tray},
    hotkey::{self, Hotkey},
    panel::Panel,
    paste,
    theme::{
        self, ACCENT, AMBER, CARD, GREEN, INK, Icon, LAVENDER, LINE, MUTED, NAV, PANEL, QUIET, RED,
        WELL,
    },
    update::{State as UpdateState, Updater},
};

/// How long the window stays in the tray before an update may restart the app.
const QUIET_BEFORE_UPDATE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    History,
    Conversations,
    Devices,
    Diagnostics,
    Settings,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Clipboard dashboard",
            Self::History => "Clipboard history",
            Self::Conversations => "Conversations",
            Self::Devices => "Devices",
            Self::Diagnostics => "LAN diagnostics",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Filter {
    All,
    Clips,
    Text,
    Image,
    Message,
    Delivered,
    Queued,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All items",
            Self::Clips => "Clipboard",
            Self::Text => "Text",
            Self::Image => "Images",
            Self::Message => "Messages",
            Self::Delivered => "Delivered",
            Self::Queued => "Outbox",
        }
    }

    fn matches(self, entry: &HistoryEntry) -> bool {
        match self {
            Self::All => true,
            Self::Clips => entry.kind.is_clipboard(),
            Self::Text => entry.kind == Kind::Text,
            Self::Image => entry.kind == Kind::Image,
            Self::Message => entry.kind == Kind::Message,
            Self::Delivered => entry.state == TransferState::Delivered,
            Self::Queued => entry.state == TransferState::Queued,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum HistorySource {
    All,
    Local,
    Peer(Uuid),
}

impl HistorySource {
    fn matches(self, entry: &HistoryEntry) -> bool {
        match self {
            Self::All => true,
            Self::Local => entry.kind.is_clipboard() && entry.direction == Direction::Local,
            Self::Peer(peer) => {
                entry.kind.is_clipboard()
                    && entry.direction == Direction::Incoming
                    && entry.peer == Some(peer)
            }
        }
    }
}

enum Dialog {
    Pair,
    OnlineAccount,
    Quit,
    Preview {
        entry: HistoryEntry,
        body: Preview,
    },
    AttachmentImage {
        row: i64,
        name: String,
        texture: TextureHandle,
    },
    AttachmentText {
        row: i64,
        name: String,
        text: Option<Result<String, String>>,
        image: Option<TextureHandle>,
        show_source: bool,
    },
    FontLicense,
    Update(Release),
    Remove(Peer),
    Clear,
    DeleteReceivedMedia {
        sources: Vec<(Uuid, String)>,
        selected: Option<Uuid>,
    },
}

enum Preview {
    Text(String),
    Image(TextureHandle),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowState {
    StartingInBackground,
    Open,
    InTray,
    Quitting,
}

struct View {
    device: Device,
    settings: Settings,
    peers: Vec<Peer>,
    entries: Vec<HistoryEntry>,
    last_copy: Option<LastCopy>,
    stats: Stats,
    lan: LanStatus,
}

impl View {
    fn load(store: &Store, lan: &Lan) -> Result<Self> {
        Ok(Self {
            device: store.device()?,
            settings: store.settings()?,
            peers: store.peers()?,
            entries: store.history(378)?,
            last_copy: store
                .last_copy()?
                .filter(|copy| now() - copy.at < 24 * 3600),
            stats: store.stats()?,
            lan: lan.status(),
        })
    }
}

pub struct App {
    store: Arc<Store>,
    lan: Lan,
    changed: mpsc::Receiver<DesktopEvent>,
    ui_events: mpsc::Sender<DesktopEvent>,
    clipboard: ClipboardAgent,
    panel: Panel,
    hotkey: Option<Hotkey>,
    window_open_at: Option<Instant>,
    shortcut_allowed: bool,
    open_panel: bool,
    giphy_key: String,
    tray: Option<Tray>,
    tray_issue: Option<String>,
    startup_args: Vec<String>,
    autostart: Option<bool>,
    #[cfg(target_os = "windows")]
    network_profiles: String,
    system_hint: Option<String>,
    page: Page,
    filter: Filter,
    history_source: HistorySource,
    query: String,
    window: Window,
    message: String,
    recipient: Option<Uuid>,
    conversations: conversations::Conversations,
    online: online::OnlinePanel,
    pair_address: String,
    pair_started: Option<Instant>,
    test_address: String,
    check_page: usize,
    name: String,
    dialog: Option<Dialog>,
    file_dialog: rfd::FileDialog,
    file_picker: Option<mpsc::Receiver<()>>,
    toast: Option<(String, bool, Instant)>,
    window_state: WindowState,
    hidden_since: Option<Instant>,
    updater: Option<Updater>,
    updates_unattended: bool,
    view: View,
    refresh_at: Instant,
}

impl App {
    pub fn new(ctx: &egui::Context, store: Arc<Store>, lan: Lan, options: Options) -> Result<Self> {
        theme::install(ctx);
        ctx.add_texture_loader(Arc::new(conversations::emoji::Loader::default()));
        let view = View::load(&store, &lan)?;
        let (ui_events, changed) = mpsc::channel();
        let clipboard = ClipboardAgent::start(
            Arc::clone(&store),
            &lan,
            ctx.clone(),
            ui_events.clone(),
            &options.directory,
        )?;
        let panel = Panel::new(
            ctx,
            Arc::clone(&store),
            &clipboard,
            ui_events.clone(),
            view.settings,
            options.directory.join("gifs"),
        );
        let shortcut_allowed = store.shortcut_allowed()?;
        let tray = Tray::new(ui_events.clone(), ctx.clone(), view.settings.sync);
        let (tray, tray_issue) = match tray {
            Ok(tray) => (Some(tray), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let startup_args = options.startup_args;
        let autostart = desktop::auto_launch(&startup_args)
            .ok()
            .and_then(|app| app.is_enabled().ok());
        let hint = machine_uid::get()
            .ok()
            .filter(|id| !id.trim().is_empty())
            .map(|id| {
                let digest = blake3::derive_key("N4TSUCLIP system hint", id.trim().as_bytes());
                digest[..8]
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect::<String>()
            });
        let updater =
            Updater::start(&options.directory, view.settings.auto_update, ctx.clone()).ok();
        // A profile that waits for a passphrase would stay offline after an unattended restart,
        // and a failed installation would repeat every minute.
        let updates_unattended =
            !options.needs_unlock && !matches!(options.update_result, Some(Err(_)));
        let toast = options.update_result.map(|result| match result {
            Ok(version) => (format!("Updated to {version}"), false, Instant::now()),
            Err(error) => (
                format!("Update not installed · {error}"),
                true,
                Instant::now(),
            ),
        });
        // Forward LAN events to a UI-owned queue so a hidden window wakes on activity.
        let mut incoming = lan.subscribe();
        let forward = ui_events.clone();
        let repaint = ctx.clone();
        thread::spawn(move || {
            loop {
                match incoming.blocking_recv() {
                    Ok(event) => desktop::signal(&forward, &repaint, DesktopEvent::Lan(event)),
                    Err(_) if incoming.is_closed() => break,
                    Err(_) => {}
                }
            }
        });
        Ok(Self {
            store,
            lan,
            changed,
            ui_events,
            clipboard,
            panel,
            hotkey: None,
            window_open_at: None,
            shortcut_allowed,
            open_panel: options.panel,
            giphy_key: String::new(),
            tray,
            tray_issue,
            startup_args,
            autostart,
            #[cfg(target_os = "windows")]
            network_profiles: "Checking…".into(),
            system_hint: hint,
            page: Page::Overview,
            filter: Filter::All,
            history_source: HistorySource::All,
            query: String::new(),
            window: Window::Day,
            message: String::new(),
            recipient: None,
            conversations: conversations::Conversations::default(),
            online: online::OnlinePanel::default(),
            pair_address: String::new(),
            pair_started: None,
            test_address: String::new(),
            check_page: 0,
            name: view.device.name.clone(),
            dialog: None,
            file_dialog: rfd::FileDialog::new(),
            file_picker: None,
            toast,
            hidden_since: None,
            updater,
            updates_unattended,
            window_state: if options.background {
                WindowState::StartingInBackground
            } else {
                WindowState::Open
            },
            view,
            refresh_at: Instant::now(),
        })
    }

    fn report(&mut self, result: Result<()>, success: &str) {
        match result {
            Ok(()) => {
                if !success.is_empty() {
                    self.toast(success, false);
                }
                self.refresh_at = Instant::now();
            }
            Err(error) => self.toast(error.to_string(), true),
        }
    }

    fn toast(&mut self, value: impl Into<String>, error: bool) {
        self.toast = Some((value.into(), error, Instant::now()));
    }

    fn open(&mut self, page: Page) {
        self.page = page;
        if page == Page::History {
            self.filter = Filter::All;
            self.history_source = HistorySource::All;
            self.query.clear();
        }
        if page == Page::Conversations {
            self.conversations.dirty = true;
            self.refresh_at = Instant::now();
        }
    }

    fn open_from_ui(&mut self, page: Page, _ctx: &egui::Context) {
        #[cfg(target_os = "windows")]
        if page == Page::Diagnostics && self.page != page {
            desktop::read_network_profiles(self.ui_events.clone(), _ctx.clone());
        }
        self.open(page);
    }

    fn filtered(&mut self, filter: Filter) {
        self.open(Page::History);
        self.filter = filter;
    }

    fn clipboard_job(&mut self, job: Job) {
        self.report(self.clipboard.send(job), "");
    }

    fn cancel_transfer(&mut self, row: i64) {
        let result = self.store.cancel(row);
        if result.is_ok() {
            self.conversations.dirty = true;
            self.lan.wake_outbox();
        }
        self.report(result, "Transfer cancelled");
    }

    fn update_settings(&mut self, ctx: &egui::Context, settings: Settings) {
        let result = self.store.set_settings(settings);
        if result.is_ok() {
            let sync_changed = self.view.settings.sync != settings.sync;
            let mode_changed = self.view.settings.share_all != settings.share_all;
            if self.view.settings.auto_update != settings.auto_update
                && let Some(updater) = &self.updater
            {
                updater.set_automatic(settings.auto_update);
            }
            if self.view.settings.quick_panel != settings.quick_panel {
                self.hotkey = settings
                    .quick_panel
                    .then(|| Hotkey::start(self.ui_events.clone(), ctx.clone()));
            }
            self.view.settings = settings;
            self.panel.set_settings(settings);
            if sync_changed && let Some(tray) = &self.tray {
                tray.update_sync(settings.sync);
            }
            if sync_changed || mode_changed {
                self.lan.wake_outbox();
            }
        }
        self.report(result, "");
    }

    fn toggle_sync(&mut self, ctx: &egui::Context) {
        self.update_settings(
            ctx,
            Settings {
                sync: !self.view.settings.sync,
                paused_until: 0,
                ..self.view.settings
            },
        );
    }

    /// A desktop that asks about the shortcut does so while the main window shows, not at login.
    fn start_hotkey(&mut self, ctx: &egui::Context) {
        const WINDOW_SETTLES: Duration = Duration::from_millis(1500);

        if let Some(hotkey) = &self.hotkey {
            if !self.shortcut_allowed && matches!(hotkey.status(), hotkey::Status::Ready(_)) {
                self.shortcut_allowed = true;
                let _ = self.store.set_shortcut_allowed(true);
            } else if hotkey.status() == hotkey::Status::Declined {
                // Asking again at every start would ignore the answer.
                self.shortcut_allowed = false;
                let _ = self.store.set_shortcut_allowed(false);
                self.update_settings(
                    ctx,
                    Settings {
                        quick_panel: false,
                        ..self.view.settings
                    },
                );
                self.toast(
                    format!(
                        "{} is off. You can turn it on in Settings.",
                        hotkey::SHORTCUT
                    ),
                    false,
                );
            }
            return;
        }
        if !self.view.settings.quick_panel {
            return;
        }
        if !self.shortcut_allowed && paste::needs_permission() {
            if self.window_state != WindowState::Open {
                self.window_open_at = None;
                return;
            }
            let shown = self
                .window_open_at
                .get_or_insert_with(Instant::now)
                .elapsed();
            if shown < WINDOW_SETTLES {
                ctx.request_repaint_after(WINDOW_SETTLES - shown);
                return;
            }
        }
        self.hotkey = Some(Hotkey::start(self.ui_events.clone(), ctx.clone()));
    }

    fn quick_panel_card(&mut self, ui: &mut Ui) {
        let mut settings = self.view.settings;
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "Quick panel");
            ui.label(theme::text(
                "A small window with your clipboard history, emoji, GIFs, kaomoji, and symbols.",
                13.0,
                MUTED,
            ));
            let description = if cfg!(target_os = "windows") {
                "Takes over from the Windows panel while N4TSUCLIP runs."
            } else {
                "Works in any app while N4TSUCLIP runs."
            };
            setting(
                ui,
                &format!("Open with {}", hotkey::SHORTCUT),
                description,
                &mut settings.quick_panel,
            );
            match self.hotkey.as_ref().map(Hotkey::status) {
                Some(hotkey::Status::Unavailable(problem)) => {
                    ui.label(theme::text(problem, 12.5, AMBER));
                }
                Some(hotkey::Status::Waiting) => {
                    ui.label(theme::text("Waiting for your desktop to allow the shortcut", 12.5, MUTED));
                }
                Some(hotkey::Status::Ready(trigger)) if trigger != hotkey::SHORTCUT => {
                    ui.label(theme::text(format!("Your desktop uses {trigger}"), 12.5, MUTED));
                }
                _ => {}
            }
            setting(
                ui,
                "Keep copies in the history while sync is paused",
                "Text and images you copy are saved encrypted on this device only.",
                &mut settings.keep_history,
            );
            let mut paste = settings.auto_paste.unwrap_or(!paste::needs_permission());
            if !cfg!(target_os = "macos")
                && setting(
                    ui,
                    "Paste for me",
                    if paste::needs_permission() {
                        "Your desktop asks once. Turn on Allow Remote Interaction there and select Share. Otherwise choices are copied."
                    } else {
                        "Put a choice straight into the app you are using. Otherwise it is copied."
                    },
                    &mut paste,
                )
            {
                settings.auto_paste = Some(paste);
            }
            ui.horizontal(|ui| {
                ui.add_sized(
                    [ui.available_width().min(460.0) - 125.0, 34.0],
                    theme::field(&mut self.giphy_key, "Your own GIPHY API key (optional)")
                        .password(true)
                        .char_limit(64),
                );
                if theme::action(ui, "Save key", false).clicked() {
                    let result = self.panel.save_key(&self.giphy_key);
                    if result.is_ok() {
                        self.giphy_key.clear();
                    }
                    self.report(result, "GIPHY key saved on this device");
                }
            });
        });
        if settings != self.view.settings {
            #[cfg(target_os = "linux")]
            if settings.auto_paste == Some(true)
                && self.view.settings.auto_paste != Some(true)
                && paste::needs_permission()
            {
                let (store, events) = (Arc::clone(&self.store), self.ui_events.clone());
                let ctx = ui.ctx().clone();
                thread::spawn(move || {
                    let result = paste::request_permission(&store);
                    desktop::signal(&events, &ctx, DesktopEvent::PastePermission(result));
                });
            }
            self.update_settings(ui.ctx(), settings);
        }
    }

    fn pause_sync(&mut self, minutes: i64) {
        let result = self.store.pause_sync(minutes * 60);
        if result.is_ok() {
            if let Some(tray) = &self.tray {
                tray.update_sync(false);
            }
            self.refresh_at = Instant::now();
        }
        self.report(
            result,
            &format!("Clipboard sync paused for {minutes} minutes"),
        );
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.window_state = WindowState::Quitting;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Closes the app so the helper can install the downloaded version and open it again.
    fn install_update(&mut self, ctx: &egui::Context, background: bool) {
        let Some(updater) = &self.updater else { return };
        match updater.install(&self.startup_args, background) {
            Ok(()) => self.quit(ctx),
            Err(error) => self.toast(format!("Update not installed · {error:#}"), true),
        }
    }

    /// Updates without asking while nobody is using the window.
    fn update_in_background(&mut self, ctx: &egui::Context) {
        if self.window_state != WindowState::InTray {
            self.hidden_since = None;
            return;
        }
        let hidden = self.hidden_since.get_or_insert_with(Instant::now).elapsed();
        if !self.updates_unattended
            || !self.view.settings.auto_update
            || self
                .updater
                .as_ref()
                .is_none_or(|updater| updater.ready().is_none())
        {
            return;
        }
        if hidden < QUIET_BEFORE_UPDATE {
            ctx.request_repaint_after(QUIET_BEFORE_UPDATE - hidden);
        } else if self.dialog.is_none()
            && self.message.trim().is_empty()
            && !self.conversations.has_drafts()
        {
            self.hidden_since = Some(Instant::now());
            self.install_update(ctx, true);
        }
    }

    fn updates_card(&mut self, ui: &mut Ui) {
        let Some(updater) = &self.updater else { return };
        let state = updater.state();
        let mut settings = self.view.settings;
        let mut install = false;
        let mut check = false;
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "Updates");
            let (message, color) = match &state {
                UpdateState::Idle => (format!("N4TSUCLIP {CURRENT_VERSION}"), MUTED),
                UpdateState::Checking => ("Checking for a new version…".into(), MUTED),
                UpdateState::Current => {
                    (format!("N4TSUCLIP {CURRENT_VERSION} is the latest version"), GREEN)
                }
                UpdateState::Available(release) => {
                    (format!("Version {} is available", release.version), LAVENDER)
                }
                UpdateState::Downloading { version, size, total } => (
                    match (size * 100).checked_div(*total) {
                        Some(percent) => format!("Downloading version {version} · {percent}%"),
                        None => format!("Downloading version {version} · {}", format_bytes(*size as usize)),
                    },
                    LAVENDER,
                ),
                UpdateState::Ready { release, .. } => {
                    (format!("Version {} is ready to install", release.version), LAVENDER)
                }
                UpdateState::Failed(error) => (error.clone(), AMBER),
            };
            ui.label(theme::text(message, 13.0, color));
            setting(
                ui,
                "Update automatically",
                "Check GitHub for new releases while the N4TSUCLIP window is open or the app runs in the system tray.",
                &mut settings.auto_update,
            );
            match &state {
                UpdateState::Ready { .. } => {
                    install = theme::action(ui, "Restart and update", true).clicked();
                }
                UpdateState::Available(_) => {
                    if theme::action(ui, "Open the download page", true).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(RELEASES_PAGE));
                    }
                }
                UpdateState::Checking | UpdateState::Downloading { .. } => {}
                _ => check = theme::action(ui, "Check for updates", false).clicked(),
            }
        });
        if check {
            updater.check();
        }
        if settings != self.view.settings {
            self.update_settings(ui.ctx(), settings);
        }
        if install {
            self.install_update(ui.ctx(), false);
        }
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        self.window_state = WindowState::InTray;
        // A minimized Windows viewport skips GPU presentation while hidden.
        #[cfg(target_os = "windows")]
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn process_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.changed.try_recv() {
            match event {
                DesktopEvent::Feedback(message, error) => {
                    self.conversations.dirty = true;
                    self.toast(message, error);
                    self.refresh_at = Instant::now();
                    self.lan.wake_outbox();
                }
                DesktopEvent::Open | DesktopEvent::Quit | DesktopEvent::ToggleSync
                    if self.file_picker.is_some() => {}
                DesktopEvent::Open | DesktopEvent::Quit => {
                    self.window_state = WindowState::Open;
                    self.refresh_at = Instant::now();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    if matches!(event, DesktopEvent::Quit) {
                        self.dialog = Some(Dialog::Quit);
                    }
                }
                DesktopEvent::PauseSync(minutes) => self.pause_sync(minutes),
                DesktopEvent::SyncResumed => {
                    if let Some(tray) = &self.tray {
                        tray.update_sync(true);
                    }
                    self.refresh_at = Instant::now();
                    self.lan.wake_outbox();
                    self.toast("Clipboard sync resumed", false);
                }
                DesktopEvent::Panel(request) => self.panel.toggle(ctx, request),
                DesktopEvent::SettingsChanged => self.refresh_at = Instant::now(),
                DesktopEvent::Captured => {
                    self.panel.refresh();
                    self.refresh_at = Instant::now();
                }
                #[cfg(target_os = "linux")]
                DesktopEvent::PastePermission(result) => match result {
                    Ok(()) => self.toast("Choices from the panel paste by themselves now", false),
                    Err(_) => {
                        self.update_settings(
                            ctx,
                            Settings {
                                auto_paste: Some(false),
                                ..self.view.settings
                            },
                        );
                        self.toast("Pasting was not allowed. Use Ctrl+V after choosing.", true);
                    }
                },
                DesktopEvent::ToggleSync => self.toggle_sync(ctx),
                DesktopEvent::Lan(event) => self.handle_lan_event(event),
                DesktopEvent::Online(result) => self.finish_online(result),
                DesktopEvent::DraftImage { peer, image } => {
                    self.conversations.finish_paste(peer, image);
                }
                DesktopEvent::DraftFile {
                    peer,
                    file,
                    texture,
                } => {
                    self.conversations.stage_file(peer, file, texture);
                }
                DesktopEvent::Thumbnail(row, texture) => {
                    self.conversations.finish_thumbnail(row, texture);
                }
                DesktopEvent::BackupFinished(result) => {
                    self.conversations.backing_up = false;
                    match result {
                        Ok(Some(path)) => {
                            self.toast(format!("Backup saved to {}", path.display()), false)
                        }
                        Ok(None) => {}
                        Err(error) => self.toast(format!("{error:#}"), true),
                    }
                }
                DesktopEvent::TextPreview { row, result } => {
                    if let Some(Dialog::AttachmentText {
                        row: opening, text, ..
                    }) = &mut self.dialog
                        && *opening == row
                    {
                        *text = Some(result.map_err(|error| format!("{error:#}")));
                    }
                }
                DesktopEvent::Document { row, result } => {
                    self.conversations
                        .finish_document(row, result.map_err(|error| format!("{error:#}")));
                }
                #[cfg(target_os = "windows")]
                DesktopEvent::NetworkProfiles(value) => self.network_profiles = value,
            }
        }
    }

    fn handle_lan_event(&mut self, event: Event) {
        match event {
            Event::PairRequested => {
                if self.dialog.is_none() {
                    self.online.selected = false;
                    self.dialog = Some(Dialog::Pair);
                }
            }
            Event::Paired(name) => {
                self.pair_started = None;
                if matches!(self.dialog, Some(Dialog::Pair)) && self.lan.pair_requests().len() <= 1
                {
                    self.dialog = None;
                }
                self.toast(format!("Paired with {name}"), false);
                self.lan.wake_outbox();
            }
            Event::PairFailed(error) | Event::ServiceError(error) => {
                self.pair_started = None;
                self.toast(error, true);
            }
            Event::Incoming { name, kind, .. } => {
                self.conversations.dirty = true;
                self.toast(format!("{} received from {name}", kind.label()), false);
            }
            Event::Delivered | Event::ConversationChanged => self.conversations.dirty = true,
            Event::Applied => {}
        }
        self.panel.refresh();
        self.refresh_at = Instant::now();
    }

    fn refresh(&mut self) {
        if Instant::now() < self.refresh_at {
            return;
        }
        match View::load(&self.store, &self.lan) {
            Ok(view) => {
                if !view
                    .peers
                    .iter()
                    .any(|peer| Some(peer.device.id) == self.recipient)
                {
                    self.recipient = view.peers.first().map(|peer| peer.device.id);
                }
                if let HistorySource::Peer(id) = self.history_source
                    && !view.peers.iter().any(|peer| peer.device.id == id)
                {
                    self.history_source = HistorySource::All;
                }
                self.view = view;
            }
            Err(error) => self.toast(error.to_string(), true),
        }
        if self.page == Page::Conversations {
            self.conversations.refresh(&self.store, &self.view.peers);
        }
        self.refresh_at = Instant::now() + Duration::from_millis(720);
    }

    fn navigation(&mut self, ui: &mut Ui, rail: Rect) {
        let paint = ui.painter();
        let logo =
            Rect::from_center_size(pos2(rail.center().x, rail.top() + 39.0), vec2(35.0, 35.0));
        paint.rect_filled(logo, 10, ACCENT);
        theme::draw_icon(paint, logo.center(), 23.0, Icon::Clip, INK);
        paint.hline(
            (rail.left() + 13.0)..=(rail.right() - 13.0),
            rail.top() + 73.0,
            Stroke::new(1.0_f32, LINE),
        );

        let nav = [
            (Page::Overview, Icon::Home, "Dashboard"),
            (Page::History, Icon::History, "Clipboard history"),
            (Page::Conversations, Icon::Message, "Conversations"),
            (Page::Devices, Icon::Devices, "Devices"),
            (Page::Diagnostics, Icon::Wifi, "LAN diagnostics"),
            (Page::Settings, Icon::Settings, "Settings"),
        ];
        for (index, (page, icon, label)) in nav.into_iter().enumerate() {
            let at = pos2(rail.center().x, rail.top() + 112.0 + index as f32 * 54.0);
            let rect = Rect::from_center_size(at, vec2(42.0, 42.0));
            let mut item = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(label));
            if theme::icon_button(&mut item, icon, label, 42.0, self.page == page).clicked() {
                self.open_from_ui(page, ui.ctx());
            }
        }
        let indicator = theme::animate_position(
            ui,
            ui.id().with("workspace-indicator"),
            self.page as usize as f32,
            0.22,
        );
        ui.painter().rect_filled(
            Rect::from_center_size(
                pos2(rail.left() + 2.0, rail.top() + 112.0 + indicator * 54.0),
                vec2(3.0, 28.0),
            ),
            2,
            LAVENDER,
        );
        let quit_rect = Rect::from_center_size(
            pos2(rail.center().x, rail.bottom() - 32.0),
            vec2(40.0, 40.0),
        );
        let account_rect =
            Rect::from_center_size(quit_rect.center() - vec2(0.0, 46.0), quit_rect.size());
        let mut account = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(account_rect)
                .id_salt("online-account"),
        );
        let label = if self.lan.online_status().account.is_some() {
            "Manage your Online account"
        } else {
            "Account Login"
        };
        if theme::icon_button(&mut account, Icon::Person, label, 40.0, false).clicked() {
            self.dialog = Some(Dialog::OnlineAccount);
        }
        let mut quit = ui.new_child(egui::UiBuilder::new().max_rect(quit_rect).id_salt("quit"));
        if theme::icon_button(&mut quit, Icon::Power, "Quit app", 40.0, false).clicked() {
            self.dialog = Some(Dialog::Quit);
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                if !theme::CUSTOM_TITLE_BAR {
                    ui.label(theme::strong(APP_NAME, 11.5, LAVENDER));
                }
                ui.label(theme::strong(self.page.label(), 29.0, INK));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let awaiting = self
                    .lan
                    .pair_requests()
                    .iter()
                    .any(|entry| entry.incoming && !entry.confirmed);
                if theme::action(
                    ui,
                    if awaiting {
                        "Review pairing"
                    } else {
                        "+  Pair device"
                    },
                    true,
                )
                .clicked()
                {
                    if awaiting {
                        self.online.selected = false;
                    }
                    self.dialog = Some(Dialog::Pair);
                }
                if let Some(release) = self.updater.as_ref().and_then(Updater::ready)
                    && theme::action(ui, &format!("Update to {}", release.version), false).clicked()
                {
                    self.dialog = Some(Dialog::Update(release));
                }
                ui.add_space(7.0);
                let connected = !self.view.lan.interfaces.is_empty();
                theme::status(
                    ui,
                    if connected {
                        "LAN ready"
                    } else {
                        "Local listener"
                    },
                    if connected { GREEN } else { AMBER },
                );
            });
        });
    }

    fn overview(&mut self, ui: &mut Ui) {
        let mut side = dashboard::overview_columns(ui, |ui| self.overview_activity(ui));
        self.network_panel(&mut side);
    }

    fn overview_activity(&mut self, ui: &mut Ui) {
        if let Some(metric) = dashboard::metrics(ui, self.view.stats, self.view.peers.len()) {
            match metric {
                Metric::Clips => self.filtered(Filter::Clips),
                Metric::Sent => self.filtered(Filter::Delivered),
                Metric::Devices => self.open(Page::Devices),
                Metric::Queued => self.filtered(Filter::Queued),
            }
        }
        ui.add_space(9.0);
        dashboard::activity(ui, &self.view.entries, &mut self.window);
        ui.add_space(8.0);
        self.last_copy(ui);
        ui.horizontal(|ui| {
            theme::title(ui, "Recent activity");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::action(ui, "View history  →", false).clicked() {
                    self.open(Page::History);
                }
            });
        });
        let recent: Vec<_> = self.view.entries.iter().take(3).cloned().collect();
        if recent.is_empty() {
            theme::card(CARD, 12).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    item_icon(ui, Icon::History, LAVENDER);
                    ui.vertical(|ui| {
                        ui.label(theme::strong("Your clipboard history is empty", 14.0, INK));
                        ui.label(theme::text(
                            "Pair a device to exchange clipboard items and messages.",
                            12.5,
                            MUTED,
                        ));
                    });
                });
            });
        } else {
            for entry in recent {
                self.history_row(ui, &entry, true);
            }
        }
        ui.add_space(8.0);
        ui.add_enabled_ui(!self.conversations.backing_up, |ui| self.composer(ui));
    }

    /// Shows on which clipboards the latest copy arrived.
    fn last_copy(&self, ui: &mut Ui) {
        let Some(copy) = &self.view.last_copy else {
            return;
        };
        theme::card(CARD, 9).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(theme::strong("Last copy", 13.0, INK));
                ui.add(
                    egui::Label::new(theme::text(
                        format!("{} · {}", copy.preview, elapsed(copy.at)),
                        12.0,
                        MUTED,
                    ))
                    .truncate(),
                );
            });
            ui.spacing_mut().interact_size.y = 18.0;
            ui.horizontal_wrapped(|ui| {
                for device in &copy.devices {
                    let (state, color) = if device.applied {
                        ("on its clipboard", GREEN)
                    } else if device.delivered {
                        ("received", LAVENDER)
                    } else {
                        ("waiting", AMBER)
                    };
                    theme::status(ui, &format!("{} · {state}", device.name), color);
                    ui.add_space(6.0);
                }
            });
        });
        ui.add_space(8.0);
    }

    fn network_panel(&mut self, ui: &mut Ui) {
        let compact = ui.available_height() < 580.0;
        let padding = if compact { 10 } else { 13 };
        theme::card(Color32::from_rgb(36, 42, 81), padding).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::title(ui, "Local network");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::icon_button(ui, Icon::Wifi, "Network diagnostics", 25.0, false)
                        .clicked()
                    {
                        self.open_from_ui(Page::Diagnostics, ui.ctx());
                    }
                });
            });
            let reachable = self
                .view
                .peers
                .iter()
                .filter(|peer| {
                    self.lan
                        .presence(peer.device.id)
                        .is_some_and(|presence| presence.reachable)
                })
                .count();
            if !compact {
                dashboard::network_map(ui, &self.view.lan, reachable);
            }
            dashboard::network_reachability(ui, reachable);
            ui.add_space(2.0);
            let endpoint = self.endpoint();
            if network_row(
                ui,
                Icon::Devices,
                &self.view.device.name,
                &endpoint,
                Icon::Copy,
                "Copy this device address",
            ) {
                self.clipboard_job(Job::CopyText(endpoint));
            }
            let nearby = self.nearby_unpaired();
            let label = format!("{nearby} available to pair");
            if network_row(
                ui,
                Icon::Search,
                "Nearby devices",
                &label,
                Icon::Arrow,
                "Find a device to pair",
            ) {
                self.dialog = Some(Dialog::Pair);
            }
            ui.add_space(5.0);
            theme::card(CARD, 9).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let text_width = ui.available_width() - 37.0 - ui.spacing().item_spacing.x;
                    ui.vertical(|ui| {
                        ui.set_max_width(text_width);
                        ui.label(theme::strong("Clipboard sync", 13.0, INK));
                        ui.label(theme::text(
                            if self.view.settings.sync && self.view.settings.share_all {
                                "Sharing with all paired devices".into()
                            } else if self.view.settings.sync {
                                "Monitoring enabled".into()
                            } else {
                                pause_label(self.view.settings.paused_until)
                            },
                            12.0,
                            if self.view.settings.sync {
                                GREEN
                            } else {
                                MUTED
                            },
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut syncing = self.view.settings.sync;
                        if theme::switch(ui, &mut syncing, "Automatic clipboard sync").changed() {
                            self.toggle_sync(ui.ctx());
                        }
                        if self.view.settings.sync {
                            let pause = theme::icon_button(
                                ui,
                                Icon::History,
                                "Pause for a while",
                                25.0,
                                false,
                            );
                            egui::Popup::menu(&pause).show(|ui| {
                                for (label, minutes) in
                                    [("Pause for 15 minutes", 15), ("Pause for 1 hour", 60)]
                                {
                                    if ui.button(label).clicked() {
                                        self.pause_sync(minutes);
                                    }
                                }
                            });
                        }
                    });
                });
            });
            ui.add_space(4.0);
            dashboard::lockup(ui, "Encrypted transfers · LAN and VPN");
        });
        ui.add_space(6.0);
        if !self.view.peers.is_empty() {
            theme::card(PANEL, padding).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    theme::title(ui, "Paired devices");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Arrow, "Manage paired devices", 25.0, false)
                            .clicked()
                        {
                            self.open(Page::Devices);
                        }
                    });
                });
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                for peer in self.view.peers.iter().take(3) {
                    if ui.available_height() < 24.0 {
                        break;
                    }
                    let online = self
                        .lan
                        .presence(peer.device.id)
                        .is_some_and(|presence| presence.reachable);
                    theme::status(ui, &peer.device.name, if online { GREEN } else { QUIET });
                }
            });
        }
    }

    fn endpoint(&self) -> String {
        let address = self
            .view
            .lan
            .interfaces
            .iter()
            .find(|interface| interface.address.is_ipv4() || self.view.lan.ipv6)
            .map(|interface| interface.address)
            .unwrap_or_else(|| Ipv4Addr::LOCALHOST.into());
        SocketAddr::new(address, self.lan.port()).to_string()
    }

    fn nearby_unpaired(&self) -> usize {
        self.view
            .lan
            .nearby
            .iter()
            .filter(|found| {
                !self
                    .view
                    .peers
                    .iter()
                    .any(|peer| peer.device.id == found.device.id)
            })
            .count()
    }

    fn composer(&mut self, ui: &mut Ui) {
        theme::card(PANEL, 12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(theme::strong("Send over LAN", 14.0, INK));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.recipient_picker(ui);
                });
            });
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 91.0).max(100.0);
                let input = ui.add_sized(
                    [width, 34.0],
                    theme::field(&mut self.message, "Write a message…").char_limit(262_144),
                );
                let ready = self.recipient.is_some() && !self.message.trim().is_empty();
                let send = ui
                    .add_enabled_ui(ready, |ui| theme::action(ui, "Send  →", true))
                    .inner;
                let enter = ui.is_enabled()
                    && input.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if (send.clicked() || (enter && ready))
                    && let Some(peer) = self.recipient
                {
                    let result = Item::text(Kind::Message, self.message.clone())
                        .and_then(|item| self.store.queue(peer, &item));
                    if result.is_ok() {
                        self.message.clear();
                        self.lan.wake_outbox();
                    }
                    self.report(result.map(|_| ()), "Message queued");
                }
            });
            ui.horizontal(|ui| {
                ui.add_enabled_ui(self.recipient.is_some(), |ui| {
                    if theme::action(ui, "Share clipboard", false).clicked()
                        && let Some(peer) = self.recipient
                    {
                        self.clipboard_job(Job::Share(peer));
                    }
                    if theme::action(ui, "Choose PNG…", false).clicked()
                        && let Some(peer) = self.recipient
                    {
                        self.choose_png(ui.ctx(), peer);
                    }
                });
                if self.recipient.is_none() {
                    ui.label(theme::text("Pair a device to send", 12.0, QUIET));
                }
            });
        });
    }

    fn recipient_picker(&mut self, ui: &mut Ui) {
        let label = self
            .view
            .peers
            .iter()
            .find(|peer| self.recipient == Some(peer.device.id))
            .map_or("Select device".into(), |peer| {
                format!("To  {}", shorten(&peer.device.name, 23))
            });
        ui.add_enabled_ui(!self.view.peers.is_empty(), |ui| {
            egui::ComboBox::from_id_salt("recipient")
                .selected_text(theme::text(label, 12.5, INK))
                .width(140.0)
                .show_ui(ui, |ui| {
                    for peer in &self.view.peers {
                        let id = Some(peer.device.id);
                        if ui
                            .add(theme::button(&peer.device.name).selected(self.recipient == id))
                            .clicked()
                        {
                            self.recipient = id;
                            ui.close();
                        }
                    }
                });
        });
    }

    fn choose_png(&mut self, ctx: &egui::Context, peer: Uuid) {
        let dialog = self.file_dialog.clone().add_filter("PNG image", &["png"]);
        let events = self.ui_events.clone();
        let repaint = ctx.clone();
        let store = Arc::clone(&self.store);
        self.select_path(ctx, dialog, rfd::FileDialog::pick_file, move |path| {
            let Some(path) = path else { return };
            let result = (|| {
                let mut data = Vec::new();
                File::open(path)?
                    .take(MAX_IMAGE_BYTES as u64 + 1)
                    .read_to_end(&mut data)?;
                ensure!(data.len() <= MAX_IMAGE_BYTES, "PNG exceeds 20 MiB");
                store.queue(peer, &Item::png(data)?)?;
                Ok::<_, anyhow::Error>(())
            })();
            desktop::signal(
                &events,
                &repaint,
                match result {
                    Ok(()) => DesktopEvent::Feedback("Image queued".into(), false),
                    Err(error) => DesktopEvent::Feedback(error.to_string(), true),
                },
            );
        });
    }

    fn select_path(
        &mut self,
        ctx: &egui::Context,
        dialog: rfd::FileDialog,
        select: fn(rfd::FileDialog) -> Option<PathBuf>,
        finished: impl FnOnce(Option<PathBuf>) + Send + 'static,
    ) -> bool {
        if self.file_picker.is_some() {
            return false;
        }
        match desktop::start_file_picker(ctx, dialog, select, finished) {
            Ok(closed) => {
                self.file_picker = Some(closed);
                egui::Popup::close_all(ctx);
                ctx.memory_mut(|memory| {
                    if let Some(id) = memory.focused() {
                        memory.surrender_focus(id);
                    }
                });
                true
            }
            Err(error) => {
                self.toast(error.to_string(), true);
                false
            }
        }
    }

    fn history_page(&mut self, ui: &mut Ui) {
        let mut reset_scroll = false;
        ui.horizontal_wrapped(|ui| {
            for filter in [
                Filter::All,
                Filter::Clips,
                Filter::Text,
                Filter::Image,
                Filter::Message,
                Filter::Delivered,
                Filter::Queued,
            ] {
                if ui
                    .add_sized(
                        [91.0, 31.0],
                        theme::button(filter.label()).selected(self.filter == filter),
                    )
                    .clicked()
                    && self.filter != filter
                {
                    reset_scroll = true;
                    self.filter = filter;
                    if matches!(filter, Filter::Message | Filter::Delivered | Filter::Queued) {
                        self.history_source = HistorySource::All;
                    }
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            reset_scroll |= ui
                .add_sized(
                    [(ui.available_width() * 0.42).min(350.0), 32.0],
                    theme::field(&mut self.query, "Search clipboard history…").char_limit(128),
                )
                .changed();
            let source = match self.history_source {
                HistorySource::All => "All sources",
                HistorySource::Local => "This device",
                HistorySource::Peer(id) => self
                    .view
                    .peers
                    .iter()
                    .find(|peer| peer.device.id == id)
                    .map_or("All sources", |peer| peer.device.name.as_str()),
            };
            let mut chosen = self.history_source;
            egui::ComboBox::from_id_salt("clipboard-source")
                .selected_text(shorten(source, 22))
                .show_ui(ui, |ui| {
                    let sources = [
                        (HistorySource::All, "All sources"),
                        (HistorySource::Local, "This device"),
                    ]
                    .into_iter()
                    .chain(self.view.peers.iter().map(|peer| {
                        (
                            HistorySource::Peer(peer.device.id),
                            peer.device.name.as_str(),
                        )
                    }));
                    for (source, label) in sources {
                        if ui
                            .add(theme::button(label).selected(chosen == source))
                            .clicked()
                        {
                            chosen = source;
                            ui.close();
                        }
                    }
                });
            if chosen != self.history_source {
                reset_scroll = true;
                self.history_source = chosen;
                if chosen != HistorySource::All
                    && !matches!(self.filter, Filter::Text | Filter::Image)
                {
                    self.filter = Filter::Clips;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::action(ui, "Retry outbox", false).clicked() {
                    let result = self.store.retry_queued();
                    self.lan.wake_outbox();
                    self.report(result, "Queued transfers will retry");
                }
            });
        });
        ui.add_space(7.0);
        let query = self.query.trim().to_lowercase();
        let entries: Vec<_> = self
            .view
            .entries
            .iter()
            .filter(|entry| {
                self.filter.matches(entry)
                    && self.history_source.matches(entry)
                    && (query.is_empty()
                        || entry.preview.to_lowercase().contains(&query)
                        || entry.peer_name.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();
        let mut history = theme::vertical_scroll()
            .id_salt("clipboard-results")
            .auto_shrink([false, false]);
        if reset_scroll {
            history = history.vertical_scroll_offset(0.0);
        }
        history.show(ui, |ui| {
            if entries.is_empty() {
                empty(
                    ui,
                    Icon::History,
                    "No matching items",
                    "Clipboard items shared by your devices appear here.",
                );
            }
            for entry in entries {
                self.history_row(ui, &entry, false);
            }
        });
    }

    fn history_row(&mut self, ui: &mut Ui, entry: &HistoryEntry, compact: bool) {
        let fill = if compact { CARD } else { PANEL };
        ui.push_id(entry.row, |ui| {
            theme::card(fill, if compact { 7 } else { 10 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let accent = match entry.kind {
                        Kind::Text => LAVENDER,
                        Kind::Image => GREEN,
                        Kind::Message | Kind::Chat => AMBER,
                        Kind::File => LAVENDER,
                    };
                    item_icon(ui, kind_icon(entry.kind), accent);
                    let available = ui.available_width();
                    let reserved = 28.0
                        + 77.0
                        + 73.0
                        + if compact { 0.0 } else { 28.0 + 58.0 }
                        + ui.spacing().item_spacing.x * if compact { 3.0 } else { 5.0 };
                    ui.vertical(|ui| {
                        ui.set_width((available - reserved).max(80.0));
                        ui.add(
                            egui::Label::new(theme::strong(&entry.preview, 13.5, INK)).truncate(),
                        );
                        let subtitle = activity_label(entry);
                        ui.add(egui::Label::new(theme::text(subtitle, 11.5, MUTED)).truncate());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Copy, "Copy item", 28.0, false).clicked() {
                            self.clipboard_job(Job::CopyItem(entry.row));
                        }
                        if ui
                            .add_sized([77.0, 30.0], theme::button("Preview"))
                            .clicked()
                        {
                            self.show_item(ui.ctx(), entry);
                        }
                        if !compact {
                            if entry.state == TransferState::Queued {
                                if theme::icon_button(
                                    ui,
                                    Icon::Close,
                                    "Cancel queued transfer",
                                    28.0,
                                    false,
                                )
                                .clicked()
                                {
                                    self.cancel_transfer(entry.row);
                                }
                            } else {
                                ui.allocate_space(vec2(28.0, 28.0));
                            }
                            ui.add_sized(
                                [58.0, 20.0],
                                egui::Label::new(theme::text(
                                    format_bytes(entry.size),
                                    11.5,
                                    QUIET,
                                ))
                                .truncate(),
                            );
                        }
                        let (label, color) = match entry.state {
                            TransferState::Queued => ("Queued".into(), AMBER),
                            TransferState::Cancelled => ("Cancelled".into(), QUIET),
                            _ => (elapsed(entry.at), MUTED),
                        };
                        let response = ui.add_sized(
                            [73.0, 20.0],
                            egui::Label::new(theme::text(label, 11.5, color)).truncate(),
                        );
                        if let Some(error) = &entry.last_error {
                            response.on_hover_text(error);
                        }
                    });
                });
            });
        });
    }

    fn show_item(&mut self, ctx: &egui::Context, entry: &HistoryEntry) {
        let result = self.store.item(entry.row).and_then(|item| {
            if item.kind() == Kind::Image {
                Ok(Preview::Image(image_texture(
                    ctx,
                    format!("clipboard-{}", entry.row),
                    decode_png(item.data())?,
                )))
            } else {
                Ok(Preview::Text(shorten(
                    std::str::from_utf8(item.data())?,
                    32_000,
                )))
            }
        });
        match result {
            Ok(body) => {
                self.dialog = Some(Dialog::Preview {
                    entry: entry.clone(),
                    body,
                })
            }
            Err(error) => self.toast(error.to_string(), true),
        }
    }

    fn devices_page(&mut self, ui: &mut Ui) {
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                item_icon(ui, Icon::Devices, LAVENDER);
                ui.vertical(|ui| {
                    ui.label(theme::strong(&self.view.device.name, 16.0, INK));
                    ui.label(theme::text(
                        format!("This device · {}", self.endpoint()),
                        12.5,
                        MUTED,
                    ));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::action(ui, "Copy address", false).clicked() {
                        self.clipboard_job(Job::CopyText(self.endpoint()));
                    }
                });
            });
        });
        ui.add_space(9.0);
        theme::title(ui, "Paired devices");
        let peers = self.view.peers.clone();
        if peers.is_empty() {
            empty(
                ui,
                Icon::Devices,
                "No paired devices",
                "Use Pair device to connect by LAN or exchange Online invites.",
            );
        }
        for peer in peers {
            ui.push_id(peer.device.id, |ui| self.peer_card(ui, &peer));
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            theme::title(ui, "Nearby");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::action(ui, "Search subnet", false).clicked() {
                    self.report(
                        self.lan.scan_subnet(),
                        "Searching this subnet for N4TSUCLIP",
                    );
                }
            });
        });
        self.nearby_list(ui);
    }

    fn peer_card(&mut self, ui: &mut Ui, peer: &Peer) {
        let presence = self.lan.presence(peer.device.id);
        let reachable = presence.as_ref().is_some_and(|state| state.reachable);
        let route = if peer.is_online_peer() {
            "Online relay".to_owned()
        } else {
            presence
                .as_ref()
                .map_or(peer.address, |state| state.address)
                .to_string()
        };
        theme::card(CARD, 13).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                item_icon(ui, Icon::Devices, LAVENDER);
                ui.vertical(|ui| {
                    ui.label(theme::strong(&peer.device.name, 15.0, INK));
                    ui.label(theme::text(
                        format!("{} · {route}", platform(&peer.device.platform)),
                        12.0,
                        MUTED,
                    ));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::action(ui, "Remove", false).clicked() {
                        self.dialog = Some(Dialog::Remove(peer.clone()));
                    }
                    if !peer.is_online_peer() {
                        ui.add_space(8.0);
                        theme::status(
                            ui,
                            if reachable { "Reachable" } else { "Offline" },
                            if reachable { GREEN } else { QUIET },
                        );
                    }
                });
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                let mut send = peer.send_copies;
                let mut apply = peer.apply_copies;
                if self.view.settings.share_all && self.view.settings.sync {
                    ui.label(theme::text(
                        "Sharing new copies with all paired devices",
                        12.0,
                        LAVENDER,
                    ));
                } else {
                    ui.checkbox(&mut send, "Send my new copies");
                }
                ui.checkbox(&mut apply, "Apply received copies");
                if theme::action(ui, "Clipboard history", false).clicked() {
                    self.filtered(Filter::Clips);
                    self.history_source = HistorySource::Peer(peer.device.id);
                }
                if send != peer.send_copies || apply != peer.apply_copies {
                    self.report(
                        self.store.set_peer_sync(peer.device.id, send, apply),
                        "Device sync settings saved",
                    );
                    self.lan.wake_outbox();
                }
            });
            if self.view.settings.share_all || peer.send_copies || peer.apply_copies {
                ui.horizontal_wrapped(|ui| {
                    let mut clips = peer.clips;
                    ui.label(theme::text("Copies include", 12.0, MUTED));
                    ui.checkbox(&mut clips.text, "Text");
                    ui.checkbox(&mut clips.images, "Images");
                    ui.checkbox(&mut clips.files, "Files");
                    if clips != peer.clips {
                        self.report(
                            self.store.set_peer_clips(peer.device.id, clips),
                            "Device sync settings saved",
                        );
                        self.refresh_at = Instant::now();
                        self.lan.wake_outbox();
                    }
                });
            }
            if let Some(error) = presence.and_then(|state| state.last_error) {
                ui.label(theme::text(error, 11.5, QUIET));
            }
        });
    }

    fn nearby_list(&mut self, ui: &mut Ui) {
        let candidates: Vec<_> = self
            .view
            .lan
            .nearby
            .iter()
            .filter(|found| {
                !self
                    .view
                    .peers
                    .iter()
                    .any(|peer| peer.device.id == found.device.id)
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            ui.label(theme::text(
                "No unpaired devices discovered yet. You can enter an address directly.",
                13.0,
                MUTED,
            ));
        }
        for found in candidates.into_iter().take(30) {
            ui.push_id(found.device.id, |ui| {
                theme::card(CARD, 8).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        item_icon(ui, Icon::Devices, LAVENDER);
                        let width = ui.available_width() - 103.0;
                        ui.vertical(|ui| {
                            ui.set_max_width(width);
                            ui.add(
                                egui::Label::new(theme::strong(&found.device.name, 13.5, INK))
                                    .truncate(),
                            );
                            let methods = found
                                .methods
                                .iter()
                                .map(|method| method.label())
                                .collect::<Vec<_>>()
                                .join(" / ");
                            let address = found
                                .addresses
                                .first()
                                .map(ToString::to_string)
                                .unwrap_or_default();
                            ui.add(
                                egui::Label::new(theme::text(
                                    format!("{methods} · {address}"),
                                    11.5,
                                    MUTED,
                                ))
                                .truncate(),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::action(ui, "Pair", false).clicked() {
                                self.dialog = Some(Dialog::Pair);
                                self.pair_with(found.addresses, Some(found.device.id));
                            }
                        });
                    });
                });
            });
        }
    }

    fn diagnostics(&mut self, ui: &mut Ui) {
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "Test a direct connection");
            ui.label(theme::text(
                "Enter the other device’s IP address or hostname to test its encrypted connection.",
                13.0,
                MUTED,
            ));
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 175.0).min(420.0);
                let input = ui.add_sized(
                    [width, 35.0],
                    theme::field(&mut self.test_address, "IP address or hostname").char_limit(260),
                );
                let clicked = theme::action(ui, "Test connection", true).clicked();
                if clicked
                    || (input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                {
                    let result = parse_endpoint(&self.test_address)
                        .map(|endpoint| self.lan.test_connection(endpoint));
                    self.report(result, "Testing encrypted connection…");
                }
            });
        });
        ui.add_space(9.0);
        theme::title(ui, "Discovery");
        theme::card(CARD, 13).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::text(
                format!(
                    "TCP port {} · {}",
                    self.lan.port(),
                    if self.view.lan.ipv6 {
                        "IPv4 and IPv6"
                    } else {
                        "IPv4"
                    },
                ),
                13.0,
                INK,
            ));
            ui.label(theme::text(
                format!("mDNS   {}", self.view.lan.mdns),
                13.0,
                MUTED,
            ));
            ui.label(theme::text(
                format!("UDP broadcast   {}", self.view.lan.broadcast),
                13.0,
                MUTED,
            ));
            ui.label(theme::text(
                format!("Nearby devices   {}", self.view.lan.nearby.len()),
                13.0,
                MUTED,
            ));
            ui.horizontal_wrapped(|ui| {
                if theme::action(ui, "Search subnet", false).clicked() {
                    self.report(
                        self.lan.scan_subnet(),
                        "Searching this subnet for N4TSUCLIP",
                    );
                }
                ui.label(theme::text(&self.view.lan.scan, 12.0, MUTED));
            });
        });
        ui.add_space(8.0);
        theme::title(ui, "Network adapters");
        #[cfg(target_os = "windows")]
        ui.label(theme::text(
            format!("Windows network profiles   {}", self.network_profiles),
            13.0,
            if self.network_profiles.contains("Public") {
                AMBER
            } else {
                MUTED
            },
        ));
        self.adapter_addresses(ui);
        ui.add_space(9.0);
        const CHECKS_PER_PAGE: usize = 10;
        let pages = self.view.lan.checks.len().div_ceil(CHECKS_PER_PAGE);
        self.check_page = self.check_page.min(pages.saturating_sub(1));
        ui.horizontal_wrapped(|ui| {
            theme::title(ui, "Connection checks");
            if pages > 1 {
                for page in 0..pages {
                    if ui
                        .add(
                            theme::button(&(page + 1).to_string())
                                .selected(page == self.check_page),
                        )
                        .on_hover_text(format!("Connection checks page {}", page + 1))
                        .clicked()
                    {
                        self.check_page = page;
                    }
                }
            }
        });
        if self.view.lan.checks.is_empty() {
            ui.label(theme::text(
                "Pairing and direct test results will appear here.",
                13.0,
                MUTED,
            ));
        }
        for check in self
            .view
            .lan
            .checks
            .iter()
            .skip(self.check_page * CHECKS_PER_PAGE)
            .take(CHECKS_PER_PAGE)
        {
            theme::card(PANEL, 9).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    let width = (ui.available_width() - 190.0).max(100.0);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.label(theme::strong(
                            &check.target,
                            13.0,
                            if check.success { GREEN } else { RED },
                        ));
                        ui.label(theme::text(&check.message, 12.5, MUTED));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        ui.label(theme::text(check_timestamp(check.at), 11.5, MUTED).monospace());
                    });
                });
            });
        }
        ui.add_space(9.0);
        theme::title(ui, "If a device is missing");
        ui.label(theme::text(
            format!("For Tailscale or another VPN, try the other device’s VPN IP or hostname. For local discovery, check UDP port {} and guest Wi-Fi isolation. Direct pairing uses TCP on the listening port.", self.lan.port()), 13.0, MUTED,
        ));
        #[cfg(target_os = "windows")]
        ui.label(theme::text("On Windows, use the Private network profile for a LAN you trust and allow N4TSUCLIP through Windows Defender Firewall.", 13.0, MUTED));
        #[cfg(target_os = "macos")]
        ui.label(theme::text(
            "On macOS, allow local network access for N4TSUCLIP in Privacy & Security.",
            13.0,
            MUTED,
        ));
    }

    fn adapter_addresses(&mut self, ui: &mut Ui) {
        let mut copy = None;
        let mut any = false;
        for interface in self
            .view
            .lan
            .interfaces
            .iter()
            .filter(|item| item.address.is_ipv4() || self.view.lan.ipv6)
        {
            any = true;
            let address = SocketAddr::new(interface.address, self.lan.port());
            ui.push_id((&interface.name, address), |ui| {
                theme::card(PANEL, 7).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(theme::strong(&interface.name, 12.5, INK));
                        ui.label(theme::text(address.to_string(), 12.5, MUTED));
                        if interface.virtual_adapter {
                            ui.label(theme::text("VPN / virtual", 11.0, QUIET));
                        }
                        if theme::action(ui, "Copy address", false).clicked() {
                            copy = Some(address.to_string());
                        }
                    });
                });
            });
        }
        if !any {
            ui.label(theme::text(
                "No active network addresses found.",
                12.5,
                MUTED,
            ));
        }
        if let Some(address) = copy {
            self.clipboard_job(Job::CopyText(address));
        }
    }

    fn settings_page(&mut self, ui: &mut Ui) {
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                theme::title(ui, "Online account");
                let status = self.lan.online_status();
                if let Some(email) = &status.email {
                    ui.label(theme::text(email, 13.0, MUTED));
                }
                if theme::action(
                    ui,
                    if status.account.is_some() {
                        "Manage account"
                    } else {
                        "Sign in or create account"
                    },
                    false,
                )
                .clicked()
                {
                    self.dialog = Some(Dialog::OnlineAccount);
                }
            });
        });
        ui.add_space(8.0);
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "This device");
            ui.horizontal(|ui| {
                ui.add_sized(
                    [ui.available_width().min(460.0) - 125.0, 34.0],
                    theme::field(&mut self.name, "Device name").char_limit(96),
                );
                if theme::action(ui, "Save name", false).clicked() {
                    self.report(self.store.rename(&self.name), "Device name saved");
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::text(
                    format!("Device ID   {}", self.view.device.id),
                    12.5,
                    MUTED,
                ));
                if theme::icon_button(ui, Icon::Copy, "Copy device ID", 27.0, false).clicked() {
                    self.clipboard_job(Job::CopyText(self.view.device.id.to_string()));
                }
            });
            if let Some(hint) = &self.system_hint {
                ui.label(theme::text(format!("System ID hint   {hint}"), 12.5, MUTED));
            }
            let mut settings = self.view.settings;
            if setting(
                ui,
                "Reduce motion",
                "Skip page transitions and pause GIF previews.",
                &mut settings.reduce_motion,
            ) {
                self.update_settings(ui.ctx(), settings);
            }
        });
        ui.add_space(8.0);
        theme::card(CARD, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "Clipboard and background");
            let mut settings = self.view.settings;
            setting(ui, "Automatic clipboard sync", "Monitor new copies and resume queued clipboard transfers.",
                &mut settings.sync);
            if setting(ui, "Share new copies with all paired devices", "Send every device what its card under Devices includes. Skips folders, several files at once, and ZIP files.", &mut settings.share_all)
                && settings.share_all
            {
                settings.sync = true;
            }
            setting(ui, "Desktop notifications", "Show pairing and received-item alerts.", &mut settings.notifications);
            ui.add_enabled_ui(self.tray.is_some(), |ui| {
                setting(ui, "Close to tray", "Keep LAN and clipboard monitoring active after closing the window.", &mut settings.close_to_tray);
            });
            if let Some(error) = &self.tray_issue {
                ui.label(theme::text("System tray unavailable", 12.0, AMBER)).on_hover_text(error);
            }
            if settings != self.view.settings {
                self.update_settings(ui.ctx(), settings);
            }
            let mut launch = self.autostart.unwrap_or_default();
            if setting(ui, "Start at login", "Open the background agent when you sign in.", &mut launch) {
                let result = desktop::auto_launch(&self.startup_args).and_then(|application| {
                    if launch { application.enable()?; } else { application.disable()?; }
                    Ok(())
                });
                if result.is_ok() { self.autostart = Some(launch); }
                self.report(result, "Login setting saved");
            }
            let clipboard = self.clipboard.status();
            ui.add_space(4.0);
            ui.label(theme::text(format!("Clipboard backend   {}", clipboard.backend), 12.0, LAVENDER));
            if let Some(error) = clipboard.issue {
                ui.label(theme::text(error, 12.0, AMBER));
            }
            #[cfg(target_os = "linux")]
            if clipboard.backend.starts_with("XWayland") {
                ui.label(theme::text("When GNOME restricts background clipboard access, focus this window before sharing. You can also paste a message or choose a PNG.", 12.5, MUTED));
            }
        });
        ui.add_space(8.0);
        self.quick_panel_card(ui);
        ui.add_space(8.0);
        theme::card(PANEL, 14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::title(ui, "Local history");
            ui.label(theme::text(
                "Saved items are stored in this device’s application data.",
                13.0,
                MUTED,
            ));
            if theme::action(ui, "Clear saved history", false).clicked() {
                self.dialog = Some(Dialog::Clear);
            }
            if theme::action(ui, "Delete received files and images", false).clicked() {
                match self.store.received_media_sources() {
                    Ok(sources) if sources.is_empty() => {
                        self.toast(
                            "No received files or images are saved on this device.",
                            false,
                        );
                    }
                    Ok(sources) => {
                        let selected = (sources.len() == 1).then(|| sources[0].0);
                        self.dialog = Some(Dialog::DeleteReceivedMedia { sources, selected });
                    }
                    Err(error) => self.toast(error.to_string(), true),
                }
            }
        });
        ui.add_space(8.0);
        self.updates_card(ui);
        ui.add_space(8.0);
        if theme::action(ui, "Font and emoji licenses", false).clicked() {
            self.dialog = Some(Dialog::FontLicense);
        }
    }

    fn pair_with(&mut self, addresses: Vec<SocketAddr>, device: Option<Uuid>) {
        self.report_pair_start(self.lan.pair(addresses, device));
    }

    fn report_pair_start(&mut self, result: Result<()>) {
        if result.is_ok() {
            self.pair_started = Some(Instant::now());
        }
        self.report(result, "");
    }

    fn pair_dialog(&mut self, ui: &mut Ui) -> bool {
        let close = dialog_heading(ui, "Connect a device");
        ui.horizontal(|ui| {
            if ui
                .add(theme::button("LAN").selected(!self.online.selected))
                .clicked()
            {
                self.online.selected = false;
            }
            if ui
                .add(theme::button("Online").selected(self.online.selected))
                .clicked()
            {
                self.online.selected = true;
            }
        });
        ui.separator();
        if self.online.selected {
            self.online_panel(ui, true);
            return close;
        }
        let requests = self.lan.pair_requests();
        if !requests.is_empty() {
            self.pair_started = None;
            let mut close_dialog = close;
            for request in requests {
                ui.push_id(request.id, |ui| {
                    theme::card(CARD, 13).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(theme::strong(&request.device.name, 17.0, INK));
                        ui.label(theme::text(
                            format!(
                                "{} · {}",
                                platform(&request.device.platform),
                                request.address
                            ),
                            12.0,
                            MUTED,
                        ));
                        ui.label(theme::text(
                            "Compare this code on both devices.",
                            13.0,
                            MUTED,
                        ));
                        ui.label(
                            egui::RichText::new(request.code)
                                .monospace()
                                .size(25.0)
                                .color(LAVENDER),
                        );
                        if request.confirmed {
                            ui.label(theme::text(
                                "Waiting for confirmation on the other device…",
                                13.0,
                                AMBER,
                            ));
                        } else {
                            ui.horizontal(|ui| {
                                if theme::action(ui, "Codes match", true).clicked() {
                                    self.report(self.lan.answer_pair(request.id, true), "");
                                }
                                if theme::action(ui, "Decline", false).clicked() {
                                    self.report(
                                        self.lan.answer_pair(request.id, false),
                                        "Pairing declined",
                                    );
                                    close_dialog = true;
                                }
                            });
                        }
                    });
                });
            }
            return close_dialog;
        }

        ui.label(theme::text(
            "Select a nearby device or enter its IP address. For Tailscale, use the other device’s VPN IP.",
            13.0,
            MUTED,
        ));
        if self
            .pair_started
            .is_some_and(|started| started.elapsed() < Duration::from_secs(7))
        {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::text(
                    "Opening encrypted pairing session…",
                    13.0,
                    LAVENDER,
                ));
            });
        }
        ui.horizontal(|ui| {
            let input = ui.add_sized(
                [ui.available_width() - 100.0, 34.0],
                theme::field(&mut self.pair_address, "IP address or IP:port").char_limit(260),
            );
            let clicked = theme::action(ui, "Connect", true).clicked();
            if clicked
                || (input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            {
                if let Ok(id) = self.pair_address.trim().parse::<Uuid>() {
                    if let Some(found) = self
                        .view
                        .lan
                        .nearby
                        .iter()
                        .find(|found| found.device.id == id)
                    {
                        self.pair_with(found.addresses.clone(), Some(id));
                    } else {
                        self.toast(
                            "This device ID is absent from discovery. Try its IP address.",
                            true,
                        );
                    }
                } else {
                    let result = parse_endpoint(&self.pair_address)
                        .and_then(|endpoint| self.lan.pair_endpoint(endpoint));
                    self.report_pair_start(result);
                }
            }
        });
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            theme::title(ui, "Nearby");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::action(ui, "Search subnet", false).clicked() {
                    self.report(
                        self.lan.scan_subnet(),
                        "Searching this subnet for N4TSUCLIP",
                    );
                }
            });
        });
        theme::vertical_scroll()
            .id_salt("pair-nearby")
            .max_height(145.0)
            .show(ui, |ui| self.nearby_list(ui));
        ui.add_space(4.0);
        theme::title(ui, "This device’s addresses");
        theme::vertical_scroll()
            .id_salt("pair-addresses")
            .max_height(140.0)
            .show(ui, |ui| self.adapter_addresses(ui));
        close
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let id = match &dialog {
            Dialog::Pair => "pair",
            Dialog::OnlineAccount => "online-account",
            Dialog::Quit => "quit",
            Dialog::Preview { .. } => "preview",
            Dialog::AttachmentImage { .. } => "attachment-image",
            Dialog::AttachmentText { .. } => "attachment-text",
            Dialog::FontLicense => "font-license",
            Dialog::Update(_) => "update",
            Dialog::Remove(_) => "remove",
            Dialog::Clear => "clear",
            Dialog::DeleteReceivedMedia { .. } => "delete-received-media",
        };
        let file_picker_open = self.file_picker.is_some();
        let response = egui::Modal::new(egui::Id::new(id)).frame(theme::card(PANEL, 19)).show(ctx, |ui| {
            if file_picker_open {
                ui.disable();
            }
            let width: f32 = match id {
                "preview" | "attachment-image" | "attachment-text" | "font-license" | "update" => 550.0,
                "online-account" => online::ACCOUNT_DIALOG_WIDTH,
                _ => 455.0,
            };
            ui.set_width(width.min(ctx.content_rect().width() - 52.0));
            match &mut dialog {
                Dialog::Pair => self.pair_dialog(ui),
                Dialog::OnlineAccount => {
                    let status = self.lan.online_status();
                    let title = if status.configured && status.account.is_none() {
                        self.online.form_title()
                    } else {
                        "Online account"
                    };
                    online::account_dialog(ui, title, |ui| self.online_panel(ui, false))
                }
                Dialog::Quit => {
                    let close = dialog_heading(ui, "Exit N4TSUCLIP?");
                    ui.label(theme::text("Quitting stops clipboard sync and message delivery on this device.", 13.0, MUTED));
                    let can_hide = self.tray.is_some();
                    ui.horizontal_wrapped(|ui| {
                        if close || theme::action(ui, "Cancel", false).clicked() {
                            return true;
                        }
                        if can_hide && theme::action(ui, "Minimize to tray", true).clicked() {
                            self.hide_to_tray(ctx);
                            return true;
                        }
                        if theme::action(ui, "Quit app", !can_hide).clicked() {
                            self.quit(ctx);
                            return true;
                        }
                        false
                    }).inner
                }
                Dialog::Preview { entry, body } => {
                    let close = dialog_heading(ui, entry.kind.label());
                    ui.label(theme::text(format!("{} · {} · {}", activity_label(entry), format_bytes(entry.size), elapsed(entry.at)), 12.5, MUTED));
                    if let Some(error) = &entry.last_error {
                        ui.label(theme::text(error, 12.5, AMBER));
                    }
                    ui.add_space(3.0);
                    theme::vertical_scroll().max_height(360.0).show(ui, |ui| match body {
                        Preview::Text(text) => { ui.label(egui::RichText::new(text.as_str()).monospace().size(13.0)); }
                        Preview::Image(texture) => draw_image_preview(ui, texture),
                    });
                    ui.add_space(6.0);
                    if theme::action(ui, "Copy item", true).clicked() {
                        self.clipboard_job(Job::CopyItem(entry.row));
                    }
                    close
                }
                Dialog::AttachmentImage { row, name, texture } => {
                    let close = dialog_heading(ui, "Image preview");
                    ui.add(egui::Label::new(theme::text(name.as_str(), 12.5, MUTED)).truncate());
                    ui.add_space(4.0);
                    draw_image_preview(ui, texture);
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if theme::action(ui, "Copy image", true).clicked() {
                            self.clipboard_job(Job::CopyAttachmentImage(*row));
                        }
                        if theme::action(ui, "Download", false).clicked() {
                            self.save_attachment(ui.ctx(), *row, name);
                        }
                    });
                    close
                }
                Dialog::AttachmentText { row, name, text, image, show_source } => {
                    let close = dialog_heading(ui, "File preview");
                    ui.add(egui::Label::new(theme::text(name.as_str(), 12.5, MUTED)).truncate());
                    let svg = is_svg(name);
                    if image.is_some() {
                        let label = if *show_source { "Show image" } else { "Show source" };
                        if theme::action(ui, label, false).clicked() {
                            *show_source = !*show_source;
                        }
                    } else if svg {
                        ui.label(theme::text("Image preview unavailable", 12.5, MUTED));
                    }
                    ui.separator();
                    let height = (ctx.content_rect().height() - 194.0).clamp(120.0, 460.0);
                    let image = image.as_ref().filter(|_| !*show_source);
                    if svg && image.is_none() && let Some(Ok(source)) = text {
                        conversations::svg::source_editor(ui, *row, source, height);
                    } else {
                        theme::vertical_scroll()
                            .id_salt(("file-preview", *row, *show_source))
                            .max_height(height)
                            .show(ui, |ui| match (image, text) {
                                (Some(image), _) => draw_image_preview(ui, image),
                                (_, Some(Ok(text))) => {
                                    ui.label(egui::RichText::new(text.as_str()).monospace().size(13.0));
                                }
                                (_, Some(Err(error))) => { ui.label(theme::text(error.as_str(), 13.0, RED)); }
                                (_, None) => { ui.spinner(); }
                            });
                    }
                    ui.add_space(6.0);
                    if theme::action(ui, "Download", false).clicked() {
                        self.save_attachment(ui.ctx(), *row, name);
                    }
                    close
                }
                Dialog::FontLicense => {
                    let close = dialog_heading(ui, "Font and emoji licenses");
                    theme::vertical_scroll().max_height(365.0).show(ui, |ui| {
                        for (name, license) in [
                            ("Montserrat", include_str!("../../../src/fonts/Montserrat/OFL.txt")),
                            ("Noto Emoji · © Google LLC", include_str!("../assets/NOTO-EMOJI-LICENSE.txt")),
                            ("Noto Sans symbols · © Google LLC and Adobe", include_str!("../assets/NOTO-EMOJI-LICENSE.txt")),
                            ("Unicode emoji data", include_str!("../../core/assets/UNICODE-LICENSE.txt")),
                        ] {
                            theme::title(ui, name);
                            ui.label(theme::text(license, 12.5, MUTED));
                            ui.add_space(8.0);
                        }
                    });
                    close
                }
                Dialog::Update(release) => {
                    let close = dialog_heading(ui, &format!("Update to {}", release.version));
                    ui.label(theme::text("N4TSUCLIP closes, installs the new version, and opens again. Queued messages stay in the outbox.", 13.0, MUTED));
                    if self.conversations.has_drafts() {
                        ui.label(theme::text("Send or copy your unsent draft first. It is not kept.", 13.0, AMBER));
                    }
                    if !release.notes.trim().is_empty() {
                        ui.separator();
                        theme::vertical_scroll().max_height(300.0).show(ui, |ui| {
                            self.conversations.release_notes(ui, &release.notes);
                        });
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if theme::action(ui, "Restart and update", true).clicked() {
                            self.install_update(ctx, false);
                            true
                        } else {
                            close || theme::action(ui, "Later", false).clicked()
                        }
                    }).inner
                }
                Dialog::Remove(peer) => {
                    let close = dialog_heading(ui, "Remove paired device?");
                    ui.label(theme::text(format!("Remove trust for {} and cancel its queued transfers.", peer.device.name), 13.0, MUTED));
                    ui.horizontal(|ui| {
                        if theme::action(ui, "Remove device", true).clicked() {
                            self.report(self.store.forget(peer.device.id), "Device removed");
                            true
                        } else {
                            close || theme::action(ui, "Cancel", false).clicked()
                        }
                    }).inner
                }
                Dialog::Clear => {
                    let close = dialog_heading(ui, "Clear saved history?");
                    ui.label(theme::text("Remove saved and delivered clipboard items and messages from this device.", 13.0, MUTED));
                    ui.horizontal(|ui| {
                        if theme::action(ui, "Clear history", true).clicked() {
                            self.report(self.store.clear_history(), "Saved history cleared");
                            true
                        } else {
                            close || theme::action(ui, "Cancel", false).clicked()
                        }
                    }).inner
                }
                Dialog::DeleteReceivedMedia { sources, selected } => {
                    let close = dialog_heading(ui, "Delete received files and images?");
                    ui.label(theme::text("Permanently delete N4TSUCLIP’s local copies of attachments and clipboard images sent by the selected device.", 13.0, MUTED));
                    let label = sources.iter().find(|(id, _)| Some(*id) == *selected)
                        .map_or("Choose a sending device", |(_, name)| name.as_str());
                    egui::ComboBox::from_id_salt("received-media-source")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (id, name) in sources {
                                if ui.add(theme::button(name.as_str()).selected(*selected == Some(*id))).clicked() {
                                    *selected = Some(*id);
                                }
                            }
                        });
                    ui.horizontal(|ui| {
                        if ui.add_enabled(selected.is_some(), theme::action_button("Delete files and images", true)).clicked()
                            && let Some(peer) = *selected
                        {
                            self.conversations.dirty = true;
                            self.refresh_at = Instant::now();
                            self.report(self.store.delete_received_media(peer), "Received files and images deleted");
                            true
                        } else {
                            close || theme::action(ui, "Cancel", false).clicked()
                        }
                    }).inner
                }
            }
        });
        if file_picker_open || !response.inner && !response.should_close() && self.dialog.is_none()
        {
            self.dialog = Some(dialog);
        } else if id == "online-account" {
            self.online.close_account();
        }
    }

    fn window(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| {
                if self.view.settings.reduce_motion {
                    ui.style_mut().animation_time = 0.0;
                }
                let screen = ui.max_rect();
                let painter = ui.painter();
                theme::canvas(
                    painter,
                    screen,
                    Color32::from_rgb(84, 95, 151),
                    Color32::from_rgb(62, 72, 123),
                );
                painter.add(Shape::convex_polygon(
                    vec![
                        pos2(screen.left(), screen.top() + screen.height() * 0.13),
                        pos2(screen.left() + screen.width() * 0.50, screen.bottom()),
                        screen.left_bottom(),
                    ],
                    Color32::from_rgb(69, 79, 133),
                    Stroke::NONE,
                ));
                painter.add(Shape::convex_polygon(
                    vec![
                        pos2(screen.right(), screen.top() + screen.height() * 0.45),
                        screen.right_bottom(),
                        pos2(screen.left() + screen.width() * 0.70, screen.bottom()),
                    ],
                    Color32::from_rgb(76, 84, 139),
                    Stroke::NONE,
                ));

                let inset = if screen.width() < 1040.0 { 16.0 } else { 30.0 };
                let board = screen.shrink2(vec2(inset, 24.0));
                let shadow = egui::epaint::Shadow {
                    offset: [0, 13],
                    blur: 28,
                    spread: 1,
                    color: Color32::from_black_alpha(87),
                };
                painter.add(shadow.as_shape(board, 15));
                painter.rect_filled(board, 15, PANEL);
                let rail = Rect::from_min_max(board.min, pos2(board.left() + 63.0, board.bottom()));
                painter.rect_filled(
                    rail,
                    egui::CornerRadius {
                        nw: 15,
                        sw: 15,
                        ne: 0,
                        se: 0,
                    },
                    NAV,
                );
                painter.vline(
                    rail.right(),
                    board.y_range(),
                    Stroke::new(1.0_f32, LINE.gamma_multiply(0.68)),
                );
                painter.rect_stroke(
                    board,
                    15,
                    Stroke::new(1.0_f32, Color32::from_rgb(84, 96, 151)),
                    StrokeKind::Inside,
                );
                self.navigation(ui, rail);

                let content = Rect::from_min_max(
                    pos2(rail.right() + 20.0, board.top() + 14.0),
                    board.max - vec2(20.0, 13.0),
                );
                let (offset, opacity) = theme::slide_in(
                    ui,
                    ui.id().with("workspace-transition"),
                    self.page as usize,
                    vec2(0.0, 26.0),
                );
                let mut content_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content.translate(offset))
                        .id_salt("workspace"),
                );
                content_ui.set_clip_rect(board.shrink(1.0));
                content_ui.multiply_opacity(opacity);
                self.header(&mut content_ui);
                content_ui.add_space(11.0);
                let space = content_ui.available_size();
                if self.page == Page::Overview {
                    self.overview(&mut content_ui);
                    return;
                }
                if self.page == Page::Conversations {
                    self.conversations_page(&mut content_ui, space.y);
                    return;
                }
                if self.page == Page::History {
                    self.history_page(&mut content_ui);
                    return;
                }
                theme::vertical_scroll()
                    .id_salt(self.page.label())
                    .max_height(space.y)
                    .auto_shrink([false, false])
                    .show(&mut content_ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        match self.page {
                            Page::Overview | Page::Conversations | Page::History => {}
                            Page::Devices => self.devices_page(ui),
                            Page::Diagnostics => self.diagnostics(ui),
                            Page::Settings => self.settings_page(ui),
                        }
                    });
            });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Tray and launcher requests must also run while the viewport is hidden.
        if self.window_state == WindowState::Quitting {
            return;
        }
        let was_picking = self.file_picker.is_some();
        if let Some(closed) = &self.file_picker {
            ctx.input_mut(|input| input.events.clear());
            if matches!(closed.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                self.file_picker = None;
            }
        }
        self.process_events(ctx);
        self.start_hotkey(ctx);
        if std::mem::take(&mut self.open_panel) {
            self.panel.toggle(ctx, hotkey::request());
        }
        self.panel.show(ctx);
        if self.window_state == WindowState::StartingInBackground {
            if self.tray.is_some() {
                self.hide_to_tray(ctx);
            } else {
                self.window_state = WindowState::Open;
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        self.update_in_background(ctx);
        if ctx.input(|input| input.viewport().close_requested()) {
            if was_picking {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if self.tray.is_some() && self.view.settings.close_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_to_tray(ctx);
            } else {
                self.window_state = WindowState::Quitting;
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if self.window_state != WindowState::Open {
            return;
        }
        self.file_dialog = rfd::FileDialog::new().set_parent(frame);
        if self.file_picker.is_some() {
            ui.disable();
        }
        theme::title_bar(ui);
        self.refresh();
        self.window(ui);
        let ctx = ui.ctx();
        self.show_dialog(ctx);
        if let Some((message, error, since)) = &self.toast
            && since.elapsed() < Duration::from_secs(5)
        {
            egui::Area::new(egui::Id::new("toast"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .anchor(Align2::RIGHT_BOTTOM, vec2(-38.0, -32.0))
                .show(ctx, |ui| {
                    ui.set_max_width(382.0);
                    theme::card(CARD, 12).show(ui, |ui| {
                        ui.label(theme::strong(message, 13.0, if *error { RED } else { INK }));
                    });
                });
        }
        ctx.request_repaint_after(Duration::from_millis(400));
    }
}

fn network_row(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    value: &str,
    control: Icon,
    hint: &str,
) -> bool {
    theme::card(CARD, 9)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                item_icon(ui, icon, LAVENDER);
                let text_width = (ui.available_width() - 34.0).max(30.0);
                ui.vertical(|ui| {
                    ui.set_max_width(text_width);
                    ui.add(egui::Label::new(theme::strong(title, 13.0, INK)).truncate());
                    ui.add(egui::Label::new(theme::text(value, 11.5, MUTED)).truncate());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::icon_button(ui, control, hint, 26.0, false).clicked()
                })
                .inner
            })
            .inner
        })
        .inner
}

fn setting(ui: &mut Ui, label: &str, description: &str, value: &mut bool) -> bool {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(theme::strong(label, 14.0, INK));
            ui.label(theme::text(description, 12.5, MUTED));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            theme::switch(ui, value, label).changed()
        })
        .inner
    })
    .inner
}

pub(crate) fn image_texture(
    ctx: &egui::Context,
    label: String,
    image: image::DynamicImage,
) -> TextureHandle {
    let image = image.thumbnail(720, 520).to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    ctx.load_texture(
        label,
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        egui::TextureOptions::LINEAR,
    )
}

fn draw_image_preview(ui: &mut Ui, texture: &TextureHandle) {
    let size = texture.size_vec2();
    let scale = (ui.available_width() / size.x).min(345.0 / size.y).min(1.0);
    ui.image((texture.id(), size * scale));
}

fn dialog_heading(ui: &mut Ui, label: &str) -> bool {
    ui.horizontal(|ui| {
        ui.label(theme::strong(label, 21.0, INK));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            theme::icon_button(ui, Icon::Close, "Close dialog", 28.0, false).clicked()
        })
        .inner
    })
    .inner
}

fn item_icon(ui: &mut Ui, icon: Icon, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(33.0, 33.0), Sense::hover());
    ui.painter().rect_filled(rect, 8, WELL);
    theme::draw_icon(ui.painter(), rect.center(), 17.0, icon, color);
}

fn kind_icon(kind: Kind) -> Icon {
    match kind {
        Kind::Text => Icon::Text,
        Kind::Image => Icon::Image,
        Kind::Message | Kind::Chat => Icon::Message,
        Kind::File => Icon::Clip,
    }
}

fn empty(ui: &mut Ui, icon: Icon, label: &str, context: &str) {
    theme::card(PANEL, 14).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            item_icon(ui, icon, LAVENDER);
            ui.vertical(|ui| {
                ui.label(theme::strong(label, 15.0, INK));
                ui.label(theme::text(context, 13.0, MUTED));
            });
        });
    });
}

fn activity_label(entry: &HistoryEntry) -> String {
    let kind = entry.kind.label();
    match entry.direction {
        Direction::Local => format!("{kind} · This device"),
        Direction::Incoming => format!("{kind} · From {}", entry.peer_name),
        Direction::Outgoing if entry.applied => {
            format!("{kind} · On the clipboard of {}", entry.peer_name)
        }
        Direction::Outgoing => format!("{kind} · To {}", entry.peer_name),
    }
}

fn pause_label(until: i64) -> String {
    match until - now() {
        left if until > 0 => format!("Paused for {} more min", (left.max(1) + 59) / 60),
        _ => "Paused".into(),
    }
}

fn check_timestamp(at: i64) -> String {
    let Ok(at) = time::OffsetDateTime::from_unix_timestamp(at) else {
        return format!("{at} UTC");
    };
    let (hour, minute, second) = at.time().as_hms();
    format!("{} {hour:02}:{minute:02}:{second:02} UTC", at.date())
}

pub(crate) fn elapsed(at: i64) -> String {
    match now().saturating_sub(at).max(0) {
        0..=59 => "Just now".into(),
        seconds @ 60..=3599 => format!("{}m ago", seconds / 60),
        seconds @ 3600..=86399 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86400),
    }
}

fn format_bytes(size: usize) -> String {
    if size >= 1024 * 1024 {
        format!("{:.1} MiB", size as f64 / (1024.0 * 1024.0))
    } else if size >= 1024 {
        format!("{:.1} KiB", size as f64 / 1024.0)
    } else {
        format!("{size} B")
    }
}

fn platform(value: &str) -> &str {
    match value {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        other => other,
    }
}

fn shorten(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}
