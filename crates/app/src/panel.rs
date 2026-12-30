//! The quick panel: recent picks, emoji, GIFs, kaomoji, symbols, and clipboard history.

mod gifs;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use eframe::egui::{
    self, Align2, Color32, Key, Modifiers, Rect, Response, Sense, Stroke, StrokeKind,
    TextureHandle, Ui, ViewportCommand, pos2, vec2,
};
use n4tsuclip_core::{
    Gif, GiphyIssue, Kind, PanelClip, Pick, PickKind, Settings, Store, decode_png,
};

pub use gifs::key_file;
use gifs::{Gifs, Problem};

use crate::{
    app::{elapsed, emoji},
    clipboard::{ClipboardAgent, Insert, Job},
    desktop::{self, DesktopEvent},
    hotkey::PanelRequest,
    paste::{self, Target},
    theme::{self, AMBER, CARD, INK, Icon, LAVENDER, LINE, MUTED, NAV, PANEL, QUIET, WELL},
};

const SIZE: egui::Vec2 = vec2(384.0, 468.0);
const MARGIN: f32 = 12.0;
const CLIPS: usize = 250;
const THUMBNAIL_HEIGHT: f32 = 84.0;
const GIF_COLUMNS: usize = 3;
const GIF_GAP: f32 = 6.0;
const TITLE: &str = "N4TSUCLIP quick panel";
const FIRST_FRAMES: u32 = 10;
const HANDING_BACK: Duration = Duration::from_millis(600);
const FOCUS_GRACE: Duration = Duration::from_millis(180);

pub(super) fn viewport() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("n4tsuclip-quick-panel")
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    Recent,
    Emoji,
    Gif,
    Kaomoji,
    Symbols,
    Clipboard,
}

impl Tab {
    const ALL: [Self; 6] = [
        Self::Recent,
        Self::Emoji,
        Self::Gif,
        Self::Kaomoji,
        Self::Symbols,
        Self::Clipboard,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Recent => "Recent and favorites",
            Self::Emoji => "Emoji",
            Self::Gif => "GIF",
            Self::Kaomoji => "Kaomoji",
            Self::Symbols => "Symbols",
            Self::Clipboard => "Clipboard",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Recent => "",
            Self::Emoji => "Search emojis",
            Self::Gif => "Search GIPHY",
            Self::Kaomoji => "Search kaomoji",
            Self::Symbols => "Search symbols",
            Self::Clipboard => "Search your copies",
        }
    }
}

struct Entry {
    value: &'static str,
    label: &'static str,
    keywords: String,
    group: usize,
}

struct Catalog {
    groups: Vec<&'static str>,
    entries: Vec<Entry>,
}

static KAOMOJI: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog = Catalog {
        groups: Vec::new(),
        entries: Vec::new(),
    };
    for line in include_str!("../assets/kaomoji.txt").lines() {
        if let Some(group) = line.strip_prefix("# ") {
            catalog.groups.push(group);
        } else if !line.is_empty() {
            let group = catalog.groups.len() - 1;
            let label = catalog.groups[group];
            catalog.entries.push(Entry {
                value: line,
                label,
                keywords: format!("{} {line}", label.to_lowercase()),
                group,
            });
        }
    }
    catalog
});

static SYMBOLS: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog = Catalog {
        groups: Vec::new(),
        entries: Vec::new(),
    };
    for line in include_str!("../assets/symbols.tsv").lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(value), Some(label), Some(group)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if catalog.groups.last() != Some(&group) {
            catalog.groups.push(group);
        }
        catalog.entries.push(Entry {
            value,
            label,
            keywords: format!("{} {} {value}", label.to_lowercase(), group.to_lowercase()),
            group: catalog.groups.len() - 1,
        });
    }
    catalog
});

impl Catalog {
    fn find(&self, query: &str, group: usize) -> Vec<&Entry> {
        let query = query.to_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                if query.is_empty() {
                    entry.group == group
                } else {
                    query
                        .split_whitespace()
                        .all(|word| entry.keywords.contains(word))
                }
            })
            .collect()
    }
}

/// What a click or Enter chooses.
#[derive(Clone)]
enum Choice {
    Pick {
        kind: PickKind,
        value: String,
        label: String,
    },
    Gif(Gif),
    Clip(i64),
}

/// The picture of a chosen GIF, or why it did not arrive.
struct Fetched {
    id: String,
    page: String,
    file: Result<PathBuf>,
}

pub struct Panel {
    state: Arc<Mutex<State>>,
}

struct State {
    store: Arc<Store>,
    jobs: mpsc::SyncSender<Job>,
    events: mpsc::Sender<DesktopEvent>,
    settings: Settings,
    open: bool,
    target: Option<Target>,
    position: Option<egui::Pos2>,
    opened_at: Instant,
    frames: Arc<AtomicU32>,
    focused: bool,
    unfocused_at: Option<Instant>,
    /// The person asked for the panel to stay.
    keep_open: bool,
    /// The app in use has the keyboard again, and the panel stays for the next emoji.
    handed_back: Option<Instant>,
    moving: bool,
    tab: Tab,
    query: String,
    groups: HashMap<Tab, usize>,
    selected: usize,
    /// Set by the keyboard, so the list scrolls along.
    reveal: bool,
    tiles: Vec<Rect>,
    choices: Vec<Choice>,
    clips: Vec<PanelClip>,
    picks: Vec<Pick>,
    gifs: Gifs,
    fetching: Option<String>,
    fetched: Arc<Mutex<Option<Fetched>>>,
    key_draft: String,
    notice: Option<String>,
    thumbnails: HashMap<i64, Option<TextureHandle>>,
    thumbnail_jobs: mpsc::Sender<i64>,
    thumbnail_results: mpsc::Receiver<(i64, TextureHandle)>,
}

impl Panel {
    pub fn new(
        ctx: &egui::Context,
        store: Arc<Store>,
        clipboard: &ClipboardAgent,
        events: mpsc::Sender<DesktopEvent>,
        settings: Settings,
        gif_folder: PathBuf,
    ) -> Self {
        let (thumbnail_jobs, work) = mpsc::channel::<i64>();
        let (finished, thumbnail_results) = mpsc::channel();
        let (images, repaint) = (Arc::clone(&store), ctx.clone());
        thread::spawn(move || {
            for row in work {
                let image = images
                    .item(row)
                    .and_then(|item| decode_png(item.data()))
                    .map(|image| {
                        crate::app::image_texture(&repaint, format!("panel-{row}"), image)
                    });
                if let Ok(image) = image {
                    if finished.send((row, image)).is_err() {
                        return;
                    }
                    repaint.request_repaint_of(viewport());
                }
            }
        });
        Self {
            state: Arc::new(Mutex::new(State {
                store,
                jobs: clipboard.sender(),
                events,
                settings,
                open: false,
                target: None,
                position: None,
                opened_at: Instant::now(),
                frames: Arc::default(),
                focused: false,
                unfocused_at: None,
                keep_open: false,
                handed_back: None,
                moving: false,
                tab: Tab::Clipboard,
                query: String::new(),
                groups: HashMap::new(),
                selected: 0,
                reveal: false,
                tiles: Vec::new(),
                choices: Vec::new(),
                clips: Vec::new(),
                picks: Vec::new(),
                gifs: Gifs::new(ctx.clone(), key_file(), gif_folder),
                fetching: None,
                fetched: Arc::default(),
                key_draft: String::new(),
                notice: None,
                thumbnails: HashMap::new(),
                thumbnail_jobs,
                thumbnail_results,
            })),
        }
    }

    /// The shortcut opens the panel, and closes it when it is already open.
    pub fn toggle(&self, ctx: &egui::Context, request: PanelRequest) {
        let mut state = self.state.lock().expect("quick panel");
        if state.open {
            state.dismiss(ctx);
            return;
        }
        state.open(ctx, request);
    }

    /// Copies from other devices and this one appear while the panel is open.
    pub fn refresh(&self) {
        let mut state = self.state.lock().expect("quick panel");
        if state.open {
            state.load();
        }
    }

    pub fn set_settings(&self, settings: Settings) {
        self.state.lock().expect("quick panel").settings = settings;
    }

    pub fn save_key(&self, key: &str) -> Result<()> {
        self.state.lock().expect("quick panel").gifs.save_key(key)
    }

    /// Keeps the panel's window alive. Runs with every pass of the main window, shown or not.
    pub fn show(&self, ctx: &egui::Context) {
        let builder = {
            let state = self.state.lock().expect("quick panel");
            if !state.open {
                return;
            }
            let mut builder = egui::ViewportBuilder::default()
                .with_title(TITLE)
                .with_app_id(desktop::APP_ID)
                .with_decorations(false)
                .with_resizable(false)
                .with_inner_size(SIZE)
                .with_min_inner_size(SIZE)
                .with_max_inner_size(SIZE)
                .with_taskbar(false)
                .with_window_type(egui::X11WindowType::Utility)
                .with_active(true)
                .with_always_on_top();
            if let Some(position) = state.position {
                builder = builder.with_position(position);
            }
            builder
        };
        let state = Arc::clone(&self.state);
        ctx.show_viewport_deferred(viewport(), builder, move |ui, _| {
            state.lock().expect("quick panel").ui(ui);
        });
    }
}

/// Keeps the panel next to the anchor and inside the free screen area.
fn position(place: paste::Place, scale: f32) -> Option<egui::Pos2> {
    let [left, top, right, bottom] = place.area?.map(|value| value as f32 / scale);
    let gap = 10.0;
    let wanted = match place.anchor {
        Some((x, y)) => {
            let (x, y) = (x as f32 / scale, y as f32 / scale);
            let below = y + gap;
            let above = y - gap - SIZE.y - 24.0;
            pos2(
                x + gap,
                if below + SIZE.y <= bottom || above < top {
                    below
                } else {
                    above
                },
            )
        }
        None => pos2((left + right - SIZE.x) * 0.5, (top + bottom - SIZE.y) * 0.5),
    };
    Some(pos2(
        wanted.x.min(right - SIZE.x - gap).max(left + gap),
        wanted.y.min(bottom - SIZE.y - gap).max(top + gap),
    ))
}

impl State {
    fn open(&mut self, ctx: &egui::Context, request: PanelRequest) {
        #[cfg(target_os = "windows")]
        let scale = paste::system_scale();
        #[cfg(not(target_os = "windows"))]
        let scale = ctx
            .input_for(egui::ViewportId::ROOT, |input| {
                input.viewport().native_pixels_per_point
            })
            .unwrap_or(1.0);
        self.position = position(request.place, scale.max(0.5));
        self.target = request.target;
        self.open = true;
        self.opened_at = Instant::now();
        self.focused = false;
        self.unfocused_at = None;
        self.handed_back = None;
        self.moving = false;
        self.fetching = None;
        self.notice = None;
        self.show_tab(Tab::Clipboard);
        self.gifs.check_key();
        self.load();
        ctx.request_repaint();
        // Windows drops what a new window draws before it is on screen, and the main window may
        // sleep in the tray. A few more frames make sure that the panel appears.
        self.frames.store(0, Ordering::Relaxed);
        let (frames, repaint) = (Arc::clone(&self.frames), ctx.clone());
        thread::spawn(move || {
            for _ in 0..60 {
                thread::sleep(Duration::from_millis(30));
                if frames.load(Ordering::Relaxed) >= FIRST_FRAMES {
                    return;
                }
                repaint.request_repaint_of(viewport());
            }
        });
    }

    /// Closes the panel for someone who still works in it, and returns them to their app.
    fn dismiss(&mut self, ctx: &egui::Context) {
        // Windows would bring the main window forward, because it belongs to the same app.
        #[cfg(target_os = "windows")]
        if let Some(target) = self.target {
            paste::leave_to(target);
        }
        self.close(ctx);
    }

    fn close(&mut self, ctx: &egui::Context) {
        self.open = false;
        // The window hides at once. It is removed with the main window's next pass.
        ctx.send_viewport_cmd_to(viewport(), ViewportCommand::Visible(false));
        ctx.request_repaint_of(viewport());
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    fn load(&mut self) {
        match (self.store.panel_clips(CLIPS), self.store.panel_picks()) {
            (Ok(clips), Ok(picks)) => {
                self.thumbnails
                    .retain(|row, _| clips.iter().any(|clip| clip.row == *row));
                self.clips = clips;
                self.picks = picks;
            }
            (Err(error), _) | (_, Err(error)) => self.notice = Some(error.to_string()),
        }
    }

    fn show_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.query.clear();
        self.selected = 0;
        self.reveal = true;
        self.notice = None;
    }

    /// Whether a choice goes straight into the app in use.
    fn pastes(&self) -> bool {
        self.target.is_some()
            && self
                .settings
                .auto_paste
                .unwrap_or(!paste::needs_permission())
    }

    fn save_settings(&mut self, settings: Settings) {
        match self.store.set_settings(settings) {
            Ok(()) => {
                self.settings = settings;
                let _ = self.events.send(DesktopEvent::SettingsChanged);
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        if !self.open {
            return;
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        let ctx = ui.ctx().clone();
        while let Ok((row, image)) = self.thumbnail_results.try_recv() {
            self.thumbnails.insert(row, Some(image));
        }
        self.follow_focus(&ctx);
        if self.open {
            self.finish_gif(&ctx);
        }
        if !self.open {
            return;
        }
        if self.settings.reduce_motion {
            ui.style_mut().animation_time = 0.0;
        }
        let window = ui.max_rect();
        let painter = ui.painter();
        painter.rect_filled(window, 0, PANEL);
        painter.rect_filled(
            Rect::from_min_size(window.min, vec2(window.width(), 84.0)),
            0,
            NAV,
        );
        let before = self.tab;
        self.header(ui, window);
        let choice = self.keyboard(ui);
        let tab_row = Rect::from_min_size(
            window.min + vec2(MARGIN, 38.0),
            vec2(window.width() - 2.0 * MARGIN, 42.0),
        );
        self.tab_row(ui, tab_row);
        if self.tab != before {
            ctx.request_repaint();
        }
        self.tiles.clear();
        self.choices.clear();
        let footer = self.footer_text();
        let body = Rect::from_min_max(
            window.min + vec2(MARGIN, 94.0),
            window.max - vec2(MARGIN, if footer.is_some() { 32.0 } else { 10.0 }),
        );
        let (offset, opacity) = theme::slide_in(
            ui,
            ui.id().with("panel-transition"),
            self.tab as usize,
            vec2(24.0, 0.0),
        );
        let mut content = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(body.translate(offset))
                .ui_stack_info(
                    egui::UiStackInfo::new(egui::UiKind::Frame)
                        .with_frame(egui::Frame::NONE.fill(PANEL)),
                )
                .id_salt(self.tab),
        );
        content.set_clip_rect(body.expand(2.0));
        content.multiply_opacity(opacity);
        let clicked = match self.tab {
            Tab::Recent => self.recent_tab(&mut content),
            Tab::Emoji => self.emoji_tab(&mut content),
            Tab::Gif => self.gif_tab(&mut content),
            Tab::Kaomoji => self.text_tab(&mut content, &KAOMOJI, PickKind::Kaomoji, 2),
            Tab::Symbols => self.text_tab(&mut content, &SYMBOLS, PickKind::Symbol, 9),
            Tab::Clipboard => self.clipboard_tab(&mut content),
        };
        self.reveal = false;
        if let Some((text, color)) = footer {
            ui.painter().text(
                pos2(window.center().x, window.bottom() - 16.0),
                Align2::CENTER_CENTER,
                text,
                theme::font(11.5, false),
                color,
            );
        }
        ui.painter().rect_stroke(
            window,
            0,
            Stroke::new(1.0_f32, Color32::from_rgb(84, 96, 151)),
            StrokeKind::Inside,
        );
        let choice = clicked.or_else(|| {
            choice
                .then(|| self.choices.get(self.selected).cloned())
                .flatten()
        });
        if let Some(choice) = choice {
            self.choose(&ctx, choice);
        }
        // Times and new copies stay current.
        ctx.request_repaint_after(Duration::from_secs(20));
    }

    /// A click elsewhere closes the panel, as it does on Windows.
    fn follow_focus(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|input| input.viewport().focused).unwrap_or(true);
        if focused {
            if !self.focused {
                let _ = self.jobs.try_send(Job::Look);
            }
            self.focused = true;
            self.unfocused_at = None;
            // The panel still has the keyboard for a moment after a choice.
            if self
                .handed_back
                .is_some_and(|at| at.elapsed() > HANDING_BACK)
            {
                self.handed_back = None;
            }
            self.moving = false;
            return;
        }
        if !self.focused {
            // Some window managers leave a new window behind the one in use.
            let age = self.opened_at.elapsed();
            if age < Duration::from_secs(2) {
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                ctx.request_repaint_after(Duration::from_millis(60));
            }
            return;
        }
        if self.keep_open || self.moving {
            return;
        }
        #[cfg(target_os = "windows")]
        if self.handed_back.is_some() {
            let outside = !ctx.input(|input| input.pointer.has_pointer());
            // No window is active for a moment while Windows switches.
            let there = paste::foreground().is_none_or(|window| Some(window) == self.target);
            if there && !(outside && paste::left_button_down()) {
                self.unfocused_at = None;
                ctx.request_repaint_after(Duration::from_millis(60));
                return;
            }
        }
        let since = *self.unfocused_at.get_or_insert_with(Instant::now);
        if since.elapsed() < FOCUS_GRACE {
            ctx.request_repaint_after(FOCUS_GRACE);
        } else {
            self.close(ctx);
        }
    }

    fn header(&mut self, ui: &mut Ui, window: Rect) {
        let bar = Rect::from_min_size(window.min, vec2(window.width(), 38.0));
        let drag = ui.interact(
            bar.with_max_x(bar.right() - 72.0),
            ui.id().with("panel-drag"),
            Sense::drag(),
        );
        if drag.drag_started_by(egui::PointerButton::Primary) {
            self.moving = true;
            ui.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        ui.painter().text(
            bar.left_center() + vec2(MARGIN + 2.0, 1.0),
            Align2::LEFT_CENTER,
            desktop::APP_NAME,
            theme::font(12.0, true),
            LAVENDER,
        );
        let mut buttons = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("panel-controls")
                .max_rect(bar.shrink2(vec2(6.0, 4.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        buttons.spacing_mut().item_spacing.x = 3.0;
        if theme::icon_button(&mut buttons, Icon::Close, "Close", 30.0, false).clicked() {
            self.dismiss(ui.ctx());
        }
        let label = if self.keep_open {
            "Close when you click elsewhere"
        } else {
            "Keep the panel open"
        };
        if theme::icon_button(&mut buttons, Icon::Pin, label, 30.0, self.keep_open).clicked() {
            self.keep_open = !self.keep_open;
        }
    }

    fn tab_row(&mut self, ui: &mut Ui, row: Rect) {
        let width = row.width() / Tab::ALL.len() as f32;
        for (index, tab) in Tab::ALL.into_iter().enumerate() {
            let rect = Rect::from_min_size(
                row.min + vec2(index as f32 * width, 0.0),
                vec2(width, row.height()),
            )
            .shrink2(vec2(3.0, 2.0));
            let response = ui.interact(rect, ui.id().with(("panel-tab", index)), Sense::click());
            let selected = self.tab == tab;
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, tab.label())
            });
            let highlight = ui.ctx().animate_bool_with_time_and_easing(
                response.id,
                selected || response.hovered() || response.has_focus(),
                theme::motion_time(ui, 0.14),
                egui::emath::easing::quadratic_out,
            );
            let color = MUTED.lerp_to_gamma(INK, highlight);
            let painter = ui.painter();
            if highlight > 0.0 {
                let fill = if selected { CARD } else { WELL };
                painter.rect_filled(rect, 8, fill.gamma_multiply(highlight));
            }
            let center = rect.center() - vec2(0.0, 1.0);
            let word = |text: &str, size| {
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    text,
                    theme::font(size, true),
                    color,
                );
            };
            match tab {
                Tab::Recent => theme::draw_icon(painter, center, 19.0, Icon::Heart, color),
                Tab::Emoji => theme::draw_icon(painter, center, 21.0, Icon::Emoji, color),
                Tab::Gif => {
                    painter.rect_stroke(
                        Rect::from_center_size(center, vec2(27.0, 18.0)),
                        4,
                        Stroke::new(1.4_f32, color),
                        StrokeKind::Middle,
                    );
                    word("GIF", 10.0);
                }
                Tab::Kaomoji => word(";-)", 15.0),
                Tab::Symbols => word("Ω%", 14.0),
                Tab::Clipboard => theme::draw_icon(painter, center, 19.0, Icon::Clip, color),
            }
            if response.on_hover_text(tab.label()).clicked() && !selected {
                self.show_tab(tab);
            }
        }
        let target = self.tab as usize as f32;
        let id = ui.id().with("panel-indicator");
        let head = theme::animate_position(ui, id, target, 0.17);
        let tail = theme::animate_position(ui, id.with("tail"), target, 0.25);
        ui.painter().rect_filled(
            Rect::from_center_size(
                pos2(
                    row.left() + width * (0.5 + (head + tail) * 0.5),
                    row.bottom() - 4.5,
                ),
                vec2(18.0 + (head - tail).abs() * width * 0.5, 3.0),
            ),
            2,
            LAVENDER,
        );
    }

    /// Handles keys before the search field sees them. Returns whether Enter chose something.
    fn keyboard(&mut self, ui: &mut Ui) -> bool {
        let ctx = ui.ctx().clone();
        let pressed = |modifiers, key| ctx.input_mut(|input| input.consume_key(modifiers, key));
        if pressed(Modifiers::NONE, Key::Escape) {
            if self.query.is_empty() {
                self.dismiss(ui.ctx());
            } else {
                self.query.clear();
                self.selected = 0;
            }
            return false;
        }
        let current = Tab::ALL
            .iter()
            .position(|&tab| tab == self.tab)
            .unwrap_or_default();
        let count = Tab::ALL.len();
        // Shift has to be checked first, because the plain shortcut would match it too.
        if pressed(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) {
            self.show_tab(Tab::ALL[(current + count - 1) % count]);
        } else if pressed(Modifiers::CTRL, Key::Tab) {
            self.show_tab(Tab::ALL[(current + 1) % count]);
        }
        for (key, tab) in [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
        ]
        .into_iter()
        .zip(Tab::ALL)
        {
            if pressed(Modifiers::CTRL, key) {
                self.show_tab(tab);
            }
        }
        let mut step = None;
        for (key, direction) in [
            (Key::ArrowDown, vec2(0.0, 1.0)),
            (Key::ArrowUp, vec2(0.0, -1.0)),
        ] {
            if pressed(Modifiers::NONE, key) {
                step = Some(direction);
            }
        }
        // Left and right move through the text while someone is searching.
        if self.query.is_empty() {
            for (key, direction) in [
                (Key::ArrowRight, vec2(1.0, 0.0)),
                (Key::ArrowLeft, vec2(-1.0, 0.0)),
            ] {
                if pressed(Modifiers::NONE, key) {
                    step = Some(direction);
                }
            }
        }
        if let Some(direction) = step {
            self.selected = nearest(&self.tiles, self.selected, direction);
            self.reveal = true;
        }
        pressed(Modifiers::NONE, Key::Enter)
    }

    fn footer_text(&self) -> Option<(String, Color32)> {
        if let Some(notice) = &self.notice {
            return Some((notice.clone(), AMBER));
        }
        if self.fetching.is_some() {
            return Some(("Getting the GIF…".into(), MUTED));
        }
        if self.tab == Tab::Gif && self.gifs.has_key() {
            // GIPHY asks for this wherever its results show.
            return Some(("Powered By GIPHY".into(), MUTED));
        }
        (!self.pastes()).then(|| {
            let keys = if cfg!(target_os = "macos") {
                "⌘V"
            } else {
                "Ctrl+V"
            };
            (format!("Choose an item, then paste it with {keys}"), QUIET)
        })
    }

    fn search(&mut self, ui: &mut Ui) {
        let hint = self.tab.hint();
        let field = ui.add(
            theme::field(&mut self.query, hint)
                .id(egui::Id::new("panel-search"))
                .char_limit(50)
                .desired_width(f32::INFINITY),
        );
        if field.changed() {
            self.selected = 0;
            self.reveal = true;
        }
        if !field.has_focus() {
            field.request_focus();
        }
    }

    fn group_row(&mut self, ui: &mut Ui, groups: &[&'static str]) -> usize {
        let mut chosen = self.groups.get(&self.tab).copied().unwrap_or_default();
        if !self.query.trim().is_empty() {
            return chosen;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            ui.spacing_mut().button_padding = vec2(8.0, 3.0);
            ui.spacing_mut().interact_size.y = 24.0;
            for (index, group) in groups.iter().enumerate() {
                let button = egui::Button::new(theme::text(*group, 11.5, INK))
                    .corner_radius(12)
                    .selected(chosen == index);
                if ui.add(button).clicked() {
                    chosen = index;
                    self.selected = 0;
                    self.reveal = true;
                }
            }
        });
        self.groups.insert(self.tab, chosen);
        chosen
    }

    /// Reserves a tile and draws its background. Returns its response and whether it is selected.
    fn tile(&mut self, ui: &mut Ui, rect: Rect, label: &str, choice: Choice) -> (Response, bool) {
        let index = self.choices.len();
        self.tiles.push(rect);
        self.choices.push(choice);
        let response = ui.interact(rect, ui.id().with(("tile", index)), Sense::click());
        let selected = self.selected == index;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label)
        });
        if selected && self.reveal {
            ui.scroll_to_rect(rect.expand(6.0), None);
        }
        if ui.is_rect_visible(rect) && (selected || response.hovered()) {
            ui.painter().rect(
                rect,
                8,
                if response.hovered() { CARD } else { WELL },
                Stroke::new(1.0_f32, if selected { LAVENDER } else { LINE }),
                StrokeKind::Inside,
            );
        }
        (response, selected)
    }

    fn favorite_menu(&mut self, response: &Response, kind: PickKind, value: &str, label: &str) {
        let favorite = self
            .picks
            .iter()
            .any(|pick| pick.favorite && pick.kind == kind && pick.value == value);
        let mut change = false;
        egui::Popup::context_menu(response).show(|ui| {
            let text = if favorite {
                "Remove from favorites"
            } else {
                "Add to favorites"
            };
            if theme::action(ui, text, false).clicked() {
                change = true;
                ui.close();
            }
        });
        if change {
            if let Err(error) = self.store.set_favorite(kind, value, label, !favorite) {
                self.notice = Some(error.to_string());
            }
            self.load();
        }
    }

    /// Emoji show from the color atlas and other picks as text.
    fn draw_pick(&self, ui: &Ui, rect: Rect, kind: PickKind, value: &str, size: f32) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        if kind == PickKind::Emoji
            && let Some((index, ..)) = emoji::lookup(value)
        {
            emoji::image(index, 26.0)
                .paint_at(ui, Rect::from_center_size(rect.center(), vec2(26.0, 26.0)));
            return;
        }
        let galley = ui
            .painter()
            .layout_no_wrap(value.to_owned(), theme::font(size, false), INK);
        let shrink = ((rect.width() - 10.0) / galley.size().x).min(1.0);
        let galley = if shrink < 1.0 {
            ui.painter()
                .layout_no_wrap(value.to_owned(), theme::font(size * shrink, false), INK)
        } else {
            galley
        };
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, INK);
    }

    fn grid(
        &mut self,
        ui: &mut Ui,
        kind: PickKind,
        columns: usize,
        height: f32,
        entries: &[(&'static str, &'static str)],
    ) -> Option<Choice> {
        if entries.is_empty() {
            message(ui, "No matches", "Try another word.");
            return None;
        }
        let mut chosen = None;
        let gap = 4.0;
        scroll(
            ui,
            (
                "grid",
                self.tab,
                self.groups.get(&self.tab).copied(),
                self.query.is_empty(),
            ),
            |ui| {
                let width = (ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32;
                let rows = entries.len().div_ceil(columns);
                let (area, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), rows as f32 * (height + gap)),
                    Sense::hover(),
                );
                for (index, &(value, label)) in entries.iter().enumerate() {
                    let rect = Rect::from_min_size(
                        area.min
                            + vec2(
                                (index % columns) as f32 * (width + gap),
                                (index / columns) as f32 * (height + gap),
                            ),
                        vec2(width, height),
                    );
                    let choice = Choice::Pick {
                        kind,
                        value: value.to_owned(),
                        label: label.to_owned(),
                    };
                    if !ui.is_rect_visible(rect) && index != self.selected {
                        // Tiles out of sight only keep their place for the arrow keys.
                        self.tiles.push(rect);
                        self.choices.push(choice);
                        continue;
                    }
                    let (response, _) = self.tile(ui, rect, label, choice.clone());
                    self.draw_pick(ui, rect, kind, value, 17.0);
                    self.favorite_menu(&response, kind, value, label);
                    if response.on_hover_text(label).clicked() {
                        chosen = Some(choice);
                    }
                }
            },
        );
        chosen
    }

    fn emoji_tab(&mut self, ui: &mut Ui) -> Option<Choice> {
        self.search(ui);
        const GROUPS: &[&str] = &[
            "Smileys",
            "People",
            "Animals",
            "Food",
            "Travel",
            "Activities",
            "Objects",
            "Symbols",
            "Flags",
        ];
        let group = self.group_row(ui, GROUPS);
        let entries = emoji::find(&self.query, group + 1);
        self.grid(ui, PickKind::Emoji, 9, 36.0, &entries)
    }

    fn text_tab(
        &mut self,
        ui: &mut Ui,
        catalog: &'static Catalog,
        kind: PickKind,
        columns: usize,
    ) -> Option<Choice> {
        self.search(ui);
        let group = self.group_row(ui, &catalog.groups);
        let entries: Vec<_> = catalog
            .find(&self.query, group)
            .into_iter()
            .map(|entry| (entry.value, entry.label))
            .collect();
        self.grid(ui, kind, columns, 36.0, &entries)
    }

    fn recent_tab(&mut self, ui: &mut Ui) -> Option<Choice> {
        if self.picks.is_empty() {
            message(
                ui,
                "Nothing here yet",
                "Emojis, GIFs, kaomoji, and symbols you choose appear here. Right-click one to keep it as a favorite.",
            );
            return None;
        }
        let picks = self.picks.clone();
        let gif_ids: Vec<_> = picks
            .iter()
            .filter(|pick| pick.kind == PickKind::Gif)
            .take(12)
            .map(|pick| pick.value.clone())
            .collect();
        let gifs = self.gifs.remembered(&gif_ids);
        let mut chosen = None;
        scroll(ui, "recent", |ui| {
            for (title, favorite) in [("Favorites", true), ("Recently used", false)] {
                let section: Vec<_> = picks
                    .iter()
                    .filter(|pick| pick.favorite == favorite && pick.kind != PickKind::Gif)
                    .collect();
                if section.is_empty() {
                    continue;
                }
                ui.label(theme::strong(title, 13.0, MUTED));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for pick in section {
                        let width = if pick.kind == PickKind::Kaomoji {
                            let text = ui.painter().layout_no_wrap(
                                pick.value.clone(),
                                theme::font(15.0, false),
                                INK,
                            );
                            (text.size().x + 18.0).clamp(36.0, ui.max_rect().width())
                        } else {
                            36.0
                        };
                        let (rect, _) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
                        let choice = Choice::Pick {
                            kind: pick.kind,
                            value: pick.value.clone(),
                            label: pick.label.clone(),
                        };
                        let (response, _) = self.tile(ui, rect, &pick.label, choice.clone());
                        self.draw_pick(ui, rect, pick.kind, &pick.value, 15.0);
                        self.favorite_menu(&response, pick.kind, &pick.value, &pick.label);
                        if response.on_hover_text(&pick.label).clicked() {
                            chosen = Some(choice);
                        }
                    }
                });
                ui.add_space(6.0);
            }
            if !gifs.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(theme::strong("GIFs", 13.0, MUTED));
                    ui.label(theme::text("Powered By GIPHY", 11.0, QUIET));
                });
                if let Some(gif) = self.gif_tiles(ui, &gifs) {
                    chosen = Some(gif);
                }
            }
            if picks.iter().any(|pick| !pick.favorite)
                && theme::action(ui, "Clear recent", false).clicked()
            {
                let result = self.store.clear_picks();
                self.notice = result.err().map(|error| error.to_string());
                self.load();
            }
        });
        chosen
    }

    fn gif_tab(&mut self, ui: &mut Ui) -> Option<Choice> {
        if !self.gifs.has_key() {
            self.key_form(ui, GiphyIssue::NoKey);
            return None;
        }
        self.search(ui);
        let query = self.query.clone();
        self.gifs.update(&query);
        match self.gifs.results() {
            None => {
                message(ui, "Getting GIFs…", "");
                None
            }
            Some(Err(Problem::Key(issue))) => {
                self.key_form(ui, issue);
                None
            }
            Some(Err(Problem::Other(problem))) => {
                message(ui, "No GIFs right now", &problem);
                ui.vertical_centered(|ui| {
                    if theme::action(ui, "Try again", false).clicked() {
                        self.gifs.retry();
                    }
                });
                None
            }
            Some(Ok(gifs)) if gifs.is_empty() => {
                message(ui, "No GIFs found", "Try another word.");
                None
            }
            Some(Ok(gifs)) => scroll(ui, ("gifs", &query), |ui| self.gif_tiles(ui, &gifs)).inner,
        }
    }

    fn gif_tiles(&mut self, ui: &mut Ui, gifs: &[Gif]) -> Option<Choice> {
        let size = gif_tile_size(ui.available_width());
        let origin = ui.cursor().min;
        let mut chosen = None;
        let time = ui.input(|input| input.time);
        let hover_time = theme::motion_time(ui, 0.18);
        for (index, gif) in gifs.iter().enumerate() {
            let rect = gif_tile_rect(origin, size, index);
            let choice = Choice::Gif(gif.clone());
            let (response, selected) = self.tile(ui, rect, &gif.title, choice.clone());
            if ui.is_rect_visible(rect) {
                let hover = ui.ctx().animate_bool_with_time_and_easing(
                    response.id.with("gif-hover"),
                    response.hovered(),
                    hover_time,
                    egui::emath::easing::quadratic_out,
                );
                let wait = self.gifs.preview(gif, |animation| match animation {
                    Some(animation) => {
                        let (texture, wait) =
                            animation.at(if hover_time > 0.0 { time } else { 0.0 });
                        let zoom = if hover_time > 0.0 {
                            1.0 + 0.075 * hover
                        } else {
                            1.0
                        };
                        let bounds = rect.shrink(1.0);
                        egui::Image::new((texture.id(), rect.size()))
                            .corner_radius(7)
                            .uv(gif_tile_uv(texture.size_vec2(), bounds.size(), zoom))
                            .paint_at(ui, bounds);
                        (hover_time > 0.0).then_some(wait)
                    }
                    None => {
                        ui.painter().rect_filled(rect.shrink(1.0), 7, CARD);
                        None
                    }
                });
                if let Some(wait) = wait {
                    // Windows redraws the top window first, so without a gap the panel would keep
                    // the main window from handling the shortcut.
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(wait.max(0.045)));
                }
                if selected || hover > 0.0 {
                    ui.painter().rect_stroke(
                        rect,
                        8,
                        Stroke::new(
                            2.0_f32,
                            LAVENDER.gamma_multiply(if selected { 1.0 } else { hover }),
                        ),
                        StrokeKind::Inside,
                    );
                }
                if self.fetching.as_deref() == Some(&gif.id) {
                    ui.painter()
                        .rect_filled(rect, 7, Color32::from_black_alpha(130));
                    theme::draw_icon(ui.painter(), rect.center(), 26.0, Icon::Inbox, INK);
                }
            }
            self.favorite_menu(&response, PickKind::Gif, &gif.id, &gif.title);
            if response.on_hover_text(&gif.title).clicked() {
                chosen = Some(choice);
            }
        }
        let rows = gifs.len().div_ceil(GIF_COLUMNS);
        ui.allocate_space(vec2(ui.available_width(), rows as f32 * (size.y + GIF_GAP)));
        chosen
    }

    fn key_form(&mut self, ui: &mut Ui, issue: GiphyIssue) {
        message(
            ui,
            &issue.to_string(),
            "Create a free API key at developers.giphy.com and add it here. It stays on this device.",
        );
        ui.add_space(4.0);
        ui.add(
            theme::field(&mut self.key_draft, "GIPHY API key")
                .password(true)
                .char_limit(64)
                .desired_width(f32::INFINITY),
        );
        ui.vertical_centered(|ui| {
            if theme::action(ui, "Save key", true).clicked() {
                match self.gifs.save_key(&self.key_draft) {
                    Ok(()) => {
                        self.key_draft.clear();
                        self.notice = None;
                    }
                    Err(error) => self.notice = Some(error.to_string()),
                }
            }
        });
    }

    fn clipboard_tab(&mut self, ui: &mut Ui) -> Option<Choice> {
        let recording = self.settings.sync || self.settings.keep_history;
        if !recording && self.clips.is_empty() {
            message(
                ui,
                "Clipboard history is off",
                "Turn it on to see your copied text and images here. They stay encrypted on this device.",
            );
            ui.vertical_centered(|ui| {
                if theme::action(ui, "Turn on", true).clicked() {
                    self.save_settings(Settings {
                        keep_history: true,
                        ..self.settings
                    });
                }
            });
            return None;
        }
        if self.clips.is_empty() {
            message(
                ui,
                "Nothing copied yet",
                "Text and images you copy, here or on your paired devices, appear here.",
            );
            return None;
        }
        ui.horizontal(|ui| {
            let space = ui.available_width() - 86.0;
            ui.allocate_ui(vec2(space, 34.0), |ui| self.search(ui));
            if ui
                .add_sized([78.0, 32.0], theme::button("Clear all"))
                .on_hover_text("Pinned items stay")
                .clicked()
            {
                let result = self.store.clear_clips();
                self.notice = result.err().map(|error| error.to_string());
                self.selected = 0;
                self.load();
            }
        });
        if !recording {
            ui.horizontal(|ui| {
                ui.label(theme::text("New copies are not being saved.", 12.0, AMBER));
                if ui.link(theme::text("Turn on", 12.0, LAVENDER)).clicked() {
                    self.save_settings(Settings {
                        keep_history: true,
                        ..self.settings
                    });
                }
            });
        }
        let query = self.query.trim().to_lowercase();
        let clips: Vec<_> = self
            .clips
            .iter()
            .filter(|clip| {
                query.is_empty()
                    || clip.text.to_lowercase().contains(&query)
                    || clip
                        .from
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();
        if clips.is_empty() {
            message(ui, "No matches", "Try another word.");
            return None;
        }
        let mut chosen = None;
        scroll(ui, "clips", |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for clip in &clips {
                if self.clip_card(ui, clip) {
                    chosen = Some(Choice::Clip(clip.row));
                }
            }
        });
        chosen
    }

    fn clip_card(&mut self, ui: &mut Ui, clip: &PanelClip) -> bool {
        const PADDING: f32 = 10.0;
        const BUTTONS: f32 = 30.0;
        let width = ui.available_width();
        let text_width = width - 2.0 * PADDING - BUTTONS;
        let text = (clip.kind == Kind::Text)
            .then(|| emoji::clip_text(ui, clip.text.trim(), text_width, 3));
        let height = 2.0 * PADDING
            + 20.0
            + text
                .as_ref()
                .map_or(THUMBNAIL_HEIGHT, |galley| galley.size().y);
        let (rect, _) = ui.allocate_exact_size(vec2(width, height.max(70.0)), Sense::hover());
        let label = if clip.kind == Kind::Text {
            clip.text.as_str()
        } else {
            "Copied image"
        };
        if ui.is_rect_visible(rect) {
            ui.painter().rect(
                rect,
                8,
                CARD,
                Stroke::new(1.0_f32, LINE),
                StrokeKind::Inside,
            );
        }
        let (response, selected) = self.tile(ui, rect, label, Choice::Clip(clip.row));
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let origin = rect.min + vec2(PADDING, PADDING);
        match text {
            Some(galley) => emoji::paint_clip_text(ui, &galley, origin),
            None => {
                let jobs = &self.thumbnail_jobs;
                let image = self.thumbnails.entry(clip.row).or_insert_with(|| {
                    let _ = jobs.send(clip.row);
                    None
                });
                if let Some(image) = image {
                    let size = image.size_vec2();
                    let scale = (THUMBNAIL_HEIGHT / size.y)
                        .min(text_width / size.x)
                        .min(1.0);
                    egui::Image::new((image.id(), size * scale))
                        .corner_radius(5)
                        .paint_at(ui, Rect::from_min_size(origin, size * scale));
                }
            }
        }
        let source = clip.from.as_ref().map_or_else(
            || elapsed(clip.at),
            |name| format!("From {name} · {}", elapsed(clip.at)),
        );
        ui.painter().text(
            pos2(origin.x, rect.bottom() - 9.0),
            Align2::LEFT_BOTTOM,
            source,
            theme::font(11.0, false),
            QUIET,
        );
        let active = selected || response.hovered() || ui.rect_contains_pointer(rect);
        let mut buttons = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("clip-buttons", clip.row))
                .max_rect(Rect::from_min_max(
                    pos2(rect.right() - BUTTONS, rect.top() + 5.0),
                    rect.max - vec2(4.0, 5.0),
                )),
        );
        buttons.spacing_mut().item_spacing.y = 4.0;
        let mut changed = None;
        if active || clip.pinned {
            let label = if clip.pinned { "Unpin" } else { "Pin" };
            if theme::icon_button(&mut buttons, Icon::Pin, label, 26.0, clip.pinned).clicked() {
                changed = Some(self.store.pin_clip(clip.row, !clip.pinned));
            }
        }
        if active && theme::icon_button(&mut buttons, Icon::Trash, "Delete", 26.0, false).clicked()
        {
            changed = Some(self.store.remove_clip(clip.row));
        }
        if let Some(result) = changed {
            self.notice = result.err().map(|error| error.to_string());
            self.load();
            return false;
        }
        response.clicked()
    }

    fn choose(&mut self, ctx: &egui::Context, choice: Choice) {
        let paste = self.pastes();
        match choice {
            Choice::Clip(row) => self.insert(ctx, Insert::Saved(row), paste),
            Choice::Pick { kind, value, label } => {
                if let Err(error) = self.store.record_pick(kind, &value, &label) {
                    self.notice = Some(error.to_string());
                }
                // Windows can type characters, so the panel stays for the next one.
                if cfg!(target_os = "windows") && paste {
                    self.handed_back = Some(Instant::now());
                    self.send(Insert::Typed(value), paste);
                    self.load();
                } else {
                    self.insert(ctx, Insert::Text(value), paste);
                }
            }
            Choice::Gif(gif) => {
                if self.fetching.is_some() {
                    return;
                }
                self.fetching = Some(gif.id.clone());
                self.gifs.remember(&gif);
                if let Err(error) = self.store.record_pick(PickKind::Gif, &gif.id, &gif.title) {
                    self.notice = Some(error.to_string());
                }
                let (fetched, repaint) = (Arc::clone(&self.fetched), ctx.clone());
                let (id, page) = (gif.id.clone(), gif.page.clone());
                self.gifs.fetch(&gif, move |file| {
                    *fetched.lock().expect("chosen GIF") = Some(Fetched { id, page, file });
                    repaint.request_repaint_of(viewport());
                });
            }
        }
    }

    fn finish_gif(&mut self, ctx: &egui::Context) {
        let fetched = self.fetched.lock().expect("chosen GIF").take();
        // Closing the panel while a GIF loads cancels the choice.
        let Some(fetched) = fetched.filter(|gif| self.fetching.as_ref() == Some(&gif.id)) else {
            return;
        };
        self.fetching = None;
        match fetched.file {
            Ok(path) => {
                let page = fetched.page;
                self.insert(ctx, Insert::Gif { path, page }, self.pastes());
            }
            Err(error) => self.notice = Some(format!("{error:#}")),
        }
    }

    fn insert(&mut self, ctx: &egui::Context, insert: Insert, paste: bool) {
        if self.send(insert, paste) && !self.keep_open {
            self.dismiss(ctx);
        } else if self.keep_open {
            self.handed_back = Some(Instant::now());
            self.load();
        }
    }

    fn send(&mut self, insert: Insert, paste: bool) -> bool {
        let job = Job::Insert {
            insert,
            target: self.target.filter(|_| paste),
        };
        let sent = self.jobs.try_send(job).is_ok();
        if !sent {
            self.notice = Some("The clipboard is busy. Try again.".into());
        }
        sent
    }
}

fn scroll<R>(
    ui: &mut Ui,
    salt: impl std::hash::Hash,
    contents: impl FnOnce(&mut Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    ui.scope(|ui| {
        let animated = theme::motion_time(ui, 1.0) > 0.0;
        ui.spacing_mut().scroll = egui::style::ScrollStyle {
            bar_width: 10.0,
            floating_width: if animated { 3.0 } else { 10.0 },
            handle_min_length: 24.0,
            active_background_opacity: 0.0,
            active_handle_opacity: 0.0,
            interact_background_opacity: 0.9,
            interact_handle_opacity: 0.86,
            fade: egui::style::ScrollFadeStyle {
                size: 14.0,
                strength: if animated { 0.8 } else { 0.0 },
            },
            ..egui::style::ScrollStyle::floating()
        };
        let widgets = ui.visuals().widgets.clone();
        ui.visuals_mut().widgets.inactive.fg_stroke.color = LAVENDER;
        ui.visuals_mut().widgets.hovered.fg_stroke.color = LAVENDER;
        ui.visuals_mut().widgets.active.fg_stroke.color = LAVENDER;
        egui::ScrollArea::vertical()
            .id_salt(salt)
            .animated(animated)
            .content_margin(egui::Margin {
                right: 13,
                ..egui::Margin::ZERO
            })
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.visuals_mut().widgets = widgets;
                contents(ui)
            })
    })
    .inner
}

fn gif_tile_size(width: f32) -> egui::Vec2 {
    let width = (width - GIF_GAP * (GIF_COLUMNS - 1) as f32) / GIF_COLUMNS as f32;
    vec2(width, width * 0.75)
}

fn gif_tile_rect(origin: egui::Pos2, size: egui::Vec2, index: usize) -> Rect {
    let column = (index % GIF_COLUMNS) as f32;
    let row = (index / GIF_COLUMNS) as f32;
    Rect::from_min_size(
        origin + vec2(column, row) * (size + egui::Vec2::splat(GIF_GAP)),
        size,
    )
}

fn gif_tile_uv(texture: egui::Vec2, tile: egui::Vec2, zoom: f32) -> Rect {
    let ratio = (tile.x / tile.y) / (texture.x / texture.y);
    Rect::from_center_size(
        pos2(0.5, 0.5),
        vec2(ratio.min(1.0), ratio.recip().min(1.0)) / zoom,
    )
}

/// The closest tile in one direction. Rows may hold tiles of different widths.
fn nearest(tiles: &[Rect], from: usize, direction: egui::Vec2) -> usize {
    let Some(start) = tiles.get(from) else {
        return 0;
    };
    let mut best = (f32::INFINITY, from);
    for (index, tile) in tiles.iter().enumerate() {
        let offset = tile.center() - start.center();
        let ahead = offset.dot(direction);
        let aside = (offset - direction * ahead).length();
        let edge = if direction.x == 0.0 {
            start.height().min(tile.height())
        } else {
            start.width().min(tile.width())
        };
        // Left and right stay on the same line.
        if index == from || ahead < edge * 0.4 || (direction.y == 0.0 && aside > edge.max(20.0)) {
            continue;
        }
        let distance = ahead + aside * 2.0;
        if distance < best.0 {
            best = (distance, index);
        }
    }
    if best.1 == from && direction.y == 0.0 {
        // The end of a line continues on the next one.
        let next = if direction.x > 0.0 {
            from + 1
        } else {
            from.saturating_sub(1)
        };
        return next.min(tiles.len() - 1);
    }
    best.1
}

fn message(ui: &mut Ui, title: &str, text: &str) {
    ui.add_space(46.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(290.0);
        ui.label(theme::strong(title, 15.0, INK));
        ui.label(theme::text(text, 13.0, MUTED));
        ui.add_space(6.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_on_screen_and_opens_above_a_low_cursor() {
        let area = Some([0, 32, 1920, 1080]);
        let at = |anchor, scale| position(paste::Place { anchor, area }, scale).unwrap();
        assert_eq!(at(Some((300, 200)), 1.0), pos2(310.0, 210.0));
        let low = at(Some((1900, 1060)), 1.0);
        assert!(low.x + SIZE.x <= 1920.0 && low.y + SIZE.y < 1060.0);
        assert_eq!(at(None, 1.0).x, (1920.0 - SIZE.x) * 0.5);
        assert!(at(Some((1900, 1060)), 1.5).x + SIZE.x <= 1280.0);
        assert!(position(paste::Place::default(), 1.0).is_none());
    }

    #[test]
    fn arrow_keys_move_to_the_closest_tile() {
        let tiles: Vec<_> = (0..7)
            .map(|index| {
                Rect::from_min_size(
                    pos2((index % 3) as f32 * 40.0, (index / 3) as f32 * 40.0),
                    vec2(36.0, 36.0),
                )
            })
            .collect();
        assert_eq!(nearest(&tiles, 0, vec2(1.0, 0.0)), 1);
        assert_eq!(nearest(&tiles, 2, vec2(1.0, 0.0)), 3);
        assert_eq!(nearest(&tiles, 1, vec2(0.0, 1.0)), 4);
        assert_eq!(nearest(&tiles, 5, vec2(0.0, 1.0)), 6);
        assert_eq!(nearest(&tiles, 0, vec2(0.0, -1.0)), 0);
        assert_eq!(nearest(&[], 4, vec2(0.0, 1.0)), 0);
    }

    #[test]
    fn gif_rows_hold_three_tiles_and_crop_to_fit() {
        let size = gif_tile_size(342.0);
        let rect = |index| gif_tile_rect(pos2(0.0, 0.0), size, index);
        assert_eq!(rect(2).right(), 342.0);
        assert_eq!(rect(0).top(), rect(2).top());
        assert_eq!(rect(3).left(), rect(0).left());
        assert_eq!(rect(3).top(), rect(0).bottom() + GIF_GAP);

        let wide = gif_tile_uv(vec2(240.0, 120.0), size, 1.0);
        let tall = gif_tile_uv(vec2(120.0, 240.0), size, 1.0);
        assert!(wide.width() < 1.0 && wide.height() == 1.0);
        assert!(tall.width() == 1.0 && tall.height() < 1.0);
        assert_eq!(wide.center(), pos2(0.5, 0.5));
        assert!(wide.contains_rect(gif_tile_uv(vec2(240.0, 120.0), size, 1.1)));
    }

    #[test]
    fn scrollbar_reveals_at_the_edge_and_keeps_wheel_scrolling() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 280.0));
        let render = |events| {
            let mut area = Rect::NOTHING;
            let mut offset = 0.0;
            let frame = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(viewport),
                    ..Default::default()
                },
                |ui| {
                    let out = scroll(ui, "test", |ui| {
                        ui.add_space(920.0);
                    });
                    area = out.inner_rect;
                    offset = out.state.offset.y;
                },
            );
            let thumb = LAVENDER.gamma_multiply(0.86);
            let visible = frame
                .shapes
                .iter()
                .any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == thumb));
            (area, offset, visible)
        };
        let (area, _, visible) = render(vec![]);
        assert!(!visible);
        let middle = || egui::Event::PointerMoved(area.center());
        assert!(!render(vec![middle()]).2);
        let edge = egui::Event::PointerMoved(pos2(area.right() - 4.0, area.center().y));
        assert!(render(vec![edge]).2);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, -3.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        let (_, offset, visible) = render(vec![middle(), wheel]);
        assert!(offset > 0.0 && !visible);
    }

    #[test]
    fn tab_motion_follows_direction_and_respects_reduced_motion() {
        let ctx = egui::Context::default();
        let render = |page, time, reduce| {
            let mut state = (egui::Vec2::ZERO, 1.0);
            let _ = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    if reduce {
                        ui.style_mut().animation_time = 0.0;
                    }
                    state = theme::slide_in(ui, ui.id(), page, vec2(24.0, 0.0));
                },
            );
            state
        };
        assert_eq!(render(0, 0.0, false), (egui::Vec2::ZERO, 1.0));
        let (offset, opacity) = render(1, 0.1, false);
        assert!(offset.x > 0.0 && opacity < 1.0);
        assert_eq!(render(1, 0.4, false), (egui::Vec2::ZERO, 1.0));
        assert!(render(0, 0.5, false).0.x < 0.0);
        assert_eq!(render(1, 0.6, true), (egui::Vec2::ZERO, 1.0));
    }

    #[test]
    fn lists_have_groups_names_and_glyphs() {
        assert_eq!(KAOMOJI.groups.len(), 9);
        assert!(!KAOMOJI.find("shrug", 0).is_empty());
        assert!(
            SYMBOLS
                .find("peso", 0)
                .iter()
                .any(|entry| entry.value == "₱")
        );
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|fonts| {
                for entry in KAOMOJI.entries.iter().chain(&SYMBOLS.entries) {
                    assert!(
                        fonts.has_glyphs(&theme::font(17.0, false), entry.value),
                        "{} cannot be drawn",
                        entry.value
                    );
                }
            });
        });
    }
}
