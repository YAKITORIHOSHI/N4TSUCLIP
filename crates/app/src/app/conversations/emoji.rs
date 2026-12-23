use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

use eframe::egui::{
    self, Color32, Galley, Rect, Ui, UiBuilder, load, pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    text_edit::TextEditOutput,
    vec2,
};
use n4tsuclip_core::{EMOJI_CATALOG, MAX_TEXT_BYTES};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::theme::{self, INK, MUTED};

const URI_PREFIX: &str = "n4tsuclip-emoji://";
const CELL: u32 = 32;
const ATLAS_COLUMNS: u32 = 64;
const COLUMNS: usize = 8;
const CATEGORIES: &[&str] = &[
    "All emojis",
    "Smileys & Emotion",
    "People & Body",
    "Animals & Nature",
    "Food & Drink",
    "Travel & Places",
    "Activities",
    "Objects",
    "Symbols",
    "Flags",
];

struct Emoji {
    symbol: &'static str,
    name: &'static str,
    keywords: String,
    category: &'static str,
}

static CATALOG: LazyLock<Vec<Emoji>> = LazyLock::new(|| {
    EMOJI_CATALOG
        .lines()
        .map(|line| {
            let (symbol, rest) = line.split_once('\t').expect("emoji symbol");
            let (name, category) = rest.split_once('\t').expect("emoji category");
            Emoji {
                symbol,
                name,
                keywords: name.to_lowercase(),
                category,
            }
        })
        .collect()
});

static BY_SYMBOL: LazyLock<HashMap<&str, usize>> = LazyLock::new(|| {
    CATALOG
        .iter()
        .enumerate()
        .map(|(index, emoji)| (emoji.symbol, index))
        .collect()
});

pub(crate) fn lookup(symbol: &str) -> Option<(usize, &'static str, &'static str)> {
    let symbol = if symbol == "❤" { "❤️" } else { symbol };
    let &index = BY_SYMBOL.get(symbol)?;
    let emoji = &CATALOG[index];
    Some((index, emoji.name, emoji.symbol))
}

pub(super) fn uri(index: usize) -> String {
    format!("{URI_PREFIX}{index}")
}

pub(crate) fn image(index: usize, size: f32) -> egui::Image<'static> {
    egui::Image::new(uri(index)).fit_to_exact_size(vec2(size, size))
}

pub(super) fn draft_editor(ui: &mut Ui, id: egui::Id, text: &mut String) -> TextEditOutput {
    let mut layout = |ui: &Ui, buffer: &dyn egui::TextBuffer, width| {
        color_layout(
            ui,
            buffer.as_str(),
            TextFormat::simple(theme::font(15.0, false), INK),
            TextWrapping {
                max_width: width,
                ..Default::default()
            },
        )
    };
    let output = egui::TextEdit::multiline(text)
        .id(id)
        .hint_text(theme::text("Write a message…", 15.0, MUTED))
        .font(theme::font(15.0, false))
        .text_color(INK)
        .frame(egui::Frame::NONE.inner_margin(3))
        .desired_rows(1)
        .desired_width(ui.available_width())
        .char_limit(MAX_TEXT_BYTES)
        .layouter(&mut layout)
        .show(ui);
    paint_emoji(
        ui,
        &output.galley,
        output.galley_pos - vec2(output.galley.rect.left(), 0.0),
        output.text_clip_rect,
        17.0,
    );
    output
}

pub(super) fn preview_label(ui: &mut Ui, text: &str) {
    let galley = color_layout(
        ui,
        text,
        TextFormat::simple(theme::font(12.0, false), MUTED),
        TextWrapping::truncate_at_width(ui.available_width()),
    );
    let (rect, response) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    let origin = rect.min - vec2(galley.rect.left(), 0.0);
    ui.painter().galley(origin, Arc::clone(&galley), MUTED);
    paint_emoji(ui, &galley, origin, rect, 14.0);
}

/// Emojis of one category, or matches from all of them when there is a search.
pub(crate) fn find(query: &str, category: usize) -> Vec<(&'static str, &'static str)> {
    let query = query.trim().to_lowercase();
    CATALOG
        .iter()
        .filter(|emoji| {
            if query.is_empty() {
                emoji.category == CATEGORIES[category]
            } else {
                query == emoji.symbol
                    || query
                        .split_whitespace()
                        .all(|word| emoji.keywords.contains(word))
            }
        })
        .map(|emoji| (emoji.symbol, emoji.name))
        .collect()
}

pub(crate) fn clip_text(ui: &Ui, text: &str, width: f32, rows: usize) -> Arc<Galley> {
    color_layout(
        ui,
        text,
        TextFormat::simple(theme::font(13.5, false), INK),
        TextWrapping {
            max_width: width,
            max_rows: rows,
            break_anywhere: false,
            ..Default::default()
        },
    )
}

pub(crate) fn paint_clip_text(ui: &mut Ui, galley: &Arc<Galley>, at: egui::Pos2) {
    let origin = at - vec2(galley.rect.left(), 0.0);
    let bounds = Rect::from_min_size(at, galley.size());
    ui.painter().galley(origin, Arc::clone(galley), INK);
    paint_emoji(ui, galley, origin, bounds, 15.0);
}

fn color_layout(ui: &Ui, text: &str, normal: TextFormat, wrap: TextWrapping) -> Arc<Galley> {
    ui.fonts_mut(|fonts| {
        let mut job = LayoutJob {
            wrap,
            ..Default::default()
        };
        if text.is_ascii() {
            job.append(text, 0.0, normal);
            return fonts.layout_job(job);
        }
        let font = &normal.font_id;
        let mut collapsed = TextFormat::simple(theme::font(0.01, false), Color32::TRANSPARENT);
        collapsed.line_height = Some(fonts.row_height(font));
        let mut start = 0;
        for (offset, symbol) in text.grapheme_indices(true) {
            if symbol.is_ascii() || lookup(symbol).is_none() {
                continue;
            }
            let first = symbol.chars().next().expect("nonempty grapheme");
            let first_width = fonts.glyph_width(font, first);
            if first_width <= 0.0 {
                continue;
            }
            job.append(&text[start..offset], 0.0, normal.clone());
            // Reserve one icon's width while keeping every character available to the editor.
            let mut slot = collapsed.clone();
            slot.font_id.size = font.size * ((font.size + 4.0) / first_width);
            job.append(&symbol[..first.len_utf8()], 0.0, slot);
            job.append(&symbol[first.len_utf8()..], 0.0, collapsed.clone());
            start = offset + symbol.len();
        }
        job.append(&text[start..], 0.0, normal);
        fonts.layout_job(job)
    })
}

fn paint_emoji(ui: &mut Ui, galley: &Galley, origin: egui::Pos2, bounds: Rect, size: f32) {
    if galley.job.text.is_ascii() {
        return;
    }
    let clip = ui.clip_rect().intersect(bounds);
    let mut overlay = ui.new_child(UiBuilder::new().max_rect(clip).id_salt("inline-emoji"));
    overlay.set_clip_rect(clip);
    let mut offset = 0;
    let mut emojis = galley
        .job
        .text
        .graphemes(true)
        .filter_map(|symbol| {
            let start = offset;
            offset += symbol.chars().count();
            lookup(symbol).map(|(index, _, _)| (start, index, symbol))
        })
        .peekable();
    let mut row_start = 0;
    for row in &galley.rows {
        let row_end = row_start + row.glyphs.len();
        let row_rect = row.rect().translate(origin.to_vec2());
        while let Some(&(start, index, symbol)) = emojis.peek() {
            if start >= row_end {
                break;
            }
            emojis.next();
            let glyph = &row.glyphs[start - row_start];
            if !symbol.starts_with(glyph.chr) {
                continue;
            }
            let size = glyph.advance_width.min(row_rect.height()).min(size);
            let center = pos2(
                row_rect.left() + glyph.pos.x + glyph.advance_width * 0.5,
                row_rect.center().y,
            );
            let rect = Rect::from_center_size(center, vec2(size, size));
            if size > 0.0 && clip.intersects(rect) {
                image(index, size).paint_at(&overlay, rect);
            }
        }
        row_start += row.char_count_including_newline();
    }
}

#[derive(Clone, Default)]
struct Picker {
    query: String,
    category: usize,
    show_categories: bool,
}

pub(super) fn popup(ui: &mut Ui, button: &egui::Response) -> Option<&'static str> {
    if button.clicked() {
        ui.data_mut(|data| data.remove::<Picker>(button.id));
    }
    egui::Popup::menu(button)
        .width(305.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let picked = picker(ui, button.id, None);
            if picked.is_some() {
                ui.close();
            }
            picked
        })
        .and_then(|response| response.inner)
}

pub(super) fn picker(ui: &mut Ui, id: egui::Id, current: Option<&str>) -> Option<&'static str> {
    ui.set_min_width(294.0);
    let mut state = ui
        .data(|data| data.get_temp::<Picker>(id))
        .unwrap_or_default();
    let search =
        ui.add(theme::field(&mut state.query, "Search emojis").desired_width(f32::INFINITY));
    let arrow = if state.show_categories { "▲" } else { "▼" };
    let label = format!("{}  {arrow}", CATEGORIES[state.category]);
    if ui
        .add(theme::button(&label).selected(state.show_categories))
        .clicked()
    {
        state.show_categories = !state.show_categories;
    }
    if search.changed() {
        state.show_categories = false;
    }
    if state.show_categories {
        // A nested combo box would replace this picker as the open popup.
        for (row, categories) in CATEGORIES.chunks(2).enumerate() {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - ui.spacing().item_spacing.x) * 0.5;
                for (column, &category) in categories.iter().enumerate() {
                    let index = row * 2 + column;
                    let button = theme::button(category)
                        .selected(state.category == index)
                        .truncate();
                    if ui
                        .add_sized([width, 30.0], button)
                        .on_hover_text(category)
                        .clicked()
                    {
                        state.category = index;
                        state.show_categories = false;
                        ui.ctx().request_repaint();
                    }
                }
            });
        }
        ui.data_mut(|data| data.insert_temp(id, state));
        return None;
    }
    let query = state.query.to_lowercase();
    let matches: Vec<_> = CATALOG
        .iter()
        .enumerate()
        .filter(|(_, emoji)| {
            (state.category == 0 || emoji.category == CATEGORIES[state.category])
                && (query == emoji.symbol
                    || query
                        .split_whitespace()
                        .all(|word| emoji.keywords.contains(word)))
        })
        .collect();
    let mut picked = None;
    if matches.is_empty() {
        ui.label(theme::text("No matching emojis", 12.5, MUTED));
    } else {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.spacing_mut().button_padding = vec2(3.0, 3.0);
        let grid = theme::vertical_scroll()
            .id_salt(id.with(("results", state.category)))
            .max_height(240.0);
        let grid = if search.changed() {
            grid.vertical_scroll_offset(0.0)
        } else {
            grid
        };
        grid.show_rows(ui, 33.0, matches.len().div_ceil(COLUMNS), |ui, rows| {
            for row in rows {
                ui.horizontal(|ui| {
                    for &(index, emoji) in matches.iter().skip(row * COLUMNS).take(COLUMNS) {
                        let selected = current == Some(emoji.symbol);
                        let button = ui.add_sized(
                            [32.0, 33.0],
                            egui::Button::image(image(index, 24.0).alt_text(emoji.name))
                                .selected(selected),
                        );
                        button.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::Button,
                                true,
                                selected,
                                emoji.name,
                            )
                        });
                        if button.on_hover_text(emoji.name).clicked() {
                            picked = Some(emoji.symbol);
                        }
                    }
                });
            }
        });
    }
    ui.data_mut(|data| data.insert_temp(id, state));
    picked
}

#[derive(Default)]
pub(in crate::app) struct Loader {
    atlas: OnceLock<image::RgbaImage>,
    cells: Mutex<HashMap<usize, egui::TextureHandle>>,
}

impl load::TextureLoader for Loader {
    fn id(&self) -> &str {
        module_path!()
    }

    fn load(
        &self,
        ctx: &egui::Context,
        uri: &str,
        _options: egui::TextureOptions,
        _size_hint: load::SizeHint,
    ) -> load::TextureLoadResult {
        let index = uri
            .strip_prefix(URI_PREFIX)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value < CATALOG.len())
            .ok_or(load::LoadError::NotSupported)?;
        let mut cells = self.cells.lock().expect("emoji textures");
        let cell = cells.entry(index).or_insert_with(|| {
            let atlas = self.atlas.get_or_init(|| {
                image::load_from_memory_with_format(
                    include_bytes!("../../../assets/emoji.png"),
                    image::ImageFormat::Png,
                )
                .expect("bundled emoji atlas")
                .into_rgba8()
            });
            let index = index as u32;
            let glyph = image::imageops::crop_imm(
                atlas,
                index % ATLAS_COLUMNS * CELL,
                index / ATLAS_COLUMNS * CELL,
                CELL,
                CELL,
            )
            .to_image();
            ctx.load_texture(
                uri,
                egui::ColorImage::from_rgba_unmultiplied([CELL as usize; 2], glyph.as_raw()),
                egui::TextureOptions::LINEAR,
            )
        });
        Ok(load::TexturePoll::Ready {
            texture: load::SizedTexture::new(cell.id(), vec2(20.0, 20.0)),
        })
    }

    fn forget(&self, uri: &str) {
        if let Some(index) = uri
            .strip_prefix(URI_PREFIX)
            .and_then(|value| value.parse().ok())
        {
            self.cells.lock().expect("emoji textures").remove(&index);
        }
    }

    fn forget_all(&self) {
        self.cells.lock().expect("emoji textures").clear();
    }

    fn byte_size(&self) -> usize {
        self.atlas.get().map_or(0, |atlas| atlas.as_raw().len())
            + self.cells.lock().expect("emoji textures").len() * (CELL * CELL * 4) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_a_category_keeps_the_emoji_popup_open() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.add_texture_loader(Arc::new(Loader::default()));
        let render = |events| {
            let mut open = false;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 700.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let trigger = theme::action(ui, "Insert emoji", false);
                    popup(ui, &trigger);
                    open = egui::Popup::is_id_open(
                        ui.ctx(),
                        egui::Popup::default_response_id(&trigger),
                    );
                },
            );
            (output, open)
        };
        let position = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text.starts_with(label) => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing button {label}"))
        };
        let click = |pos| {
            render(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            render(Vec::new())
        };
        let (output, _) = render(Vec::new());
        let (output, open) = click(position(&output, "Insert emoji"));
        assert!(open);
        let (output, open) = click(position(&output, "All emojis"));
        assert!(open);
        let (output, open) = click(position(&output, "Animals & Nature"));
        assert!(open);
        position(&output, "Animals & Nature");
        assert!(
            output.shapes.iter().any(
                |shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.brush.is_some())
            )
        );
    }

    #[test]
    fn draft_draws_full_color_emoji_without_changing_its_text() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.add_texture_loader(Arc::new(Loader::default()));
        let original = "Typing 🫩 a long draft 👩🏽‍💻\n🫟 together";
        let mut text = original.to_owned();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(112.0);
            let output = draft_editor(ui, egui::Id::new("draft-test"), &mut text);
            assert_eq!(output.galley.job.text, original);
            assert_eq!(output.galley.end().index, original.chars().count());
            assert!(output.galley.rows.len() >= 3);
        });
        let icons: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.brush.is_some() => Some(rect.rect),
                _ => None,
            })
            .collect();
        assert_eq!(icons.len(), 3);
        assert!(icons.iter().all(|rect| rect.width() >= 12.0));
        assert_eq!(text, original);
    }

    #[test]
    fn sidebar_preview_draws_emoji_with_the_color_atlas() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.add_texture_loader(Arc::new(Loader::default()));
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(112.0);
            preview_label(ui, "You · 😆 ❤ with a longer message");
        });
        let images = output.shapes.iter().filter(
            |shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.brush.is_some()),
        );
        assert_eq!(images.count(), 2);
    }
}
