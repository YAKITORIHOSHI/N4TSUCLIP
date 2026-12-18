use super::*;
use crate::conversation::removal::Removal;

const TABLE: &str = "n4tsuclip_removals";
const COMMAND: i16 = -2;
const MAX_ENCODED_BYTES: usize = 256;

#[derive(Deserialize, Serialize)]
struct Instruction {
    #[serde(flatten)]
    envelope: Envelope,
    data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
}

pub(super) async fn receive(
    api: &Api,
    session: &Session,
    device: Uuid,
    store: &Store,
    events: &broadcast::Sender<Event>,
    private: &[u8; 32],
) -> Result<()> {
    let instructions: Vec<Instruction> = match read(api.rest(Method::GET, TABLE, session).query(&[
        ("recipient", format!("eq.{}", session.user.id)),
        ("target", format!("eq.{device}")),
        ("receipt", "is.null".into()),
        ("order", "created_at.asc,message.asc".into()),
        ("limit", "8".into()),
    ]))
    .await
    {
        Err(error) if files::schema_missing(&error) => return Ok(()),
        result => result?,
    };
    let mut result = Ok(());
    for instruction in instructions {
        let from = instruction.envelope;
        let Some(peer) = store
            .peer(from.device)?
            .filter(|peer| peer.online == Some((session.user.id, from.owner)))
        else {
            continue;
        };
        let next = async {
            ensure!(
                from.recipient == session.user.id
                    && from.target == device
                    && instruction.data.len() <= MAX_ENCODED_BYTES,
                "Invalid Online removal instruction"
            );
            let key = pairing_key(private, peer.public_key)?;
            let bytes = STANDARD.decode(instruction.data)?;
            let removal: Removal =
                serde_json::from_slice(&transform(&key, from, COMMAND, 1, &bytes, false)?)?;
            if store.receive_removals(&peer, &[removal])? {
                let _ = events.send(Event::ConversationChanged);
            }
            send(
                api.rest(Method::PATCH, TABLE, session)
                    .query(&from.filters())
                    .json(&json!({ "receipt": from.receipt(&key).to_hex().to_string() })),
            )
            .await?;
            Ok(())
        }
        .await;
        result = result.and(next);
    }
    result
}

pub(super) async fn publish_pending(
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
    let pending = store.pending_removals(peer)?;
    if pending.is_empty() {
        return Ok(());
    }
    let key = pairing_key(private, peer.public_key)?;
    let id_key = Zeroizing::new(blake3::derive_key(
        "N4TSUCLIP online removal ID v1",
        key.as_ref(),
    ));
    let mut result = Ok(());
    for removal in pending {
        if !store.claim_online_removal(peer, removal)? {
            continue;
        }
        let bytes = serde_json::to_vec(&removal)?;
        let hash = blake3::keyed_hash(&id_key, &bytes);
        let envelope = Envelope {
            owner,
            device,
            recipient,
            target: peer.device.id,
            message: Uuid::from_bytes(*hash.as_bytes().first_chunk::<16>().expect("removal ID")),
        };
        let next = match advance(api, session, envelope, &key, &bytes).await {
            Ok(true) => store.acknowledge_removals(peer, &[removal]),
            result => result.map(|_| ()),
        };
        result = result.and(next);
    }
    result
}

async fn advance(
    api: &Api,
    session: &Session,
    envelope: Envelope,
    key: &PairingKey,
    bytes: &[u8],
) -> Result<bool> {
    let instructions: Vec<Instruction> = read(
        api.rest(Method::GET, TABLE, session)
            .query(&envelope.filters()),
    )
    .await?;
    if let Some(instruction) = instructions.into_iter().next() {
        if let Some(receipt) = instruction.receipt {
            ensure!(
                blake3::Hash::from_hex(&receipt).context("Invalid Online removal receipt")?
                    == envelope.receipt(key),
                "Invalid Online removal receipt"
            );
            send(
                api.rest(Method::DELETE, TABLE, session)
                    .query(&envelope.filters()),
            )
            .await?;
            return Ok(true);
        }
    } else {
        let data = STANDARD.encode(transform(key, envelope, COMMAND, 1, bytes, true)?);
        send(
            api.rest(Method::POST, TABLE, session)
                .header("Prefer", "resolution=ignore-duplicates,return=minimal")
                .json(&Instruction {
                    envelope,
                    data,
                    receipt: None,
                }),
        )
        .await?;
    }
    Ok(false)
}
