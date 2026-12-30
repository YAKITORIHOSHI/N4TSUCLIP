use std::{
    fs::File,
    io::{Cursor, Read},
    net::SocketAddr,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, codecs::png::PngDecoder};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 12_000_000;
pub(crate) const MAX_SIDE: u32 = 8192;
pub const EMOJI_CATALOG: &str = include_str!("../assets/emoji.tsv");
pub const REACTIONS: &[(&str, &str)] = &[
    ("❤", "Love"),
    ("😆", "Laugh"),
    ("😮", "Surprised"),
    ("😢", "Sad"),
    ("😠", "Angry"),
    ("👍", "Like"),
    ("😀", "Happy"),
    ("😂", "Tears of joy"),
    ("😉", "Wink"),
    ("😍", "Heart eyes"),
    ("😎", "Cool"),
    ("😅", "Relieved"),
    ("🙌", "Celebration"),
    ("👏", "Applause"),
    ("🙏", "Thanks"),
    ("🎉", "Party"),
    ("🔥", "Fire"),
    ("✨", "Sparkles"),
    ("💯", "Hundred"),
    ("👀", "Eyes"),
    ("✅", "Check mark"),
    ("😐", "Neutral"),
    ("😱", "Scared"),
    ("😴", "Sleepy"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Text,
    Image,
    Message,
    Chat,
    File,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Clipboard text",
            Self::Image => "Image",
            Self::Message | Self::Chat => "Message",
            Self::File => "File",
        }
    }

    pub fn is_clipboard(self) -> bool {
        matches!(self, Self::Text | Self::Image)
    }

    pub(crate) fn is_conversation(self) -> bool {
        matches!(self, Self::Chat | Self::File)
    }

    pub(crate) fn limit(self) -> usize {
        match self {
            Self::Image => MAX_IMAGE_BYTES,
            Self::Text | Self::Message | Self::Chat => MAX_TEXT_BYTES,
            Self::File => MAX_FILE_BYTES,
        }
    }
}

pub struct Item {
    pub(crate) kind: Kind,
    pub(crate) data: Vec<u8>,
    pub(crate) digest: [u8; 32],
    pub(crate) preview: String,
}

impl Item {
    pub fn text(kind: Kind, text: impl Into<String>) -> Result<Self> {
        ensure!(
            matches!(kind, Kind::Text | Kind::Message | Kind::Chat),
            "Text requires a text or message kind"
        );
        Self::new(kind, text.into().into_bytes())
    }

    pub fn png(bytes: Vec<u8>) -> Result<Self> {
        Self::new(Kind::Image, bytes)
    }

    pub fn file(name: &str, data: Vec<u8>) -> Result<Self> {
        ensure!(
            valid_file_name(name),
            "Enter a valid file name up to 255 bytes"
        );
        ensure!(data.len() <= MAX_FILE_BYTES, "File exceeds 64 MiB");
        Ok(Self {
            kind: Kind::File,
            digest: *blake3::hash(&data).as_bytes(),
            data,
            preview: name.to_owned(),
        })
    }

    pub fn can_broadcast_file(name: &str) -> bool {
        valid_file_name(name) && !name.to_ascii_lowercase().ends_with(".zip")
    }

    pub fn read_file(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .context("Choose a file with a name")?
            .to_string_lossy();
        let metadata = path.metadata()?;
        ensure!(metadata.is_file(), "Choose a regular file");
        ensure!(
            metadata.len() <= MAX_FILE_BYTES as u64,
            "File exceeds 64 MiB"
        );
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::file(&name, bytes)
    }

    pub(crate) fn new(kind: Kind, data: Vec<u8>) -> Result<Self> {
        ensure!(!data.is_empty(), "This clipboard item is empty");
        ensure!(
            data.len() <= kind.limit(),
            "{} exceeds the size limit",
            kind.label()
        );
        let preview = match kind {
            Kind::Image => image_preview(&decode_png(&data)?),
            Kind::Text | Kind::Message | Kind::Chat => {
                let text = std::str::from_utf8(&data)?;
                ensure!(
                    kind == Kind::Text || !text.trim().is_empty(),
                    "Write a message first"
                );
                let mut preview = String::new();
                for word in text.split_whitespace() {
                    if !preview.is_empty() {
                        preview.push(' ');
                    }
                    preview.extend(word.chars().filter(|ch| !ch.is_control()).take(161));
                    if preview.chars().count() > 160 {
                        preview = preview.chars().take(160).collect();
                        preview.push('…');
                        break;
                    }
                }
                if preview.is_empty() {
                    preview = "Whitespace".to_owned();
                }
                preview
            }
            Kind::File => anyhow::bail!("A file requires a name"),
        };
        let digest = *blake3::hash(&data).as_bytes();
        Ok(Self {
            kind,
            data,
            digest,
            preview,
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }

    pub fn file_name(&self) -> Option<&str> {
        (self.kind == Kind::File).then_some(&self.preview)
    }
}

pub(crate) fn image_preview(image: &DynamicImage) -> String {
    format!("PNG image · {} × {}", image.width(), image.height())
}

pub(crate) fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Reads a text attachment as UTF-8 or UTF-16, up to the text limit.
pub fn preview_text(data: &[u8]) -> String {
    let bytes = &data[..data.len().min(MAX_TEXT_BYTES)];
    let text = if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        let little_endian = bytes[0] == 0xff;
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if little_endian {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect::<Vec<_>>();
        std::borrow::Cow::Owned(String::from_utf16_lossy(&units))
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
    };
    let mut text = text.into_owned();
    if data.len() > bytes.len() {
        text.push_str("\n\nThis shows the first 1 MiB. Save the file to read the rest.");
    }
    text
}

pub fn decode_png(bytes: &[u8]) -> Result<DynamicImage> {
    ensure!(bytes.len() <= MAX_IMAGE_BYTES, "PNG exceeds 20 MiB");
    decode_image(PngDecoder::with_limits(Cursor::new(bytes), image_limits())?)
}

pub fn decode_attachment(bytes: &[u8]) -> Result<DynamicImage> {
    ensure!(bytes.len() <= MAX_FILE_BYTES, "File exceeds 64 MiB");
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(image_limits());
    decode_image(reader.into_decoder()?)
}

fn image_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits
}

fn decode_image(mut decoder: impl ImageDecoder) -> Result<DynamicImage> {
    decoder.set_limits(image_limits())?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Image exceeds 12 megapixels"
    );
    Ok(DynamicImage::from_decoder(decoder)?)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    pub platform: String,
}

impl Device {
    pub(crate) fn valid(&self) -> bool {
        !self.id.is_nil() && valid_name(&self.name) && valid_name(&self.platform)
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 96
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// What copies include for one paired device, in both directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipKinds {
    pub text: bool,
    pub images: bool,
    pub files: bool,
}

impl ClipKinds {
    pub fn allows(self, kind: Kind) -> bool {
        match kind {
            Kind::Text => self.text,
            Kind::Image => self.images,
            Kind::File => self.files,
            Kind::Message | Kind::Chat => false,
        }
    }

    pub(crate) fn bits(self) -> i64 {
        i64::from(self.text) | i64::from(self.images) << 1 | i64::from(self.files) << 2
    }

    pub(crate) fn from_bits(bits: i64) -> Self {
        Self {
            text: bits & 1 != 0,
            images: bits & 2 != 0,
            files: bits & 4 != 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub device: Device,
    pub address: SocketAddr,
    pub(crate) endpoint: Option<String>,
    pub send_copies: bool,
    pub apply_copies: bool,
    pub clips: ClipKinds,
    pub(crate) public_key: [u8; 32],
    pub(crate) online: Option<(Uuid, Uuid)>,
}

impl Peer {
    pub fn is_online_peer(&self) -> bool {
        self.online.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub sync: bool,
    pub share_all: bool,
    pub notifications: bool,
    pub close_to_tray: bool,
    pub auto_update: bool,
    /// When a timed pause of clipboard sync ends. Zero without one.
    pub paused_until: i64,
    /// The panel shortcut: Win+V on Windows and Super+Z on Linux.
    pub quick_panel: bool,
    /// Keep new copies in the local history while sync is paused.
    pub keep_history: bool,
    /// Insert a panel choice into the app in use. `None` follows the platform.
    pub auto_paste: Option<bool>,
    pub reduce_motion: bool,
}

/// A clipboard item as the quick panel lists it, once per content.
#[derive(Clone, Debug)]
pub struct PanelClip {
    pub row: i64,
    pub kind: Kind,
    pub text: String,
    /// The device it came from, or `None` for this one.
    pub from: Option<String>,
    pub at: i64,
    pub pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PickKind {
    Emoji,
    Kaomoji,
    Symbol,
    /// Holds the GIPHY id. The picture itself is never stored.
    Gif,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub kind: PickKind,
    pub value: String,
    pub label: String,
    pub favorite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Local,
    Incoming,
    Outgoing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferState {
    Saved,
    Queued,
    Sent,
    Delivered,
    Seen,
    Cancelled,
}

impl TransferState {
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::Sent)
    }
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub row: i64,
    pub direction: Direction,
    pub kind: Kind,
    pub preview: String,
    pub peer: Option<Uuid>,
    pub peer_name: String,
    pub at: i64,
    pub size: usize,
    pub state: TransferState,
    /// The receiving device put this copy on its clipboard.
    pub applied: bool,
    pub last_error: Option<String>,
}

/// Where this device's latest copy went.
#[derive(Clone, Debug)]
pub struct LastCopy {
    pub preview: String,
    pub at: i64,
    pub devices: Vec<CopyDevice>,
}

#[derive(Clone, Debug)]
pub struct CopyDevice {
    pub name: String,
    pub delivered: bool,
    pub applied: bool,
}

pub struct ConversationSummary {
    pub peer: Uuid,
    pub preview: String,
    pub outgoing: bool,
    pub at: i64,
    pub state: TransferState,
    pub unread: bool,
    pub unread_reaction: bool,
}

pub enum ConversationContent {
    Text(String),
    File { name: String, size: usize },
}

pub struct ConversationEntry {
    pub row: i64,
    pub message_group: Option<Uuid>,
    pub outgoing: bool,
    pub content: ConversationContent,
    pub at: i64,
    pub state: TransferState,
    pub last_error: Option<String>,
    pub seen: bool,
    pub my_reaction: Option<String>,
    pub peer_reaction: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub target: String,
    pub message: String,
    pub success: bool,
    pub at: i64,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub clips: u64,
    pub sent: u64,
    pub received: u64,
    pub queued: u64,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
