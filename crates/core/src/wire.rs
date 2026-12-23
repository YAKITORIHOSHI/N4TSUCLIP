use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use snow::{Builder, TransportState};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use uuid::Uuid;

use crate::{
    Device, Item, Kind,
    conversation::{Update, removal::Removal},
    model::valid_file_name,
};

const PROLOGUE: &[u8] = b"N4TSUCLIP LAN 1";
const NOISE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const CONTROL_LIMIT: usize = 4096;
const TAG_BYTES: usize = 16;
pub(crate) const CHUNK_SIZE: usize = 60 * 1024;
const FRAME_SIZE: usize = CHUNK_SIZE + TAG_BYTES;

pub(crate) fn noise_builder() -> Result<Builder<'static>> {
    Ok(Builder::new(NOISE.parse()?).prologue(PROLOGUE)?)
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Header {
    pub id: Uuid,
    pub kind: Kind,
    pub size: usize,
    pub digest: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_group: Option<Uuid>,
    /// A file that was copied, not attached. It can also go on the receiver's clipboard.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipboard: bool,
}

impl Header {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_nil()
                && (!self.kind.is_conversation() || self.id.get_version_num() == 7)
                && self.size <= self.kind.limit()
                && (self.size > 0 || self.kind == Kind::File),
            "Invalid transfer size or ID"
        );
        ensure!(
            match self.kind {
                Kind::File => self.file_name.as_deref().is_some_and(valid_file_name),
                _ => self.file_name.is_none(),
            },
            "Invalid transfer file name"
        );
        ensure!(
            self.message_group.is_none_or(|id| {
                self.kind.is_conversation() && id.get_version_num() == 7 && id != self.id
            }),
            "Invalid conversation message group"
        );
        Ok(())
    }

    pub fn for_clipboard(&self) -> bool {
        self.kind.is_clipboard() || self.kind == Kind::File && self.clipboard
    }

    pub fn item(&self, data: Vec<u8>) -> Result<Item> {
        if self.kind == Kind::File {
            Item::file(
                self.file_name.as_deref().context("Missing file name")?,
                data,
            )
        } else {
            Item::new(self.kind, data)
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    Probe,
    Pair {
        device: Device,
        port: u16,
    },
    Ping {
        from: Uuid,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updates: Option<Vec<Update>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removals: Vec<Removal>,
        /// The sender keeps the channel open to collect items it cannot be reached for.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pull: bool,
        /// Copies from the other device that this one put on its clipboard.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        applied: Vec<Uuid>,
        /// The sender saves battery and hopes to be called less often.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        resting: bool,
    },
    Transfer {
        from: Uuid,
        port: u16,
        header: Header,
        /// The sender can continue a payload the receiver already holds part of.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        resume: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Reply {
    Ready,
    Updated,
    UpdatedWithRemovals,
    Pair {
        device: Device,
        port: u16,
    },
    Decision(bool),
    SendData,
    SendFrom(usize),
    Received,
    /// Follows a heartbeat reply when the other device asked to pull queued items.
    Offer(Header),
    /// Ends a pull. Devices before 0.3.0 stop reading here, which is what `Nothing` asks for too.
    Applied(Vec<Uuid>),
    /// Ends a pull from a device that saves battery. Older devices stop reading here too.
    Resting,
    Nothing,
    Error(String),
}

pub(crate) struct Channel {
    stream: TcpStream,
    state: TransportState,
    encrypted: Vec<u8>,
    plain: Vec<u8>,
    pub remote_key: [u8; 32],
    pub code: String,
}

impl Channel {
    pub async fn open(mut stream: TcpStream, secret: &[u8; 32], initiator: bool) -> Result<Self> {
        stream.set_nodelay(true)?;
        let builder = noise_builder()?.local_private_key(secret)?;
        let mut handshake = if initiator {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut input = [0u8; 256];
        let mut output = [0u8; 256];
        while !handshake.is_handshake_finished() {
            if handshake.is_my_turn() {
                let size = handshake.write_message(&[], &mut output)?;
                write_frame(&mut stream, &output[..size]).await?;
            } else {
                let size = read_frame(&mut stream, &mut input).await?;
                ensure!(
                    handshake.read_message(&input[..size], &mut output)? == 0,
                    "Unexpected handshake data"
                );
            }
        }
        let remote_key = handshake
            .get_remote_static()
            .and_then(|key| key.try_into().ok())
            .ok_or_else(|| anyhow!("Peer did not provide a static key"))?;
        let binding = blake3::derive_key(
            "N4TSUCLIP LAN v1 pairing confirmation",
            handshake.get_handshake_hash(),
        );
        let code = binding[..8]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| format!("{:02X}{:02X}", pair[0], pair[1]))
            .collect::<Vec<_>>()
            .join("  ");
        Ok(Self {
            stream,
            state: handshake.into_transport_mode()?,
            remote_key,
            code,
            encrypted: vec![0; FRAME_SIZE],
            plain: vec![0; CHUNK_SIZE],
        })
    }

    pub async fn send_control(&mut self, value: &impl Serialize) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        ensure!(data.len() <= CONTROL_LIMIT, "Control frame is too large");
        self.send(&data).await
    }

    pub async fn read_control<T: DeserializeOwned>(&mut self) -> Result<T> {
        let data = self.read(CONTROL_LIMIT).await?;
        Ok(serde_json::from_slice(data)?)
    }

    pub async fn send(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= CHUNK_SIZE, "Transfer frame is too large");
        let size = self.state.write_message(data, &mut self.encrypted)?;
        write_frame(&mut self.stream, &self.encrypted[..size]).await
    }

    pub async fn read(&mut self, limit: usize) -> Result<&[u8]> {
        let size = read_frame(&mut self.stream, &mut self.encrypted[..limit + TAG_BYTES]).await?;
        let count = self
            .state
            .read_message(&self.encrypted[..size], &mut self.plain)?;
        Ok(&self.plain[..count])
    }
}

async fn read_frame(stream: &mut TcpStream, data: &mut [u8]) -> Result<usize> {
    let size = usize::from(stream.read_u16().await?);
    ensure!(size > 0 && size <= data.len(), "Invalid frame size");
    stream.read_exact(&mut data[..size]).await?;
    Ok(size)
}

async fn write_frame(stream: &mut TcpStream, data: &[u8]) -> Result<()> {
    stream.write_u16(data.len().try_into()?).await?;
    stream.write_all(data).await?;
    Ok(())
}
