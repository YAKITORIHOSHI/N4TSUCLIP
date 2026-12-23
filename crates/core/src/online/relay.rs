mod files;
mod removals;

use aes_siv::{KeyInit, siv::Aes256Siv};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use curve25519_dalek::montgomery::MontgomeryPoint;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Event, Kind, MAX_FILE_BYTES, Peer, Store, conversation::Update, store::Outgoing, wire::Header,
};

use super::api::{Api, Session, read, send};

const LINKS: &str = "n4tsuclip_links";
const MAIL: &str = "n4tsuclip_mail";
const CHUNK_BYTES: usize = 384 * 1024;
const BATCH: usize = 4;
const CONTROL_BYTES: usize = 8192;
const MAX_PARTS: usize = (MAX_FILE_BYTES + CONTROL_BYTES + 4).div_ceil(CHUNK_BYTES);
const MARKER: i16 = -1;

type PairingKey = Zeroizing<[u8; 64]>;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Envelope {
    owner: Uuid,
    device: Uuid,
    recipient: Uuid,
    target: Uuid,
    message: Uuid,
}

impl Envelope {
    fn filters(self) -> [(&'static str, String); 5] {
        [
            ("owner", format!("eq.{}", self.owner)),
            ("device", format!("eq.{}", self.device)),
            ("recipient", format!("eq.{}", self.recipient)),
            ("target", format!("eq.{}", self.target)),
            ("message", format!("eq.{}", self.message)),
        ]
    }

    fn context(self) -> [u8; 80] {
        let mut bytes = [0; 80];
        for (range, id) in bytes.as_chunks_mut::<16>().0.iter_mut().zip([
            self.owner,
            self.device,
            self.recipient,
            self.target,
            self.message,
        ]) {
            *range = *id.as_bytes();
        }
        bytes
    }

    fn receipt(self, key: &PairingKey) -> blake3::Hash {
        let proof_key = Zeroizing::new(blake3::derive_key(
            "N4TSUCLIP online receipt v1",
            key.as_ref(),
        ));
        blake3::keyed_hash(&proof_key, &self.context())
    }
}

#[derive(Deserialize, Serialize)]
struct Part {
    #[serde(flatten)]
    envelope: Envelope,
    part: i16,
    total: usize,
    data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Notice {
    Item {
        header: Header,
    },
    Updates {
        updates: Vec<Update>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        applied: Vec<Uuid>,
    },
}

pub(super) fn pairing_key(private_key: &[u8; 32], public_key: [u8; 32]) -> Result<PairingKey> {
    let shared = Zeroizing::new(
        MontgomeryPoint(public_key)
            .mul_clamped(*private_key)
            .to_bytes(),
    );
    ensure!(
        shared.iter().any(|byte| *byte != 0),
        "Invalid Online device identity"
    );
    let mut derive = blake3::Hasher::new_derive_key("N4TSUCLIP online payload v1");
    derive.update(shared.as_ref());
    let mut key = Zeroizing::new([0; 64]);
    derive.finalize_xof().fill(key.as_mut());
    Ok(key)
}

fn transform(
    key: &PairingKey,
    envelope: Envelope,
    part: i16,
    total: usize,
    data: &[u8],
    encrypt: bool,
) -> Result<Vec<u8>> {
    let mut cipher = Aes256Siv::new_from_slice(key.as_ref()).expect("64-byte key");
    let associated_data: [&[u8]; 3] = [
        &envelope.context(),
        &part.to_be_bytes(),
        &(total as u16).to_be_bytes(),
    ];
    if encrypt {
        cipher.encrypt(associated_data, data)
    } else {
        cipher.decrypt(associated_data, data)
    }
    .map_err(|_| anyhow::anyhow!("Could not authenticate an Online transfer"))
}

#[derive(Deserialize, Serialize)]
struct Link {
    owner: Uuid,
    device: Uuid,
    recipient: Uuid,
    target: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_relay: Option<bool>,
}

pub(super) async fn add_link(
    api: &Api,
    session: &Session,
    device: Uuid,
    recipient: Uuid,
    target: Uuid,
) -> Result<()> {
    let mut link = Link {
        owner: session.user.id,
        device,
        recipient,
        target,
        storage_relay: Some(true),
    };
    let request = |link: &Link| {
        api.rest(Method::POST, LINKS, session)
            .header("Prefer", "resolution=ignore-duplicates,return=minimal")
            .json(link)
    };
    match send(request(&link)).await {
        Err(error) if files::schema_missing(&error) => {
            link.storage_relay = None;
            send(request(&link)).await?;
        }
        result => {
            result?;
        }
    }
    Ok(())
}

pub(super) async fn prune_links(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
) -> Result<()> {
    let peers = store.peers()?;
    let filters = [
        ("owner", format!("eq.{}", session.user.id)),
        ("device", format!("eq.{device}")),
    ];
    let links: Vec<Link> = read(api.rest(Method::GET, LINKS, session).query(&filters)).await?;
    if links.iter().any(|link| link.storage_relay == Some(false)) {
        send(
            api.rest(Method::PATCH, LINKS, session)
                .query(&filters)
                .json(&json!({ "storage_relay": true })),
        )
        .await?;
    }
    for link in links {
        if !peers.iter().any(|peer| {
            peer.device.id == link.target && peer.online == Some((link.owner, link.recipient))
        }) {
            // Recheck local trust after the network request in case pairing just completed.
            if store
                .peer(link.target)?
                .is_some_and(|peer| peer.online == Some((link.owner, link.recipient)))
            {
                continue;
            }
            send(
                api.rest(Method::DELETE, LINKS, session)
                    .query(&filters)
                    .query(&[
                        ("recipient", format!("eq.{}", link.recipient)),
                        ("target", format!("eq.{}", link.target)),
                    ]),
            )
            .await?;
        }
    }
    files::prune(api, session, device, store).await
}

fn pack(notice: &Notice, payload: &[u8]) -> Result<Vec<u8>> {
    let control = serde_json::to_vec(notice)?;
    ensure!(
        control.len() <= CONTROL_BYTES && payload.len() <= MAX_FILE_BYTES,
        "Online transfer is too large"
    );
    let mut bytes = Vec::with_capacity(4 + control.len() + payload.len());
    bytes.extend_from_slice(&(control.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&control);
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

fn unpack(bytes: Vec<u8>) -> Result<(Notice, Vec<u8>)> {
    let size = bytes
        .first_chunk::<4>()
        .copied()
        .context("Missing Online message header")?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(
        size <= CONTROL_BYTES && size + 4 <= bytes.len(),
        "Invalid Online message header"
    );
    let notice = serde_json::from_slice(&bytes[4..4 + size])?;
    let mut bytes = bytes;
    bytes.drain(..4 + size);
    Ok((notice, bytes))
}

async fn publish(
    api: &Api,
    session: &Session,
    envelope: Envelope,
    key: &PairingKey,
    notice: &Notice,
    payload: &[u8],
) -> Result<()> {
    let bytes = pack(notice, payload)?;
    let total = bytes.len().div_ceil(CHUNK_BYTES);
    let mut batch = Vec::with_capacity(BATCH);
    for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
        let part = index as i16;
        let data = STANDARD.encode(transform(key, envelope, part, total, chunk, true)?);
        batch.push(Part {
            envelope,
            part,
            total,
            data,
            receipt: None,
        });
        if batch.len() == BATCH {
            insert(api, session, &batch).await?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        insert(api, session, &batch).await?;
    }
    // Publish the marker last so readers only see complete messages.
    insert(
        api,
        session,
        &[Part {
            envelope,
            part: MARKER,
            total,
            data: String::new(),
            receipt: None,
        }],
    )
    .await
}

async fn insert(api: &Api, session: &Session, packets: &[Part]) -> Result<()> {
    send(
        api.rest(Method::POST, MAIL, session)
            .header("Prefer", "resolution=ignore-duplicates,return=minimal")
            .json(packets),
    )
    .await?;
    Ok(())
}

async fn download(
    api: &Api,
    session: &Session,
    marker: &Part,
    key: &PairingKey,
) -> Result<(Notice, Vec<u8>)> {
    ensure!(
        (1..=MAX_PARTS).contains(&marker.total),
        "Invalid Online message part count"
    );
    let mut bytes = Vec::new();
    for start in (0..marker.total).step_by(BATCH) {
        let end = (start + BATCH).min(marker.total);
        let parts: Vec<Part> = read(
            api.rest(Method::GET, MAIL, session)
                .query(&marker.envelope.filters())
                .query(&[
                    ("and", format!("(part.gte.{start},part.lt.{end})")),
                    ("order", "part.asc".into()),
                ]),
        )
        .await?;
        ensure!(
            parts.len() == end - start,
            "An Online message is missing parts"
        );
        for (index, part) in (start..end).zip(parts) {
            ensure!(
                part.part == index as i16
                    && part.total == marker.total
                    && part.data.len() <= (CHUNK_BYTES + 16).div_ceil(3) * 4,
                "Invalid Online message part"
            );
            let chunk = transform(
                key,
                marker.envelope,
                part.part,
                marker.total,
                &STANDARD.decode(part.data)?,
                false,
            )?;
            ensure!(
                chunk.len() <= CHUNK_BYTES
                    && (index + 1 == marker.total || chunk.len() == CHUNK_BYTES)
                    && bytes.len() + chunk.len() <= MAX_FILE_BYTES + CONTROL_BYTES + 4,
                "Invalid Online message size"
            );
            bytes.extend_from_slice(&chunk);
        }
    }
    unpack(bytes)
}

async fn receive(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
    events: &broadcast::Sender<Event>,
    private: &[u8; 32],
) -> Result<()> {
    let Some(known) = known_senders(store, session)? else {
        return Ok(());
    };
    let markers: Vec<Part> = read(api.rest(Method::GET, MAIL, session).query(&[
        ("recipient", format!("eq.{}", session.user.id)),
        ("target", format!("eq.{device}")),
        ("device", known),
        ("part", "eq.-1".into()),
        ("receipt", "is.null".into()),
        ("order", "created_at.asc".into()),
        ("limit", "24".into()),
    ]))
    .await?;
    let mut result = Ok(());
    for marker in markers {
        // One damaged message must not hold back the ones behind it.
        let next = receive_marker(api, session, store, events, private, &marker).await;
        result = result.and(next);
    }
    result
}

/// Limits a relay query to paired devices, so mail from others cannot fill the page.
fn known_senders(store: &Store, session: &Session) -> Result<Option<String>> {
    let ids: Vec<_> = store
        .peers()?
        .into_iter()
        .filter(|peer| peer.online.is_some_and(|route| route.0 == session.user.id))
        .map(|peer| peer.device.id.to_string())
        .collect();
    Ok((!ids.is_empty()).then(|| format!("in.({})", ids.join(","))))
}

async fn receive_marker(
    api: &Api,
    session: &Session,
    store: &Store,
    events: &broadcast::Sender<Event>,
    private: &[u8; 32],
    marker: &Part,
) -> Result<()> {
    let from = marker.envelope;
    let Some(peer) = store
        .peer(from.device)?
        .filter(|peer| peer.online == Some((from.recipient, from.owner)))
    else {
        return Ok(());
    };
    let key = pairing_key(private, peer.public_key)?;
    let (notice, bytes) = download(api, session, marker, &key).await?;
    let transfer = match notice {
        Notice::Item { header } => {
            validate_header(from, &header)?;
            record_received(store, events, &peer, &header, bytes)?;
            true
        }
        Notice::Updates { updates, applied } => {
            ensure!(bytes.is_empty(), "Unexpected Online status payload");
            if store.receive_updates(&peer, &updates)? {
                let _ = events.send(Event::ConversationChanged);
            }
            if store.receive_applied(from.device, &applied)? {
                let _ = events.send(Event::Applied);
            }
            false
        }
    };
    if transfer {
        send(
            api.rest(Method::PATCH, MAIL, session)
                .query(&from.filters())
                .query(&[("part", "eq.-1")])
                .json(&json!({ "receipt": from.receipt(&key).to_hex().to_string() })),
        )
        .await?;
    }
    let cleanup = api
        .rest(Method::DELETE, MAIL, session)
        .query(&from.filters());
    send(if transfer {
        cleanup.query(&[("part", "gte.0")])
    } else {
        cleanup
    })
    .await?;
    Ok(())
}

fn validate_header(envelope: Envelope, header: &Header) -> Result<()> {
    ensure!(
        header.id == envelope.message,
        "Online transfer ID did not match"
    );
    header.validate()
}

fn record_received(
    store: &Store,
    events: &broadcast::Sender<Event>,
    peer: &Peer,
    header: &Header,
    bytes: Vec<u8>,
) -> Result<()> {
    let item = header.item(bytes)?;
    if let Some(row) = store.record_incoming(peer, header, &item)? {
        let _ = events.send(Event::Incoming {
            row,
            peer: peer.device.id,
            name: peer.device.name.clone(),
            kind: header.kind,
            clipboard: header.for_clipboard(),
        });
    }
    Ok(())
}

async fn deliver(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
    delivery: &Outgoing,
    peer: &Peer,
    private: &[u8; 32],
) -> Result<bool> {
    let Some((owner, recipient)) = peer.online.filter(|route| route.0 == session.user.id) else {
        return Ok(false);
    };
    let envelope = Envelope {
        owner,
        device,
        recipient,
        target: delivery.peer,
        message: delivery.id,
    };
    let key = pairing_key(private, peer.public_key)?;
    let markers: Vec<Part> = read(
        api.rest(Method::GET, MAIL, session)
            .query(&envelope.filters())
            .query(&[("part", "eq.-1")]),
    )
    .await?;
    if let Some(marker) = markers.first() {
        if let Some(receipt) = &marker.receipt {
            let receipt =
                blake3::Hash::from_hex(receipt).context("Invalid Online delivery receipt")?;
            ensure!(
                receipt == envelope.receipt(&key),
                "Invalid Online delivery receipt"
            );
            store.acknowledge(delivery.row)?;
            let _ = send(
                api.rest(Method::DELETE, MAIL, session)
                    .query(&envelope.filters()),
            )
            .await;
            return Ok(true);
        }
    } else {
        if matches!(delivery.kind, Kind::File | Kind::Image)
            && files::peer_supports_storage(api, session, envelope).await?
        {
            return files::deliver(api, session, store, delivery, envelope, &key).await;
        }
        let Some((header, payload)) = store.outgoing_payload(delivery.row)? else {
            return Ok(false);
        };
        publish(
            api,
            session,
            envelope,
            &key,
            &Notice::Item { header },
            &payload,
        )
        .await?;
    }
    store.await_online_receipt(delivery.row)
}

pub(super) async fn tick(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
    events: &broadcast::Sender<Event>,
) -> Result<()> {
    let peers: Vec<_> = store
        .peers()?
        .into_iter()
        .filter(|peer| peer.online.is_some_and(|route| route.0 == session.user.id))
        .collect();
    if peers.is_empty() {
        return Ok(());
    }
    let private = Zeroizing::new(store.private_key()?);
    let incoming_removals = removals::receive(api, session, device, store, events, &private).await;
    let mut outgoing_removals = Ok(());
    for peer in &peers {
        let next = removals::publish_pending(api, session, device, store, peer, &private).await;
        outgoing_removals = outgoing_removals.and(next);
    }
    let incoming = receive(api, session, device, store, events, &private).await;
    let incoming_files = files::receive(api, session, device, store, events, &private).await;
    for delivery in store.due_for(Some(session.user.id))? {
        let Some(peer) = peers.iter().find(|peer| peer.device.id == delivery.peer) else {
            continue;
        };
        match deliver(api, session, device, store, &delivery, peer, &private).await {
            Ok(true) => {
                let _ = events.send(Event::Delivered);
            }
            Ok(false) => {}
            Err(error) => {
                let refused = error.downcast_ref::<super::api::ApiError>().is_some();
                let reason = if error
                    .downcast_ref::<super::api::ApiError>()
                    .is_some_and(|error| error.code == "42501")
                {
                    "The other device needs to add your Online invite.".into()
                } else {
                    error.to_string()
                };
                store.retry_later(&delivery, &reason, refused)?;
            }
        }
    }

    let mut outgoing_updates = Ok(());
    for peer in &peers {
        let next = publish_updates(api, session, device, store, peer, &private).await;
        outgoing_updates = outgoing_updates.and(next);
    }
    incoming_removals
        .and(outgoing_removals)
        .and(incoming)
        .and(incoming_files)
        .and(outgoing_updates)
}

async fn publish_updates(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
    peer: &Peer,
    private: &[u8; 32],
) -> Result<()> {
    let Some((owner, recipient)) = peer.online else {
        return Ok(());
    };
    let updates = store.pending_updates(peer)?;
    let applied = store.pending_applied(peer.device.id)?;
    if updates.is_empty() && applied.is_empty() {
        return Ok(());
    }
    let notice = Notice::Updates { updates, applied };
    let hash = blake3::hash(&serde_json::to_vec(&notice)?);
    let id = Uuid::from_bytes(*hash.as_bytes().first_chunk::<16>().expect("update ID"));
    let envelope = Envelope {
        owner,
        device,
        recipient,
        target: peer.device.id,
        message: id,
    };
    let key = pairing_key(private, peer.public_key)?;
    publish(api, session, envelope, &key, &notice, &[]).await?;
    if let Notice::Updates { updates, applied } = &notice {
        store.acknowledge_updates(peer, updates)?;
        store.acknowledge_applied(peer.device.id, applied)?;
    }
    Ok(())
}
