use std::{
    fs,
    io::{self, Read as _, Write as _},
    net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
use n4tsuclip_core::{
    ClipKinds, ConversationContent, Direction, Event, Item, Kind, Lan, Settings, Store,
    TransferState, parse_endpoint,
};
use tempfile::tempdir;

fn start(path: &Path, name: &str, port: u16) -> Result<(Arc<Store>, Lan)> {
    let store = Arc::new(Store::open(path, name, &[7; 32])?);
    let lan = Lan::start(Arc::clone(&store), port, false)?;
    Ok((store, lan))
}

fn address(lan: &Lan) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), lan.port())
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
    accept_pair(first, second)
}

fn accept_pair(first: &Lan, second: &Lan) -> Result<()> {
    eventually(|| Ok(first.pair_requests().len() == 1 && second.pair_requests().len() == 1))?;
    let first_request = &first.pair_requests()[0];
    let second_request = &second.pair_requests()[0];
    assert_eq!(first_request.code, second_request.code);
    first.answer_pair(first_request.id, true)?;
    second.answer_pair(second_request.id, true)?;
    Ok(())
}

#[test]
fn opens_independent_encrypted_profiles_concurrently() -> Result<()> {
    let root = tempdir()?;
    let ready = Barrier::new(12);
    thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..12)
            .map(|index| {
                let profile = root.path().join(index.to_string());
                let ready = &ready;
                scope.spawn(move || -> Result<()> {
                    ready.wait();
                    let store = Store::open(&profile, "Test device", &[7; 32])?;
                    assert_eq!(store.device()?.name, "Test device");
                    Ok(())
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("profile worker stopped")?;
        }
        Ok(())
    })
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
    assert_eq!(history[0].peer, Some(sender.device()?.id));
    assert_eq!(receiver.item(history[0].row)?.data(), bytes);
    assert_eq!(history[1].preview, "Copied text from Studio");
    assert_eq!(history[2].preview, "The LAN is up.");
    assert!(
        sender
            .history(10)?
            .iter()
            .all(|entry| entry.state == TransferState::Delivered)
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
fn enforces_payload_limits_and_parses_direct_endpoints() {
    assert!(Item::text(Kind::Text, "x".repeat(n4tsuclip_core::MAX_TEXT_BYTES + 1)).is_err());
    assert!(Item::png(vec![1, 2, 3]).is_err());
    assert_eq!(parse_endpoint("192.168.1.42").unwrap().port(), 47473);
    assert_eq!(parse_endpoint("192.168.1.42:47890").unwrap().port(), 47890);
    assert_eq!(
        parse_endpoint("100.64.2.7").unwrap().to_string(),
        "100.64.2.7:47473"
    );
    assert_eq!(
        parse_endpoint("fd7a:115c:a1e0::25").unwrap().to_string(),
        "[fd7a:115c:a1e0::25]:47473"
    );
    assert_eq!(
        parse_endpoint("[fd7a:115c:a1e0::25]:47890").unwrap().port(),
        47890
    );
    assert_eq!(
        parse_endpoint("Laptop.Tailnet.ts.net").unwrap().to_string(),
        "laptop.tailnet.ts.net:47473"
    );
    assert_eq!(
        parse_endpoint("[::ffff:127.0.0.1]:47473")
            .unwrap()
            .to_string(),
        "127.0.0.1:47473"
    );
    assert!(parse_endpoint("tcp://local-device").is_err());
    assert!(parse_endpoint("laptop..ts.net").is_err());
    assert!(parse_endpoint("laptop:0").is_err());
    assert!(parse_endpoint("0.0.0.0").is_err());
}

#[test]
fn direct_probe_and_transfer_work_with_hostnames_and_ipv6() -> Result<()> {
    let sender_dir = tempdir()?;
    let receiver_dir = tempdir()?;
    let (sender, first) = start(sender_dir.path(), "Studio", 0)?;
    let (receiver, second) = start(receiver_dir.path(), "Laptop", 0)?;
    let hostname = format!("localhost:{}", second.port());
    first.test_connection(parse_endpoint(&hostname)?);
    eventually(|| {
        Ok(first
            .status()
            .checks
            .iter()
            .any(|check| check.target == hostname && check.success))
    })?;

    // Exercise the IPv6-only listener where the test host supports IPv6.
    let address = if second.status().ipv6 {
        SocketAddr::new(Ipv6Addr::LOCALHOST.into(), second.port())
    } else {
        address(&second)
    };
    first.pair_endpoint(parse_endpoint(&address.to_string())?)?;
    accept_pair(&first, &second)?;
    eventually(|| {
        Ok(sender
            .peers()?
            .first()
            .is_some_and(|peer| peer.address == address))
    })?;
    sender.queue(
        receiver.device()?.id,
        &Item::text(Kind::Chat, "Message over the direct endpoint")?,
    )?;
    first.wake_outbox();
    eventually(|| Ok(receiver.conversation(sender.device()?.id, 10)?.len() == 1))?;
    assert!(matches!(
        &receiver.conversation(sender.device()?.id, 10)?[0].content,
        ConversationContent::Text(text) if text == "Message over the direct endpoint"
    ));
    Ok(())
}

#[test]
fn copies_reach_all_paired_devices_and_archive_single_files() -> Result<()> {
    let source_dir = tempdir()?;
    let left_dir = tempdir()?;
    let right_dir = tempdir()?;
    let (source, sender) = start(source_dir.path(), "Sender", 0)?;
    let (left, first) = start(left_dir.path(), "First recipient", 0)?;
    let (right, second) = start(right_dir.path(), "Second recipient", 0)?;

    confirm_pair(&sender, &first)?;
    eventually(|| Ok(source.peers()?.len() == 1 && left.peers()?.len() == 1))?;
    confirm_pair(&sender, &second)?;
    eventually(|| Ok(source.peers()?.len() == 2 && right.peers()?.len() == 1))?;

    let bytes: Vec<u8> = (0..130_000).map(|index| (index % 251) as u8).collect();
    let file = Item::file("notes.unknown", bytes.clone())?;
    let before = Settings {
        sync: true,
        ..source.settings()?
    };
    source.set_settings(before)?;
    assert_eq!(source.capture(&file)?, (0, 0));
    assert!(source.peers()?.iter().all(|peer| !peer.send_copies));
    source.set_settings(Settings {
        share_all: true,
        ..before
    })?;
    assert_eq!(
        source.capture(&Item::file("archive.ZIP", vec![1, 2, 3])?)?,
        (0, 0)
    );

    let text = "Long clipboard text for both devices\n".repeat(3000);
    assert_eq!(source.capture(&Item::text(Kind::Text, &text)?)?, (2, 0));
    assert_eq!(source.capture(&file)?, (2, 0));
    sender.wake_outbox();

    let sender_id = source.device()?.id;
    let left_id = left.device()?.id;
    let right_id = right.device()?.id;
    eventually(|| {
        Ok(source.stats()?.sent == 4
            && left.conversation_archive(sender_id)?.is_some()
            && right.conversation_archive(sender_id)?.is_some()
            && source.conversation_archive(left_id)?.is_some()
            && source.conversation_archive(right_id)?.is_some())
    })?;
    for (receiver, receiver_id) in [(&left, left_id), (&right, right_id)] {
        let history = receiver.history(10)?;
        assert_eq!(history.len(), 1);
        assert_eq!(receiver.item(history[0].row)?.data(), text.as_bytes());
        let thread = receiver.conversation(sender_id, 10)?;
        assert_eq!(thread.len(), 1);
        assert!(!thread[0].outgoing);
        assert_eq!(receiver.item(thread[0].row)?.data(), bytes);
        let archived = fs::read(receiver.conversation_archive(sender_id)?.unwrap())?;
        assert_eq!(
            archived,
            fs::read(source.conversation_archive(receiver_id)?.unwrap())?
        );
    }
    Ok(())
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
    let mut png = std::io::Cursor::new(Vec::new());
    DynamicImage::new_rgba8(3, 3).write_to(&mut png, ImageFormat::Png)?;
    let png = png.into_inner();
    sender.queue_items(
        receiver_id,
        &[
            &Item::text(Kind::Chat, text)?,
            &Item::file("clipboard.png", png.clone())?,
            &Item::file(file_name, data.clone())?,
        ],
    )?;
    let queued = sender.conversation(receiver_id, 1)?;
    assert_eq!(queued.len(), 3);
    let group = queued[0].message_group.context("Missing message group")?;
    assert!(
        queued
            .iter()
            .all(|entry| entry.message_group == Some(group))
    );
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
    assert_eq!(received.len(), 5);
    assert_eq!(
        received
            .iter()
            .filter(|entry| entry.message_group == Some(group))
            .count(),
        3
    );
    let attachment = received.iter().find(|entry| {
        matches!(&entry.content, ConversationContent::File { name, size } if name == file_name && *size == data.len())
    }).context("Missing binary attachment")?;
    assert!(!attachment.outgoing);
    assert_eq!(receiver.item(attachment.row)?.data(), data);
    let sent = sender.conversation(receiver_id, 20)?;
    let empty = sent.iter().find(|entry| matches!(&entry.content, ConversationContent::File { name, size: 0 } if name == "empty"))
        .context("Missing empty attachment")?;
    assert_eq!(sender.item(empty.row)?.data(), b"");

    let export = tempdir()?;
    let folder = receiver.backup_conversation(sender_id, export.path())?;
    let backup: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join("conversation.json"))?)?;
    let messages = backup["messages"]
        .as_array()
        .context("Missing backup messages")?;
    assert_eq!(messages.len(), 5);
    assert!(
        messages
            .iter()
            .any(|entry| entry["text"] == text && entry["message_group"] == group.to_string())
    );
    for (name, prefix, bytes) in [("clipboard.png", "imgs/", png), (file_name, "files/", data)] {
        let path = messages
            .iter()
            .find(|entry| entry["name"] == name)
            .and_then(|entry| entry["path"].as_str())
            .context("Missing backup attachment")?;
        assert!(path.starts_with(prefix));
        assert_eq!(fs::read(folder.join(path))?, bytes);
    }
    assert_ne!(
        folder,
        receiver.backup_conversation(sender_id, export.path())?
    );

    sender.clear_history()?;
    assert_eq!(sender.conversation(receiver_id, 20)?.len(), 5);
    drop(second);
    drop(receiver);
    fs::remove_file(&receiver_archive)?;
    let (receiver, _second) = start(receiver_dir.path(), "Laptop", receiver_port)?;
    eventually(|| Ok(receiver.conversation_archive(sender_id)?.is_some()))?;
    ensure!(
        fs::read(receiver_archive)? == encoded,
        "The recreated archive differs"
    );
    assert_eq!(receiver.conversation(sender_id, 20)?.len(), 5);
    Ok(())
}

#[test]
fn seen_and_reactions_sync_after_a_receiver_restarts() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    let receiver_port = second.port();
    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;

    let row = sender.queue(receiver_id, &Item::text(Kind::Chat, "Read this")?)?;
    first.wake_outbox();
    eventually(|| Ok(sender.conversation(receiver_id, 1)?[0].state == TransferState::Delivered))?;
    drop(second);
    let received = receiver.conversation(sender_id, 1)?.remove(0);
    assert!(!received.seen);
    assert!(receiver.conversation_summaries()?[0].unread);
    assert!(receiver.mark_seen(&[received.row])?);
    assert!(!receiver.mark_seen(&[received.row])?);
    assert!(!receiver.conversation_summaries()?[0].unread);
    receiver.react(received.row, "👩🏽‍💻")?;
    drop(receiver);

    let (receiver, second) = start(b.path(), "Receiver", receiver_port)?;
    second.wake_conversations();
    eventually(|| {
        let entry = sender.conversation(receiver_id, 1)?.remove(0);
        Ok(entry.state == TransferState::Seen && entry.peer_reaction.as_deref() == Some("👩🏽‍💻"))
    })?;
    sender.react(row, "👍")?;
    first.wake_conversations();
    eventually(|| {
        Ok(receiver.conversation(sender_id, 1)?[0]
            .peer_reaction
            .as_deref()
            == Some("👍"))
    })?;
    receiver.react(received.row, "👩🏽‍💻")?;
    second.wake_conversations();
    eventually(|| {
        Ok(sender.conversation(receiver_id, 1)?[0]
            .peer_reaction
            .is_none())
    })?;
    assert_eq!(
        sender.conversation_summaries()?[0].state,
        TransferState::Seen
    );
    Ok(())
}

#[test]
fn message_removals_resume_after_both_lan_devices_restart() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    let receiver_port = second.port();
    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;

    let attachment = sender.queue_items(
        receiver_id,
        &[
            &Item::text(Kind::Chat, "Remove this on both devices")?,
            &Item::file("attachment.bin", vec![1, 2, 3])?,
        ],
    )?;
    first.wake_outbox();
    eventually(|| {
        let entries = sender.conversation(receiver_id, 10)?;
        Ok(entries.len() == 2
            && entries
                .iter()
                .all(|entry| entry.state == TransferState::Delivered))
    })?;
    let received = receiver.conversation(sender_id, 10)?;
    assert!(receiver.unsend(received[0].row, true).is_err());
    drop(second);
    drop(receiver);

    let local_only = sender.queue(
        receiver_id,
        &Item::text(Kind::Chat, "Keep this on the recipient")?,
    )?;
    sender.unsend(local_only, false)?;
    sender.unsend(attachment, true)?;
    assert!(sender.conversation(receiver_id, 10)?.is_empty());
    assert!(sender.item(local_only).is_err());
    first.wake_conversations();
    drop(first);
    drop(sender);

    let (receiver, _second) = start(b.path(), "Receiver", receiver_port)?;
    assert_eq!(receiver.conversation(sender_id, 10)?.len(), 2);
    let (sender, _first) = start(a.path(), "Sender", 0)?;
    eventually(|| {
        let remaining = receiver.conversation(sender_id, 10)?;
        Ok(remaining.len() == 1
            && receiver.item(remaining[0].row)?.data() == b"Keep this on the recipient")
    })?;
    assert!(sender.conversation(receiver_id, 10)?.is_empty());
    for entry in received {
        assert!(receiver.item(entry.row).is_err());
    }
    Ok(())
}

/// Forwards to `target` and cuts the first large connection after `budget` bytes.
/// Returns the listening port and the bytes sent toward the target on each connection.
fn unreliable_link(target: u16, budget: usize) -> Result<(u16, Arc<Mutex<Vec<usize>>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let counted = Arc::clone(&sizes);
    let cut = Arc::new(AtomicBool::new(false));
    thread::spawn(move || {
        for client in listener.incoming() {
            let (Ok(mut client), Ok(mut server)) =
                (client, TcpStream::connect((Ipv4Addr::LOCALHOST, target)))
            else {
                continue;
            };
            let (Ok(mut answers), Ok(mut back)) = (server.try_clone(), client.try_clone()) else {
                continue;
            };
            thread::spawn(move || {
                let _ = io::copy(&mut answers, &mut back);
                let _ = back.shutdown(Shutdown::Both);
            });
            let index = {
                let mut sizes = counted.lock().unwrap();
                sizes.push(0);
                sizes.len() - 1
            };
            let counted = Arc::clone(&counted);
            let cut = Arc::clone(&cut);
            thread::spawn(move || {
                let mut buffer = vec![0; 32 * 1024];
                while let Ok(size) = client.read(&mut buffer) {
                    if size == 0 || server.write_all(&buffer[..size]).is_err() {
                        break;
                    }
                    let sent = {
                        let mut sizes = counted.lock().unwrap();
                        sizes[index] += size;
                        sizes[index]
                    };
                    if sent > budget && !cut.swap(true, Ordering::SeqCst) {
                        break;
                    }
                }
                let _ = server.shutdown(Shutdown::Both);
                let _ = client.shutdown(Shutdown::Both);
            });
        }
    });
    Ok((port, sizes))
}

#[test]
fn an_interrupted_file_continues_where_it_stopped() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    let (port, sizes) = unreliable_link(second.port(), 2_000_000)?;
    first.pair_endpoint(parse_endpoint(&format!("127.0.0.1:{port}"))?)?;
    accept_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;

    let data: Vec<u8> = (0..3_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    sender.queue(receiver_id, &Item::file("recording.bin", data.clone())?)?;
    first.wake_outbox();
    eventually(|| Ok(sender.conversation(receiver_id, 1)?[0].state == TransferState::Delivered))?;
    let received = receiver.conversation(sender_id, 1)?;
    assert_eq!(receiver.item(received[0].row)?.data(), data);
    let sizes = sizes.lock().unwrap();
    let large: Vec<_> = sizes.iter().filter(|size| **size > 100_000).collect();
    assert_eq!(large.len(), 2, "{sizes:?}");
    assert!(*large[1] < 1_500_000, "{sizes:?}");
    Ok(())
}

#[test]
fn a_peer_that_cannot_be_called_collects_its_messages() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Behind a firewall", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    // A saved endpoint stays in use, so moving the receiver leaves only its own calls working.
    first.pair_endpoint(parse_endpoint(&format!("127.0.0.1:{}", second.port()))?)?;
    accept_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;
    drop(second);
    drop(receiver);
    let (receiver, _second) = start(b.path(), "Behind a firewall", 0)?;

    let data = vec![7; 400_000];
    sender.queue_items(
        receiver_id,
        &[
            &Item::text(Kind::Chat, "Pick this up")?,
            &Item::file("notes.bin", data.clone())?,
        ],
    )?;
    first.wake_outbox();
    let until = Instant::now() + Duration::from_secs(20);
    while receiver.conversation(sender_id, 10)?.len() < 2 {
        ensure!(Instant::now() < until, "the receiver did not collect");
        thread::sleep(Duration::from_millis(50));
    }
    eventually(|| Ok(sender.stats()?.queued == 0))?;
    assert!(
        first
            .presence(receiver_id)
            .is_some_and(|state| state.reachable)
    );
    let received = receiver.conversation(sender_id, 10)?;
    assert!(received.iter().any(|entry| {
        matches!(entry.content, ConversationContent::File { size, .. } if size == data.len())
    }));
    Ok(())
}

#[test]
fn queued_messages_leave_as_soon_as_a_peer_returns() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let (sender, first) = start(a.path(), "Sender", 0)?;
    let (receiver, second) = start(b.path(), "Receiver", 0)?;
    let sender_id = sender.device()?.id;
    let receiver_id = receiver.device()?.id;
    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;
    drop(second);
    drop(receiver);
    sender.queue(receiver_id, &Item::text(Kind::Chat, "Welcome back")?)?;
    // Long enough for the retry delay to grow, with the peer reported as gone.
    thread::sleep(Duration::from_secs(22));
    assert!(
        first
            .presence(receiver_id)
            .is_some_and(|state| !state.reachable)
    );

    // The device returns on another port, as after a restart or a new network lease.
    let (receiver, _second) = start(b.path(), "Receiver", 0)?;
    let returned = Instant::now();
    eventually(|| Ok(receiver.conversation(sender_id, 1)?.len() == 1))?;
    assert!(
        returned.elapsed() < Duration::from_secs(6),
        "{:?}",
        returned.elapsed()
    );
    assert!(
        first
            .presence(receiver_id)
            .is_some_and(|state| state.reachable)
    );
    Ok(())
}

#[test]
fn a_busy_port_moves_the_listener_to_a_nearby_one() -> Result<()> {
    let directory = tempdir()?;
    let taken = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let port = taken.local_addr()?.port();
    let store = Arc::new(Store::open(directory.path(), "Studio", &[7; 32])?);
    let lan = Lan::start_near(store, port, false)?;
    assert_ne!(lan.port(), port);
    assert!(lan.port() > port && lan.port() <= port + 9);
    Ok(())
}

#[test]
fn copies_follow_each_devices_choice_and_report_back_when_applied() -> Result<()> {
    let sender_dir = tempdir()?;
    let receiver_dir = tempdir()?;
    let (sender, first) = start(sender_dir.path(), "Studio", 0)?;
    let (receiver, second) = start(receiver_dir.path(), "Laptop", 0)?;
    let mut incoming = second.subscribe();
    confirm_pair(&first, &second)?;
    eventually(|| Ok(sender.peers()?.len() == 1 && receiver.peers()?.len() == 1))?;
    for (store, other) in [(&sender, &receiver), (&receiver, &sender)] {
        store.set_settings(Settings {
            sync: true,
            ..store.settings()?
        })?;
        store.set_peer_sync(other.device()?.id, true, true)?;
    }
    let (sender_id, receiver_id) = (sender.device()?.id, receiver.device()?.id);
    let choose = |text, images, files| {
        sender.set_peer_clips(
            receiver_id,
            ClipKinds {
                text,
                images,
                files,
            },
        )
    };

    choose(false, true, true)?;
    assert_eq!(sender.capture(&Item::text(Kind::Text, "Kept here")?)?.0, 0);
    let picture = Item::picture(DynamicImage::new_rgb8(20, 10))?;
    // A device that takes files gets the image file and not a second copy of its picture.
    assert_eq!(sender.capture_file_picture(&picture, None)?.0, 0);
    choose(false, true, false)?;
    assert_eq!(sender.capture_file_picture(&picture, None)?.0, 1);
    choose(true, true, true)?;

    let file = Item::file("notes.pdf", b"copied, not attached".to_vec())?;
    assert_eq!(sender.capture(&file)?.0, 1);
    first.wake_outbox();
    let mut row = None;
    eventually(|| {
        while let Ok(event) = incoming.try_recv() {
            if let Event::Incoming {
                row: received,
                kind: Kind::File,
                clipboard: true,
                ..
            } = event
            {
                row = Some(received);
            }
        }
        Ok(row.is_some())
    })?;
    assert!(receiver.applies(sender_id, Kind::File)?);
    let copy = sender.last_copy()?.context("No copy")?;
    assert_eq!(copy.preview, "notes.pdf");
    assert!(!copy.devices[0].applied);

    receiver.mark_applied(row.context("No file arrived")?)?;
    second.waker().statuses();
    eventually(|| {
        let copy = sender.last_copy()?.context("No copy")?;
        Ok(copy.devices.len() == 1 && copy.devices[0].applied && copy.devices[0].delivered)
    })
}

#[test]
fn a_timed_pause_turns_sync_back_on() -> Result<()> {
    let directory = tempdir()?;
    let store = Store::open(directory.path(), "Test device", &[7; 32])?;
    store.pause_sync(60)?;
    assert_eq!(store.settings()?.paused_until, 0, "sync was already off");
    store.set_settings(Settings {
        sync: true,
        ..store.settings()?
    })?;
    store.pause_sync(1)?;
    assert!(!store.settings()?.sync);
    assert!(!store.resume_sync_if_due()?);
    eventually(|| store.resume_sync_if_due())?;
    let settings = store.settings()?;
    assert!(settings.sync && settings.paused_until == 0);
    Ok(())
}

#[test]
fn a_resting_device_still_gets_copies_at_once() -> Result<()> {
    let desk_dir = tempdir()?;
    let phone_dir = tempdir()?;
    let (desk, first) = start(desk_dir.path(), "Desk", 0)?;
    let (phone, second) = start(phone_dir.path(), "Phone", 0)?;
    confirm_pair(&first, &second)?;
    eventually(|| Ok(desk.peers()?.len() == 1 && phone.peers()?.len() == 1))?;
    let phone_id = phone.device()?.id;
    second.rest(true);
    std::thread::sleep(Duration::from_secs(1));

    desk.queue(phone_id, &Item::text(Kind::Text, "While it rests")?)?;
    let sent = Instant::now();
    first.wake_outbox();
    eventually(|| Ok(phone.history(5)?.len() == 1))?;
    assert!(sent.elapsed() < Duration::from_secs(3));

    phone.queue(desk.device()?.id, &Item::text(Kind::Text, "And back")?)?;
    second.wake_outbox();
    eventually(|| Ok(desk.history(5)?.len() == 2))?;
    // Longer than an active device may stay quiet.
    std::thread::sleep(Duration::from_secs(26));
    assert!(first.presence(phone_id).is_some_and(|link| link.reachable));
    Ok(())
}
