use eframe::egui::{
    self, Align, Align2, Color32, Layout, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use n4tsuclip_core::{Direction, HistoryEntry, LanStatus, Stats, TransferState, now};

use crate::theme::{self, ACCENT, CARD, GREEN, INK, Icon, LAVENDER, LINE, MUTED, QUIET, WELL};

const SEND_COLOR: Color32 = Color32::from_rgb(146, 139, 255);
const RECEIVE_COLOR: Color32 = Color32::from_rgb(113, 207, 219);

#[derive(Clone, Copy, PartialEq)]
pub enum Window {
    Day,
    Week,
}

#[derive(Clone, Copy)]
pub enum Metric {
    Clips,
    Sent,
    Devices,
    Queued,
}

pub fn overview_columns(ui: &mut Ui, activity: impl FnOnce(&mut Ui)) -> Ui {
    let region = ui.available_rect_before_wrap();
    let side_width = (region.width() * 0.27).clamp(225.0, 279.0);
    let side_rect = Rect::from_min_max(pos2(region.right() - side_width, region.top()), region.max);
    let main_rect = Rect::from_min_max(region.min, pos2(side_rect.left() - 18.0, region.bottom()));
    let mut main = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(main_rect)
            .id_salt("overview_main"),
    );
    theme::vertical_scroll()
        .max_height(main_rect.height())
        .auto_shrink([false, false])
        .show(&mut main, |ui| {
            ui.set_min_width(ui.available_width());
            activity(ui);
        });
    let mut side = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(side_rect)
            .id_salt("overview_side"),
    );
    side.set_clip_rect(side.clip_rect().intersect(side_rect));
    ui.advance_cursor_after_rect(region);
    side
}

pub fn metrics(ui: &mut Ui, stats: Stats, peers: usize) -> Option<Metric> {
    let cards = [
        (Metric::Clips, "Clipboard items", stats.clips, Icon::Clip),
        (Metric::Sent, "Delivered", stats.sent, Icon::Send),
        (
            Metric::Devices,
            "Paired devices",
            peers as u64,
            Icon::Devices,
        ),
        (Metric::Queued, "Outbox", stats.queued, Icon::Inbox),
    ];
    let gap = 12.0;
    let width = (ui.available_width() - gap * 3.0) / 4.0;
    let mut target = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (metric, label, count, icon) in cards {
            let (rect, response) = ui.allocate_exact_size(vec2(width, 102.0), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    format!("{label}, {count}"),
                )
            });
            let primary = matches!(metric, Metric::Clips);
            let fill = if primary {
                if response.hovered() {
                    Color32::from_rgb(112, 108, 215)
                } else {
                    Color32::from_rgb(91, 86, 182)
                }
            } else if response.hovered() {
                Color32::from_rgb(54, 62, 110)
            } else {
                CARD
            };
            let painter = ui.painter();
            painter.rect(
                rect,
                11,
                fill,
                Stroke::new(1.0_f32, if response.has_focus() { LAVENDER } else { LINE }),
                StrokeKind::Inside,
            );
            if primary {
                let glow = painter.with_clip_rect(rect.shrink(2.0));
                let edge = rect.right() - 2.0;
                let bottom = rect.bottom() - 2.0;
                glow.add(Shape::convex_polygon(
                    vec![
                        pos2(edge - 69.0, bottom),
                        pos2(edge, bottom - 64.0),
                        pos2(edge, bottom),
                    ],
                    Color32::from_white_alpha(14),
                    Stroke::NONE,
                ));
            }
            let x = rect.left() + 14.0;
            painter.text(
                pos2(x, rect.top() + 14.0),
                Align2::LEFT_TOP,
                count,
                theme::font(29.0, true),
                INK,
            );
            painter.text(
                pos2(x, rect.bottom() - 15.0),
                Align2::LEFT_BOTTOM,
                label,
                theme::font(12.5, true),
                if primary { INK } else { MUTED },
            );
            theme::draw_icon(
                painter,
                pos2(rect.right() - 20.0, rect.top() + 24.0),
                16.0,
                icon,
                if primary { INK } else { LAVENDER },
            );
            if response.clicked() {
                target = Some(metric);
            }
        }
    });
    target
}

pub fn activity(ui: &mut Ui, history: &[HistoryEntry], window: &mut Window) {
    theme::card(Color32::from_rgb(37, 43, 81), 15).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            theme::title(ui, "Transfer activity");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(theme::button("7 days").selected(*window == Window::Week))
                    .clicked()
                {
                    *window = Window::Week;
                }
                if ui
                    .add(theme::button("24 hours").selected(*window == Window::Day))
                    .clicked()
                {
                    *window = Window::Day;
                }
            });
        });
        ui.horizontal(|ui| {
            theme::status(ui, "Delivered", SEND_COLOR);
            ui.add_space(7.0);
            theme::status(ui, "Received", RECEIVE_COLOR);
        });
        ui.add_space(2.0);

        let chart_width = ui.available_width();
        let (chart, response) = ui.allocate_exact_size(vec2(chart_width, 134.0), Sense::hover());
        let plot = Rect::from_min_max(chart.min + vec2(19.0, 9.0), chart.max - vec2(8.0, 22.0));
        let (sent, received) = series(history, *window);
        let peak = sent.iter().chain(&received).copied().max().unwrap_or(0);
        let top = peak.max(4).next_multiple_of(4);
        let painter = ui.painter();

        for step in 0..=4 {
            let y = egui::lerp(plot.bottom()..=plot.top(), step as f32 * 0.25);
            painter.hline(
                plot.x_range(),
                y,
                Stroke::new(1.0_f32, LINE.gamma_multiply(0.75)),
            );
            theme::caption(
                painter,
                pos2(plot.left() - 6.0, y),
                Align2::RIGHT_CENTER,
                &(top * step / 4).to_string(),
                10.0,
                QUIET,
            );
        }

        let labels = match window {
            Window::Day => ["24h ago", "18h", "12h", "6h", "Now"],
            Window::Week => ["7d ago", "5d", "3d", "1d", "Now"],
        };
        for (index, label) in labels.into_iter().enumerate() {
            let x = egui::lerp(plot.x_range(), index as f32 * 0.25);
            let align = if index == 0 {
                Align2::LEFT_TOP
            } else if index == 4 {
                Align2::RIGHT_TOP
            } else {
                Align2::CENTER_TOP
            };
            theme::caption(
                painter,
                pos2(x, plot.bottom() + 6.0),
                align,
                label,
                10.5,
                QUIET,
            );
        }

        if peak == 0 {
            let width = (plot.width() * 0.78).min(258.0);
            let empty = Rect::from_center_size(plot.center(), vec2(width, 32.0));
            painter.rect_filled(empty, 7, Color32::from_rgb(41, 47, 86));
            theme::caption(
                painter,
                empty.center(),
                Align2::CENTER_CENTER,
                "No transfers in this period",
                12.5,
                MUTED,
            );
            return;
        }

        let sent_points = render_series(plot, &sent, top);
        let received_points = render_series(plot, &received, top);
        let sent_curve = smooth(&sent_points);
        let received_curve = smooth(&received_points);
        let mut mesh = Mesh::default();
        for point in &sent_curve {
            mesh.colored_vertex(*point, SEND_COLOR.gamma_multiply(0.25));
            mesh.colored_vertex(pos2(point.x, plot.bottom()), Color32::TRANSPARENT);
        }
        for i in 0..sent_curve.len().saturating_sub(1) {
            let a = (i * 2) as u32;
            mesh.add_triangle(a, a + 1, a + 2);
            mesh.add_triangle(a + 1, a + 2, a + 3);
        }
        painter.add(Shape::mesh(mesh));
        painter.add(Shape::line(
            received_curve,
            Stroke::new(1.7_f32, RECEIVE_COLOR),
        ));
        painter.add(Shape::line(sent_curve, Stroke::new(2.0_f32, SEND_COLOR)));
        if let Some(hover) = response.hover_pos().filter(|point| plot.contains(*point)) {
            let index =
                ((hover.x - plot.left()) / plot.width() * (sent.len() - 1) as f32).round() as usize;
            let sent_point = sent_points[index];
            painter.vline(
                sent_point.x,
                plot.y_range(),
                Stroke::new(1.0_f32, LAVENDER.gamma_multiply(0.55)),
            );
            painter.circle_filled(sent_point, 3.0, SEND_COLOR);
            painter.circle_filled(received_points[index], 3.0, RECEIVE_COLOR);
            response.on_hover_text(format!(
                "{} delivered · {} received",
                sent[index], received[index]
            ));
        }
    });
}

fn series(history: &[HistoryEntry], window: Window) -> (Vec<u32>, Vec<u32>) {
    let (bins, span) = match window {
        Window::Day => (12, 2 * 3600),
        Window::Week => (7, 24 * 3600),
    };
    let end = now();
    let start = end - span * bins as i64;
    let mut sent = vec![0; bins];
    let mut received = vec![0; bins];
    for entry in history.iter().filter(|entry| entry.at >= start) {
        let index = ((entry.at - start) / span) as usize;
        let index = index.min(bins - 1);
        if entry.direction == Direction::Incoming {
            received[index] += 1;
        } else if entry.state == TransferState::Delivered {
            sent[index] += 1;
        }
    }
    (sent, received)
}

fn render_series(plot: Rect, counts: &[u32], peak: u32) -> Vec<Pos2> {
    counts
        .iter()
        .enumerate()
        .map(|(index, count)| {
            pos2(
                egui::lerp(plot.x_range(), index as f32 / (counts.len() - 1) as f32),
                egui::lerp(plot.bottom()..=plot.top(), *count as f32 / peak as f32),
            )
        })
        .collect()
}

fn smooth(points: &[Pos2]) -> Vec<Pos2> {
    let mut curve = Vec::new();
    for pair in points.windows(2) {
        for segment in 0..6 {
            let fraction = segment as f32 / 6.0;
            let eased = fraction * fraction * (3.0 - 2.0 * fraction);
            curve.push(pos2(
                egui::lerp(pair[0].x..=pair[1].x, fraction),
                egui::lerp(pair[0].y..=pair[1].y, eased),
            ));
        }
    }
    curve.extend(points.last().copied());
    curve
}

pub fn network_map(ui: &mut Ui, status: &LanStatus, reachable: usize) {
    let width = ui.available_width();
    let side_label_width = ["Direct IP", "Peers"]
        .into_iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.into(), theme::font(11.0, false), INK)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max);
    let radius = (width / 2.0 - side_label_width - 14.0).clamp(0.0, 65.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 2.0 * radius + 43.0), Sense::hover());
    let middle = rect.center();
    let p = ui.painter();
    p.circle_filled(middle, radius, Color32::from_rgb(50, 56, 102));
    for ring in [0.25, 0.5, 0.75, 1.0] {
        p.circle_stroke(middle, radius * ring, Stroke::new(1.0_f32, LINE));
    }
    p.hline(
        (middle.x - radius)..=(middle.x + radius),
        middle.y,
        Stroke::new(1.0_f32, LINE),
    );
    p.vline(
        middle.x,
        (middle.y - radius)..=(middle.y + radius),
        Stroke::new(1.0_f32, LINE),
    );

    let axes = [
        (vec2(0.0, -1.0), "mDNS", status.mdns.starts_with("Browsing")),
        (vec2(1.0, 0.0), "Direct IP", !status.interfaces.is_empty()),
        (
            vec2(0.0, 1.0),
            "Broadcast",
            status.broadcast.starts_with("Listening"),
        ),
        (vec2(-1.0, 0.0), "Peers", reachable > 0),
    ];
    let corners = axes
        .iter()
        .map(|(axis, _, active)| middle + *axis * radius * if *active { 0.82 } else { 0.2 })
        .collect::<Vec<_>>();
    let mut outline = Vec::new();
    for index in 0..corners.len() {
        let previous = corners[(index + 3) % 4];
        let current = corners[index];
        let next = corners[(index + 1) % 4];
        outline.push(current.lerp(previous, 0.22));
        outline.push(current);
        outline.push(current.lerp(next, 0.22));
    }
    p.add(Shape::convex_polygon(
        outline,
        Color32::from_rgba_unmultiplied(115, 126, 242, 47),
        Stroke::new(1.5_f32, Color32::from_rgb(129, 140, 246)),
    ));
    let hub = (radius * 0.32).min(17.0);
    p.circle_filled(middle, hub, WELL);
    p.circle_stroke(middle, hub, Stroke::new(1.0_f32, LINE));
    theme::draw_icon(p, middle, hub, Icon::Devices, LAVENDER);
    for ((axis, label, active), point) in axes.into_iter().zip(corners) {
        let edge = middle + axis * (radius + 12.0);
        let alignment = if axis.x == -1.0 {
            Align2::RIGHT_CENTER
        } else if axis.x == 1.0 {
            Align2::LEFT_CENTER
        } else {
            Align2::CENTER_CENTER
        };
        p.circle_filled(point, 3.2, if active { LAVENDER } else { QUIET });
        theme::caption(
            p,
            edge,
            alignment,
            label,
            11.0,
            if active { INK } else { QUIET },
        );
    }
}

pub fn network_reachability(ui: &mut Ui, reachable: usize) {
    let reachable_label = match reachable {
        0 => "No paired devices reachable".into(),
        1 => "1 paired device reachable".into(),
        count => format!("{count} paired devices reachable"),
    };
    ui.vertical_centered(|ui| {
        ui.label(theme::text(
            reachable_label,
            11.0,
            if reachable > 0 { GREEN } else { QUIET },
        ));
    });
}

pub fn lockup(ui: &mut Ui, status: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
        theme::draw_icon(ui.painter(), rect.center(), 13.0, Icon::Lock, ACCENT);
        ui.add(egui::Label::new(theme::text(status, 11.5, MUTED)).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_scroll_moves_only_the_center_column() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1060.0, 600.0));
        let render = |events| {
            let mut activity = Rect::NOTHING;
            let mut network = Rect::NOTHING;
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(viewport),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut side = overview_columns(ui, |ui| {
                        activity = ui.label("Transfer activity").rect;
                        ui.add_space(1200.0);
                    });
                    network = side.label("Local network").rect;
                },
            );
            (activity, network)
        };
        let wheel = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -240.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let before = render(Vec::new());
        render(wheel(before.1.center()));
        assert_eq!(render(Vec::new()), before);
        render(wheel(before.0.center()));
        let (activity, network) = render(Vec::new());
        assert!(activity.top() < before.0.top());
        assert_eq!(network, before.1);
    }
}
