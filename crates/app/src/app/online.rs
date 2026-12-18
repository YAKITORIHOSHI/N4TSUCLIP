use eframe::egui::{self, Ui};
use n4tsuclip_core::{OnlineAction, OnlineReply};
use zeroize::{Zeroize, Zeroizing};

use super::{App, Job, desktop};
use crate::theme::{self, INK, LAVENDER, MUTED, RED};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AccountForm {
    #[default]
    Login,
    Register,
    Verify,
    Recover,
    Reset,
}

#[derive(Default)]
pub(super) struct OnlinePanel {
    pub(super) selected: bool,
    form: AccountForm,
    email: String,
    password: Zeroizing<String>,
    code: Zeroizing<String>,
    remote_invite: String,
    busy: bool,
    error: Option<String>,
}

impl OnlinePanel {
    fn show_form(&mut self, form: AccountForm) {
        if self.form != form {
            self.error = None;
            self.password.zeroize();
            self.code.zeroize();
            self.form = form;
        }
    }
}

impl App {
    pub(super) fn finish_online(&mut self, result: anyhow::Result<OnlineReply>) {
        self.online.busy = false;
        self.refresh_at = std::time::Instant::now();
        self.conversations.dirty = true;
        match result {
            Ok(OnlineReply::Notice(message)) => {
                self.online.remote_invite.clear();
                self.online.show_form(AccountForm::Login);
                self.toast(message, false);
            }
            Ok(OnlineReply::Invite(code)) => {
                self.clipboard_job(Job::CopyText(code));
                self.toast("Online invite copied. Share it privately.", false);
            }
            Ok(OnlineReply::ConfirmEmail) => {
                self.online.show_form(AccountForm::Verify);
                self.toast("Check your email for the confirmation code.", false);
            }
            Ok(OnlineReply::ResetEmailSent) => {
                self.online.show_form(AccountForm::Reset);
                self.toast("A reset code was requested for that email.", false);
            }
            Err(error) => self.online.error = Some(error.to_string()),
        }
    }

    pub(super) fn online_panel(&mut self, ui: &mut Ui) {
        let status = self.lan.online_status();
        if !status.configured {
            ui.label(theme::strong("Online setup is required", 15.0, INK));
            ui.label(theme::text(
                status
                    .issue
                    .as_deref()
                    .unwrap_or("Configure the Supabase project to sign in on this build."),
                13.0,
                MUTED,
            ));
            return;
        }
        if let Some(issue) = status.issue.as_deref() {
            ui.label(theme::text(issue, 12.5, MUTED));
        }
        if let Some(error) = &self.online.error {
            ui.label(theme::text(error, 13.0, RED));
        }
        let action = ui.add_enabled_ui(!self.online.busy, |ui| {
            if status.account.is_some() {
                ui.label(theme::strong(status.email.as_deref().unwrap_or("Signed in"), 15.0, INK));
                ui.label(theme::text(
                    "Exchange invites privately. Each person adds the other device’s invite before sending.",
                    13.0, MUTED,
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if theme::action(ui, "Copy my invite", false).clicked() {
                        return Some(OnlineAction::Invite);
                    }
                    if theme::action(ui, "Sign out", false).clicked() {
                        return Some(OnlineAction::Logout);
                    }
                    None
                }).inner.or_else(|| {
                    ui.add_sized([ui.available_width(), 34.0], theme::field(
                        &mut self.online.remote_invite, "Paste the other device’s Online invite",
                    ).char_limit(800));
                    ui.add_enabled_ui(!self.online.remote_invite.trim().is_empty(), |ui| {
                        theme::action(ui, "Add online device", true).clicked().then(|| OnlineAction::Pair {
                            invite: self.online.remote_invite.clone(),
                        })
                    }).inner
                })
            } else {
                self.online.account_form(ui)
            }
        }).inner;
        if self.online.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::text("Contacting Supabase…", 12.5, LAVENDER));
            });
        }
        if let Some(action) = action {
            self.online.error = None;
            self.online.busy = true;
            let events = self.ui_events.clone();
            let ctx = ui.ctx().clone();
            self.lan.online_action(action, move |result| {
                desktop::signal(&events, &ctx, desktop::DesktopEvent::Online(result));
            });
        }
    }
}

impl OnlinePanel {
    fn account_form(&mut self, ui: &mut Ui) -> Option<OnlineAction> {
        use AccountForm::{Login, Recover, Register, Reset, Verify};

        let (heading, description, submit) = match self.form {
            Login => (
                "Sign in",
                "Connect with paired devices on another network.",
                "Sign in",
            ),
            Register => (
                "Create account",
                "Use an email address you can confirm from this device.",
                "Create account",
            ),
            Verify => (
                "Confirm your email",
                "Enter the confirmation code from your email.",
                "Confirm email",
            ),
            Recover => (
                "Forgot password",
                "Request a password reset code for your email address.",
                "Send reset code",
            ),
            Reset => (
                "Set a new password",
                "Enter the reset code from your email and choose a new password.",
                "Update password",
            ),
        };
        ui.label(theme::strong(heading, 18.0, INK));
        ui.label(theme::text(description, 13.0, MUTED));
        ui.add_space(3.0);
        let email = ui.add_sized(
            [ui.available_width(), 34.0],
            theme::field(&mut self.email, "Email address").char_limit(254),
        );
        let mut enter = email.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if matches!(self.form, Verify | Reset) {
            let code = ui.add_sized(
                [ui.available_width(), 34.0],
                theme::field(&mut self.code, "Email code").char_limit(10),
            );
            enter |= code.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
        if matches!(self.form, Login | Register | Reset) {
            let hint = if self.form == Reset {
                "New password"
            } else {
                "Password"
            };
            let password = ui.add_sized(
                [ui.available_width(), 34.0],
                theme::field(&mut self.password, hint)
                    .password(true)
                    .char_limit(128),
            );
            enter |= password.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
        let ready = !self.email.trim().is_empty()
            && (!matches!(self.form, Verify | Reset) || !self.code.trim().is_empty())
            && (!matches!(self.form, Login | Register | Reset) || !self.password.is_empty());
        if ui
            .add_enabled_ui(ready, |ui| {
                theme::action(ui, submit, true).clicked() || ready && enter
            })
            .inner
        {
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
        let mut resend = false;
        ui.horizontal_wrapped(|ui| match self.form {
            Login => {
                if theme::action(ui, "Create account", false).clicked() {
                    self.show_form(Register);
                }
                if theme::action(ui, "Forgot password?", false).clicked() {
                    self.show_form(Recover);
                }
            }
            _ => {
                if theme::action(ui, "Back to sign in", false).clicked() {
                    self.show_form(Login);
                }
                if self.form == Register
                    && theme::action(ui, "Enter confirmation code", false).clicked()
                {
                    self.show_form(Verify);
                }
                if self.form == Verify && !self.email.trim().is_empty() {
                    resend = theme::action(ui, "Resend code", false).clicked();
                }
                if self.form == Reset && theme::action(ui, "Request another code", false).clicked()
                {
                    self.show_form(Recover);
                }
            }
        });
        resend.then(|| OnlineAction::Resend {
            email: self.email.trim().to_owned(),
        })
    }
}
