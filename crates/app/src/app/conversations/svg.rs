use eframe::egui::{self, Align2, Ui, pos2};

use crate::theme::{self, CARD, INK, QUIET, WELL};

pub(in crate::app) fn source_editor(ui: &mut Ui, row: i64, mut source: &str, height: f32) {
    let font = theme::code_font();
    let lines = source.split('\n').count();
    let digit_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
    let gutter_width = ((lines.ilog10() + 1) as f32 * digit_width + 16.0).ceil() as i8;

    theme::card(WELL, 6).show(ui, |ui| {
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        egui::ScrollArea::both()
            .id_salt(("svg-source", row))
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _| {
                    ui.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(text.as_str().to_owned(), font.clone(), INK)
                    })
                };
                let output = egui::TextEdit::multiline(&mut source)
                    .font(font.clone())
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .cursor_at_end(false)
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                        left: gutter_width,
                        right: 8,
                        top: 4,
                        bottom: 4,
                    }))
                    .layouter(&mut layouter)
                    .show(ui);

                let gutter = output
                    .response
                    .rect
                    .with_max_x(output.text_clip_rect.left() - 6.0);
                let painter = ui.painter_at(gutter);
                painter.rect_filled(gutter, 0, CARD);
                let origin = output.galley_pos.y;
                let clip = painter.clip_rect();
                let rows = &output.galley.rows;
                let first = rows.partition_point(|row| origin + row.rect().bottom() < clip.top());
                for (index, row) in rows.iter().enumerate().skip(first) {
                    let top = origin + row.pos.y;
                    if top > clip.bottom() {
                        break;
                    }
                    painter.text(
                        pos2(gutter.right() - 6.0, top),
                        Align2::RIGHT_TOP,
                        index + 1,
                        font.clone(),
                        QUIET,
                    );
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Event, Modifiers, RawInput, Rect, Shape, vec2};

    use super::*;

    #[test]
    fn source_editor_keeps_long_lines_scrollable_and_copies_literal_source() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let source = format!(
            "<svg>\n  <image href=\"data:image/png;base64,{}\"/>\n</svg>",
            "A".repeat(2048)
        );
        let frame = |events| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(340.0, 240.0))),
                    events,
                    ..Default::default()
                },
                |ui| source_editor(ui, 1, &source, 130.0),
            )
        };
        let code_position = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == source => {
                        assert_eq!(text.galley.rows.len(), 3);
                        assert!(text.galley.size().x > shape.clip_rect.width());
                        Some(text.pos)
                    }
                    _ => None,
                })
                .expect("literal source is visible")
        };
        let output = frame(Vec::new());
        let start = code_position(&output);
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "3")
        }));

        let pos = start + vec2(14.0, 6.0);
        for pressed in [true, false] {
            frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        frame(vec![
            Event::Text("modified".into()),
            Event::Paste("pasted".into()),
        ]);
        let copied = frame(vec![
            Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
            Event::Copy,
        ]);
        assert!(copied.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == &source)
        }));

        frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            phase: egui::TouchPhase::Move,
            delta: vec2(-260.0, 0.0),
            modifiers: Modifiers::NONE,
        }]);
        assert!(code_position(&frame(Vec::new())).x < start.x);
    }
}
