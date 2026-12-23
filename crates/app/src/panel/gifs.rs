use std::{
    collections::HashMap,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use eframe::egui::{self, TextureHandle};
use image::{AnimationDecoder as _, ImageDecoder as _, codecs::gif::GifDecoder};
use n4tsuclip_core::{Gif, Giphy, GiphyIssue, valid_giphy_key};
use tokio::{runtime::Runtime, task::JoinHandle};

/// Everyone who uses the built-in key shares one hourly limit, so typing must stop first.
const TYPING_PAUSE: Duration = Duration::from_millis(600);
const TRENDING_FOR: Duration = Duration::from_secs(15 * 60);
const MAX_FRAMES: usize = 40;
const MAX_PREVIEW_PIXELS: u64 = 400 * 800;

pub struct Animation {
    frames: Vec<(TextureHandle, f64)>,
    length: f64,
}

impl Animation {
    /// The frame for this moment, and how long it stays.
    pub fn at(&self, time: f64) -> (&TextureHandle, f64) {
        let mut left = time % self.length;
        for (texture, length) in &self.frames {
            if left < *length {
                return (texture, length - left);
            }
            left -= length;
        }
        let (texture, length) = &self.frames[0];
        (texture, *length)
    }
}

#[derive(Clone)]
pub enum Problem {
    /// The panel offers a field for a key.
    Key(GiphyIssue),
    Other(String),
}

#[derive(Default)]
struct Loaded {
    query: Option<String>,
    gifs: Vec<Gif>,
    problem: Option<Problem>,
    remembered: HashMap<String, Gif>,
    previews: HashMap<String, Option<Animation>>,
    looking_up: bool,
}

pub struct Gifs {
    runtime: Option<Runtime>,
    ctx: egui::Context,
    giphy: Option<Giphy>,
    key_file: PathBuf,
    folder: PathBuf,
    loaded: Arc<Mutex<Loaded>>,
    search: Option<JoinHandle<()>>,
    wanted: String,
    typed_at: Option<Instant>,
    loaded_at: Option<Instant>,
}

/// `~/.config/n4tsuclip/giphy.key` on Linux and `%APPDATA%\n4tsuclip\giphy.key` on Windows.
pub fn key_file() -> PathBuf {
    directories::BaseDirs::new()
        .map(|folders| folders.config_dir().to_path_buf())
        .unwrap_or_default()
        .join("n4tsuclip")
        .join("giphy.key")
}

fn read_key(path: &Path) -> Option<String> {
    let key = std::fs::read_to_string(path).ok()?.trim().to_owned();
    valid_giphy_key(&key).then_some(key)
}

impl Gifs {
    pub fn new(ctx: egui::Context, key_file: PathBuf, folder: PathBuf) -> Self {
        // GIFs picked earlier only have to last until they are pasted.
        let _ = std::fs::remove_dir_all(&folder);
        Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("n4tsuclip-gifs")
                .enable_all()
                .build()
                .ok(),
            ctx,
            giphy: Giphy::new(read_key(&key_file)).ok(),
            key_file,
            folder,
            loaded: Arc::default(),
            search: None,
            wanted: String::new(),
            typed_at: None,
            loaded_at: None,
        }
    }

    pub fn has_key(&self) -> bool {
        self.giphy.as_ref().is_some_and(Giphy::has_key)
    }

    /// Picks up a key file that appeared since the last time.
    pub fn check_key(&mut self) {
        if !self.has_key() && self.key_file.exists() {
            self.reload();
        }
    }

    fn reload(&mut self) {
        self.giphy = Giphy::new(read_key(&self.key_file)).ok();
        *self.loaded.lock().expect("GIF results") = Loaded::default();
        self.loaded_at = None;
    }

    pub fn save_key(&mut self, key: &str) -> Result<()> {
        let key = key.trim();
        ensure!(
            valid_giphy_key(key),
            "This does not look like a GIPHY API key"
        );
        let folder = self
            .key_file
            .parent()
            .context("Locate the settings folder")?;
        std::fs::create_dir_all(folder)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        std::io::Write::write_all(&mut file, key.as_bytes())?;
        file.persist(&self.key_file)?;
        self.reload();
        Ok(())
    }

    /// Call each frame while the GIF tab shows, with what the search field holds.
    pub fn update(&mut self, query: &str) {
        let query = query.trim();
        let stale = query.is_empty()
            && self
                .loaded_at
                .is_some_and(|loaded| loaded.elapsed() > TRENDING_FOR);
        if query != self.wanted {
            self.wanted = query.to_owned();
            self.typed_at = Some(Instant::now());
        }
        if let Some(typed) = self.typed_at {
            let waited = typed.elapsed();
            if waited < TYPING_PAUSE {
                self.ctx
                    .request_repaint_after_for(TYPING_PAUSE - waited, super::viewport());
                return;
            }
            self.typed_at = None;
        }
        let current = {
            let loaded = self.loaded.lock().expect("GIF results");
            loaded.query.as_deref() == Some(&self.wanted)
        };
        if (!current || stale) && self.search.as_ref().is_none_or(JoinHandle::is_finished) {
            self.start_search();
        }
    }

    pub fn retry(&mut self) {
        self.start_search();
    }

    fn start_search(&mut self) {
        let (Some(runtime), Some(giphy)) = (&self.runtime, self.giphy.clone()) else {
            return;
        };
        self.loaded_at = Some(Instant::now());
        let query = self.wanted.clone();
        let loaded = Arc::clone(&self.loaded);
        let ctx = self.ctx.clone();
        self.search = Some(runtime.spawn(async move {
            let result = giphy.find(&query).await;
            {
                let mut loaded = loaded.lock().expect("GIF results");
                loaded.query = Some(query);
                loaded.gifs.clear();
                loaded.problem = None;
                match result {
                    Ok(gifs) => loaded.gifs = gifs,
                    Err(error) => {
                        loaded.problem = Some(match error.downcast_ref::<GiphyIssue>() {
                            Some(&issue @ (GiphyIssue::NoKey | GiphyIssue::KeyRefused)) => {
                                Problem::Key(issue)
                            }
                            _ => Problem::Other(format!("{error:#}")),
                        });
                    }
                }
                let Loaded {
                    gifs,
                    remembered,
                    previews,
                    ..
                } = &mut *loaded;
                previews.retain(|id, _| {
                    remembered.contains_key(id) || gifs.iter().any(|gif| gif.id == *id)
                });
            }
            ctx.request_repaint_of(super::viewport());
        }));
    }

    /// `None` while the search runs.
    pub fn results(&self) -> Option<Result<Vec<Gif>, Problem>> {
        let loaded = self.loaded.lock().expect("GIF results");
        if loaded.query.as_deref() != Some(&self.wanted) || self.typed_at.is_some() {
            return None;
        }
        Some(match &loaded.problem {
            Some(problem) => Err(problem.clone()),
            None => Ok(loaded.gifs.clone()),
        })
    }

    /// Recent GIFs are saved by id, so their addresses are looked up once per session.
    pub fn remembered(&mut self, ids: &[String]) -> Vec<Gif> {
        let mut loaded = self.loaded.lock().expect("GIF results");
        let missing = ids.iter().any(|id| !loaded.remembered.contains_key(id));
        if missing
            && !loaded.looking_up
            && let (Some(runtime), Some(giphy)) = (&self.runtime, &self.giphy)
            && giphy.has_key()
        {
            // Stays set after a failure, so a removed GIF does not use up the shared limit.
            loaded.looking_up = true;
            let (giphy, ids) = (giphy.clone(), ids.to_vec());
            let (loaded, ctx) = (Arc::clone(&self.loaded), self.ctx.clone());
            runtime.spawn(async move {
                if let Ok(found) = giphy.by_ids(&ids).await {
                    let mut loaded = loaded.lock().expect("GIF results");
                    for gif in found {
                        loaded.remembered.insert(gif.id.clone(), gif);
                    }
                }
                ctx.request_repaint_of(super::viewport());
            });
        }
        ids.iter()
            .filter_map(|id| loaded.remembered.get(id).cloned())
            .collect()
    }

    pub fn remember(&self, gif: &Gif) {
        self.loaded
            .lock()
            .expect("GIF results")
            .remembered
            .insert(gif.id.clone(), gif.clone());
    }

    /// Runs `draw` with the preview, and starts loading it the first time.
    pub fn preview<T>(&self, gif: &Gif, draw: impl FnOnce(Option<&Animation>) -> T) -> T {
        let mut loaded = self.loaded.lock().expect("GIF results");
        if !loaded.previews.contains_key(&gif.id) {
            loaded.previews.insert(gif.id.clone(), None);
            if let (Some(runtime), Some(giphy)) = (&self.runtime, self.giphy.clone()) {
                let (loaded, ctx, gif) = (Arc::clone(&self.loaded), self.ctx.clone(), gif.clone());
                runtime.spawn(async move {
                    let animation = match giphy.download(&gif.preview).await {
                        Ok(bytes) => animation(&ctx, &gif.id, &bytes).ok(),
                        Err(_) => None,
                    };
                    if let Some(animation) = animation {
                        loaded
                            .lock()
                            .expect("GIF results")
                            .previews
                            .insert(gif.id, Some(animation));
                        ctx.request_repaint_of(super::viewport());
                    }
                });
            }
        }
        draw(loaded.previews.get(&gif.id).and_then(Option::as_ref))
    }

    /// Fetches the picture to insert and hands its path to `finished`.
    pub fn fetch(&self, gif: &Gif, finished: impl FnOnce(Result<PathBuf>) + Send + 'static) {
        let (Some(runtime), Some(giphy)) = (&self.runtime, self.giphy.clone()) else {
            finished(Err(anyhow::anyhow!("GIF search is unavailable")));
            return;
        };
        let path = self.folder.join(file_name(&gif.title, &gif.id));
        let url = gif.full.clone();
        runtime.spawn(async move {
            let result = async {
                let bytes = giphy.download(&url).await?;
                ensure!(
                    bytes.starts_with(b"GIF8"),
                    "GIPHY sent something other than a GIF"
                );
                std::fs::create_dir_all(path.parent().context("Locate the GIF folder")?)?;
                std::fs::write(&path, bytes)?;
                Ok(path)
            }
            .await;
            finished(result);
        });
    }
}

fn file_name(title: &str, id: &str) -> String {
    let name: String = title
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let name = name
        .split('-')
        .filter(|part| !part.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let id: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(24)
        .collect();
    let name: String = name.chars().take(60).collect();
    if name.is_empty() {
        format!("{id}.gif")
    } else {
        format!("{name}-{id}.gif")
    }
}

fn animation(ctx: &egui::Context, id: &str, bytes: &[u8]) -> Result<Animation> {
    let mut decoder = GifDecoder::new(Cursor::new(bytes))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    decoder.set_limits(limits)?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PREVIEW_PIXELS,
        "The preview is too large"
    );
    let mut frames = Vec::new();
    for frame in decoder.into_frames().take(MAX_FRAMES) {
        let frame = frame?;
        let (top, bottom) = frame.delay().numer_denom_ms();
        // Browsers also slow down frames that ask for almost no time.
        let seconds = f64::from(top) / f64::from(bottom.max(1)) / 1000.0;
        let seconds = if seconds < 0.02 { 0.1 } else { seconds };
        let pixels = frame.into_buffer();
        let size = [pixels.width() as usize, pixels.height() as usize];
        frames.push((
            ctx.load_texture(
                format!("gif-{id}-{}", frames.len()),
                egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw()),
                egui::TextureOptions::LINEAR,
            ),
            seconds,
        ));
    }
    ensure!(!frames.is_empty(), "The preview has no frames");
    Ok(Animation {
        length: frames.iter().map(|(_, seconds)| seconds).sum(),
        frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, RgbaImage, codecs::gif::GifEncoder};

    #[test]
    fn previews_play_their_frames_in_turn() -> Result<()> {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            for shade in [0, 255] {
                encoder.encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(4, 3, image::Rgba([shade, shade, shade, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(200, 1),
                ))?;
            }
        }
        let animation = animation(&egui::Context::default(), "test", &bytes)?;
        let first = animation.at(0.05).0.id();
        let (second, left) = animation.at(0.25);
        assert_ne!(first, second.id());
        assert!((left - 0.15).abs() < 0.01);
        assert_eq!(animation.at(0.45).0.id(), first);
        Ok(())
    }

    #[test]
    fn names_saved_gifs_without_unsafe_characters() {
        assert_eq!(
            file_name("Happy ../../Dance: GIF by Someone", "aB3/x"),
            "Happy-Dance-GIF-by-Someone-aB3x.gif"
        );
        assert_eq!(file_name("***", "id9"), "id9.gif");
    }

    #[test]
    fn saves_and_finds_a_key_outside_the_project() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("n4tsuclip/giphy.key");
        let mut gifs = Gifs::new(
            egui::Context::default(),
            path.clone(),
            folder.path().join("gifs"),
        );
        assert!(gifs.save_key("not a key").is_err() && !path.exists());
        gifs.save_key(" 0123456789abcdefTESTKEY\n")?;
        assert!(gifs.has_key());
        assert_eq!(std::fs::read_to_string(path)?, "0123456789abcdefTESTKEY");
        Ok(())
    }
}
