use eframe::egui::{self, Align, Layout, Ui};
use n4tsuclip_core::{
    NEW_PASSWORD_REQUIREMENTS, OnlineAction, OnlineReply, meets_password_requirements,
};
use zeroize::{Zeroize, Zeroizing};

use super::{App, Job, desktop};
use crate::theme::{self, INK, LAVENDER, MUTED, RED};

const FORM_CONTROL_HEIGHT: f32 = 38.0;
pub(super) const ACCOUNT_DIALOG_WIDTH: f32 = 396.0;

pub(super) fn account_dialog(ui: &mut Ui, title: &str, fields: impl FnOnce(&mut Ui)) -> bool {
    let close = super::dialog_heading(ui, title);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        fields(ui);
    });
    close
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AccountForm {
    #[default]
    Login,
    Register,
    Verify,
    Recover,
    Reset,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    Submit,
    ResendSignup,
    SendChangeCode,
    CopyInvite,
    Pair,
    SignOut,
}

impl From<&OnlineAction> for PendingAction {
    fn from(action: &OnlineAction) -> Self {
        match action {
            OnlineAction::Login { .. }
            | OnlineAction::Register { .. }
            | OnlineAction::Verify { .. }
            | OnlineAction::Recover { .. }
            | OnlineAction::Reset { .. }
            | OnlineAction::VerifyPasswordChangeCode { .. }
            | OnlineAction::ChangePassword { .. } => Self::Submit,
            OnlineAction::Resend { .. } => Self::ResendSignup,
            OnlineAction::SendPasswordChangeCode => Self::SendChangeCode,
            OnlineAction::Invite => Self::CopyInvite,
            OnlineAction::Pair { .. } => Self::Pair,
            OnlineAction::Logout => Self::SignOut,
        }
    }
}

#[derive(Default)]
struct PasswordChange {
    password: Zeroizing<String>,
    confirmation: Zeroizing<String>,
    code: Zeroizing<String>,
    password_visible: bool,
    confirmation_visible: bool,
    code_sent: bool,
    verified: bool,
}

#[derive(Default)]
pub(super) struct OnlinePanel {
    pub(super) selected: bool,
    form: AccountForm,
    email: String,
    password: Zeroizing<String>,
    password_visible: bool,
    code: Zeroizing<String>,
    password_change: Option<PasswordChange>,
    remote_invite: String,
    pending: Option<PendingAction>,
    error: Option<String>,
}

impl OnlinePanel {
    pub(super) fn form_title(&self) -> &'static str {
        match self.form {
            AccountForm::Login => "Account Login",
            AccountForm::Register => "Create your account",
            AccountForm::Verify => "Confirm your email",
            AccountForm::Recover => "Forgot password",
            AccountForm::Reset => "Set a new password",
        }
    }

    pub(super) fn close_account(&mut self) {
        self.password_change = None;
        self.password.zeroize();
        self.password_visible = false;
        self.code.zeroize();
        self.error = None;
    }

    fn show_form(&mut self, form: AccountForm) {
        if self.form != form {
            self.error = None;
            self.password.zeroize();
            self.password_visible = false;
            self.code.zeroize();
            self.form = form;
        }
    }
}

impl App {
    pub(super) fn finish_online(&mut self, result: anyhow::Result<OnlineReply>) {
        self.online.pending = None;
        self.refresh_at = std::time::Instant::now();
        self.conversations.dirty = true;
        match result {
            Ok(OnlineReply::Notice(message)) => {
                self.online.remote_invite.clear();
                self.online.show_form(AccountForm::Login);
                self.online.password_change = None;
                self.toast(message, false);
            }
            Ok(OnlineReply::Invite(code)) => {
                self.clipboard_job(Job::CopyText(code));
                self.toast("Online invite copied. Share it privately.", false);
            }
            Ok(OnlineReply::ConfirmEmail) => {
                self.online.show_form(AccountForm::Verify);
                self.online.code.zeroize();
                self.toast("Check your email for the confirmation code.", false);
            }
            Ok(OnlineReply::ResetEmailSent) => {
                self.online.show_form(AccountForm::Reset);
                self.toast("A reset code was requested for that email.", false);
            }
            Ok(OnlineReply::PasswordChangeCodeSent) => {
                if let Some(change) = &mut self.online.password_change {
                    change.code.zeroize();
                    change.code_sent = true;
                }
                self.toast("Check your email for the password change code.", false);
            }
            Ok(OnlineReply::PasswordChangeVerified) => {
                if let Some(change) = &mut self.online.password_change {
                    change.code.zeroize();
                    change.verified = true;
                }
            }
            Err(error) => self.online.error = Some(error.to_string()),
        }
    }

    pub(super) fn online_panel(&mut self, ui: &mut Ui, pair_device: bool) {
        let status = self.lan.online_status();
        if status.account.is_none() {
            self.online.password_change = None;
        }
        if !status.configured {
            ui.label(theme::strong("Online setup is required", 15.0, INK));
            ui.label(theme::text(
                status
                    .issue
                    .as_deref()
                    .unwrap_or("Online is unavailable in this build."),
                13.0,
                MUTED,
            ));
            return;
        }
        if status.account.is_some()
            && let Some(error) = &self.online.error
        {
            ui.label(theme::text(error, 13.0, RED));
        } else if let Some(issue) = status.issue.as_deref() {
            ui.label(theme::text(issue, 12.5, MUTED));
        }
        let action = ui
            .add_enabled_ui(self.online.pending.is_none(), |ui| {
                if status.account.is_some() {
                    if pair_device {
                        self.online.pairing_form(ui, status.email.as_deref())
                    } else {
                        self.online.signed_in_account(ui, status.email.as_deref())
                    }
                } else {
                    if pair_device {
                        ui.label(theme::strong(self.online.form_title(), 18.0, INK));
                    }
                    self.online.account_form(ui)
                }
            })
            .inner;
        if let Some(action) = action {
            self.online.error = None;
            self.online.pending = Some(PendingAction::from(&action));
            self.online.password_visible = false;
            if let Some(change) = &mut self.online.password_change {
                change.password_visible = false;
                change.confirmation_visible = false;
            }
            let events = self.ui_events.clone();
            let ctx = ui.ctx().clone();
            self.lan.online_action(action, move |result| {
                desktop::signal(&events, &ctx, desktop::DesktopEvent::Online(result));
            });
        }
    }
}

impl OnlinePanel {
    fn pairing_form(&mut self, ui: &mut Ui, email: Option<&str>) -> Option<OnlineAction> {
        ui.label(theme::strong(email.unwrap_or("Signed in"), 15.0, INK));
        ui.label(theme::text(
            "Exchange invites privately. Each person adds the other device’s invite before sending.",
            13.0,
            MUTED,
        ));
        ui.add_space(4.0);
        let invite_action = ui
            .horizontal(|ui| {
                let copy = request_button(
                    ui,
                    "Copy my invite",
                    self.pending == Some(PendingAction::CopyInvite),
                    false,
                    None,
                );
                let logout = request_button(
                    ui,
                    "Sign out",
                    self.pending == Some(PendingAction::SignOut),
                    false,
                    None,
                );
                if copy.clicked() {
                    Some(OnlineAction::Invite)
                } else {
                    logout.clicked().then_some(OnlineAction::Logout)
                }
            })
            .inner;
        ui.add_sized(
            [ui.available_width(), 34.0],
            theme::field(
                &mut self.remote_invite,
                "Paste the other device’s Online invite",
            )
            .char_limit(800),
        );
        let pair = ui
            .add_enabled_ui(!self.remote_invite.trim().is_empty(), |ui| {
                request_button(
                    ui,
                    "Add online device",
                    self.pending == Some(PendingAction::Pair),
                    true,
                    None,
                )
            })
            .inner;
        invite_action.or_else(|| {
            pair.clicked().then(|| OnlineAction::Pair {
                invite: self.remote_invite.clone(),
            })
        })
    }

    fn signed_in_account(&mut self, ui: &mut Ui, email: Option<&str>) -> Option<OnlineAction> {
        ui.label(theme::text("Email address", 12.5, MUTED));
        ui.label(theme::strong(
            email.unwrap_or("Email unavailable"),
            16.0,
            INK,
        ));
        ui.add_space(4.0);
        if let Some(change) = &mut self.password_change {
            ui.separator();
            ui.label(theme::strong("Change password", 18.0, INK));
            let pending = self.pending == Some(PendingAction::Submit);
            let action = if change.verified {
                let password = password_field(
                    ui,
                    &mut change.password,
                    "New password",
                    &mut change.password_visible,
                );
                ui.label(theme::text(NEW_PASSWORD_REQUIREMENTS, 12.5, MUTED));
                let confirmation = password_field(
                    ui,
                    &mut change.confirmation,
                    "Confirm New Password",
                    &mut change.confirmation_visible,
                );
                let matches = change.password.as_str() == change.confirmation.as_str();
                if !change.confirmation.is_empty() && !matches {
                    ui.label(theme::text("The passwords don’t match.", 12.5, RED));
                }
                let ready = matches && meets_password_requirements(&change.password);
                let enter = (password.lost_focus() || confirmation.lost_focus())
                    && ui.input(|input| input.key_pressed(egui::Key::Enter));
                submit_button(ui, "Update password", pending, ready, enter).then(|| {
                    change.confirmation.zeroize();
                    OnlineAction::ChangePassword {
                        password: std::mem::take(&mut *change.password),
                    }
                })
            } else {
                let (code, send_code) = password_code_row(
                    ui,
                    change,
                    self.pending == Some(PendingAction::SendChangeCode),
                );
                let value = change.code.trim();
                let ready = (6..=10).contains(&value.len())
                    && value.bytes().all(|digit| digit.is_ascii_digit());
                let enter =
                    code.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if submit_button(ui, "Verify code", pending, ready, enter) {
                    Some(OnlineAction::VerifyPasswordChangeCode {
                        code: value.to_owned(),
                    })
                } else {
                    send_code
                        .clicked()
                        .then_some(OnlineAction::SendPasswordChangeCode)
                }
            };
            if theme::action(ui, "Cancel", false).clicked() {
                self.close_account();
            }
            return action;
        }

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled_ui(email.is_some(), |ui| {
                    theme::action(ui, "Change password", false).clicked()
                })
                .inner
            {
                self.error = None;
                self.password_change = Some(PasswordChange::default());
            }
            request_button(
                ui,
                "Sign out",
                self.pending == Some(PendingAction::SignOut),
                false,
                None,
            )
            .clicked()
            .then_some(OnlineAction::Logout)
        })
        .inner
    }

    fn account_form(&mut self, ui: &mut Ui) -> Option<OnlineAction> {
        use AccountForm::{Login, Recover, Register, Reset, Verify};

        let (description, submit) = match self.form {
            Login => (None, "Sign in"),
            Register => (
                Some("We’ll email you a confirmation code."),
                "Create account",
            ),
            Verify => (
                Some("Enter the confirmation code from your email."),
                "Confirm email",
            ),
            Recover => (
                Some("We’ll email you a password reset code."),
                "Send reset code",
            ),
            Reset => (
                Some("Use the reset code from your email."),
                "Update password",
            ),
        };
        if let Some(description) = description {
            ui.label(theme::text(description, 13.0, MUTED));
        }
        ui.add_space(4.0);
        let email = form_field(
            ui,
            "Email address",
            theme::field(&mut self.email, "").char_limit(254),
        );
        let mut enter = email.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if matches!(self.form, Verify | Reset) {
            let code = form_field(
                ui,
                "Email code",
                theme::field(&mut self.code, "").char_limit(10),
            );
            enter |= code.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
        let needs_new_password = matches!(self.form, Register | Reset);
        if self.form == Login || needs_new_password {
            let hint = if self.form == Reset {
                "New password"
            } else {
                "Password"
            };
            let password = password_field(ui, &mut self.password, hint, &mut self.password_visible);
            enter |= password.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if needs_new_password {
                ui.label(theme::text(NEW_PASSWORD_REQUIREMENTS, 12.5, MUTED));
            }
        }
        let recover = self.form == Login && right_aligned_action(ui, "Forgot password?", false);
        if let Some(error) = &self.error {
            ui.label(theme::text(error, 13.0, RED));
        }
        let ready = !self.email.trim().is_empty()
            && (!matches!(self.form, Verify | Reset) || !self.code.trim().is_empty())
            && (self.form != Login || !self.password.is_empty())
            && (!needs_new_password || meets_password_requirements(&self.password));
        if submit_button(
            ui,
            submit,
            self.pending == Some(PendingAction::Submit),
            ready,
            enter,
        ) {
            let email = self.email.trim().to_owned();
            return Some(match self.form {
                Login => OnlineAction::Login {
                    email,
                    password: std::mem::take(&mut *self.password),
                },
                Register => OnlineAction::Register {
                    email,
                    password: std::mem::take(&mut *self.password),
                },
                Verify => OnlineAction::Verify {
                    email,
                    code: self.code.to_string(),
                },
                Recover => OnlineAction::Recover { email },
                Reset => OnlineAction::Reset {
                    email,
                    code: self.code.to_string(),
                    password: std::mem::take(&mut *self.password),
                },
            });
        }
        ui.add_space(4.0);
        ui.separator();
        if self.form == Login {
            let create = ui
                .add_sized(
                    [ui.available_width(), FORM_CONTROL_HEIGHT],
                    theme::button("Create account"),
                )
                .clicked();
            if recover {
                self.show_form(Recover);
            } else if create {
                self.show_form(Register);
            }
            return None;
        }
        let (back, retry) = ui
            .horizontal(|ui| {
                let back = theme::action(ui, "Back to sign in", false).clicked();
                let retry = ui
                    .with_layout(Layout::right_to_left(Align::Center), |ui| match self.form {
                        Verify => {
                            ui.add_enabled_ui(!self.email.trim().is_empty(), |ui| {
                                request_button(
                                    ui,
                                    "Resend code",
                                    self.pending == Some(PendingAction::ResendSignup),
                                    false,
                                    None,
                                )
                                .clicked()
                            })
                            .inner
                        }
                        Reset => theme::action(ui, "Request another code", false).clicked(),
                        _ => false,
                    })
                    .inner;
                (back, retry)
            })
            .inner;
        if back {
            self.show_form(Login);
        } else if retry && self.form == Reset {
            self.show_form(Recover);
        } else if retry {
            return Some(OnlineAction::Resend {
                email: self.email.trim().to_owned(),
            });
        }
        None
    }
}

fn right_aligned_action(ui: &mut Ui, label: &str, pending: bool) -> bool {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            request_button(ui, label, pending, false, None).clicked()
        })
        .inner
    })
    .inner
}

fn submit_button(ui: &mut Ui, label: &str, pending: bool, ready: bool, enter: bool) -> bool {
    ui.add_enabled_ui(ready, |ui| {
        let size = [ui.available_width(), FORM_CONTROL_HEIGHT];
        request_button(ui, label, pending, true, Some(size)).clicked() || ui.is_enabled() && enter
    })
    .inner
}

fn request_button(
    ui: &mut Ui,
    label: &str,
    pending: bool,
    primary: bool,
    size: Option<[f32; 2]>,
) -> egui::Response {
    let color = if pending {
        egui::Color32::TRANSPARENT
    } else {
        INK
    };
    let button = theme::action_button_text(theme::strong(label, 13.0, color), primary);
    let response = if let Some(size) = size {
        ui.add_sized(size, button)
    } else {
        ui.add(button)
    };
    if pending {
        let spinner = egui::Rect::from_center_size(response.rect.center(), egui::Vec2::splat(17.0));
        egui::Spinner::new()
            .color(if primary { INK } else { LAVENDER })
            .paint_at(ui, spinner);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                false,
                format!("{label}, in progress"),
            )
        });
    }
    response
}

fn form_field(ui: &mut Ui, label: &str, edit: egui::TextEdit<'_>) -> egui::Response {
    let label = ui.label(theme::strong(label, 12.5, MUTED));
    ui.add_sized([ui.available_width(), FORM_CONTROL_HEIGHT], edit)
        .labelled_by(label.id)
}

fn password_code_row(
    ui: &mut Ui,
    change: &mut PasswordChange,
    pending: bool,
) -> (egui::Response, egui::Response) {
    let label = ui.label(theme::strong("Code from your email", 12.5, MUTED));
    let send_label = if change.code_sent {
        "Resend code"
    } else {
        "Send code"
    };
    ui.horizontal(|ui| {
        let button_width = 112.0;
        let field_width = ui.available_width() - button_width - ui.spacing().item_spacing.x;
        let field = ui
            .add_sized(
                [field_width, FORM_CONTROL_HEIGHT],
                theme::field(&mut change.code, "").char_limit(10),
            )
            .labelled_by(label.id);
        let send = request_button(
            ui,
            send_label,
            pending,
            false,
            Some([button_width, FORM_CONTROL_HEIGHT]),
        );
        (field, send)
    })
    .inner
}

fn password_field(
    ui: &mut Ui,
    value: &mut String,
    label: &str,
    visible: &mut bool,
) -> egui::Response {
    let field = form_field(
        ui,
        label,
        theme::field(value, "")
            .password(!*visible)
            .char_limit(128)
            .margin(egui::Margin {
                left: 11,
                right: 70,
                top: 9,
                bottom: 9,
            }),
    );
    let mut toggle = field.rect.shrink(3.0);
    toggle.min.x = toggle.right() - 64.0;
    let action = if *visible { "Hide" } else { "Show" };
    if ui
        .place(toggle, theme::button(action))
        .on_hover_text(format!("{action} {}", label.to_lowercase()))
        .clicked()
    {
        *visible = !*visible;
    }
    field
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_spinner_keeps_the_button_bounds() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        for size in [None, Some([340.0, FORM_CONTROL_HEIGHT])] {
            let render = |pending: bool| {
                let mut bounds = egui::Rect::NOTHING;
                let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    bounds = ui
                        .add_enabled_ui(!pending, |ui| {
                            request_button(ui, "Resend code", pending, size.is_some(), size)
                        })
                        .inner
                        .rect;
                });
                (bounds, output.shapes)
            };
            let (idle, _) = render(false);
            let (pending, shapes) = render(true);
            assert_eq!(idle, pending);
            assert!(
                shapes
                    .iter()
                    .any(|shape| matches!(shape.shape, egui::Shape::Path(_)))
            );
        }
    }

    #[test]
    fn password_code_field_and_send_button_share_a_row() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut change = PasswordChange::default();
        let mut render = |sent, pending| {
            change.code_sent = sent;
            let mut bounds = (egui::Rect::NOTHING, egui::Rect::NOTHING);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(ACCOUNT_DIALOG_WIDTH);
                let (field, send) = password_code_row(ui, &mut change, pending);
                bounds = (field.rect, send.rect);
            });
            bounds
        };
        let (field, send) = render(false, false);
        assert!(field.right() < send.left());
        assert!((field.center().y - send.center().y).abs() < 1.0);
        assert_eq!(render(true, true), (field, send));
    }

    #[test]
    fn account_dialog_fits_the_window() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut panel = OnlinePanel::default();
        for size in [egui::vec2(1220.0, 792.0), egui::vec2(900.0, 610.0)] {
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for (form, changing_password) in [
                (AccountForm::Login, false),
                (AccountForm::Register, false),
                (AccountForm::Verify, false),
                (AccountForm::Recover, false),
                (AccountForm::Reset, false),
                (AccountForm::Login, true),
            ] {
                panel.show_form(form);
                panel.password_change = changing_password.then(PasswordChange::default);
                let title = if changing_password {
                    "Online account"
                } else {
                    panel.form_title()
                };
                let mut rect = egui::Rect::NOTHING;
                for _ in 0..2 {
                    let input = egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    };
                    let _ = ctx.run_ui(input, |ui| {
                        rect = egui::Modal::new(egui::Id::new("online-account"))
                            .frame(theme::card(theme::PANEL, 19))
                            .show(ui.ctx(), |ui| {
                                ui.set_width(ACCOUNT_DIALOG_WIDTH);
                                account_dialog(ui, title, |ui| {
                                    ui.add_enabled_ui(true, |ui| {
                                        if changing_password {
                                            panel
                                                .signed_in_account(ui, Some("account@example.test"))
                                        } else {
                                            panel.account_form(ui)
                                        }
                                    });
                                })
                            })
                            .response
                            .rect;
                    });
                }
                assert!(
                    viewport.contains_rect(rect),
                    "{title}: {rect:?} in {viewport:?}"
                );
                let height_limit = if changing_password { 565.0 } else { 470.0 };
                assert!(
                    rect.height() < height_limit,
                    "{title}: {rect:?} in {viewport:?}"
                );
            }
        }
    }

    #[test]
    fn password_visibility_control_has_its_own_click_target() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut password = String::new();
        let mut visible = false;
        let mut render = |events, visible: &mut bool| {
            let mut field = egui::Rect::NOTHING;
            let _ = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(396.0);
                    field = password_field(ui, &mut password, "Password", visible).rect;
                },
            );
            field
        };
        let field = render(Vec::new(), &mut visible);
        let mut click = |pos, visible: &mut bool| {
            for pressed in [true, false] {
                render(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    visible,
                );
            }
        };

        click(field.center(), &mut visible);
        assert!(!visible);
        let toggle = egui::pos2(field.right() - 30.0, field.center().y);
        click(toggle, &mut visible);
        assert!(visible);
        click(toggle, &mut visible);
        assert!(!visible);
    }
}
