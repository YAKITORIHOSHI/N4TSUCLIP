use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::now;

pub(super) struct Api {
    http: Client,
    url: Url,
    key: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub(super) struct Session {
    #[serde(flatten)]
    tokens: Tokens,
    pub user: User,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    expires_in: i64,
}

#[derive(Deserialize, Serialize, Clone)]
struct Tokens {
    access_token: String,
    refresh_token: String,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

#[derive(Deserialize, Serialize, Clone)]
pub(super) struct User {
    pub id: Uuid,
    pub email: Option<String>,
}

impl Session {
    pub fn validate(mut self) -> Result<Self> {
        ensure!(
            !self.tokens.access_token.is_empty() && !self.tokens.refresh_token.is_empty(),
            "The online service returned an incomplete session."
        );
        ensure!(
            !self.user.id.is_nil(),
            "The online service returned an invalid account."
        );
        if self.expires_at == 0 {
            self.expires_at = now().saturating_add(self.expires_in);
        }
        Ok(self)
    }
}

#[derive(Debug)]
pub(super) struct ApiError {
    pub status: StatusCode,
    pub code: String,
    message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code == "over_email_send_rate_limit" {
            return f.write_str(&self.message);
        }
        write!(f, "{} (HTTP {})", self.message, self.status.as_u16())
    }
}

impl std::error::Error for ApiError {}

impl Api {
    pub fn configured() -> Result<Option<Self>> {
        let url = std::env::var("N4TSUCLIP_SUPABASE_URL")
            .ok()
            .or_else(|| option_env!("N4TSUCLIP_SUPABASE_URL").map(str::to_owned));
        let key = std::env::var("N4TSUCLIP_SUPABASE_PUBLISHABLE_KEY")
            .ok()
            .or_else(|| option_env!("N4TSUCLIP_SUPABASE_PUBLISHABLE_KEY").map(str::to_owned));
        match (url, key) {
            (None, None) => Ok(None),
            (Some(url), Some(key)) => Self::new(&url, key).map(Some),
            _ => anyhow::bail!("Online setup is incomplete in this build."),
        }
    }

    pub(super) fn new(url: &str, key: String) -> Result<Self> {
        let mut url = Url::parse(url).context("Invalid online service address.")?;
        let allowed = url.scheme() == "https"
            || cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        ensure!(
            allowed
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "The online service address must be an HTTPS origin."
        );
        ensure!(
            key.starts_with("sb_publishable_")
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
            "The online service key is invalid."
        );
        url.set_path("/");
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(18))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { http, url, key })
    }

    pub fn project(&self) -> &str {
        self.url.as_str()
    }

    fn request(&self, method: Method, path: &str, session: Option<&Session>) -> RequestBuilder {
        let url = self.url.join(path).expect("static online endpoint");
        let request = self.http.request(method, url).header("apikey", &self.key);
        match session {
            Some(session) => request.bearer_auth(&session.tokens.access_token),
            None => request,
        }
    }

    /// Treats a rejected access token as expired, for when the local clock runs behind.
    pub fn expire(session: &mut Session) {
        session.expires_at = 0;
    }

    pub fn rest(&self, method: Method, table: &str, session: &Session) -> RequestBuilder {
        // Message parts carry up to 2 MB of text per request.
        self.request(method, &format!("rest/v1/{table}"), Some(session))
            .timeout(Duration::from_secs(60))
    }

    pub fn storage(&self, method: Method, path: &str, session: &Session) -> RequestBuilder {
        // A 4 MiB part needs minutes on a slow mobile uplink.
        self.request(method, &format!("storage/v1/object/{path}"), Some(session))
            .timeout(Duration::from_secs(240))
    }

    pub async fn auth(
        &self,
        method: Method,
        path: &str,
        body: Value,
        session: Option<&Session>,
    ) -> Result<Response> {
        send(
            self.request(method, &format!("auth/v1/{path}"), session)
                .json(&body),
        )
        .await
    }

    pub async fn refresh(&self, session: &Session) -> Result<Session> {
        let response = self
            .auth(
                Method::POST,
                "token?grant_type=refresh_token",
                serde_json::json!({ "refresh_token": session.tokens.refresh_token }),
                None,
            )
            .await?;
        let next = json_body::<Session>(response).await?.validate()?;
        ensure!(
            next.user.id == session.user.id,
            "The online session returned a different account."
        );
        Ok(next)
    }

    pub async fn sign_out(&self, session: &Session) -> Result<()> {
        send(self.request(Method::POST, "auth/v1/logout?scope=local", Some(session))).await?;
        Ok(())
    }
}

pub(super) async fn read<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    json_body(send(request).await?).await
}

pub(super) async fn json_body<T: DeserializeOwned>(response: Response) -> Result<T> {
    response
        .json()
        .await
        .map_err(reqwest::Error::without_url)
        .context("The online service returned an unreadable response.")
}

pub(super) async fn send(request: RequestBuilder) -> Result<Response> {
    let response = request
        .send()
        .await
        .map_err(|error| error.without_url())
        .context("Could not reach the online service.")?;
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    let code = body
        .get("error_code")
        .or_else(|| body.get("code"))
        .or_else(|| body.get("error"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let fallback = if status == StatusCode::TOO_MANY_REQUESTS {
        "Too many requests. Try again in a moment."
    } else {
        "The online request could not be completed."
    };
    let mut message: String = body
        .get("msg")
        .or_else(|| body.get("message"))
        .or_else(|| body.get("error_description"))
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(220)
        .collect();
    if message.trim().is_empty() || message.to_ascii_lowercase().contains("supabase") {
        message = fallback.to_owned();
    }
    Err(ApiError {
        status,
        code,
        message,
    }
    .into())
}
