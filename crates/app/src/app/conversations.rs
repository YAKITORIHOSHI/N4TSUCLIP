use std::{collections::BTreeMap, io::Write, path::Path, sync::Arc, thread};

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Align, Layout, Rect, TextureHandle, Ui, UiBuilder, vec2};
use n4tsuclip_core::{
    ConversationContent, ConversationEntry, ConversationSummary, Item, Kind, MAX_TEXT_BYTES, Peer,
    REACTIONS, Store, TransferState, decode_attachment, decode_png, is_svg, preview_text,
    render_svg,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{App, Dialog, Job, check_timestamp, desktop, format_bytes, image_texture, theme};
use crate::{
    desktop::DesktopEvent,
    theme::{ACCENT, AMBER, CARD, GREEN, INK, Icon, LAVENDER, MUTED, PANEL, QUIET, RED, WELL},
};

pub(super) mod document;
pub(super) mod emoji;
pub(super) mod markdown;
pub(super) mod svg;

const PAGE_SIZE: usize = 60;
const MESSAGE_MENU_SIZE: f32 = 26.0;

#[derive(Default)]
struct Draft {
    text: String,
    image: Option<Attachment>,
    file: Option<Attachment>,
    pasting: bool,
}

struct Attachment {
    file: Item,
    texture: Option<TextureHandle>,
}

enum Thumbnail {
    Loading,
    Ready(Option<TextureHandle>),
}

#[derive(Default)]
pub(super) struct Conversations {
    pub(super) selected: Option<Uuid>,
    drafts: BTreeMap<Uuid, Draft>,
    messages: Vec<Vec<ConversationEntry>>,
    summaries: Vec<ConversationSummary>,
    thumbnails: BTreeMap<i64, Thumbnail>,
    reaction_icons: Option<TextureHandle>,
    markdown: markdown::Renderer,
    documents: document::Documents,
    pub(super) backing_up: bool,
    issue: Option<String>,
    limit: usize,
    has_earlier: bool,
    pub(super) dirty: bool,
}

impl Conversations {
    fn select(&mut self, peer: Option<Uuid>) {
        if self.selected != peer {
            self.selected = peer;
            self.messages.clear();
            self.markdown.clear_chat();
            self.documents.clear();
            self.thumbnails
                .retain(|_, value| matches!(value, Thumbnail::Loading));
            self.limit = PAGE_SIZE;
            self.has_earlier = false;
            self.issue = None;
            self.dirty = true;
        }
    }

    pub(super) fn stage_file(&mut self, peer: Uuid, file: Item, texture: Option<TextureHandle>) {
        self.drafts.entry(peer).or_default().file = Some(Attachment { file, texture });
    }

    pub(super) fn finish_paste(&mut self, peer: Uuid, image: Option<(Item, TextureHandle)>) {
        if let Some(draft) = self.drafts.get_mut(&peer) {
            draft.pasting = false;
            if let Some((file, texture)) = image {
                draft.image = Some(Attachment {
                    file,
                    texture: Some(texture),
                });
            }
        }
    }

    pub(super) fn finish_thumbnail(&mut self, row: i64, texture: Option<TextureHandle>) {
        self.thumbnails.remove(&row);
        if self.messages.iter().flatten().any(|entry| entry.row == row) {
            self.thumbnails.insert(row, Thumbnail::Ready(texture));
        }
    }

    pub(super) fn finish_document(&mut self, row: i64, result: Result<String, String>) {
        self.documents.finish(row, result);
    }

    pub(super) fn release_notes(&mut self, ui: &mut Ui, text: &str) {
        self.markdown.document(ui, text);
    }

    /// Drafts live in memory only, so closing the app would lose them.
    pub(super) fn has_drafts(&self) -> bool {
        self.backing_up
            || self.drafts.values().any(|draft| {
                draft.pasting
                    || !draft.text.trim().is_empty()
                    || draft.image.is_some()
                    || draft.file.is_some()
            })
    }

    pub(super) fn refresh(&mut self, store: &Store, peers: &[Peer]) {
        self.drafts
            .retain(|id, _| peers.iter().any(|peer| peer.device.id == *id));
        if !peers
            .iter()
            .any(|peer| Some(peer.device.id) == self.selected)
        {
            self.select(peers.first().map(|peer| peer.device.id));
        }
        let Some(peer) = self.selected else { return };
        if !self.dirty
            && self.issue.is_none()
            && !self
                .messages
                .iter()
                .flatten()
                .any(|entry| entry.state.is_pending())
        {
            return;
        }
        self.dirty = false;
        match store
            .conversation(peer, self.limit + 1)
            .and_then(|entries| Ok((entries, store.conversation_summaries()?)))
        {
            Ok((entries, summaries)) => {
                let mut messages: Vec<Vec<ConversationEntry>> = Vec::new();
                for entry in entries {
                    if let Some(previous) = messages.last_mut()
                        && entry.message_group.is_some()
                        && previous[0].message_group == entry.message_group
                        && previous[0].outgoing == entry.outgoing
                    {
                        previous.push(entry);
                    } else {
                        messages.push(vec![entry]);
                    }
                }
                self.has_earlier = messages.len() > self.limit;
                if self.has_earlier {
                    messages.remove(0);
                }
                self.messages = messages;
                self.markdown.retain_chat(&self.messages);
                self.documents.retain(&self.messages);
                self.summaries = summaries;
                self.issue = None;
            }
            Err(error) => self.issue = Some(error.to_string()),
        }
    }
}

impl App {
    pub(super) fn conversations_page(&mut self, ui: &mut Ui, height: f32) {
        if self.conversations.dirty {
            self.conversations.refresh(&self.store, &self.view.peers);
        }
        if self.view.peers.is_empty() {
            theme::card(CARD, 16).show(ui, |ui| {
                theme::title(ui, "No paired devices");
                ui.label(theme::text(
                    "Pair another device to send messages and files.",
                    14.0,
                    MUTED,
                ));
            });
            return;
        }

        let width = ui.available_width();
        let sidebar = (width * 0.26).clamp(194.0, 286.0);
        let sidebar_card = theme::card(PANEL, 10);
        let chat_card = theme::card(WELL, 14);
        let chat_width =
            width - sidebar - ui.spacing().item_spacing.x - chat_card.total_margin().sum().x;
        let panel_height = (height - 28.0).max(310.0);
        ui.horizontal_top(|ui| {
            let mut selected = self.conversations.selected;
            sidebar_card.show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(sidebar - sidebar_card.total_margin().sum().x);
                    ui.set_height(panel_height + 8.0);
                    theme::title(ui, "Paired devices");
                    theme::vertical_scroll()
                        .id_salt("conversation-peers")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut peers = self
                                .view
                                .peers
                                .iter()
                                .map(|peer| {
                                    let summary = self
                                        .conversations
                                        .summaries
                                        .iter()
                                        .find(|item| item.peer == peer.device.id);
                                    (peer, summary)
                                })
                                .collect::<Vec<_>>();
                            peers.sort_by_key(|(_, summary)| {
                                std::cmp::Reverse(summary.map(|item| item.at))
                            });
                            for (device, summary) in peers {
                                let id = device.device.id;
                                let online =
                                    self.lan.presence(id).is_some_and(|status| status.reachable);
                                if peer_row(
                                    ui,
                                    device,
                                    summary,
                                    self.conversations.selected == Some(id),
                                    online,
                                ) {
                                    selected = Some(id);
                                }
                            }
                        });
                });
            });
            self.conversations.select(selected);
            if self.conversations.dirty {
                self.conversations.refresh(&self.store, &self.view.peers);
            }
            if let Some(peer) = self.conversations.selected {
                chat_card.show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(chat_width);
                        ui.set_height(panel_height);
                        self.conversation_panel(ui, peer);
                    });
                });
            }
        });
    }

    fn conversation_panel(&mut self, ui: &mut Ui, peer: Uuid) {
        let name = self
            .view
            .peers
            .iter()
            .find(|entry| entry.device.id == peer)
            .map_or("Device", |entry| entry.device.name.as_str());
        let online = self
            .lan
            .presence(peer)
            .is_some_and(|status| status.reachable);
        let cloud = self
            .view
            .peers
            .iter()
            .find(|entry| entry.device.id == peer)
            .is_some_and(Peer::is_online_peer);
        let relay_issue = self.lan.online_status().issue;
        let mut backup = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.conversations.backing_up {
                    ui.spinner().on_hover_text("Preparing conversation backup");
                    ui.label(theme::text("Backing up…", 12.5, MUTED));
                } else {
                    backup = ui
                        .add_enabled(
                            !self.conversations.messages.is_empty(),
                            theme::button("Back up"),
                        )
                        .on_hover_text(
                            "Save a readable copy of this conversation and its attachments",
                        )
                        .clicked();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    theme::status(
                        ui,
                        if cloud && relay_issue.is_some() {
                            "Online relay · reconnecting"
                        } else if cloud {
                            "Online relay"
                        } else if online {
                            "LAN"
                        } else {
                            "LAN offline"
                        },
                        if cloud && relay_issue.is_some() {
                            AMBER
                        } else if cloud {
                            LAVENDER
                        } else if online {
                            GREEN
                        } else {
                            QUIET
                        },
                    );
                    ui.add(egui::Label::new(theme::strong(name, 17.0, INK)).truncate())
                        .on_hover_text(name);
                });
            });
        });
        if backup {
            self.choose_backup(ui.ctx(), peer);
        }
        ui.separator();
        let composer_size = ui.id().with("composer-height");
        let height = ui
            .data(|data| data.get_temp::<f32>(composer_size))
            .unwrap_or(74.0);
        let log_height = (ui.available_height() - height - ui.spacing().item_spacing.y).max(0.0);
        let mut log = message_log_region(ui, log_height);
        self.message_log(&mut log, peer, log_height, cloud);
        let measured = ui
            .scope(|ui| self.message_input(ui, peer))
            .response
            .rect
            .height();
        if (measured - height).abs() > 0.5 {
            ui.data_mut(|data| data.insert_temp(composer_size, measured));
            ui.ctx().request_repaint();
        }
    }

    fn message_log(&mut self, ui: &mut Ui, peer: Uuid, height: f32, cloud: bool) {
        let icons = self.conversations.reaction_icons.get_or_insert_with(|| {
            let sprite = decode_png(include_bytes!("../../assets/reactions.png"))
                .expect("embedded reaction icons");
            image_texture(ui.ctx(), "reaction-icons".into(), sprite)
        });
        let focused = self.dialog.is_none() && ui.is_enabled() && ui.input(|input| input.focused);
        let mut seen = Vec::new();
        let mut action = None;
        let mut load_earlier = false;
        let mut thumbnails = Vec::new();
        let mut opening = Vec::new();
        let loading = self
            .conversations
            .thumbnails
            .values()
            .filter(|value| matches!(value, Thumbnail::Loading))
            .count();
        theme::vertical_scroll()
            .id_salt(("conversation-log", peer))
            .max_height(height)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let row_width = ui.available_width();
                if let Some(issue) = &self.conversations.issue {
                    ui.label(theme::text(issue, 13.0, RED));
                } else if self.conversations.messages.is_empty() {
                    ui.label(theme::text(
                        "Send a message or attach a file to start the conversation.",
                        14.0,
                        MUTED,
                    ));
                }
                if self.conversations.has_earlier {
                    load_earlier = theme::action(ui, "Load earlier messages", false).clicked();
                }
                for message in &self.conversations.messages {
                    let first = &message[0];
                    let key = (
                        first.message_group,
                        first.outgoing,
                        first.message_group.is_none().then_some(first.row),
                    );
                    ui.push_id(key, |ui| {
                        ui.set_width(row_width);
                        let gap = ui.spacing().item_spacing.x;
                        let bounds =
                            (row_width - MESSAGE_MENU_SIZE - gap - 22.0).clamp(30.0, 544.0);
                        let width =
                            message_width(ui, message, &self.conversations.thumbnails, bounds);
                        let bubble = message_bubble(ui, first.outgoing, width, |ui| {
                            for entry in message {
                                match &entry.content {
                                    ConversationContent::Text(text) => {
                                        self.conversations.markdown.chat(ui, entry.row, text);
                                    }
                                    ConversationContent::File { name, size }
                                        if markdown::is_markdown(name) =>
                                    {
                                        let area = document_message(
                                            ui,
                                            entry.row,
                                            name,
                                            *size,
                                            &mut self.conversations.documents,
                                            &mut self.conversations.markdown,
                                            &mut action,
                                        );
                                        if self.conversations.documents.get_mut(entry.row).is_none()
                                            && opening.len() < 2
                                            && ui.is_rect_visible(area.expand(180.0))
                                        {
                                            opening.push(entry.row);
                                        }
                                    }
                                    ConversationContent::File { name, size } => {
                                        let picture = self.conversations.thumbnails.get(&entry.row);
                                        let caption = attachment_message(
                                            ui,
                                            entry.row,
                                            name,
                                            *size,
                                            picture,
                                            &mut action,
                                        );
                                        if picture.is_none()
                                            && image_name(name)
                                            && loading + thumbnails.len() < 2
                                            && ui.is_rect_visible(caption.expand(180.0))
                                        {
                                            thumbnails.push(entry.row);
                                        }
                                    }
                                }
                            }
                            show_reactions(ui, first, icons);
                        });
                        let menu_x = if first.outgoing {
                            bubble.left() - gap - MESSAGE_MENU_SIZE * 0.5
                        } else {
                            bubble.right() + gap + MESSAGE_MENU_SIZE * 0.5
                        };
                        let menu_rect = Rect::from_center_size(
                            egui::pos2(menu_x, bubble.center().y),
                            egui::Vec2::splat(MESSAGE_MENU_SIZE),
                        );
                        let mut menu =
                            ui.new_child(UiBuilder::new().max_rect(menu_rect).id_salt("actions"));
                        message_menu(
                            &mut menu,
                            message,
                            icons,
                            self.conversations.backing_up,
                            cloud,
                            &mut action,
                        );
                        if focused && ui.clip_rect().intersect(bubble).height() >= 16.0 {
                            seen.extend(
                                message
                                    .iter()
                                    .filter(|entry| !entry.outgoing && !entry.seen)
                                    .map(|entry| entry.row),
                            );
                        }
                    });
                }
            });
        for row in thumbnails {
            self.load_thumbnail(ui.ctx(), row);
        }
        for row in opening {
            self.conversations.documents.begin(row);
            self.read_text(ui.ctx(), row, |row, result| DesktopEvent::Document {
                row,
                result,
            });
        }
        if load_earlier {
            self.conversations.limit += PAGE_SIZE;
            self.conversations.dirty = true;
            ui.ctx().request_repaint();
        }
        if !seen.is_empty() {
            match self.store.mark_seen(&seen) {
                Ok(true) => {
                    self.conversations.dirty = true;
                    self.lan.wake_conversations();
                }
                Ok(false) => {}
                Err(error) => self.toast(error.to_string(), true),
            }
        }
        if focused
            && self
                .conversations
                .summaries
                .iter()
                .any(|entry| entry.peer == peer && entry.unread_reaction)
        {
            match self.store.mark_reactions_seen(peer) {
                Ok(changed) => self.conversations.dirty |= changed,
                Err(error) => self.toast(error.to_string(), true),
            }
        }
        match action {
            Some(MessageAction::PreviewImage(row, name, texture)) => {
                self.dialog = Some(Dialog::AttachmentImage { row, name, texture });
            }
            Some(MessageAction::Resize(row)) => self.conversations.documents.toggle(row),
            Some(MessageAction::PreviewText(row, name)) => self.preview_text(ui.ctx(), row, name),
            Some(MessageAction::Download(row, name)) => self.save_attachment(ui.ctx(), row, &name),
            Some(MessageAction::CopyText(text)) => self.clipboard_job(Job::CopyText(text)),
            Some(MessageAction::Retry(row)) => {
                let result = self.store.retry_message(row);
                self.conversations.dirty = true;
                self.lan.wake_outbox();
                self.report(result, "Retrying message");
            }
            Some(MessageAction::Copy(row)) => self.clipboard_job(Job::CopyAttachmentImage(row)),
            Some(MessageAction::Cancel(row)) => {
                self.cancel_transfer(row);
            }
            Some(MessageAction::Unsend(row, for_all)) => {
                let result = self.store.unsend(row, for_all);
                if result.is_ok() {
                    self.conversations.dirty = true;
                    self.lan.wake_outbox();
                    if for_all {
                        self.lan.wake_conversations();
                    }
                }
                self.report(
                    result,
                    if for_all {
                        "Removal queued"
                    } else {
                        "Message removed"
                    },
                );
            }
            Some(MessageAction::React(row, emoji)) => {
                let result = self.store.react(row, emoji);
                self.conversations.dirty = true;
                self.lan.wake_conversations();
                self.report(result, "");
            }
            None => {}
        }
    }

    fn message_input(&mut self, ui: &mut Ui, peer: Uuid) {
        let mut attach = false;
        let mut paste = false;
        let mut paste_button = false;
        let mut send = false;
        let enabled = !self.conversations.backing_up && self.dialog.is_none();
        let draft = self.conversations.drafts.entry(peer).or_default();
        ui.add_enabled_ui(enabled, |ui| {
            theme::card(CARD, 8).corner_radius(12).show(ui, |ui| {
                let width = ui.available_width();
                ui.set_width(width);
                if draft.image.is_some() || draft.file.is_some() {
                    ui.horizontal_wrapped(|ui| {
                        ui.push_id("clipboard", |ui| {
                            draft_attachment(ui, &mut draft.image, "Remove clipboard image")
                        });
                        ui.push_id("file", |ui| {
                            draft_attachment(ui, &mut draft.file, "Remove attached file")
                        });
                    });
                }

                let id = ui.make_persistent_id(("message-input", peer));
                let shortcut = ui.is_enabled()
                    && ui.memory(|mem| mem.has_focus(id))
                    && ui.input_mut(take_send_shortcut);
                let output = theme::vertical_scroll()
                    .max_height(76.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| emoji::draft_editor(ui, id, &mut draft.text))
                    .inner;
                paste = ui.is_enabled()
                    && !draft.pasting
                    && output.response.has_focus()
                    && ui.input(|input| {
                        input.events.iter().any(|event| {
                            matches!(event, egui::Event::Paste(_))
                        // egui-winit consumes paste presses even when the clipboard has no text.
                        || matches!(event, egui::Event::Key { key, pressed: false, modifiers, .. }
                            if *key == egui::Key::Paste
                                || *key == egui::Key::V && modifiers.command
                                || cfg!(windows) && *key == egui::Key::Insert && modifiers.shift)
                        })
                    });

                let mut inserted = None;
                ui.horizontal(|ui| {
                    ui.set_width(width);
                    attach = theme::action(ui, "+  Attach file", false).clicked();
                    let pick = theme::icon_button(ui, Icon::Emoji, "Insert emoji", 29.0, false);
                    inserted = emoji::popup(ui, &pick);
                    paste_button = ui
                        .add_enabled_ui(!draft.pasting, |ui| {
                            theme::icon_button(
                                ui,
                                Icon::Image,
                                "Paste clipboard image",
                                29.0,
                                false,
                            )
                            .clicked()
                        })
                        .inner;
                    if draft.pasting {
                        ui.spinner().on_hover_text("Reading clipboard");
                    }
                    let can_send = !draft.pasting
                        && !paste
                        && !paste_button
                        && (!draft.text.trim().is_empty()
                            || draft.image.is_some()
                            || draft.file.is_some());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        send = ui
                            .add_enabled_ui(can_send, |ui| {
                                theme::action(ui, "Send", true)
                                    .on_hover_text("Send message (Alt + Enter or Ctrl/⌘ + Enter)")
                                    .clicked()
                            })
                            .inner
                            || can_send && shortcut;
                    });
                });
                if let Some(symbol) = inserted {
                    insert_emoji(ui, &mut draft.text, output, symbol);
                } else if send {
                    output.response.request_focus();
                }
            });
        });
        if paste || paste_button {
            let result = self.clipboard.send(Job::StageImage {
                peer,
                explicit: paste_button,
            });
            draft.pasting = result.is_ok();
            self.report(result, "");
        } else if send {
            let result = (|| {
                let text = (!draft.text.trim().is_empty())
                    .then(|| Item::text(Kind::Chat, draft.text.as_str()))
                    .transpose()?;
                let batch = text
                    .iter()
                    .chain(draft.image.iter().map(|entry| &entry.file))
                    .chain(draft.file.iter().map(|entry| &entry.file))
                    .collect::<Vec<_>>();
                self.store.queue_items(peer, &batch)?;
                Ok(())
            })();
            if result.is_ok() {
                *draft = Draft::default();
                self.conversations.dirty = true;
                self.lan.wake_outbox();
                ui.ctx().request_repaint();
            }
            self.report(result, "");
        }
        if attach {
            self.choose_attachment(ui.ctx(), peer);
        }
    }

    fn choose_backup(&mut self, ctx: &egui::Context, peer: Uuid) {
        let repaint = ctx.clone();
        let events = self.ui_events.clone();
        let store = Arc::clone(&self.store);
        let mut dialog = self
            .file_dialog
            .clone()
            .set_title("Choose where to save the conversation backup");
        if let Some(dirs) = directories::UserDirs::new() {
            let documents = dirs
                .document_dir()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| dirs.home_dir().join("Documents"));
            dialog = dialog.set_directory(&documents);
            #[cfg(target_os = "linux")]
            if let Some(folder) = documents.join("").to_str() {
                // rfd's Zenity fallback only forwards the filename hint.
                dialog = dialog.set_file_name(folder);
            }
        }
        if self.select_path(ctx, dialog, rfd::FileDialog::pick_folder, move |folder| {
            let result = folder
                .map(|folder| store.backup_conversation(peer, &folder))
                .transpose();
            desktop::signal(&events, &repaint, DesktopEvent::BackupFinished(result));
        }) {
            self.conversations.backing_up = true;
        }
    }

    fn preview_text(&mut self, ctx: &egui::Context, row: i64, name: String) {
        let image = match self.conversations.thumbnails.get(&row) {
            Some(Thumbnail::Ready(texture)) => texture.clone(),
            _ => None,
        };
        self.dialog = Some(Dialog::AttachmentText {
            row,
            name,
            text: None,
            image,
            show_source: false,
        });
        self.read_text(ctx, row, |row, result| DesktopEvent::TextPreview {
            row,
            result,
        });
    }

    fn read_text(
        &self,
        ctx: &egui::Context,
        row: i64,
        event: fn(i64, Result<String>) -> DesktopEvent,
    ) {
        let ctx = ctx.clone();
        let store = Arc::clone(&self.store);
        let events = self.ui_events.clone();
        thread::spawn(move || {
            let result = store.item(row).and_then(|item| {
                ensure!(item.kind() == Kind::File, "Attachment is unavailable");
                Ok(preview_text(item.data()))
            });
            desktop::signal(&events, &ctx, event(row, result));
        });
    }

    fn choose_attachment(&mut self, ctx: &egui::Context, peer: Uuid) {
        let dialog = self.file_dialog.clone().set_title("Attach a file");
        let repaint = ctx.clone();
        let events = self.ui_events.clone();
        self.select_path(ctx, dialog, rfd::FileDialog::pick_file, move |path| {
            let Some(path) = path else { return };
            match Item::read_file(&path) {
                Ok(file) => {
                    let texture = file
                        .file_name()
                        .filter(|name| image_name(name))
                        .and_then(|_| attachment_texture(&repaint, "file-draft".into(), &file));
                    desktop::signal(
                        &events,
                        &repaint,
                        DesktopEvent::DraftFile {
                            peer,
                            file,
                            texture,
                        },
                    );
                }
                Err(error) => feedback(&repaint, &events, Err(error), ""),
            }
        });
    }

    fn load_thumbnail(&mut self, ctx: &egui::Context, row: i64) {
        self.conversations
            .thumbnails
            .insert(row, Thumbnail::Loading);
        let store = Arc::clone(&self.store);
        let ctx = ctx.clone();
        let events = self.ui_events.clone();
        thread::spawn(move || {
            let texture = store
                .item(row)
                .ok()
                .and_then(|item| attachment_texture(&ctx, format!("attachment-{row}"), &item));
            desktop::signal(&events, &ctx, DesktopEvent::Thumbnail(row, texture));
        });
    }

    pub(super) fn save_attachment(&mut self, ctx: &egui::Context, row: i64, name: &str) {
        let repaint = ctx.clone();
        let store = Arc::clone(&self.store);
        let events = self.ui_events.clone();
        let suggested = if cfg!(windows) {
            name.replace(['<', '>', ':', '"', '|', '?', '*'], "_")
        } else {
            name.to_owned()
        };
        let dialog = self
            .file_dialog
            .clone()
            .set_title("Save attachment")
            .set_file_name(suggested);
        self.select_path(ctx, dialog, rfd::FileDialog::save_file, move |path| {
            let Some(path) = path else { return };
            let result = (|| {
                let item = store.item(row)?;
                ensure!(item.kind() == Kind::File, "Attachment is unavailable");
                let parent = path.parent().context("Choose a file destination")?;
                let mut staged = NamedTempFile::new_in(parent)?;
                staged.write_all(item.data())?;
                staged.as_file().sync_all()?;
                staged.persist(path)?;
                Ok(())
            })();
            feedback(&repaint, &events, result, "Attachment saved");
        });
    }
}

fn feedback(
    ctx: &egui::Context,
    events: &std::sync::mpsc::Sender<DesktopEvent>,
    result: Result<()>,
    success: &str,
) {
    let event = match result {
        Ok(()) => DesktopEvent::Feedback(success.into(), false),
        Err(error) => DesktopEvent::Feedback(error.to_string(), true),
    };
    desktop::signal(events, ctx, event);
}

enum MessageAction {
    PreviewImage(i64, String, TextureHandle),
    PreviewText(i64, String),
    Resize(i64),
    Download(i64, String),
    Copy(i64),
    Cancel(i64),
    Unsend(i64, bool),
    Retry(i64),
    CopyText(String),
    React(i64, &'static str),
}

fn message_log_region(ui: &mut Ui, height: f32) -> Ui {
    let (_, bounds) = ui.allocate_space(vec2(ui.available_width(), height));
    // Wide message content can grow its own scroll area without moving the composer.
    let mut log = ui.new_child(UiBuilder::new().max_rect(bounds).id_salt("message-log"));
    log.set_clip_rect(ui.clip_rect().intersect(bounds));
    log
}

fn message_bubble(ui: &mut Ui, outgoing: bool, width: f32, contents: impl FnOnce(&mut Ui)) -> Rect {
    let fill = if outgoing {
        egui::Color32::from_rgb(54, 57, 110)
    } else {
        PANEL
    };
    let frame = theme::card(fill, 8).corner_radius(12);
    let margin = frame.total_margin();
    let row = ui.available_rect_before_wrap();
    let outer_width = width + margin.sum().x;
    let left = if outgoing {
        row.right() - 2.0 - outer_width
    } else {
        row.left() + 2.0
    };
    let outer = row.with_min_x(left).with_max_x(left + outer_width);
    let content = outer - margin;
    let background = ui.painter().add(egui::Shape::Noop);
    let mut inner = ui.new_child(
        UiBuilder::new()
            .max_rect(content)
            .layout(Layout::top_down(Align::Min)),
    );
    // Keep wide content inside the bubble without using its width to size the frame.
    let clip = ui.clip_rect();
    inner.set_clip_rect(
        clip.with_min_x(clip.left().max(content.left()))
            .with_max_x(clip.right().min(content.right())),
    );
    contents(&mut inner);
    let content = content.with_max_y(inner.min_rect().bottom());
    ui.painter().set(background, frame.paint(content));
    let bubble = frame.outer_rect(content);
    ui.advance_cursor_after_rect(bubble);
    bubble
}

fn take_send_shortcut(input: &mut egui::InputState) -> bool {
    let mut send = false;
    input.events.retain(|event| {
        if let egui::Event::Key {
            key: egui::Key::Enter,
            pressed: true,
            repeat,
            modifiers,
            ..
        } = event
            && (*modifiers == egui::Modifiers::ALT
                || modifiers.command && !modifiers.alt && !modifiers.shift)
        {
            send |= !repeat;
            false
        } else {
            true
        }
    });
    send
}

fn insert_emoji(
    ui: &Ui,
    text: &mut String,
    mut output: egui::text_edit::TextEditOutput,
    symbol: &str,
) {
    use egui::{
        TextBuffer,
        text::{CCursor, CCursorRange},
    };
    let end = text.chars().count();
    let range = output
        .cursor_range
        .or_else(|| output.state.cursor.char_range())
        .map_or(end..end, |range| range.as_sorted_char_range());
    if text.len() - text.char_range(range.clone()).len() + symbol.len() <= MAX_TEXT_BYTES {
        text.delete_char_range(range.clone());
        let added = text.insert_text(symbol, range.start);
        output
            .state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(range.start + added))));
        output.state.store(ui.ctx(), output.response.id);
    }
    output.response.request_focus();
}

/// Shows a Markdown file as a formatted document with the file itself below it.
fn document_message(
    ui: &mut Ui,
    row: i64,
    name: &str,
    size: usize,
    documents: &mut document::Documents,
    renderer: &mut markdown::Renderer,
    action: &mut Option<MessageAction>,
) -> Rect {
    let mut area = Rect::NOTHING;
    match documents.get_mut(row) {
        Some(document::Document::Ready(pages)) => {
            if !pages.skip_hidden(ui) {
                let width = ui.available_width();
                let content = ui
                    .push_id(("document", row), |ui| {
                        ui.set_width(width);
                        if pages.text().trim().is_empty() {
                            ui.label(theme::text("This document is empty.", 13.0, MUTED));
                        } else {
                            renderer.document(ui, pages.text());
                        }
                    })
                    .response
                    .rect;
                pages.measured(width, content.height());
                area = content;
            }
            if pages.is_long() {
                let label = if pages.expanded {
                    "Show less"
                } else {
                    "Show more"
                };
                if theme::action(ui, label, false).clicked() {
                    *action = Some(MessageAction::Resize(row));
                }
            }
            if pages.cut && (pages.expanded || !pages.is_long()) {
                ui.label(theme::text(
                    "This is the first part. Save the file to read the rest.",
                    12.0,
                    MUTED,
                ));
            }
        }
        Some(document::Document::Failed(error)) => {
            area = ui.label(theme::text(error.as_str(), 12.5, AMBER)).rect;
        }
        Some(document::Document::Loading) | None => {
            area = ui.spinner().rect;
        }
    }
    ui.separator();
    let file = ui
        .add(theme::button(&format!("{name}  ·  {}", format_bytes(size))).truncate())
        .on_hover_text(format!("Save {name}"));
    file.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Save {name}"))
    });
    if file.clicked() {
        *action = Some(MessageAction::Download(row, name.into()));
    }
    area.union(file.rect)
}

fn attachment_message(
    ui: &mut Ui,
    row: i64,
    name: &str,
    size: usize,
    picture: Option<&Thumbnail>,
    action: &mut Option<MessageAction>,
) -> Rect {
    let svg = is_svg(name);
    if let Some(Thumbnail::Ready(Some(texture))) = picture {
        let response = ui.add(
            egui::Button::new(picture_widget(
                texture,
                name,
                thumbnail_bounds(ui.available_width(), ui.spacing().button_padding.x),
            ))
            .frame(true),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Preview {name}"))
        });
        if response.clicked() {
            *action = Some(if svg {
                MessageAction::PreviewText(row, name.into())
            } else {
                MessageAction::PreviewImage(row, name.into(), texture.clone())
            });
        }
        response.context_menu(|ui| {
            if theme::action(ui, "Download image", false).clicked() {
                *action = Some(MessageAction::Download(row, name.into()));
                ui.close();
            }
            if !svg && theme::action(ui, "Copy image", false).clicked() {
                *action = Some(MessageAction::Copy(row));
                ui.close();
            }
        });
        response.rect
    } else if markdown::is_previewable(name)
        || svg && matches!(picture, Some(Thumbnail::Ready(None)))
    {
        let button = ui
            .add(theme::button(name).truncate())
            .on_hover_text(format!("Preview {name} · {}", format_bytes(size)));
        if button.clicked() {
            *action = Some(MessageAction::PreviewText(row, name.into()));
        }
        button.rect
    } else if !image_name(name) || matches!(picture, Some(Thumbnail::Ready(None))) {
        let button = ui
            .add(theme::button(name).truncate())
            .on_hover_text(format!("Download {name} · {}", format_bytes(size)));
        if button.clicked() {
            *action = Some(MessageAction::Download(row, name.into()));
        }
        button.rect
    } else {
        ui.add(egui::Label::new(theme::text(name, 13.0, MUTED)).truncate())
            .rect
    }
}

fn message_menu(
    ui: &mut Ui,
    message: &[ConversationEntry],
    icons: &TextureHandle,
    backing_up: bool,
    cloud: bool,
    action: &mut Option<MessageAction>,
) {
    let first = &message[0];
    let button = theme::icon_button(
        ui,
        Icon::More,
        "Message actions and delivery details",
        MESSAGE_MENU_SIZE,
        false,
    );
    if button.clicked() {
        ui.data_mut(|data| data.remove::<bool>(button.id));
    }
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_max_width(320.0);
            ui.label(theme::text(check_timestamp(first.at), 11.5, MUTED));
            for (index, part) in message.iter().enumerate() {
                if index != 0 && part.state == first.state && part.last_error == first.last_error {
                    continue;
                }
                let (label, color) = delivery_label(part.state);
                let label = if message.iter().any(|entry| entry.state != first.state) {
                    let name = match &part.content {
                        ConversationContent::Text(_) => "Message",
                        ConversationContent::File { name, .. } => name,
                    };
                    format!("{label} · {name}")
                } else {
                    label.to_owned()
                };
                ui.label(theme::strong(label, 12.0, color));
                if let Some(error) = &part.last_error {
                    ui.label(theme::text(error, 11.5, AMBER));
                }
            }
            ui.separator();
            if message.iter().any(|entry| entry.state.is_pending()) {
                ui.add_enabled_ui(!backing_up, |ui| {
                    if theme::action(ui, "Retry now", false).clicked() {
                        *action = Some(MessageAction::Retry(first.row));
                        ui.close();
                    }
                    if message.iter().any(|entry| {
                        entry.state == TransferState::Queued || !cloud && entry.state.is_pending()
                    }) && theme::action(ui, "Cancel queued parts", false).clicked()
                    {
                        *action = Some(MessageAction::Cancel(first.row));
                        ui.close();
                    }
                });
            }
            for part in message {
                match &part.content {
                    ConversationContent::Text(text) => {
                        if theme::action(ui, "Copy message", false).clicked() {
                            *action = Some(MessageAction::CopyText(text.clone()));
                            ui.close();
                        }
                    }
                    ConversationContent::File { name, .. } => {
                        let label = format!("Download {}", super::shorten(name, 24));
                        if theme::action(ui, &label, false)
                            .on_hover_text(name)
                            .clicked()
                        {
                            *action = Some(MessageAction::Download(part.row, name.clone()));
                            ui.close();
                        }
                    }
                }
            }
            ui.add_enabled_ui(!backing_up, |ui| {
                if theme::action(ui, "Unsent for me", false).clicked() {
                    *action = Some(MessageAction::Unsend(first.row, false));
                    ui.close();
                }
                if first.outgoing && theme::action(ui, "Unsent for all", false).clicked() {
                    *action = Some(MessageAction::Unsend(first.row, true));
                    ui.close();
                }
            });
            if matches!(
                first.state,
                TransferState::Saved | TransferState::Delivered | TransferState::Seen
            ) {
                reaction_picker(ui, first, icons, button.id, action);
            }
        });
}

fn peer_row(
    ui: &mut Ui,
    peer: &Peer,
    summary: Option<&ConversationSummary>,
    selected: bool,
    online: bool,
) -> bool {
    let name = &peer.device.name;
    let unread = summary.is_some_and(|entry| entry.unread);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 51.0), egui::Sense::click());
    response.widget_info(|| {
        let label = if unread {
            format!("{name}, unread activity")
        } else {
            name.clone()
        };
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    let painter = ui.painter();
    painter.rect(
        rect,
        10,
        if selected || response.hovered() {
            CARD
        } else {
            WELL
        },
        egui::Stroke::new(
            1.0_f32,
            if response.has_focus() {
                LAVENDER
            } else {
                theme::LINE
            },
        ),
        egui::StrokeKind::Inside,
    );
    if selected {
        painter.rect_filled(
            Rect::from_min_size(rect.left_center() - vec2(0.0, 13.0), vec2(3.0, 26.0)),
            2,
            LAVENDER,
        );
    }
    let avatar = rect.left_center() + vec2(25.0, 0.0);
    painter.circle_filled(avatar, 16.0, if selected { ACCENT } else { CARD });
    theme::caption(
        painter,
        avatar,
        egui::Align2::CENTER_CENTER,
        &name.chars().take(1).collect::<String>(),
        14.0,
        INK,
    );
    if online {
        painter.circle_filled(avatar + vec2(11.5, 11.5), 4.0, GREEN);
    }
    if unread {
        painter.circle_filled(rect.right_center() - vec2(10.0, 0.0), 3.0, LAVENDER);
    }
    let mut content = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_max(
                rect.min + vec2(49.0, 6.0),
                rect.max - vec2(17.0, 5.0),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    content.spacing_mut().item_spacing.y = 2.0;
    content.add(
        egui::Label::new(theme::strong(name, 14.0, INK))
            .truncate()
            .selectable(false),
    );
    if let Some(entry) = summary {
        let preview = if entry.outgoing {
            format!("You · {}", entry.preview)
        } else {
            entry.preview.clone()
        };
        emoji::preview_label(&mut content, &preview);
    } else {
        content.label(theme::text("No messages yet", 12.0, QUIET));
    }
    response.on_hover_text(name).clicked()
}

fn delivery_label(state: TransferState) -> (&'static str, egui::Color32) {
    match state {
        TransferState::Saved => ("Received", MUTED),
        TransferState::Queued => ("Queued", AMBER),
        TransferState::Sent => ("Sent", MUTED),
        TransferState::Delivered => ("Delivered", LAVENDER),
        TransferState::Seen => ("Seen", GREEN),
        TransferState::Cancelled => ("Cancelled", QUIET),
    }
}

fn message_width(
    ui: &Ui,
    parts: &[ConversationEntry],
    pictures: &BTreeMap<i64, Thumbnail>,
    bounds: f32,
) -> f32 {
    let width_of = |value: &str, font| {
        if value.len() > 4096 {
            bounds
        } else {
            ui.painter()
                .layout(value.to_owned(), font, INK, bounds)
                .size()
                .x
        }
    };
    parts
        .iter()
        .map(|part| match &part.content {
            ConversationContent::Text(text) => width_of(text, theme::font(14.5, false)),
            ConversationContent::File { name, .. } if markdown::is_markdown(name) => bounds,
            ConversationContent::File { name, .. } => match pictures.get(&part.row) {
                Some(Thumbnail::Ready(Some(texture))) => {
                    let padding = ui.spacing().button_padding.x;
                    let size = picture_size(texture, thumbnail_bounds(bounds, padding));
                    size.x + 2.0 * padding
                }
                _ => {
                    width_of(name, theme::font(13.0, true))
                        + 2.0 * ui.spacing().button_padding.x
                        + 4.0
                }
            },
        })
        .fold(44.0, f32::max)
        .min(bounds)
}

fn picture_widget(texture: &TextureHandle, name: &str, bounds: egui::Vec2) -> egui::Image<'static> {
    egui::Image::new((texture.id(), picture_size(texture, bounds)))
        .corner_radius(8)
        .alt_text(name)
}

fn thumbnail_bounds(width: f32, button_padding: f32) -> egui::Vec2 {
    vec2((width - 2.0 * button_padding).clamp(1.0, 336.0), 224.0)
}

fn picture_size(texture: &TextureHandle, bounds: egui::Vec2) -> egui::Vec2 {
    let size = texture.size_vec2();
    let scale = (bounds.x / size.x).min(bounds.y / size.y).min(1.0);
    size * scale
}

fn image_name(name: &str) -> bool {
    is_svg(name)
        || Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["png", "jpg", "jpeg", "gif", "webp", "bmp"]
                    .iter()
                    .any(|format| ext.eq_ignore_ascii_case(format))
            })
}

fn attachment_texture(ctx: &egui::Context, label: String, item: &Item) -> Option<TextureHandle> {
    if item.file_name().is_some_and(is_svg) {
        let image = render_svg(item.data()).ok()?;
        let size = [image.width() as usize, image.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
        Some(ctx.load_texture(label, image, egui::TextureOptions::LINEAR))
    } else {
        let image = decode_attachment(item.data()).ok()?;
        Some(image_texture(ctx, label, image))
    }
}

fn draft_attachment(ui: &mut Ui, attachment: &mut Option<Attachment>, remove_label: &str) {
    let Some(entry) = attachment else { return };
    let name = entry.file.file_name().unwrap_or("Attachment");
    let remove = theme::card(WELL, 6)
        .corner_radius(10)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(texture) = &entry.texture {
                    ui.add(picture_widget(texture, name, vec2(72.0, 58.0)));
                } else {
                    super::item_icon(ui, Icon::Clip, LAVENDER);
                }
                ui.vertical(|ui| {
                    ui.set_max_width(136.0);
                    ui.add(egui::Label::new(theme::strong(name, 12.0, INK)).truncate());
                    ui.label(theme::text(
                        format_bytes(entry.file.data().len()),
                        11.0,
                        MUTED,
                    ));
                });
                theme::icon_button(ui, Icon::Close, remove_label, 25.0, false).clicked()
            })
            .inner
        })
        .inner;
    if remove {
        *attachment = None;
    }
}

fn show_reactions(ui: &mut Ui, entry: &ConversationEntry, icons: &TextureHandle) {
    if entry.my_reaction.is_none() && entry.peer_reaction.is_none() {
        return;
    }
    ui.horizontal(|ui| {
        for (reaction, label) in [
            (entry.my_reaction.as_deref(), "Your reaction"),
            (entry.peer_reaction.as_deref(), "Their reaction"),
        ] {
            let Some(symbol) = reaction else { continue };
            if let Some(index) = REACTIONS.iter().position(|(emoji, _)| *emoji == symbol) {
                let name = format!("{label} · {}", REACTIONS[index].1);
                ui.add(reaction_image(icons, index, 19.0).alt_text(&name))
                    .on_hover_text(name);
            } else if let Some((index, name, _)) = emoji::lookup(symbol) {
                let title = format!("{label} · {name}");
                ui.add(emoji::image(index, 19.0).alt_text(&title))
                    .on_hover_text(title);
            }
        }
    });
}

fn reaction_picker(
    ui: &mut Ui,
    entry: &ConversationEntry,
    icons: &TextureHandle,
    id: egui::Id,
    action: &mut Option<MessageAction>,
) {
    ui.separator();
    let mut expanded = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    ui.horizontal(|ui| {
        ui.spacing_mut().button_padding = vec2(3.0, 3.0);
        for index in 0..6 {
            reaction_button(ui, entry, icons, index, action);
        }
        if theme::icon_button(ui, Icon::Emoji, "Choose any reaction", 29.0, expanded).clicked() {
            expanded = !expanded;
            ui.data_mut(|data| data.insert_temp(id, expanded));
        }
    });
    if expanded
        && let Some(symbol) = emoji::picker(ui, id.with("emoji"), entry.my_reaction.as_deref())
    {
        *action = Some(MessageAction::React(entry.row, symbol));
        ui.close();
    }
}

fn reaction_button(
    ui: &mut Ui,
    entry: &ConversationEntry,
    icons: &TextureHandle,
    index: usize,
    action: &mut Option<MessageAction>,
) {
    let (emoji, label) = REACTIONS[index];
    let selected = entry.my_reaction.as_deref() == Some(emoji);
    let response = ui.add(
        egui::Button::image(reaction_image(icons, index, 29.0).alt_text(label))
            .frame(true)
            .selected(selected),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label)
    });
    if response.on_hover_text(label).clicked() {
        *action = Some(MessageAction::React(entry.row, emoji));
        ui.close();
    }
}

fn reaction_image(icons: &TextureHandle, index: usize, size: f32) -> egui::Image<'static> {
    // Centers and sampling area match the 1536 × 1024 original sprite sheet.
    const COLUMNS: [f32; 6] = [150.0, 396.0, 645.0, 891.0, 1136.0, 1383.0];
    const ROWS: [f32; 4] = [164.0, 409.0, 644.0, 883.0];
    const _: () = assert!(REACTIONS.len() == COLUMNS.len() * ROWS.len());
    let center = egui::pos2(COLUMNS[index % 6] / 1536.0, ROWS[index / 6] / 1024.0);
    let uv = Rect::from_center_size(center, vec2(230.0 / 1536.0, 230.0 / 1024.0));
    egui::Image::new((icons.id(), vec2(size, size))).uv(uv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_previews_fit_inside_their_rounded_bubbles() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let texture = ctx.load_texture(
            "test attachment",
            egui::ColorImage::filled([640, 400], INK),
            Default::default(),
        );
        let message = [ConversationEntry {
            row: 1,
            message_group: None,
            outgoing: true,
            content: ConversationContent::File {
                name: "image.png".into(),
                size: 4096,
            },
            at: 0,
            state: TransferState::Delivered,
            last_error: None,
            seen: true,
            my_reaction: None,
            peer_reaction: None,
        }];
        let thumbnails = BTreeMap::from([(1, Thumbnail::Ready(Some(texture)))]);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(390.0);
            let right = ui.max_rect().right();
            let width = message_width(ui, &message, &thumbnails, 336.0);
            for outgoing in [true, false] {
                let mut preview = Rect::NOTHING;
                let bubble = message_bubble(ui, outgoing, width, |ui| {
                    preview =
                        attachment_message(ui, 1, "image.png", 4096, thumbnails.get(&1), &mut None);
                });
                assert!(bubble.right() <= right - 2.0);
                assert!(bubble.height() < 260.0);
                assert!(bubble.shrink(8.0).contains_rect(preview));
            }
        });
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.corner_radius.ne == 12 && rect.corner_radius.se == 12)
        }));
    }

    #[test]
    fn wide_message_content_does_not_move_the_composer() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(480.0);
            let right = ui.max_rect().right();
            let mut log = message_log_region(ui, 180.0);
            assert_eq!(log.clip_rect().right(), right);
            log.allocate_space(vec2(900.0, 40.0));
            let button = ui
                .with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::action(ui, "Send", true)
                })
                .inner;
            assert_eq!(button.rect.right(), right);
        });
    }

    #[test]
    fn send_shortcut_leaves_plain_enter_available_to_the_editor() {
        let enter = |modifiers, repeat| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers,
        };
        let plain = enter(egui::Modifiers::NONE, false);
        let shifted = enter(egui::Modifiers::ALT | egui::Modifiers::SHIFT, false);
        let mut input = egui::InputState::default();
        input.events.extend([
            plain.clone(),
            shifted.clone(),
            enter(egui::Modifiers::ALT, false),
        ]);
        assert!(take_send_shortcut(&mut input));
        assert_eq!(input.events, [plain, shifted]);
        input.events = vec![enter(egui::Modifiers::ALT, true)];
        assert!(!take_send_shortcut(&mut input));
        assert!(input.events.is_empty());
    }
}
