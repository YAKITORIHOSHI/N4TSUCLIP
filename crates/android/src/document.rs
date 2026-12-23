//! Turns a Markdown file into plain blocks that the app draws with its own text styles.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde_json::{Value, json};

/// A phone lays the whole document out in one bubble, so keep it bounded.
const LIMIT: usize = 48 * 1024;
const MAX_BLOCKS: usize = 600;

#[derive(Default)]
struct Builder {
    blocks: Vec<Value>,
    spans: Vec<Value>,
    bold: usize,
    italic: usize,
    strike: usize,
    link: Option<String>,
    lists: Vec<Option<u64>>,
    quotes: usize,
    marker: Option<String>,
    code: Option<String>,
    table: Vec<Vec<String>>,
    in_table: bool,
}

pub fn blocks(text: &str) -> Value {
    let mut end = text.len().min(LIMIT);
    let mut cut = text.len() > end;
    if cut {
        end = text.floor_char_boundary(end);
        end = text[..end].rfind('\n').unwrap_or(end);
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let mut builder = Builder::default();
    for event in Parser::new_ext(&text[..end], options) {
        builder.event(event);
        if builder.blocks.len() >= MAX_BLOCKS {
            cut = true;
            break;
        }
    }
    builder.flush("p", 0);
    json!({ "blocks": builder.blocks, "cut": cut })
}

impl Builder {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text, false),
            Event::Code(text) => self.text(&text, true),
            // HTML stays visible as text, because nothing here interprets it.
            Event::Html(text) | Event::InlineHtml(text) => self.text(&text, false),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => {
                self.flush("p", 0);
                self.blocks.push(json!({ "type": "rule" }));
            }
            Event::TaskListMarker(done) => {
                self.marker = Some(if done { "☑" } else { "☐" }.into());
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::Heading { .. } | Tag::HtmlBlock => self.flush("p", 0),
            Tag::BlockQuote(_) => {
                self.flush("p", 0);
                self.quotes += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush("p", 0);
                self.code = Some(String::new());
                if let CodeBlockKind::Fenced(_) = kind {
                    self.marker = None;
                }
            }
            Tag::List(start) => {
                self.flush("p", 0);
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush("p", 0);
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•".into(),
                });
            }
            Tag::Table(_) => {
                self.flush("p", 0);
                self.in_table = true;
            }
            Tag::TableHead | Tag::TableRow => self.table.push(Vec::new()),
            Tag::TableCell => {
                if let Some(row) = self.table.last_mut() {
                    row.push(String::new());
                }
            }
            Tag::Strong => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Strikethrough => self.strike += 1,
            // Shared documents can only open web links, and only after a tap.
            Tag::Link { dest_url, .. } => {
                self.link = (dest_url.starts_with("https://") || dest_url.starts_with("http://"))
                    .then(|| dest_url.into_string());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(level) => self.flush(
                "heading",
                match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    _ => 4,
                },
            ),
            TagEnd::Paragraph | TagEnd::Item | TagEnd::HtmlBlock => self.flush("p", 0),
            TagEnd::BlockQuote(_) => {
                self.flush("p", 0);
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.blocks
                        .push(json!({ "type": "code", "text": code.trim_end_matches('\n') }));
                }
            }
            TagEnd::List(_) => {
                self.flush("p", 0);
                self.lists.pop();
            }
            TagEnd::Table => {
                self.in_table = false;
                let rows = std::mem::take(&mut self.table);
                self.blocks.push(json!({ "type": "table", "rows": rows }));
            }
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => self.link = None,
            _ => {}
        }
    }

    fn text(&mut self, text: &str, code: bool) {
        if let Some(block) = &mut self.code {
            block.push_str(text);
        } else if self.in_table {
            if let Some(cell) = self.table.last_mut().and_then(|row| row.last_mut()) {
                cell.push_str(text);
            }
        } else {
            self.spans.push(json!({
                "text": text, "bold": self.bold > 0, "italic": self.italic > 0,
                "strike": self.strike > 0, "code": code, "link": self.link,
            }));
        }
    }

    fn flush(&mut self, kind: &str, level: usize) {
        let spans = std::mem::take(&mut self.spans);
        if spans.is_empty() {
            return;
        }
        self.blocks.push(json!({
            "type": kind, "level": level, "indent": self.lists.len(), "quote": self.quotes,
            "marker": self.marker.take(), "spans": spans,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_keep_their_structure_and_only_web_links() {
        let value = blocks(
            "# Plan\n\nShip **now** with [docs](https://example.com) and [no](javascript:alert(1)).\n\n\
             1. One\n   - [x] Nested\n2. Two\n\n> Quote\n\n```sh\nls\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n<script>x</script>\n",
        );
        let blocks = value["blocks"].as_array().unwrap();
        let kinds: Vec<_> = blocks
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["heading", "p", "p", "p", "p", "p", "code", "table", "p"]
        );
        assert_eq!(blocks[0]["level"], 1);
        assert_eq!(blocks[1]["spans"][1]["bold"], true);
        assert_eq!(blocks[1]["spans"][3]["link"], "https://example.com");
        assert_eq!(blocks[1]["spans"][5]["link"], Value::Null);
        assert_eq!(
            (&blocks[2]["marker"], &blocks[2]["indent"]),
            (&json!("1."), &json!(1))
        );
        assert_eq!(
            (&blocks[3]["marker"], &blocks[3]["indent"]),
            (&json!("☑"), &json!(2))
        );
        assert_eq!(blocks[4]["marker"], "2.");
        assert_eq!(blocks[5]["quote"], 1);
        assert_eq!(blocks[6]["text"], "ls");
        assert_eq!(blocks[7]["rows"], json!([["A", "B"], ["1", "2"]]));
        assert_eq!(value["cut"], false);
        assert_eq!(super::blocks(&"é\n\n".repeat(LIMIT))["cut"], true);
    }
}
