mod api;
mod relay;
#[cfg(test)]
mod tests;

use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use curve25519_dalek::montgomery::MontgomeryPoint;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    sync::{Mutex, broadcast, watch},
    time,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Device, Event, Store, now};

use self::api::{Api, ApiError, Session};

const INVITE_PREFIX: &str = "n4tsuclip-online-v1:";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OnlineAction {
    Login {
        email: String,
        password: String,
    },
    Register {
        email: String,
        password: String,
    },
    Verify {
        email: String,
        code: String,
    },
    Resend {
        email: String,
    },
    Recover {
        email: String,
    },
    Reset {
        email: String,
        code: String,
        password: String,
    },
    Logout,
    Invite,
    Pair {
        invite: String,
    },
}

#[derive(Serialize)]
#[serde(tag = "result", content = "value", rename_all = "snake_case")]
pub enum OnlineReply {
    Notice(String),
    ConfirmEmail,
    ResetEmailSent,
    Invite(String),
}

#[derive(Clone, Default, Serialize)]
pub struct OnlineStatus {
    pub configured: bool,
    pub account: Option<Uuid>,
    pub email: Option<String>,
    pub issue: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Invite {
    device: Device,
    account: Uuid,
    key: [u8; 32],
}

#[derive(Default)]
struct Auth {
    session: Option<Session>,
    recovery: Option<Recovery>,
}

struct Recovery {
    email: String,
    code: Zeroizing<String>,
    session: Session,
}

pub(crate) struct Online {
    api: Option<Api>,
    store: Arc<Store>,
    events: broadcast::Sender<Event>,
    auth: Mutex<Auth>,
    status: RwLock<OnlineStatus>,
    changed: watch::Sender<()>,
}

impl Online {
    pub(crate) fn new(store: Arc<Store>, events: broadcast::Sender<Event>) -> Self {
        Self::with_api(store, events, Api::configured())
    }

    fn with_api(
        store: Arc<Store>,
        events: broadcast::Sender<Event>,
        api: Result<Option<Api>>,
    ) -> Self {
        let mut status = OnlineStatus::default();
        let api = match api {
            Ok(api) => api,
            Err(error) => {
                status.issue = Some(error.to_string());
                None
            }
        };
        let session = api.as_ref().and_then(|api| {
            status.configured = true;
            match store.online_session(api.project()).and_then(|saved| {
                saved
                    .map(|saved| serde_json::from_str::<Session>(&saved)?.validate())
                    .transpose()
            }) {
                Ok(session) => session,
                Err(error) => {
                    status.issue = Some(format!("Open saved online session · {error}"));
                    None
                }
            }
        });
        if let Some(session) = &session {
            status.account = Some(session.user.id);
            status.email = session.user.email.clone();
        }
        Self {
            api,
            store,
            events,
            auth: Mutex::new(Auth {
                session,
                recovery: None,
            }),
            status: RwLock::new(status),
            changed: watch::channel(()).0,
        }
    }

    pub(crate) fn status(&self) -> OnlineStatus {
        self.status.read().expect("online status").clone()
    }

    fn save(&self, api: &Api, auth: &mut Auth, session: Option<Session>) -> Result<()> {
        let saved = session
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?
            .map(Zeroizing::new);
        self.store
            .save_online_session(api.project(), saved.as_deref().map(String::as_str))?;
        let mut status = self.status.write().expect("online status");
        status.account = session.as_ref().map(|session| session.user.id);
        status.email = session
            .as_ref()
            .and_then(|session| session.user.email.clone());
        status.issue = None;
        auth.session = session;
        self.changed.send_replace(());
        Ok(())
    }

    async fn session(&self, api: &Api, auth: &mut Auth) -> Result<Session> {
        let session = auth.session.as_ref().context("Sign in to use Online")?;
        if session.expires_at > now() + 30 {
            return Ok(session.clone());
        }
        match api.refresh(session).await {
            Ok(session) => {
                self.save(api, auth, Some(session.clone()))?;
                Ok(session)
            }
            Err(error)
                if error.downcast_ref::<ApiError>().is_some_and(|error| {
                    error.status == StatusCode::UNAUTHORIZED
                        || (error.status == StatusCode::BAD_REQUEST
                            && matches!(
                                error.code.as_str(),
                                "refresh_token_not_found"
                                    | "refresh_token_already_used"
                                    | "session_not_found"
                                    | "invalid_grant"
                            ))
                }) =>
            {
                self.save(api, auth, None)?;
                anyhow::bail!("Your online session expired. Sign in again.")
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn perform(&self, action: OnlineAction) -> Result<OnlineReply> {
        let api = self
            .api
            .as_ref()
            .context("Online is unavailable. Configure the Supabase project for this build.")?;
        let mut auth = self.auth.lock().await;
        match action {
            OnlineAction::Login { email, password } => {
                let password = Zeroizing::new(password);
                let session = api
                    .auth(
                        Method::POST,
                        "token?grant_type=password",
                        json!({ "email": address(&email)?, "password": password.as_str() }),
                        None,
                    )
                    .await?
                    .json::<Session>()
                    .await?
                    .validate()?;
                auth.recovery = None;
                self.save(api, &mut auth, Some(session))?;
                Ok(OnlineReply::Notice("Signed in to Online.".into()))
            }
            OnlineAction::Register { email, password } => {
                let password = Zeroizing::new(password);
                let body: serde_json::Value = api
                    .auth(
                        Method::POST,
                        "signup",
                        json!({ "email": address(&email)?, "password": new_password(&password)? }),
                        None,
                    )
                    .await?
                    .json()
                    .await?;
                if body
                    .get("access_token")
                    .is_some_and(serde_json::Value::is_string)
                {
                    let session = serde_json::from_value::<Session>(body)?.validate()?;
                    self.save(api, &mut auth, Some(session))?;
                    Ok(OnlineReply::Notice("Account created.".into()))
                } else {
                    Ok(OnlineReply::ConfirmEmail)
                }
            }
            OnlineAction::Verify { email, code } => {
                let session = verify(api, &email, &code, "email").await?;
                self.save(api, &mut auth, Some(session))?;
                Ok(OnlineReply::Notice(
                    "Email confirmed. You're signed in.".into(),
                ))
            }
            OnlineAction::Resend { email } => {
                api.auth(
                    Method::POST,
                    "resend",
                    json!({ "email": address(&email)?, "type": "signup" }),
                    None,
                )
                .await?;
                Ok(OnlineReply::ConfirmEmail)
            }
            OnlineAction::Recover { email } => {
                auth.recovery = None;
                api.auth(
                    Method::POST,
                    "recover",
                    json!({ "email": address(&email)? }),
                    None,
                )
                .await?;
                Ok(OnlineReply::ResetEmailSent)
            }
            OnlineAction::Reset {
                email,
                code,
                password,
            } => {
                let password = Zeroizing::new(password);
                let code = Zeroizing::new(code);
                let email = address(&email)?;
                let password = new_password(&password)?;
                let session = match &auth.recovery {
                    Some(saved)
                        if saved.email == email
                            && saved.code.trim() == code.trim()
                            && saved.session.expires_at > now() =>
                    {
                        saved.session.clone()
                    }
                    _ => {
                        let session = verify(api, email, &code, "recovery").await?;
                        auth.recovery = Some(Recovery {
                            email: email.to_owned(),
                            code,
                            session: session.clone(),
                        });
                        session
                    }
                };
                api.auth(
                    Method::PUT,
                    "user",
                    json!({ "password": password }),
                    Some(&session),
                )
                .await?;
                auth.recovery = None;
                let _ = api.sign_out(&session).await;
                Ok(OnlineReply::Notice(
                    "Password updated. Sign in with your new password.".into(),
                ))
            }
            OnlineAction::Logout => {
                let old = auth.session.clone();
                auth.recovery = None;
                self.save(api, &mut auth, None)?;
                if let Some(session) = old {
                    let _ = api.sign_out(&session).await;
                }
                Ok(OnlineReply::Notice("Signed out of Online.".into()))
            }
            OnlineAction::Invite => {
                let session = self.session(api, &mut auth).await?;
                let private = Zeroizing::new(self.store.private_key()?);
                let invite = Invite {
                    account: session.user.id,
                    device: self.store.device()?,
                    key: MontgomeryPoint::mul_base_clamped(*private).to_bytes(),
                };
                Ok(OnlineReply::Invite(format!(
                    "{INVITE_PREFIX}{}",
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&invite)?)
                )))
            }
            OnlineAction::Pair { invite } => {
                let session = self.session(api, &mut auth).await?;
                let device = self.store.device()?;
                let invite = decode_invite(&invite, device.id)?;
                let private = Zeroizing::new(self.store.private_key()?);
                relay::pairing_key(&private, invite.key)?;
                self.store.check_peer_key(&invite.device, &invite.key)?;
                relay::add_link(api, &session, device.id, invite.account, invite.device.id).await?;
                self.store.trust_online(
                    &invite.device,
                    &invite.key,
                    session.user.id,
                    invite.account,
                )?;
                self.changed.send_replace(());
                let _ = self.events.send(Event::ConversationChanged);
                Ok(OnlineReply::Notice(format!(
                    "{} added. Both devices must add each other's invite.",
                    invite.device.name
                )))
            }
        }
    }

    pub(crate) async fn run(self: Arc<Self>) {
        let Some(api) = self.api.as_ref() else { return };
        let mut tick = time::interval(Duration::from_secs(3));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut changed = self.changed.subscribe();
        let mut last_links = None;
        loop {
            tick.tick().await;
            let session = {
                let mut auth = self.auth.lock().await;
                if auth.session.is_none() {
                    continue;
                }
                let session = self.session(api, &mut auth).await;
                changed.borrow_and_update();
                session
            };
            let result = match session {
                Ok(session) => {
                    // A sign-out or route change drops in-flight relay requests.
                    let device = self.store.device().map(|device| device.id);
                    tokio::select! {
                        _ = changed.changed() => continue,
                        result = async {
                            let device = device?;
                            if last_links.as_ref().is_none_or(|(id, at): &(Uuid, time::Instant)| {
                                *id != session.user.id || at.elapsed() > Duration::from_secs(30)
                            }) {
                                let current = self.auth.lock().await;
                                if current.session.as_ref().is_none_or(|active| active.user.id != session.user.id) {
                                    return Ok(());
                                }
                                relay::prune_links(api, &session, device, &self.store).await?;
                                last_links = Some((session.user.id, time::Instant::now()));
                            }
                            relay::tick(api, &session, device, &self.store, &self.events).await
                        } => result,
                    }
                }
                Err(error) => Err(error),
            };
            let issue = result.err().map(|error| {
                if error
                    .downcast_ref::<ApiError>()
                    .is_some_and(|error| error.code == "PGRST205")
                {
                    "Apply the N4TSUCLIP database migration to activate Online connections.".into()
                } else {
                    error.to_string()
                }
            });
            let mut status = self.status.write().expect("online status");
            if status.issue != issue {
                status.issue = issue;
                let _ = self.events.send(Event::ConversationChanged);
            }
        }
    }
}

fn address(email: &str) -> Result<&str> {
    let email = email.trim();
    ensure!(
        email.len() <= 254
            && email
                .split_once('@')
                .is_some_and(|(name, host)| !name.is_empty() && !host.is_empty())
            && !email.chars().any(char::is_whitespace),
        "Enter a valid email address."
    );
    Ok(email)
}

fn new_password(password: &str) -> Result<&str> {
    ensure!(
        (8..=72).contains(&password.len()),
        "Use a password between 8 and 72 bytes long."
    );
    Ok(password)
}

async fn verify(api: &Api, email: &str, code: &str, kind: &str) -> Result<Session> {
    let code = code.trim();
    ensure!(
        (6..=10).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_digit()),
        "Enter the code from your email."
    );
    api.auth(
        Method::POST,
        "verify",
        json!({ "email": address(email)?, "token": code, "type": kind }),
        None,
    )
    .await?
    .json::<Session>()
    .await?
    .validate()
}

fn decode_invite(value: &str, local: Uuid) -> Result<Invite> {
    let code = value
        .trim()
        .strip_prefix(INVITE_PREFIX)
        .context("Paste an N4TSUCLIP Online invite.")?;
    ensure!(code.len() <= 768, "The Online invite is too long.");
    let bytes = URL_SAFE_NO_PAD
        .decode(code)
        .context("The Online invite is invalid.")?;
    let invite: Invite = serde_json::from_slice(&bytes).context("The Online invite is invalid.")?;
    ensure!(
        invite.device.valid() && invite.device.id != local && !invite.account.is_nil(),
        "The invite must come from another device."
    );
    Ok(invite)
}
