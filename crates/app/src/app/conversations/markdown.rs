use std::{borrow::Cow, collections::BTreeMap, fmt::Write as _, path::Path};

use eframe::egui::{self, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use n4tsuclip_core::{ConversationEntry, MAX_TEXT_BYTES};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation as _;

use super::emoji;
use crate::theme::{self, INK, LAVENDER};

#[derive(Default)]
pub(in crate::app) struct Renderer {
    cache: CommonMarkCache,
    chat: BTreeMap<i64, Chat>,
    document: Option<(i64, Option<String>)>,
}

enum Chat {
    Plain,
    Markdown,
    Colored(String),
}

impl Renderer {
    pub(super) fn clear_chat(&mut self) {
        self.chat.clear();
    }

    pub(super) fn retain_chat(&mut self, messages: &[Vec<ConversationEntry>]) {
        self.chat
            .retain(|row, _| messages.iter().flatten().any(|entry| entry.row == *row));
    }

    pub(super) fn chat(&mut self, ui: &mut Ui, row: i64, text: &str) {
        let content = self.chat.entry(row).or_insert_with(|| {
            if let Some(colored) = color_emoji(text) {
                Chat::Colored(colored)
            } else {
                let mut events = Parser::new_ext(text, options());
                if matches!(events.next(), Some(Event::Start(Tag::Paragraph)))
                    && matches!(events.next(), Some(Event::Text(value)) if value.as_ref() == text)
                    && matches!(events.next(), Some(Event::End(TagEnd::Paragraph)))
                    && events.next().is_none()
                {
                    Chat::Plain
                } else {
                    Chat::Markdown
                }
            }
        });
        match content {
            Chat::Plain => {
                ui.label(theme::text(text, 14.5, INK));
            }
            Chat::Markdown => render(ui, &mut self.cache, text),
            Chat::Colored(colored) => render(ui, &mut self.cache, colored),
        }
    }

    pub(in crate::app) fn document(&mut self, ui: &mut Ui, row: i64, text: &str) {
        if self.document.as_ref().is_none_or(|(open, _)| *open != row) {
            self.document = Some((row, color_emoji(text)));
        }
        let colored = self
            .document
            .as_ref()
            .and_then(|(_, value)| value.as_deref());
        render(ui, &mut self.cache, colored.unwrap_or(text));
    }
}

fn render(ui: &mut Ui, cache: &mut CommonMarkCache, text: &str) {
    ui.scope(|ui| {
        let style = ui.style_mut();
        style.visuals.override_text_color = Some(INK);
        style.visuals.widgets.active.fg_stroke.color = LAVENDER;
        style
            .text_styles
            .insert(egui::TextStyle::Body, theme::font(14.5, false));
        style.url_in_tooltip = true;
        CommonMarkViewer::new()
            .explicit_image_uri_scheme(true)
            .show(ui, cache, text);
    });
    // Shared Markdown can only open web links, and only after a click.
    ui.ctx().output_mut(|output| {
        output.commands.retain(|command| {
            !matches!(command, egui::OutputCommand::OpenUrl(link)
            if !(link.url.starts_with("https://") || link.url.starts_with("http://")))
        })
    });
}

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_DEFINITION_LIST
}

fn color_emoji(text: &str) -> Option<String> {
    if text.is_ascii() {
        return None;
    }
    let mut untouched = 0;
    let mut output = String::new();
    let mut literal = 0;
    let mut colored = 0;
    'events: for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Image { .. } | Tag::Link { .. }) => literal += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::Image | TagEnd::Link) => literal -= 1,
            Event::Text(_) if literal == 0 => {
                for (index, cluster) in text[range.clone()].grapheme_indices(true) {
                    if cluster.is_ascii() {
                        continue;
                    }
                    let Some((emoji_index, name, _)) = emoji::lookup(cluster) else {
                        continue;
                    };
                    let index = range.start + index;
                    output.push_str(&text[untouched..index]);
                    let _ = write!(
                        output,
                        "![{}]({})",
                        name.replace(['[', ']'], ""),
                        emoji::uri(emoji_index)
                    );
                    untouched = index + cluster.len();
                    // shortcut: cap inline artwork per message, use a virtualized renderer for larger documents.
                    colored += 1;
                    if colored == 512 {
                        break 'events;
                    }
                }
            }
            _ => {}
        }
    }
    if untouched == 0 {
        return None;
    }
    output.push_str(&text[untouched..]);
    Some(output)
}

fn extension(name: &str) -> Option<&str> {
    Path::new(name).extension().and_then(|ext| ext.to_str())
}

pub(in crate::app) fn is_markdown(name: &str) -> bool {
    extension(name)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

pub(super) fn is_previewable(name: &str) -> bool {
    is_markdown(name) || extension(name).is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
}

pub(super) fn preview(data: &[u8]) -> String {
    let bytes = &data[..data.len().min(MAX_TEXT_BYTES)];
    let text = if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        let little_endian = bytes[0] == 0xff;
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if little_endian {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect::<Vec<_>>();
        Cow::Owned(String::from_utf16_lossy(&units))
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
    };
    let mut text = text.into_owned();
    if data.len() > bytes.len() {
        text.push_str("\n\nPreview shows the first 1 MiB. Download the file to read the rest.");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_decodes_utf16_and_keeps_emoji_inside_code_literal() {
        assert_eq!(preview(b"\xff\xfe#\0 \0H\0i\0"), "# Hi");
        let markdown = "**Hi 👩🏽‍💻**\n\n`🫩` and [link 🫤](https://example.com)\n\n```\n😀\n```";
        let rendered = color_emoji(markdown).expect("color emoji in prose");
        assert!(
            rendered.starts_with("**Hi ![woman technologist: medium skin tone](n4tsuclip-emoji://")
        );
        assert!(rendered.ends_with("\n\n`🫩` and [link 🫤](https://example.com)\n\n```\n😀\n```"));
    }
}
