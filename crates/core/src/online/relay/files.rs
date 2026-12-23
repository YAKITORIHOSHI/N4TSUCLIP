use super::*;

const TRANSFERS: &str = "n4tsuclip_files";
const BUCKET: &str = "n4tsuclip-files";
const PART_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_PARTS: usize = MAX_FILE_BYTES.div_ceil(PART_BYTES);
const TAG_BYTES: usize = 16;

#[derive(Deserialize, Serialize)]
struct Manifest {
    #[serde(flatten)]
    envelope: Envelope,
    total: usize,
    manifest: String,
}

#[derive(Deserialize)]
struct Transfer {
    #[serde(flatten)]
    file: Manifest,
    ready: bool,
    receipt: Option<String>,
}

impl Manifest {
    fn object(&self, part: usize) -> String {
        let Envelope {
            owner,
            device,
            recipient,
            target,
            message,
        } = self.envelope;
        format!("{owner}/{device}/{recipient}/{target}/{message}/{part}")
    }

    fn validate_parts(&self) -> Result<()> {
        ensure!(
            (1..=MAX_FILE_PARTS).contains(&self.total),
            "Invalid Online file part count"
        );
        Ok(())
    }
}

pub(super) fn schema_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<super::super::api::ApiError>()
        .is_some_and(|error| {
            matches!(
                error.code.as_str(),
                "PGRST204" | "PGRST205" | "42703" | "42P01"
            )
        })
}

pub(super) async fn peer_supports_storage(
    api: &Api,
    session: &Session,
    envelope: Envelope,
) -> Result<bool> {
    let links: Vec<Link> = read(api.rest(Method::GET, LINKS, session).query(&[
        ("owner", format!("eq.{}", envelope.recipient)),
        ("device", format!("eq.{}", envelope.target)),
        ("recipient", format!("eq.{}", envelope.owner)),
        ("target", format!("eq.{}", envelope.device)),
    ]))
    .await?;
    Ok(links.iter().any(|link| link.storage_relay == Some(true)))
}

fn storage_key(key: &PairingKey) -> PairingKey {
    let mut derived = Zeroizing::new([0; 64]);
    let mut hasher = blake3::Hasher::new_derive_key("N4TSUCLIP file storage v1");
    hasher.update(key.as_ref());
    hasher.finalize_xof().fill(derived.as_mut());
    derived
}

async fn existing_transfers(request: reqwest::RequestBuilder) -> Result<Vec<Transfer>> {
    match read(request).await {
        Err(error) if schema_missing(&error) => Ok(Vec::new()),
        result => result,
    }
}

async fn delete_objects(api: &Api, session: &Session, file: &Manifest) -> Result<()> {
    file.validate_parts()?;
    let prefixes: Vec<_> = (0..file.total).map(|part| file.object(part)).collect();
    send(
        api.storage(Method::DELETE, BUCKET, session)
            .json(&json!({ "prefixes": prefixes })),
    )
    .await?;
    Ok(())
}

async fn forget_transfer(api: &Api, session: &Session, envelope: Envelope) -> Result<()> {
    send(
        api.rest(Method::DELETE, TRANSFERS, session)
            .query(&envelope.filters()),
    )
    .await?;
    Ok(())
}

pub(super) async fn prune(api: &Api, session: &Session, device: Uuid, store: &Store) -> Result<()> {
    let transfers = existing_transfers(api.rest(Method::GET, TRANSFERS, session).query(&[
        ("owner", format!("eq.{}", session.user.id)),
        ("device", format!("eq.{device}")),
        ("order", "created_at.asc".into()),
    ]))
    .await?;
    for transfer in transfers {
        let envelope = transfer.file.envelope;
        if !store.is_queued_online(envelope.owner, envelope.target, envelope.message)? {
            delete_objects(api, session, &transfer.file).await?;
            forget_transfer(api, session, envelope).await?;
        }
    }
    Ok(())
}

pub(super) async fn deliver(
    api: &Api,
    session: &Session,
    store: &Store,
    delivery: &Outgoing,
    envelope: Envelope,
    key: &PairingKey,
) -> Result<bool> {
    let transfers: Vec<Transfer> = read(
        api.rest(Method::GET, TRANSFERS, session)
            .query(&envelope.filters()),
    )
    .await?;
    if let Some(transfer) = transfers.into_iter().next() {
        if let Some(receipt) = &transfer.receipt {
            let receipt = blake3::Hash::from_hex(receipt).context("Invalid Online file receipt")?;
            ensure!(
                receipt == envelope.receipt(key),
                "Invalid Online file receipt"
            );
            store.acknowledge(delivery.row)?;
            let _ = forget_transfer(api, session, envelope).await;
            return Ok(true);
        }
        if transfer.ready {
            return store.await_online_receipt(delivery.row);
        }
    }

    let Some((header, payload)) = store.outgoing_payload(delivery.row)? else {
        return Ok(false);
    };
    let key = storage_key(key);
    let total = payload.len().div_ceil(PART_BYTES).max(1);
    let encrypted_header = transform(
        &key,
        envelope,
        MARKER,
        total,
        &serde_json::to_vec(&header)?,
        true,
    )?;
    let file = Manifest {
        envelope,
        total,
        manifest: STANDARD.encode(encrypted_header),
    };
    file.validate_parts()?;
    send(
        api.rest(Method::POST, TRANSFERS, session)
            .header("Prefer", "resolution=ignore-duplicates,return=minimal")
            .json(&file),
    )
    .await?;

    for part in 0..total {
        let start = part * PART_BYTES;
        let end = (start + PART_BYTES).min(payload.len());
        let encrypted = transform(
            &key,
            envelope,
            part as i16,
            total,
            &payload[start..end],
            true,
        )?;
        let result = send(
            api.storage(
                Method::POST,
                &format!("{BUCKET}/{}", file.object(part)),
                session,
            )
            .header("content-type", "application/octet-stream")
            .header("cache-control", "no-store")
            .header("x-upsert", "false")
            .body(encrypted),
        )
        .await;
        if let Err(error) = result
            && !error
                .downcast_ref::<super::super::api::ApiError>()
                .is_some_and(|error| {
                    matches!(
                        error.code.as_str(),
                        "Duplicate" | "KeyAlreadyExists" | "ResourceAlreadyExists"
                    )
                })
        {
            return Err(error);
        }
    }
    if !store.is_queued_online(envelope.owner, envelope.target, envelope.message)? {
        delete_objects(api, session, &file).await?;
        forget_transfer(api, session, envelope).await?;
        return Ok(false);
    }
    send(
        api.rest(Method::PATCH, TRANSFERS, session)
            .query(&envelope.filters())
            .query(&[("ready", "eq.false")])
            .json(&json!({ "ready": true })),
    )
    .await?;
    store.await_online_receipt(delivery.row)
}

async fn download_part(
    api: &Api,
    session: &Session,
    file: &Manifest,
    part: usize,
    expected: usize,
) -> Result<Vec<u8>> {
    let mut response = send(api.storage(
        Method::GET,
        &format!("authenticated/{BUCKET}/{}", file.object(part)),
        session,
    ))
    .await?;
    let mut bytes = Vec::with_capacity(expected);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("Could not download an Online file part.")?
    {
        ensure!(
            chunk.len() <= expected - bytes.len(),
            "Invalid Online file part size"
        );
        bytes.extend_from_slice(&chunk);
    }
    ensure!(bytes.len() == expected, "An Online file part is incomplete");
    Ok(bytes)
}

async fn receive_one(
    api: &Api,
    session: &Session,
    store: &Store,
    events: &broadcast::Sender<Event>,
    private: &[u8; 32],
    file: Manifest,
) -> Result<()> {
    let from = file.envelope;
    let Some(peer) = store
        .peer(from.device)?
        .filter(|peer| peer.online == Some((from.recipient, from.owner)))
    else {
        return Ok(());
    };
    file.validate_parts()?;
    ensure!(
        file.manifest.len() <= (CONTROL_BYTES + TAG_BYTES).div_ceil(3) * 4,
        "Invalid Online file manifest"
    );
    let key = pairing_key(private, peer.public_key)?;
    let encryption = storage_key(&key);
    let header: Header = serde_json::from_slice(&transform(
        &encryption,
        from,
        MARKER,
        file.total,
        &STANDARD.decode(&file.manifest)?,
        false,
    )?)?;
    validate_header(from, &header)?;
    ensure!(
        matches!(header.kind, Kind::Image | Kind::File)
            && file.total == header.size.div_ceil(PART_BYTES).max(1),
        "Invalid Online file manifest"
    );

    if !store.already_received(&peer, &header)? {
        let mut bytes = Vec::with_capacity(header.size);
        for part in 0..file.total {
            let size = (header.size - bytes.len()).min(PART_BYTES);
            let encrypted = download_part(api, session, &file, part, size + TAG_BYTES).await?;
            bytes.extend(transform(
                &encryption,
                from,
                part as i16,
                file.total,
                &encrypted,
                false,
            )?);
        }
        record_received(store, events, &peer, &header, bytes)?;
    }

    // The saved transfer receipt lets a retry finish cleanup without downloading again.
    delete_objects(api, session, &file).await?;
    send(
        api.rest(Method::PATCH, TRANSFERS, session)
            .query(&from.filters())
            .json(&json!({ "receipt": from.receipt(&key).to_hex().to_string() })),
    )
    .await?;
    Ok(())
}

pub(super) async fn receive(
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
    let transfers = existing_transfers(api.rest(Method::GET, TRANSFERS, session).query(&[
        ("recipient", format!("eq.{}", session.user.id)),
        ("target", format!("eq.{device}")),
        ("device", known),
        ("ready", "eq.true".into()),
        ("receipt", "is.null".into()),
        ("order", "created_at.asc".into()),
        ("limit", "8".into()),
    ]))
    .await?;
    let mut result = Ok(());
    for transfer in transfers {
        let next = receive_one(api, session, store, events, private, transfer.file).await;
        result = result.and(next);
    }
    result
}
