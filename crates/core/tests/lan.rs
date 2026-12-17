use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
use n4tsuclip_core::{
    ConversationContent, Direction, Item, Kind, Lan, Settings, Store, TransferState, parse_endpoint,
};
use tempfile::tempdir;

fn start(path: &Path, name: &str, port: u16) -> Result<(Arc<Store>, Lan)> {
    let store = Arc::new(Store::open(path, name, &[7; 32])?);
    let lan = Lan::start(Arc::clone(&store), port, false)?;
    Ok((store, lan))
}

fn address(lan: &Lan) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, lan.port())
}

fn eventually(mut condition: impl FnMut() -> Result<bool>) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        if condition()? {
            return Ok(());
        }
        ensure!(Instant::now() < until, "condition did not become true");
        thread::sleep(Duration::from_millis(40));
    }
}

fn confirm_pair(first: &Lan, second: &Lan) -> Result<()> {
    first.pair(vec![address(second)], None)?;
    eventually(|| Ok(first.pair_requests().len() == 1 && second.pair_requests().len() == 1))?;
    let first_request = &first.pair_requests()[0];
    let second_request = &second.pair_requests()[0];
    assert_eq!(first_request.code, second_request.code);
    first.answer_pair(first_request.id, true)?;
    second.answer_pair(second_request.id, true)?;
    Ok(())
}

#[test]
fn matches_codes_and_delivers_message_and_chunked_png_after_reconnect() -> Result<()> {
    let sender_dir = tempdir()?;
    let receiver_dir = tempdir()?;
    let (sender, first) = start(sender_dir.path(), "Studio", 0)?;
    let (receiver, second) = start(receiver_dir.path(), "Laptop", 0)?;
    let receiver_id = receiver.device()?.id;
    let receiver_port = second.port();
    assert!(
        sender
            .queue(receiver_id, &Item::text(Kind::Message, "before pairing")?)
            .is_err()
    );

    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;
    drop(second);
    drop(receiver);

    let mut pixels = ImageBuffer::new(384, 384);
    let mut sequence = 24u32;
    for pixel in pixels.pixels_mut() {
        sequence ^= sequence << 13;
        sequence ^= sequence >> 17;
        sequence ^= sequence << 5;
        *pixel = Rgba(sequence.to_le_bytes());
    }
    let mut png = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(pixels).write_to(&mut png, ImageFormat::Png)?;
    let bytes = png.into_inner();
    assert!(bytes.len() > 65_535);
    sender.queue(receiver_id, &Item::text(Kind::Message, "The LAN is up.")?)?;
    sender.queue(
        receiver_id,
        &Item::text(Kind::Text, "Copied text\nfrom Studio")?,
    )?;
    sender.queue(receiver_id, &Item::png(bytes.clone())?)?;
    assert_eq!(sender.stats()?.queued, 3);
    assert!(first.presence(receiver_id).is_some());

    let (receiver, _second) = start(receiver_dir.path(), "Laptop", receiver_port)?;
    assert_eq!(receiver.device()?.id, receiver_id);
    assert_eq!(receiver.peers()?.len(), 1);
    eventually(|| Ok(sender.stats()?.sent == 3 && receiver.history(10)?.len() == 3))?;
    let history = receiver.history(10)?;
    assert!(
        history
            .iter()
            .all(|entry| entry.direction == Direction::Incoming)
    );
    assert_eq!(history[0].kind, Kind::Image);
    assert_eq!(receiver.item(history[0].row)?.data(), bytes);
    assert_eq!(history[1].preview, "Copied text from Studio");
    assert_eq!(history[2].preview, "The LAN is up.");
    assert!(
        sender
            .history(10)?
            .iter()
            .all(|entry| entry.state == TransferState::Sent)
    );
    Ok(())
}

#[test]
fn rejects_changed_identity_and_limits_clipboard_sync_to_selected_peers() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let replacement_dir = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    let receiver_id = receiver.device()?.id;
    let port = second.port();
    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;

    let clip = Item::text(Kind::Text, "A local copy")?;
    assert_eq!(sender.capture(&clip)?.0, 0);
    assert!(sender.history(20)?.is_empty());
    sender.set_settings(Settings {
        sync: true,
        ..sender.settings()?
    })?;
    assert_eq!(sender.capture(&clip)?.0, 0);
    sender.set_peer_sync(receiver_id, true, false)?;
    assert_eq!(sender.capture(&clip)?.0, 1);
    eventually(|| Ok(receiver.history(10)?.len() == 1))?;

    drop(second);
    let (replacement, _different_device) = start(replacement_dir.path(), "Receiver", port)?;
    let row = sender.queue(
        receiver_id,
        &Item::text(Kind::Message, "Only the pinned peer")?,
    )?;
    eventually(|| {
        Ok(sender.history(10)?.iter().any(|entry| {
            entry.row == row
                && entry
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("key changed"))
        }))
    })?;
    assert!(replacement.history(10)?.is_empty());
    sender.forget(receiver_id)?;
    assert_eq!(sender.stats()?.queued, 0);
    Ok(())
}

#[test]
fn declined_pair_never_persists_trust() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    first.pair(vec![address(&second)], None)?;
    eventually(|| Ok(first.pair_requests().len() == 1 && second.pair_requests().len() == 1))?;
    first.answer_pair(first.pair_requests()[0].id, true)?;
    second.answer_pair(second.pair_requests()[0].id, false)?;
    eventually(|| Ok(first.pair_requests().is_empty() && second.pair_requests().is_empty()))?;
    assert!(sender.peers()?.is_empty());
    assert!(receiver.peers()?.is_empty());
    Ok(())
}

#[test]
fn enforces_payload_limits_and_numeric_lan_addresses() {
    assert!(Item::text(Kind::Text, "x".repeat(n4tsuclip_core::MAX_TEXT_BYTES + 1)).is_err());
    assert!(Item::png(vec![1, 2, 3]).is_err());
    assert_eq!(parse_endpoint("192.168.1.42").unwrap().port(), 47473);
    assert_eq!(parse_endpoint("192.168.1.42:47890").unwrap().port(), 47890);
    assert!(parse_endpoint("example.com:47473").is_err());
    assert!(parse_endpoint("0.0.0.0").is_err());
}

#[test]
fn paired_devices_resume_binary_transfers_and_write_the_same_encrypted_conversation() -> Result<()>
{
    let sender_dir = tempdir()?;
    let receiver_dir = tempdir()?;
    let (sender, first) = start(sender_dir.path(), "Studio", 0)?;
    let (receiver, second) = start(receiver_dir.path(), "Laptop", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    let receiver_port = second.port();
    let sender_port = first.port();

    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;
    drop(second);
    drop(receiver);

    let text = "Open the studio door at 10.92.37.51.";
    let file_name = "confidential.unknown-format";
    let data: Vec<u8> = (0..170_000).map(|index| (index % 251) as u8).collect();
    sender.queue(receiver_id, &Item::text(Kind::Chat, text)?)?;
    sender.queue(receiver_id, &Item::file(file_name, data.clone())?)?;
    assert_eq!(sender.conversation(receiver_id, 20)?.len(), 2);
    assert!(sender.conversation_archive(receiver_id)?.is_none());
    drop(first);
    drop(sender);

    let (sender, first) = start(sender_dir.path(), "Studio", sender_port)?;
    let (receiver, second) = start(receiver_dir.path(), "Laptop", receiver_port)?;
    receiver.queue(sender_id, &Item::file("empty", Vec::new())?)?;
    receiver.queue(sender_id, &Item::text(Kind::Chat, "Received, thank you.")?)?;
    first.wake_outbox();
    second.wake_outbox();

    eventually(|| {
        let Some(left) = sender.conversation_archive(receiver_id)? else {
            return Ok(false);
        };
        let Some(right) = receiver.conversation_archive(sender_id)? else {
            return Ok(false);
        };
        Ok(sender.stats()?.queued == 0
            && receiver.stats()?.queued == 0
            && fs::read(left)? == fs::read(right)?)
    })?;

    let sender_archive = sender
        .conversation_archive(receiver_id)?
        .context("Missing sender archive")?;
    let receiver_archive = receiver
        .conversation_archive(sender_id)?
        .context("Missing receiver archive")?;
    assert_eq!(sender_archive.file_name(), receiver_archive.file_name());
    let encoded = fs::read(&sender_archive)?;
    let json: serde_json::Value = serde_json::from_slice(&encoded)?;
    assert_eq!(json["cipher"], "AES-256-SIV");
    assert!(
        json["ciphertext"]
            .as_str()
            .is_some_and(|body| !body.is_empty())
    );
    for secret in [text, file_name, "10.92.37.51", "Received, thank you."] {
        assert!(
            !encoded
                .windows(secret.len())
                .any(|part| part == secret.as_bytes())
        );
    }

    let received = receiver.conversation(sender_id, 20)?;
    assert_eq!(received.len(), 4);
    let attachment = received.iter().find(|entry| {
        matches!(&entry.content, ConversationContent::File { name, size } if name == file_name && *size == data.len())
    }).context("Missing binary attachment")?;
    assert!(!attachment.outgoing);
    assert_eq!(receiver.item(attachment.row)?.data(), data);
    let sent = sender.conversation(receiver_id, 20)?;
    let empty = sent.iter().find(|entry| matches!(&entry.content, ConversationContent::File { name, size: 0 } if name == "empty"))
        .context("Missing empty attachment")?;
    assert_eq!(sender.item(empty.row)?.data(), b"");

    sender.clear_history()?;
    assert_eq!(sender.conversation(receiver_id, 20)?.len(), 4);
    drop(second);
    drop(receiver);
    fs::remove_file(&receiver_archive)?;
    let (receiver, _second) = start(receiver_dir.path(), "Laptop", receiver_port)?;
    eventually(|| Ok(receiver.conversation_archive(sender_id)?.is_some()))?;
    ensure!(
        fs::read(receiver_archive)? == encoded,
        "The recreated archive differs"
    );
    assert_eq!(receiver.conversation(sender_id, 20)?.len(), 4);
    Ok(())
}
