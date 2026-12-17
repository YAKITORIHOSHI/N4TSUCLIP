use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Align, Layout, Ui};
use n4tsuclip_core::{
    ConversationContent, ConversationEntry, Item, Kind, MAX_TEXT_BYTES, Peer, Store, TransferState,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{App, Dialog, Job, desktop, elapsed, format_bytes, image_texture, theme};
use crate::{
    desktop::DesktopEvent,
    theme::{AMBER, CARD, GREEN, INK, LAVENDER, MUTED, QUIET, RED, WELL},
};

const PAGE_SIZE: usize = 60;

#[derive(Default)]
pub(super) struct Conversations {
    selected: Option<Uuid>,
    drafts: BTreeMap<Uuid, String>,
    entries: Vec<ConversationEntry>,
    archive: Option<PathBuf>,
    issue: Option<String>,
    limit: usize,
    has_earlier: bool,
    pub(super) dirty: bool,
}

impl Conversations {
    fn select(&mut self, peer: Option<Uuid>) {
        if self.selected != peer {
            self.selected = peer;
            self.archive = None;
            self.entries.clear();
            self.limit = PAGE_SIZE;
            self.has_earlier = false;
            self.issue = None;
            self.dirty = true;
        }
    }

    pub(super) fn refresh(&mut self, store: &Store, peers: &[Peer]) {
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
                .entries
                .iter()
                .any(|entry| entry.state == TransferState::Queued)
        {
            if self.archive.is_none() && !self.entries.is_empty() {
                self.archive = store.conversation_archive(peer).ok().flatten();
            }
            return;
        }
        self.dirty = false;
        match store.conversation(peer, self.limit + 1) {
            Ok(mut entries) => {
                self.has_earlier = entries.len() > self.limit;
                if self.has_earlier {
                    entries.remove(0);
                }
                self.entries = entries;
                self.archive = store.conversation_archive(peer).ok().flatten();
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
        let sidebar = (width * 0.24).clamp(173.0, 240.0);
        let chat_width = width - sidebar - ui.spacing().item_spacing.x - 28.0;
        ui.horizontal_top(|ui| {
            theme::card(CARD, 12).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(sidebar - 24.0);
                    theme::title(ui, "Paired devices");
                    egui::ScrollArea::vertical()
                        .id_salt("conversation-peers")
                        .max_height((height - 60.0).max(120.0))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for device in &self.view.peers {
                                let id = device.device.id;
                                if ui
                                    .selectable_label(
                                        self.conversations.selected == Some(id),
                                        theme::strong(
                                            super::shorten(&device.device.name, 28),
                                            14.0,
                                            INK,
                                        ),
                                    )
                                    .on_hover_text(&device.device.name)
                                    .clicked()
                                {
                                    self.conversations.select(Some(id));
                                }
                            }
                        });
                });
            });
            if self.conversations.dirty {
                self.conversations.refresh(&self.store, &self.view.peers);
            }
            if let Some(peer) = self.conversations.selected {
                theme::card(WELL, 14).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(chat_width);
                        self.conversation_panel(ui, peer, (height - 195.0).max(155.0));
                    });
                });
            }
        });
    }

    fn conversation_panel(&mut self, ui: &mut Ui, peer: Uuid, history_height: f32) {
        let name = self
            .view
            .peers
            .iter()
            .find(|entry| entry.device.id == peer)
            .map_or_else(
                || "Device".to_owned(),
                |entry| super::shorten(&entry.device.name, 36),
            );
        let online = self
            .lan
            .presence(peer)
            .is_some_and(|status| status.reachable);
        ui.horizontal(|ui| {
            theme::title(ui, &name);
            theme::status(
                ui,
                if online { "Online" } else { "Offline" },
                if online { GREEN } else { QUIET },
            );
            if let Some(path) = self
                .conversations
                .archive
                .as_ref()
                .map(|archive| archive.to_string_lossy().into_owned())
            {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::quiet_action(ui, "Copy archive path").clicked() {
                        self.clipboard_job(Job::CopyText(path));
                    }
                });
            }
        });
        ui.separator();
        let mut download = None;
        let mut preview = None;
        let mut cancel = None;
        egui::ScrollArea::vertical()
            .id_salt(("conversation-log", peer))
            .max_height(history_height)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if let Some(issue) = &self.conversations.issue {
                    ui.label(theme::text(issue, 13.0, RED));
                } else if self.conversations.entries.is_empty() {
                    ui.label(theme::text(
                        "Send a message or attach a file to start the conversation.",
                        14.0,
                        MUTED,
                    ));
                }
                if self.conversations.has_earlier
                    && theme::quiet_action(ui, "Load earlier messages").clicked()
                {
                    self.conversations.limit += PAGE_SIZE;
                    self.conversations.dirty = true;
                    ui.ctx().request_repaint();
                }
                for entry in &self.conversations.entries {
                    let align = if entry.outgoing {
                        Align::Max
                    } else {
                        Align::Min
                    };
                    ui.with_layout(Layout::top_down(align), |ui| {
                        let max_width = ui.available_width() * 0.86;
                        theme::card(CARD, 9).show(ui, |ui| {
                            ui.set_max_width(max_width);
                            match &entry.content {
                                ConversationContent::Text(text) => {
                                    ui.label(theme::text(text, 14.0, INK));
                                }
                                ConversationContent::File { name, size } => {
                                    ui.label(theme::strong(name, 14.0, INK));
                                    ui.horizontal(|ui| {
                                        ui.label(theme::text(format_bytes(*size), 12.0, MUTED));
                                        if Path::new(name)
                                            .extension()
                                            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                                            && theme::quiet_action(ui, "View image").clicked()
                                        {
                                            preview = Some((entry.row, name.clone()));
                                        }
                                        if theme::quiet_action(ui, "Save as…").clicked() {
                                            download = Some((entry.row, name.clone()));
                                        }
                                    });
                                }
                            }
                            let state = match entry.state {
                                TransferState::Saved => "",
                                TransferState::Queued => "Queued · ",
                                TransferState::Sent => "Sent · ",
                                TransferState::Cancelled => "Cancelled · ",
                            };
                            ui.label(theme::text(
                                format!("{state}{}", elapsed(entry.at)),
                                11.5,
                                LAVENDER,
                            ));
                            if let Some(error) = &entry.last_error {
                                ui.label(theme::text(error, 12.0, AMBER));
                            }
                            if entry.state == TransferState::Queued
                                && theme::quiet_action(ui, "Cancel transfer").clicked()
                            {
                                cancel = Some(entry.row);
                            }
                        });
                    });
                }
            });
        if let Some((row, name)) = preview {
            let result = self.store.item(row).and_then(|item| {
                ensure!(item.kind() == Kind::File, "Attachment is unavailable");
                image_texture(ui.ctx(), format!("attachment-{row}"), item.data())
            });
            match result {
                Ok(texture) => self.dialog = Some(Dialog::AttachmentImage { row, name, texture }),
                Err(error) => self.toast(error.to_string(), true),
            }
        }
        if let Some((row, name)) = download {
            self.save_attachment(ui.ctx(), row, &name);
        }
        if let Some(row) = cancel {
            let result = self.store.cancel(row);
            self.conversations.dirty = true;
            self.lan.wake_outbox();
            self.report(result, "Transfer cancelled");
        }

        ui.separator();
        let draft = self.conversations.drafts.entry(peer).or_default();
        ui.add_sized(
            [ui.available_width(), 59.0],
            egui::TextEdit::multiline(draft)
                .hint_text("Write a message…")
                .char_limit(MAX_TEXT_BYTES),
        );
        let can_send = !draft.trim().is_empty();
        ui.horizontal(|ui| {
            if theme::quiet_action(ui, "Attach file…").clicked() {
                self.choose_attachment(ui.ctx(), peer);
            }
            if theme::quiet_action(ui, "Send clipboard image").clicked() {
                self.clipboard_job(Job::ShareImage(peer));
            }
            if self
                .conversations
                .entries
                .iter()
                .any(|entry| entry.state == TransferState::Queued)
                && theme::quiet_action(ui, "Retry queued").clicked()
            {
                let result = self.store.retry_queued();
                self.lan.wake_outbox();
                self.report(result, "Queued transfers will retry");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clicked = ui
                    .add_enabled_ui(can_send, |ui| {
                        theme::action(ui, "Send message", true).clicked()
                    })
                    .inner;
                if clicked {
                    let draft = self.conversations.drafts.entry(peer).or_default();
                    let result = Item::text(Kind::Chat, draft.as_str())
                        .and_then(|item| self.store.queue(peer, &item))
                        .map(|_| ());
                    if result.is_ok() {
                        draft.clear();
                        self.conversations.dirty = true;
                        self.lan.wake_outbox();
                        ui.ctx().request_repaint();
                    }
                    self.report(result, "");
                }
            });
        });
    }

    fn choose_attachment(&self, ctx: &egui::Context, peer: Uuid) {
        let ctx = ctx.clone();
        let store = Arc::clone(&self.store);
        let events = self.ui_events.clone();
        thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Attach a file")
                .pick_file()
            else {
                return;
            };
            let result = Item::read_file(&path)
                .and_then(|item| store.queue(peer, &item))
                .map(|_| ());
            feedback(&ctx, &events, result, "File queued");
        });
    }

    fn save_attachment(&self, ctx: &egui::Context, row: i64, name: &str) {
        let ctx = ctx.clone();
        let store = Arc::clone(&self.store);
        let events = self.ui_events.clone();
        let suggested = if cfg!(windows) {
            name.replace(['<', '>', ':', '"', '|', '?', '*'], "_")
        } else {
            name.to_owned()
        };
        thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Save attachment")
                .set_file_name(suggested)
                .save_file()
            else {
                return;
            };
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
            feedback(&ctx, &events, result, "Attachment saved");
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
