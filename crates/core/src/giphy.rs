//! GIF search through GIPHY.
//!
//! GIPHY's terms ask for direct requests from the app, its own order of results, and no stored
//! copies. Results therefore stay in memory, and the history keeps only the ids.

use std::{fmt, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use serde::Deserialize;

const API: &str = "https://api.giphy.com/v1/gifs";
const PAGE: &str = "24";
const RATING: &str = "pg-13";
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_GIF_BYTES: usize = 16 * 1024 * 1024;
/// GIPHY accepts up to 50 characters in a search.
const MAX_QUERY_CHARS: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gif {
    pub id: String,
    pub title: String,
    pub page: String,
    pub preview: String,
    pub width: u32,
    pub height: u32,
    pub full: String,
}

/// Problems that the user can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GiphyIssue {
    NoKey,
    KeyRefused,
    LimitReached,
}

impl fmt::Display for GiphyIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NoKey => "GIF search needs a GIPHY API key",
            Self::KeyRefused => "GIPHY did not accept the API key",
            Self::LimitReached => "GIPHY’s hourly search limit is used up. Try again later.",
        })
    }
}

impl std::error::Error for GiphyIssue {}

pub fn valid_giphy_key(key: &str) -> bool {
    (16..=64).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[derive(Clone)]
pub struct Giphy {
    http: Client,
    api: String,
    key: Option<String>,
}

impl Giphy {
    /// Uses the person's own key, or the one that came with this build.
    pub fn new(own_key: Option<String>) -> Result<Self> {
        let key = own_key
            .or_else(|| option_env!("N4TSUCLIP_GIPHY_KEY").map(|key| key.trim().to_owned()))
            .filter(|key| valid_giphy_key(key));
        #[cfg(debug_assertions)]
        if let Ok(api) = std::env::var("N4TSUCLIP_GIPHY_TEST_SERVER") {
            return Self::with(api, key, false);
        }
        Self::with(API.into(), key, true)
    }

    fn with(api: String, key: Option<String>, https: bool) -> Result<Self> {
        ensure!(
            https || api.starts_with("http://127.0.0.1:"),
            "GIF rehearsals run on this computer"
        );
        let http = Client::builder()
            .user_agent(concat!("N4TSUCLIP/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .https_only(https)
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() < 4 && giphy_host(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("The request left GIPHY")
                }
            }))
            .build()?;
        Ok(Self { http, api, key })
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// Searches, or lists what is trending when `query` is blank.
    pub async fn find(&self, query: &str) -> Result<Vec<Gif>> {
        let query: String = query.trim().chars().take(MAX_QUERY_CHARS).collect();
        if query.is_empty() {
            self.list("/trending", &[("limit", PAGE)]).await
        } else {
            self.list("/search", &[("q", &query), ("limit", PAGE)])
                .await
        }
    }

    /// Looks up remembered GIFs, in the order of `ids`.
    pub async fn by_ids(&self, ids: &[String]) -> Result<Vec<Gif>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = self.list("", &[("ids", &ids.join(","))]).await?;
        found.sort_by_key(|gif| ids.iter().position(|id| *id == gif.id));
        Ok(found)
    }

    async fn list(&self, path: &str, parameters: &[(&str, &str)]) -> Result<Vec<Gif>> {
        let key = self.key.as_deref().ok_or(GiphyIssue::NoKey)?;
        let response = self
            .http
            .get(format!("{}{path}", self.api))
            .query(&[("api_key", key), ("rating", RATING)])
            .query(parameters)
            .send()
            .await
            // The address holds the key, so it stays out of messages.
            .map_err(reqwest::Error::without_url)
            .context("Could not reach GIPHY")?;
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => bail!(GiphyIssue::LimitReached),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => bail!(GiphyIssue::KeyRefused),
            status => ensure!(
                status.is_success(),
                "GIPHY answered with HTTP {}",
                status.as_u16()
            ),
        }
        let body = limited(response, MAX_RESPONSE_BYTES).await?;
        Ok(serde_json::from_slice::<Answer>(&body)
            .context("GIPHY’s answer could not be read")?
            .data
            .into_iter()
            .filter_map(Entry::gif)
            .collect())
    }

    pub async fn download(&self, url: &str) -> Result<Vec<u8>> {
        let parsed = Url::parse(url)?;
        ensure!(
            giphy_host(&parsed) || !self.api.starts_with("https:"),
            "This GIF is not on GIPHY"
        );
        let response = self
            .http
            .get(parsed)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Could not load the GIF")?;
        ensure!(
            response.status().is_success(),
            "GIPHY could not provide the GIF (HTTP {})",
            response.status().as_u16()
        );
        limited(response, MAX_GIF_BYTES).await
    }
}

async fn limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            body.len() + chunk.len() <= limit,
            "GIPHY sent too much data"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn giphy_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host == "giphy.com" || host.ends_with(".giphy.com"))
}

#[derive(Deserialize)]
struct Answer {
    data: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    images: Images,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Images {
    original: Rendition,
    downsized: Rendition,
    fixed_width: Rendition,
    fixed_width_downsampled: Rendition,
}

/// GIPHY sends sizes as text and leaves fields out when a version is missing.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Rendition {
    url: String,
    width: String,
    height: String,
}

impl Entry {
    fn gif(self) -> Option<Gif> {
        let first = |choices: [&Rendition; 2]| {
            choices
                .into_iter()
                .find(|choice| !choice.url.is_empty())
                .cloned()
        };
        let preview = first([
            &self.images.fixed_width_downsampled,
            &self.images.fixed_width,
        ])?;
        let full = first([&self.images.downsized, &self.images.original])?;
        Some(Gif {
            title: if self.title.trim().is_empty() {
                "GIF".into()
            } else {
                self.title
            },
            id: self.id,
            page: self.url,
            width: preview.width.parse().ok().filter(|&size| size > 0)?,
            height: preview.height.parse().ok().filter(|&size| size > 0)?,
            preview: preview.url,
            full: full.url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    const KEY: &str = "0123456789abcdefTESTKEY";

    fn serve(
        status: &'static str,
        body: &'static str,
    ) -> Result<(String, std::sync::mpsc::Receiver<String>)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = format!("http://{}", listener.local_addr()?);
        let (sender, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0; 2048];
                let size = stream.read(&mut request).unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..size]);
                let _ = sender.send(line.lines().next().unwrap_or_default().to_owned());
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Ok((address, requests))
    }

    const ANSWER: &str = r#"{"data":[
        {"id":"a1","title":"Hello GIF","url":"https://giphy.com/gifs/a1","images":{
            "original":{"url":"https://media.giphy.com/o.gif?cid=1"},
            "downsized":{"url":"https://media.giphy.com/d.gif?cid=1"},
            "fixed_width_downsampled":{"url":"https://media.giphy.com/p.gif?cid=1","width":"200","height":"113"}}},
        {"id":"broken","images":{}}],"meta":{"status":200}}"#;

    #[tokio::test]
    async fn searches_with_the_exact_words_and_keeps_returned_addresses() -> Result<()> {
        let (api, requests) = serve("200 OK", ANSWER)?;
        let giphy = Giphy::with(api, Some(KEY.into()), false)?;
        let found = giphy.find(" good morning & hi ").await?;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].full, "https://media.giphy.com/d.gif?cid=1");
        assert_eq!((found[0].width, found[0].height), (200, 113));
        let request = requests.recv()?;
        assert!(request.starts_with("GET /search?"), "{request}");
        assert!(request.contains("q=good+morning+%26+hi"), "{request}");
        giphy.find("  ").await?;
        assert!(requests.recv()?.starts_with("GET /trending?"));
        Ok(())
    }

    #[tokio::test]
    async fn explains_missing_keys_and_the_hourly_limit_without_showing_the_key() -> Result<()> {
        let without = Giphy::with(API.into(), None, true)?;
        let error = without.find("cat").await.unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&GiphyIssue::NoKey));
        for (status, issue) in [
            ("429 Too Many Requests", GiphyIssue::LimitReached),
            ("403 Forbidden", GiphyIssue::KeyRefused),
        ] {
            let (api, _requests) = serve(status, "{}")?;
            let error = Giphy::with(api, Some(KEY.into()), false)?
                .find("cat")
                .await
                .unwrap_err();
            assert_eq!(error.downcast_ref(), Some(&issue));
        }
        let closed = Giphy::with("http://127.0.0.1:1".into(), Some(KEY.into()), false)?;
        let error = format!("{:#}", closed.find("cat").await.unwrap_err());
        assert!(!error.contains(KEY), "{error}");
        Ok(())
    }

    #[test]
    fn follows_media_only_on_giphy() {
        for (address, allowed) in [
            ("https://media3.giphy.com/x.gif", true),
            ("https://giphy.com.example.com/x.gif", false),
            ("http://media.giphy.com/x.gif", false),
        ] {
            assert_eq!(giphy_host(&Url::parse(address).unwrap()), allowed);
        }
        assert!(valid_giphy_key(KEY));
        assert!(!valid_giphy_key("two words of text"));
    }
}
