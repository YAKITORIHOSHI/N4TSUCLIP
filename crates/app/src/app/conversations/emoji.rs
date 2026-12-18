use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, OnceLock},
};

use eframe::egui::{self, Ui, load, vec2};
use n4tsuclip_core::EMOJI_CATALOG;

use crate::theme::{self, MUTED};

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

pub(super) fn lookup(symbol: &str) -> Option<(usize, &'static str, &'static str)> {
    let &index = BY_SYMBOL.get(symbol)?;
    let emoji = &CATALOG[index];
    Some((index, emoji.name, emoji.symbol))
}

pub(super) fn uri(index: usize) -> String {
    format!("{URI_PREFIX}{index}")
}

pub(super) fn image(index: usize, size: f32) -> egui::Image<'static> {
    egui::Image::new(uri(index)).fit_to_exact_size(vec2(size, size))
}

#[derive(Clone, Default)]
struct Picker {
    query: String,
    category: usize,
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
    let previous_category = state.category;
    let search =
        ui.add(theme::field(&mut state.query, "Search emojis").desired_width(f32::INFINITY));
    egui::ComboBox::from_id_salt(id.with("category"))
        .selected_text(CATEGORIES[state.category])
        .show_ui(ui, |ui| {
            for (index, &category) in CATEGORIES.iter().enumerate() {
                if ui
                    .add(theme::button(category).selected(state.category == index))
                    .clicked()
                {
                    state.category = index;
                    ui.close();
                }
            }
        });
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
        let grid = egui::ScrollArea::vertical()
            .id_salt(id.with("results"))
            .max_height(240.0);
        let grid = if search.changed() || state.category != previous_category {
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
