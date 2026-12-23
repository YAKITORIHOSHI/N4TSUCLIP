use std::collections::BTreeMap;

use eframe::egui::{Rect, Ui, vec2};
use n4tsuclip_core::ConversationEntry;
use pulldown_cmark::{Event, Parser, TagEnd};

use super::markdown;

/// A bubble opens with about a screen of text and grows on request.
const EXCERPT: usize = 1000;
const LONGEST_BLOCK: usize = 4 * EXCERPT;
/// Laying out more than this on every frame slows the conversation down.
const LIMIT: usize = 96 * 1024;

pub(in crate::app) enum Document {
    Loading,
    Ready(Pages),
    Failed(String),
}

pub(in crate::app) struct Pages {
    excerpt: Option<String>,
    full: String,
    pub cut: bool,
    pub expanded: bool,
    size: Option<(f32, f32)>,
}

impl Pages {
    fn new(text: &str) -> Self {
        let cut = text.len() > LIMIT;
        let text = if cut {
            &text[..block_end(text, LIMIT, LIMIT)]
        } else {
            text
        };
        let end = block_end(text, EXCERPT, LONGEST_BLOCK);
        let colored = |text: &str| markdown::color_emoji(text).unwrap_or_else(|| text.to_owned());
        Self {
            excerpt: (text[end..].trim().len() > EXCERPT / 8).then(|| colored(&text[..end])),
            full: colored(text),
            cut,
            expanded: false,
            size: None,
        }
    }

    pub fn is_long(&self) -> bool {
        self.excerpt.is_some()
    }

    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
        self.size = None;
    }

    pub fn text(&self) -> &str {
        match &self.excerpt {
            Some(excerpt) if !self.expanded => excerpt,
            _ => &self.full,
        }
    }

    /// Reserves the known space without laying the text out while it is scrolled away.
    pub fn skip_hidden(&self, ui: &mut Ui) -> bool {
        let width = ui.available_width();
        let Some((_, height)) = self.size.filter(|(saved, _)| (saved - width).abs() < 0.5) else {
            return false;
        };
        let space = vec2(width, height);
        if ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, space)) {
            return false;
        }
        ui.allocate_space(space);
        true
    }

    pub fn measured(&mut self, width: f32, height: f32) {
        self.size = Some((width, height));
    }
}

#[derive(Default)]
pub(in crate::app) struct Documents(BTreeMap<i64, Document>);

impl Documents {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn retain(&mut self, messages: &[Vec<ConversationEntry>]) {
        self.0
            .retain(|row, _| messages.iter().flatten().any(|entry| entry.row == *row));
    }

    pub fn get_mut(&mut self, row: i64) -> Option<&mut Document> {
        self.0.get_mut(&row)
    }

    pub fn begin(&mut self, row: i64) {
        self.0.insert(row, Document::Loading);
    }

    pub fn finish(&mut self, row: i64, result: Result<String, String>) {
        // Leaving the conversation drops the entry before a slow read ends.
        if let Some(document) = self.0.get_mut(&row) {
            *document = match result {
                Ok(text) => Document::Ready(Pages::new(&text)),
                Err(error) => Document::Failed(error),
            };
        }
    }

    pub fn toggle(&mut self, row: i64) {
        if let Some(Document::Ready(pages)) = self.0.get_mut(&row) {
            pages.toggle();
        }
    }
}

/// Ends the text after a whole paragraph, list, table, or code block.
fn block_end(text: &str, target: usize, longest: usize) -> usize {
    let mut depth = 0;
    let mut end = 0;
    for (event, range) in Parser::new_ext(text, markdown::options()).into_offset_iter() {
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            if range.end > target && end != 0 {
                return end;
            }
            // A heading belongs with the text after it.
            if matches!(event, Event::End(TagEnd::Heading(_))) {
                continue;
            }
            end = range.end;
            if end > target {
                break;
            }
        }
        if range.start > longest {
            break;
        }
    }
    if end == 0 || end > longest {
        end = text.floor_char_boundary(longest.min(text.len()));
        end = text[..end].rfind('\n').map_or(end, |line| line + 1);
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_documents_open_with_whole_blocks() {
        let short = Pages::new("# Notes\n\nOne paragraph.");
        assert!(!short.is_long());
        assert_eq!(short.text(), "# Notes\n\nOne paragraph.");

        let code = format!("```\n{}```\n", "let x = 1;\n".repeat(60));
        let text = format!(
            "# Notes\n\n{}\n\n## Code\n\n{code}\nAfter the code.\n",
            "word ".repeat(260)
        );
        let mut pages = Pages::new(&text);
        assert!(pages.is_long());
        assert!(pages.text().trim_end().ends_with("word"));
        pages.toggle();
        assert_eq!(pages.text(), text);

        let mut huge = Pages::new(&"A line of text.\n\n".repeat(20_000));
        assert!(huge.cut);
        huge.toggle();
        assert!(huge.text().len() <= LIMIT);
        assert!(!Pages::new(&"x".repeat(LIMIT * 2)).text().is_empty());
        assert!(!Pages::new(&"é\n".repeat(LIMIT)).text().is_empty());
    }
}
