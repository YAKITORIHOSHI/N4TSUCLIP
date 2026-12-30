use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Mesh,
    Painter, Pos2, Rect, Response, RichText, Shape, Stroke, StrokeKind, Ui, vec2,
};

pub const INK: Color32 = Color32::from_rgb(246, 245, 255);
pub const MUTED: Color32 = Color32::from_rgb(177, 184, 221);
pub const QUIET: Color32 = Color32::from_rgb(143, 153, 198);
pub const ACCENT: Color32 = Color32::from_rgb(116, 108, 220);
pub const LAVENDER: Color32 = Color32::from_rgb(185, 181, 255);
pub const GREEN: Color32 = Color32::from_rgb(105, 222, 173);
pub const AMBER: Color32 = Color32::from_rgb(247, 202, 133);
pub const RED: Color32 = Color32::from_rgb(255, 162, 176);
pub const LINE: Color32 = Color32::from_rgb(63, 71, 116);
pub const CARD: Color32 = Color32::from_rgb(43, 49, 89);
pub const PANEL: Color32 = Color32::from_rgb(32, 37, 71);
pub const WELL: Color32 = Color32::from_rgb(27, 32, 64);
pub const NAV: Color32 = Color32::from_rgb(27, 32, 63);
pub const CUSTOM_TITLE_BAR: bool = cfg!(any(target_os = "windows", target_os = "linux"));

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let code = fonts.families[&FontFamily::Monospace].clone();
    fonts.families.insert(code_font().family, code);
    fonts.font_data.insert(
        "Montserrat".into(),
        FontData::from_static(include_bytes!(
            "../../../src/fonts/Montserrat/static/Montserrat-Regular.ttf"
        ))
        .into(),
    );
    fonts.font_data.insert(
        "Montserrat Bold".into(),
        FontData::from_static(include_bytes!(
            "../../../src/fonts/Montserrat/static/Montserrat-Bold.ttf"
        ))
        .into(),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, "Montserrat".into());
    }
    // Kaomoji and symbols use characters that the other fonts lack.
    fonts.font_data.insert(
        "Symbols".into(),
        FontData::from_static(include_bytes!("../assets/symbols.ttf")).into(),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(1, "Symbols".into());
    }
    let mut strong = fonts.families[&FontFamily::Proportional].clone();
    strong.insert(0, "Montserrat Bold".into());
    fonts.families.insert(bold_family(), strong);
    ctx.set_fonts(fonts);

    // The colors below are for the dark theme, also when the system uses a light one.
    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = vec2(8.0, 7.0);
    style.spacing.button_padding = vec2(12.0, 7.0);
    style.spacing.interact_size = vec2(32.0, 30.0);
    // Combo boxes also create their own scroll areas.
    style.spacing.scroll = egui::style::ScrollStyle {
        bar_width: 0.0,
        bar_inner_margin: 0.0,
        floating_width: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.0,
        active_handle_opacity: 0.0,
        interact_handle_opacity: 0.0,
        ..egui::style::ScrollStyle::floating()
    };
    style.spacing.scroll.fade.strength = 0.0;
    style.visuals = egui::Visuals::dark();
    style.visuals.override_text_color = Some(INK);
    style.visuals.window_fill = PANEL;
    style.visuals.window_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.window_corner_radius = CornerRadius::same(15);
    style.visuals.panel_fill = PANEL;
    style.visuals.extreme_bg_color = WELL;
    style.visuals.faint_bg_color = CARD;
    style.visuals.widgets.inactive.bg_fill = CARD;
    style.visuals.widgets.inactive.weak_bg_fill = CARD;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, INK);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(65, 72, 125);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(65, 72, 125);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, LAVENDER);
    style.visuals.widgets.active.bg_fill = ACCENT;
    style.visuals.widgets.active.weak_bg_fill = ACCENT;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, LAVENDER);
    style.visuals.selection.bg_fill = Color32::from_rgb(87, 80, 183);
    style.visuals.selection.stroke = Stroke::new(1.0_f32, INK);
    ctx.set_global_style(style);
}

fn bold_family() -> FontFamily {
    FontFamily::Name("Montserrat Bold".into())
}

pub fn font(size: f32, bold: bool) -> FontId {
    FontId::new(
        size,
        if bold {
            bold_family()
        } else {
            FontFamily::Proportional
        },
    )
}

pub fn code_font() -> FontId {
    FontId::new(13.0, FontFamily::Name("Code".into()))
}

pub fn text(value: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(value).size(size).color(color)
}

pub fn strong(value: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(value).font(font(size, true)).color(color)
}

pub fn title(ui: &mut Ui, value: &str) {
    ui.label(strong(value, 17.0, INK));
}

pub fn button(label: &str) -> egui::Button<'static> {
    action_button(label, false)
}

pub fn action(ui: &mut Ui, label: &str, primary: bool) -> Response {
    ui.add(action_button(label, primary))
}

pub fn action_button(label: &str, primary: bool) -> egui::Button<'static> {
    action_button_text(strong(label, 13.0, INK), primary)
}

pub fn action_button_text(label: RichText, primary: bool) -> egui::Button<'static> {
    let button = egui::Button::new(label).corner_radius(7).frame(true);
    if primary {
        button
            .fill(ACCENT)
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(140, 132, 239)))
    } else {
        button
    }
}

pub fn vertical_scroll() -> egui::ScrollArea {
    egui::ScrollArea::vertical()
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
}

pub fn motion_time(ui: &Ui, seconds: f32) -> f32 {
    if ui.style().animation_time == 0.0 {
        0.0
    } else {
        seconds
    }
}

pub fn animate_position(ui: &Ui, id: egui::Id, target: f32, seconds: f32) -> f32 {
    let duration = motion_time(ui, seconds);
    let position = ui.ctx().animate_value_with_time(id, target, duration);
    if duration == 0.0 { target } else { position }
}

pub fn slide_in(ui: &Ui, id: egui::Id, page: usize, travel: egui::Vec2) -> (egui::Vec2, f32) {
    let now = ui.input(|input| input.time);
    let (started, direction) = ui.data_mut(|data| {
        let motion = data.get_temp_mut_or_insert_with(id, || (page, f64::NEG_INFINITY, 0.0));
        if page != motion.0 {
            *motion = (page, now, if page > motion.0 { 1.0 } else { -1.0 });
        }
        (motion.1, motion.2)
    });
    let duration = motion_time(ui, 0.26);
    if duration == 0.0 {
        return (egui::Vec2::ZERO, 1.0);
    }
    let remaining = (1.0 - ((now - started) as f32 / duration)).clamp(0.0, 1.0);
    if remaining > 0.0 {
        ui.request_repaint();
    }
    (
        travel * direction * remaining.powi(3),
        1.0 - 0.55 * remaining.powi(2),
    )
}

pub fn title_bar(ui: &mut Ui) {
    use egui::{Align, Layout, PointerButton, Sense, UiBuilder, ViewportCommand, pos2};

    if !CUSTOM_TITLE_BAR {
        return;
    }
    let window = ui.max_rect();
    let maximized = ui.input(|input| input.viewport().maximized.unwrap_or(false));
    let spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    ui.spacing_mut().item_spacing.y = spacing;
    let controls = Rect::from_min_max(
        pos2(bar.right() - 116.0, bar.top() + 3.0),
        bar.right_bottom() - vec2(9.0, 3.0),
    );
    let drag = Rect::from_min_max(
        bar.min + vec2(7.0, 7.0),
        pos2(controls.left(), bar.bottom()),
    );
    let title = ui.interact(drag, ui.id().with("window-drag"), Sense::click_and_drag());
    if title.double_clicked_by(PointerButton::Primary) {
        ui.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if title.drag_started_by(PointerButton::Primary) {
        ui.send_viewport_cmd(ViewportCommand::StartDrag);
    }
    let painter = ui.painter();
    painter.rect_filled(bar, 0, NAV);
    painter.hline(bar.x_range(), bar.bottom(), Stroke::new(1.0_f32, LINE));
    painter.text(
        bar.left_center() + vec2(24.0, 0.0),
        Align2::LEFT_CENTER,
        crate::desktop::APP_NAME,
        font(12.0, true),
        LAVENDER,
    );
    let mut buttons = ui.new_child(
        UiBuilder::new()
            .id_salt("window-controls")
            .max_rect(controls)
            .layout(Layout::right_to_left(Align::Center)),
    );
    buttons.spacing_mut().item_spacing.x = 3.0;
    let maximize = if maximized {
        (Icon::Restore, "Restore window")
    } else {
        (Icon::Maximize, "Maximize window")
    };
    for (icon, label, command) in [
        (Icon::Close, "Close window", ViewportCommand::Close),
        (
            maximize.0,
            maximize.1,
            ViewportCommand::Maximized(!maximized),
        ),
        (
            Icon::Minimize,
            "Minimize window",
            ViewportCommand::Minimized(true),
        ),
    ] {
        if icon_button(&mut buttons, icon, label, 30.0, false).clicked() {
            ui.send_viewport_cmd(command);
        }
    }
    if !maximized {
        resize_edges(ui, window);
    }
}

fn resize_edges(ui: &mut Ui, window: Rect) {
    use egui::{
        CursorIcon::{ResizeHorizontal, ResizeNeSw, ResizeNwSe, ResizeVertical},
        PointerButton,
        ResizeDirection::*,
        Sense, ViewportCommand, pos2,
    };

    let inner = window.shrink(7.0);
    let x = [window.left(), inner.left(), inner.right(), window.right()];
    let y = [window.top(), inner.top(), inner.bottom(), window.bottom()];
    for (column, row, direction, cursor) in [
        (1, 0, North, ResizeVertical),
        (1, 2, South, ResizeVertical),
        (0, 1, West, ResizeHorizontal),
        (2, 1, East, ResizeHorizontal),
        (0, 0, NorthWest, ResizeNwSe),
        (2, 0, NorthEast, ResizeNeSw),
        (0, 2, SouthWest, ResizeNeSw),
        (2, 2, SouthEast, ResizeNwSe),
    ] {
        let rect = Rect::from_min_max(pos2(x[column], y[row]), pos2(x[column + 1], y[row + 1]));
        let response = ui.interact(
            rect,
            ui.id().with(("window-resize", direction as u8)),
            Sense::drag(),
        );
        if response.on_hover_cursor(cursor).is_pointer_button_down_on()
            && ui.input(|input| input.pointer.button_pressed(PointerButton::Primary))
        {
            ui.send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

pub fn field<'a>(value: &'a mut String, hint: &str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(value)
        .hint_text(text(hint, 14.0, QUIET))
        .font(font(14.0, false))
        .margin(vec2(11.0, 9.0))
        .vertical_align(egui::Align::Center)
}

pub fn card(fill: Color32, padding: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(12)
        .inner_margin(egui::Margin::same(padding))
}

pub fn canvas(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

pub fn caption(
    painter: &Painter,
    point: Pos2,
    alignment: Align2,
    value: &str,
    size: f32,
    color: Color32,
) {
    painter.text(point, alignment, value, font(size, false), color);
}

pub fn status(ui: &mut Ui, name: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.3, color);
        ui.label(text(name, 12.0, color));
    });
}

pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(37.0, 20.0), egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, label)
    });
    let painter = ui.painter();
    let fill = if *on {
        ACCENT
    } else {
        Color32::from_rgb(65, 73, 116)
    };
    painter.rect(
        rect,
        10,
        fill,
        Stroke::new(1.0_f32, if response.has_focus() { LAVENDER } else { LINE }),
        StrokeKind::Inside,
    );
    let dx = if *on { 9.0 } else { -9.0 };
    painter.circle_filled(
        rect.center() + vec2(dx, 0.0),
        6.0,
        if *on { INK } else { MUTED },
    );
    response.on_hover_text(label)
}

#[derive(Clone, Copy)]
pub enum Icon {
    Home,
    History,
    Devices,
    Wifi,
    Settings,
    Clip,
    Text,
    Image,
    Message,
    Send,
    Inbox,
    Arrow,
    Copy,
    Close,
    Minimize,
    Maximize,
    Restore,
    Person,
    Power,
    Lock,
    Search,
    Emoji,
    Heart,
    Pin,
    Trash,
    More,
}

pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, size: f32, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    let active = selected || response.hovered() || response.has_focus();
    if active {
        ui.painter().rect_filled(
            rect,
            8,
            if selected {
                Color32::from_rgb(62, 67, 123)
            } else {
                CARD
            },
        );
    }
    let color = if !ui.is_enabled() {
        QUIET.gamma_multiply(0.6)
    } else if active {
        INK
    } else {
        MUTED
    };
    draw_icon(
        ui.painter(),
        rect.center(),
        if size < 32.0 { 15.0 } else { 18.0 },
        icon,
        color,
    );
    response.on_hover_text(label)
}

pub fn draw_icon(painter: &Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    let scale = size / 24.0;
    let point = |x: f32, y: f32| center + vec2((x - 12.0) * scale, (y - 12.0) * scale);
    let stroke = Stroke::new(1.75 * scale.max(0.8), color);
    let path = |points: &[(f32, f32)]| {
        painter.add(Shape::line(
            points.iter().map(|&(x, y)| point(x, y)).collect(),
            stroke,
        ));
    };
    let rect = |a: (f32, f32), b: (f32, f32), radius| {
        painter.rect_stroke(
            Rect::from_two_pos(point(a.0, a.1), point(b.0, b.1)),
            radius,
            stroke,
            StrokeKind::Middle,
        );
    };
    let circle = |x, y, r| {
        painter.circle_stroke(point(x, y), r * scale, stroke);
    };
    let dot = |x, y, r| {
        painter.circle_filled(point(x, y), r * scale, color);
    };
    match icon {
        Icon::Home => {
            path(&[(2.5, 11.0), (12.0, 3.0), (21.5, 11.0)]);
            path(&[
                (5.0, 10.0),
                (5.0, 21.0),
                (10.0, 21.0),
                (10.0, 15.0),
                (14.0, 15.0),
                (14.0, 21.0),
                (19.0, 21.0),
                (19.0, 10.0),
            ]);
        }
        Icon::History => {
            circle(12.0, 12.0, 9.0);
            path(&[(12.0, 7.0), (12.0, 12.0), (16.0, 14.5)]);
        }
        Icon::Devices => {
            rect((3.0, 4.0), (21.0, 16.0), 2);
            path(&[(9.0, 21.0), (15.0, 21.0)]);
            path(&[(12.0, 16.0), (12.0, 21.0)]);
        }
        Icon::Wifi => {
            for (radius, steps) in [(12.0_f32, 10), (8.0, 8), (4.0, 6)] {
                painter.add(Shape::line(
                    (0..=steps)
                        .map(|i| {
                            let angle = -2.38 + (i as f32 / steps as f32) * 1.62;
                            point(12.0 + radius * angle.cos(), 19.0 + radius * angle.sin())
                        })
                        .collect(),
                    stroke,
                ));
            }
            dot(12.0, 19.0, 1.2);
        }
        Icon::Settings => {
            let points: Vec<_> = (0..=32)
                .map(|n| {
                    let angle = std::f32::consts::TAU * n as f32 / 32.0;
                    let radius = if n % 4 == 0 || n % 4 == 3 { 8.0 } else { 10.0 };
                    point(12.0 + radius * angle.cos(), 12.0 + radius * angle.sin())
                })
                .collect();
            painter.add(Shape::line(points, stroke));
            circle(12.0, 12.0, 3.2);
        }
        Icon::Clip => {
            path(&[
                (8.0, 5.0),
                (4.0, 5.0),
                (4.0, 21.0),
                (20.0, 21.0),
                (20.0, 5.0),
                (16.0, 5.0),
            ]);
            rect((8.0, 3.0), (16.0, 7.0), 1);
            path(&[(8.0, 12.0), (16.0, 12.0)]);
            path(&[(8.0, 16.0), (14.0, 16.0)]);
        }
        Icon::Text => {
            path(&[
                (6.0, 21.0),
                (6.0, 3.0),
                (14.0, 3.0),
                (19.0, 8.0),
                (19.0, 21.0),
                (6.0, 21.0),
            ]);
            path(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]);
            path(&[(9.0, 12.0), (16.0, 12.0)]);
            path(&[(9.0, 16.0), (15.0, 16.0)]);
        }
        Icon::Image => {
            rect((3.0, 4.0), (21.0, 20.0), 2);
            circle(8.0, 9.0, 1.7);
            path(&[
                (4.0, 17.0),
                (10.0, 12.0),
                (14.0, 16.0),
                (17.0, 13.0),
                (20.0, 16.0),
            ]);
        }
        Icon::Message => {
            path(&[
                (4.0, 4.0),
                (20.0, 4.0),
                (20.0, 16.0),
                (10.0, 16.0),
                (4.0, 21.0),
                (4.0, 4.0),
            ]);
            path(&[(8.0, 9.0), (16.0, 9.0)]);
            path(&[(8.0, 12.5), (14.0, 12.5)]);
        }
        Icon::Send => {
            path(&[
                (3.0, 10.0),
                (21.0, 3.0),
                (14.0, 21.0),
                (11.0, 13.0),
                (3.0, 10.0),
            ]);
            path(&[(11.0, 13.0), (21.0, 3.0)]);
        }
        Icon::Inbox => {
            path(&[
                (3.0, 12.0),
                (6.0, 5.0),
                (18.0, 5.0),
                (21.0, 12.0),
                (21.0, 19.0),
                (3.0, 19.0),
                (3.0, 12.0),
                (8.0, 12.0),
                (9.0, 15.0),
                (15.0, 15.0),
                (16.0, 12.0),
                (21.0, 12.0),
            ]);
        }
        Icon::Arrow => {
            path(&[(5.0, 12.0), (19.0, 12.0)]);
            path(&[(13.0, 6.0), (19.0, 12.0), (13.0, 18.0)]);
        }
        Icon::Copy => {
            rect((8.5, 8.5), (21.0, 21.0), 2);
            path(&[
                (15.0, 5.0),
                (15.0, 3.0),
                (3.0, 3.0),
                (3.0, 15.0),
                (5.0, 15.0),
            ]);
        }
        Icon::Close => {
            path(&[(6.0, 6.0), (18.0, 18.0)]);
            path(&[(6.0, 18.0), (18.0, 6.0)]);
        }
        Icon::Minimize => path(&[(5.0, 15.0), (19.0, 15.0)]),
        Icon::Maximize => rect((5.0, 5.0), (19.0, 19.0), 1),
        Icon::Restore => {
            rect((4.0, 9.0), (15.0, 20.0), 1);
            path(&[
                (9.0, 7.0),
                (9.0, 4.0),
                (20.0, 4.0),
                (20.0, 15.0),
                (17.0, 15.0),
            ]);
        }
        Icon::Person => {
            circle(12.0, 7.5, 4.0);
            path(&[
                (4.0, 21.0),
                (4.5, 18.0),
                (6.0, 16.0),
                (8.5, 14.8),
                (12.0, 14.4),
                (15.5, 14.8),
                (18.0, 16.0),
                (19.5, 18.0),
                (20.0, 21.0),
            ]);
        }
        Icon::Power => {
            path(&[(12.0, 3.0), (12.0, 11.0)]);
            painter.add(Shape::line(
                (0..=16)
                    .map(|i| {
                        let angle = -0.91 + (i as f32 / 16.0) * 4.96;
                        point(12.0 + 8.5 * angle.cos(), 12.0 + 8.5 * angle.sin())
                    })
                    .collect(),
                stroke,
            ));
        }
        Icon::Lock => {
            rect((5.0, 11.0), (19.0, 21.0), 2);
            path(&[
                (8.0, 11.0),
                (8.0, 6.0),
                (10.0, 3.5),
                (14.0, 3.5),
                (16.0, 6.0),
                (16.0, 11.0),
            ]);
            dot(12.0, 15.5, 1.1);
        }
        Icon::Emoji => {
            circle(12.0, 12.0, 8.5);
            dot(9.0, 10.0, 1.0);
            dot(15.0, 10.0, 1.0);
            path(&[
                (8.5, 14.0),
                (10.0, 15.5),
                (12.0, 16.0),
                (14.0, 15.5),
                (15.5, 14.0),
            ]);
        }
        Icon::More => {
            for y in [6.0, 12.0, 18.0] {
                dot(12.0, y, 1.6);
            }
        }
        Icon::Heart => {
            path(&[
                (12.0, 20.5),
                (4.6, 13.2),
                (3.2, 10.2),
                (3.6, 7.2),
                (5.6, 5.0),
                (8.2, 4.7),
                (10.6, 5.9),
                (12.0, 8.0),
                (13.4, 5.9),
                (15.8, 4.7),
                (18.4, 5.0),
                (20.4, 7.2),
                (20.8, 10.2),
                (19.4, 13.2),
                (12.0, 20.5),
            ]);
        }
        Icon::Pin => {
            path(&[
                (9.0, 3.5),
                (15.0, 3.5),
                (14.5, 9.5),
                (17.5, 13.5),
                (6.5, 13.5),
                (9.5, 9.5),
                (9.0, 3.5),
            ]);
            path(&[(12.0, 13.5), (12.0, 21.0)]);
        }
        Icon::Trash => {
            path(&[(4.0, 6.5), (20.0, 6.5)]);
            path(&[(9.0, 6.5), (9.0, 3.5), (15.0, 3.5), (15.0, 6.5)]);
            path(&[(6.0, 6.5), (7.0, 20.5), (17.0, 20.5), (18.0, 6.5)]);
            path(&[(10.0, 10.5), (10.0, 16.5)]);
            path(&[(14.0, 10.5), (14.0, 16.5)]);
        }
        Icon::Search => {
            circle(10.0, 10.0, 5.5);
            path(&[(14.0, 14.0), (21.0, 21.0)]);
        }
    }
}
