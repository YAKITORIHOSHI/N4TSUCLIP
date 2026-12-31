//! Finds, downloads, and checks new versions from the project's own GitHub releases.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Response, Url, redirect::Policy};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_PAGE: &str = "https://github.com/YAKITORIHOSHI/N4TSUCLIP/releases/latest";

const LATEST: &str = "https://api.github.com/repos/YAKITORIHOSHI/N4TSUCLIP/releases/latest";
const DOWNLOADS: &str = "https://github.com/YAKITORIHOSHI/N4TSUCLIP/releases/download";
const CHECKSUMS: &str = "SHA256SUMS";
const MAX_PACKAGE: u64 = 400 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    assets: Vec<Asset>,
}

impl Release {
    pub fn has_asset(&self, name: &str) -> bool {
        self.assets.iter().any(|asset| asset.name == name)
    }

    /// The file this platform installs from, following the names used by every release.
    pub fn android_package(&self) -> String {
        format!("N4TSUCLIP-Android-{}.apk", self.version)
    }

    pub fn windows_installer(&self) -> String {
        format!(
            "N4TSUCLIP-Setup-{}-{}.msi",
            self.version,
            if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "x64"
            }
        )
    }

    /// The single-file app, where a release has one for this system.
    pub fn portable() -> Option<&'static str> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Some("UBUNTU"),
            ("linux", "aarch64") => Some("UBUNTU_ARM64"),
            ("windows", "x86_64") => Some("WINDOWS.exe"),
            ("windows", "aarch64") => Some("WINDOWS_ARM64.exe"),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Asset {
    name: String,
}

struct Source {
    latest: String,
    downloads: String,
    http: Client,
}

impl Source {
    fn new() -> Result<Self> {
        #[cfg(debug_assertions)]
        if let Ok(base) = std::env::var("N4TSUCLIP_UPDATE_TEST_SERVER") {
            // Debug builds can rehearse an update against a server on this computer.
            return Self::rehearsal(&base);
        }
        Self::with(LATEST.into(), DOWNLOADS.into(), true)
    }

    #[cfg(any(debug_assertions, test))]
    fn rehearsal(base: &str) -> Result<Self> {
        ensure!(
            base.starts_with("http://127.0.0.1:"),
            "Update rehearsals run on this computer"
        );
        Self::with(format!("{base}/latest"), format!("{base}/download"), false)
    }

    fn with(latest: String, downloads: String, https: bool) -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("N4TSUCLIP/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(IDLE)
            .https_only(https)
            // GitHub hands downloads to its own file host.
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() < 5 && github_host(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("The download left GitHub")
                }
            }))
            .build()?;
        Ok(Self {
            latest,
            downloads,
            http,
        })
    }

    async fn get(&self, url: &str) -> Result<Response> {
        let response = self
            .http
            .get(url)
            .header("accept", "application/vnd.github+json, */*")
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Could not reach GitHub to update")?;
        ensure!(
            response.status().is_success(),
            "GitHub could not provide the update (HTTP {})",
            response.status().as_u16()
        );
        Ok(response)
    }

    async fn check(&self, current: &str) -> Result<Option<Release>> {
        let body = limited(self.get(&self.latest).await?, 4 * 1024 * 1024).await?;
        let latest: Latest = serde_json::from_slice(&body).context("Unreadable release details")?;
        let version = latest
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&latest.tag_name)
            .to_owned();
        // A release without checksums is still being uploaded.
        if latest.draft
            || latest.prerelease
            || !latest.assets.iter().any(|asset| asset.name == CHECKSUMS)
            || parse(&version).context("Unreadable release version")?
                <= parse(current).context("Unreadable app version")?
        {
            return Ok(None);
        }
        Ok(Some(Release {
            version,
            notes: latest.body.unwrap_or_default().chars().take(6000).collect(),
            assets: latest.assets,
        }))
    }

    async fn download(
        &self,
        release: &Release,
        name: &str,
        folder: &Path,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<PathBuf> {
        ensure!(parse(&release.version).is_some(), "Invalid release version");
        let base = format!("{}/v{}", self.downloads, release.version);
        let sums = limited(self.get(&format!("{base}/{CHECKSUMS}")).await?, 64 * 1024).await?;
        let expected = checksum(std::str::from_utf8(&sums)?, name)
            .with_context(|| format!("This release has no checksum for {name}"))?;

        fs::create_dir_all(folder)?;
        let target = folder.join(name);
        if fs::File::open(&target)
            .ok()
            .is_some_and(|file| digest(file).is_ok_and(|found| found == expected))
        {
            return Ok(target);
        }
        let mut response = self.get(&format!("{base}/{name}")).await?;
        let total = response.content_length().unwrap_or(0);
        ensure!(total <= MAX_PACKAGE, "The update is larger than expected");
        let mut file = tempfile::Builder::new()
            .prefix("download-")
            .tempfile_in(folder)?;
        let mut hash = Sha256::new();
        let mut size = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)
            .context("The update download was interrupted")?
        {
            size += chunk.len() as u64;
            ensure!(size <= MAX_PACKAGE, "The update is larger than expected");
            hash.update(&chunk);
            file.write_all(&chunk)?;
            progress(size, total);
        }
        if <[u8; 32]>::from(hash.finalize()) != expected {
            bail!("The downloaded update did not match its checksum and was deleted");
        }
        file.as_file().sync_all()?;
        file.persist(&target)?;
        Ok(target)
    }
}

/// Returns a release newer than this build.
pub fn check_for_update() -> Result<Option<Release>> {
    block_on(async { Source::new()?.check(CURRENT_VERSION).await })
}

/// Downloads one release file into `folder` and compares it with the published SHA-256.
pub fn download_update(
    release: &Release,
    name: &str,
    folder: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<PathBuf> {
    block_on(async {
        Source::new()?
            .download(release, name, folder, progress)
            .await
    })
}

fn block_on<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(work)
}

fn github_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host == "github.com" || host.ends_with(".githubusercontent.com"))
}

fn parse(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

fn checksum(sums: &str, name: &str) -> Option<[u8; 32]> {
    let digest = sums.lines().find_map(|line| {
        let (digest, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then_some(digest)
    })?;
    if digest.len() != 64 || !digest.is_ascii() {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn digest(mut file: fs::File) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let size = std::io::Read::read(&mut file, &mut buffer)?;
        if size == 0 {
            return Ok(hash.finalize().into());
        }
        hash.update(&buffer[..size]);
    }
}

async fn limited(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(body.len() + chunk.len() <= limit, "Unexpected release data");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read as _,
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    use super::*;

    type Files = Arc<Mutex<Vec<(&'static str, Vec<u8>)>>>;

    fn serve(files: Files) -> Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}", listener.local_addr()?);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = [0; 4096];
                let size = stream.read(&mut request).unwrap_or(0);
                let path = String::from_utf8_lossy(&request[..size])
                    .split(' ')
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let body = files
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(name, _)| *name == path)
                    .map(|(_, body)| body.clone());
                let status = if body.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body = body.unwrap_or_default();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        Ok(base)
    }

    #[test]
    fn offers_only_newer_complete_releases_and_rejects_altered_files() -> Result<()> {
        let package = b"new version".to_vec();
        let sums = Sha256::digest(&package)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let latest = |tag: &str, asset: &str| {
            format!(r#"{{"tag_name":"{tag}","body":"Notes","assets":[{{"name":"{asset}"}}]}}"#)
                .into_bytes()
        };
        let files: Files = Arc::new(Mutex::new(vec![
            ("/latest", latest("v2.10.0", CHECKSUMS)),
            (
                "/download/v2.10.0/SHA256SUMS",
                format!("{sums}  UBUNTU\n{sums} *OTHER\n").into(),
            ),
            ("/download/v2.10.0/UBUNTU", package.clone()),
            ("/download/v2.10.0/OTHER", b"altered".to_vec()),
        ]));
        let base = serve(Arc::clone(&files))?;
        let source = Source::rehearsal(&base)?;
        let release = block_on(source.check("2.9.9"))?.context("missing update")?;
        assert!(release.has_asset(CHECKSUMS));
        assert!(!release.has_asset("MISSING"));
        assert_eq!(
            (release.version.as_str(), release.notes.as_str()),
            ("2.10.0", "Notes")
        );
        assert!(block_on(source.check("2.10.0"))?.is_none());
        assert!(block_on(source.check("3.0.0"))?.is_none());

        let folder = tempfile::tempdir()?;
        let mut seen = 0;
        let saved = block_on(
            source.download(&release, "UBUNTU", folder.path(), |size, _| {
                seen = size;
            }),
        )?;
        assert_eq!(fs::read(&saved)?, package);
        assert_eq!(seen, package.len() as u64);
        assert!(block_on(source.download(&release, "OTHER", folder.path(), |_, _| {})).is_err());
        assert!(block_on(source.download(&release, "MISSING", folder.path(), |_, _| {})).is_err());
        assert_eq!(fs::read_dir(folder.path())?.count(), 1);

        files.lock().unwrap()[0].1 = latest("v2.11.0", "UBUNTU");
        assert!(block_on(source.check("2.9.9"))?.is_none());
        files.lock().unwrap()[0].1 = latest("../../other", CHECKSUMS);
        assert!(block_on(source.check("2.9.9")).is_err());
        Ok(())
    }

    #[test]
    fn follows_downloads_only_to_github() {
        for (url, allowed) in [
            ("https://github.com/a", true),
            ("https://release-assets.githubusercontent.com/a", true),
            ("http://github.com/a", false),
            ("https://github.com.example.org/a", false),
            ("https://evilgithubusercontent.com/a", false),
        ] {
            assert_eq!(github_host(&Url::parse(url).unwrap()), allowed, "{url}");
        }
    }
}
