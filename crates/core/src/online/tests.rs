use std::sync::Mutex as StdMutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

use crate::{Item, Kind, TransferState};

use super::*;

struct Request {
    method: String,
    url: reqwest::Url,
    headers: String,
    body: Value,
}

async fn mock(
    mut respond: impl FnMut(Request) -> (u16, Value) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let base = reqwest::Url::parse(&origin).unwrap();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut stream = BufReader::new(stream);
            let mut first = String::new();
            stream.read_line(&mut first).await.unwrap();
            let mut first = first.split_ascii_whitespace();
            let method = first.next().unwrap().to_owned();
            let url = base.join(first.next().unwrap()).unwrap();
            let mut headers = String::new();
            let mut size = 0;
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0; size];
            stream.read_exact(&mut body).await.unwrap();
            let body = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            };
            let (status, value) = respond(Request {
                method,
                url,
                headers,
                body,
            });
            let body = serde_json::to_vec(&value).unwrap();
            let headers = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        }
    });
    (origin, task)
}

fn session_json(id: Uuid) -> Value {
    json!({
        "access_token": "test-access-token", "refresh_token": "test-refresh-token",
        "expires_at": now() + 3600, "user": { "id": id, "email": "test@example.test" }
    })
}

#[tokio::test]
async fn signup_confirmation_and_password_recovery_use_native_auth() -> Result<()> {
    let account = Uuid::new_v4();
    let mut resets = 0;
    let mut verified_recovery = false;
    let (origin, server) = mock(move |request| {
        assert!(request.headers.contains("apikey: sb_publishable_fixture"));
        let path = request.url.path();
        match (request.method.as_str(), path) {
            ("POST", "/auth/v1/signup") => {
                assert_eq!(request.body["password"], "password-test");
                (200, json!({ "id": account }))
            }
            ("POST", "/auth/v1/verify") => {
                if request.body["token"] == "654321" {
                    return (400, json!({ "error_code": "otp_expired" }));
                }
                assert_eq!(request.body["token"], "123456");
                if request.body["type"] == "recovery" {
                    assert!(!verified_recovery);
                    verified_recovery = true;
                } else {
                    assert_eq!(request.body["type"], "email");
                }
                (200, session_json(account))
            }
            ("POST", "/auth/v1/token") => {
                assert_eq!(request.url.query(), Some("grant_type=password"));
                assert_eq!(request.body["password"], "better-password");
                (200, session_json(account))
            }
            ("POST", "/auth/v1/recover" | "/auth/v1/logout") => (200, json!({})),
            ("PUT", "/auth/v1/user") => {
                assert!(
                    request
                        .headers
                        .contains("authorization: Bearer test-access-token")
                );
                resets += 1;
                if resets == 1 {
                    (
                        422,
                        json!({ "message": "Project password policy rejected this password" }),
                    )
                } else {
                    assert_eq!(request.body["password"], "better-password");
                    (200, json!({ "id": account }))
                }
            }
            _ => panic!("unexpected endpoint {path}"),
        }
    })
    .await;
    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path(), "Test", &[1; 32])?);
    let api = Api::new(&origin, "sb_publishable_fixture".into())?;
    let (events, _) = broadcast::channel(8);
    let online = Online::with_api(Arc::clone(&store), events, Ok(Some(api)));
    let email = || "test@example.test".to_owned();
    assert!(matches!(
        online
            .perform(OnlineAction::Register {
                email: email(),
                password: "password-test".into(),
            })
            .await?,
        OnlineReply::ConfirmEmail
    ));
    online
        .perform(OnlineAction::Verify {
            email: email(),
            code: "123456".into(),
        })
        .await?;
    assert_eq!(online.status().account, Some(account));
    assert!(store.online_session(&format!("{origin}/"))?.is_some());
    online.perform(OnlineAction::Logout).await?;
    assert!(store.online_session(&format!("{origin}/"))?.is_none());
    assert!(matches!(
        online
            .perform(OnlineAction::Recover { email: email() })
            .await?,
        OnlineReply::ResetEmailSent
    ));
    let reset = |password: &str| OnlineAction::Reset {
        email: email(),
        code: "123456".into(),
        password: password.into(),
    };
    assert!(online.perform(reset("password-test")).await.is_err());
    assert!(
        online
            .perform(OnlineAction::Reset {
                email: email(),
                code: "654321".into(),
                password: "better-password".into(),
            })
            .await
            .is_err()
    );
    online.perform(reset("better-password")).await?;
    assert!(online.status().account.is_none());
    online
        .perform(OnlineAction::Login {
            email: email(),
            password: "better-password".into(),
        })
        .await?;
    assert_eq!(online.status().account, Some(account));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn two_paired_profiles_exchange_encrypted_text_and_multichunk_files() -> Result<()> {
    let mail = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let inbox = Arc::clone(&mail);
    let (origin, server) = mock(move |request| {
        assert_eq!(request.url.path(), "/rest/v1/n4tsuclip_mail");
        let matches = |row: &Value| {
            request.url.query_pairs().all(|(field, filter)| {
                if let Some(value) = filter.strip_prefix("eq.") {
                    row.get(field.as_ref()).is_some_and(|actual| {
                        actual.as_str() == Some(value)
                            || actual
                                .as_i64()
                                .is_some_and(|actual| value.parse() == Ok(actual))
                    })
                } else if field == "receipt" {
                    row["receipt"].is_null()
                } else if field == "part" && filter == "gte.0" {
                    row["part"].as_i64().unwrap() >= 0
                } else if field == "and" {
                    let (start, end) = filter
                        .strip_prefix("(part.gte.")
                        .unwrap()
                        .strip_suffix(')')
                        .unwrap()
                        .split_once(",part.lt.")
                        .unwrap();
                    let start: i64 = start.parse().unwrap();
                    let end: i64 = end.parse().unwrap();
                    (start..end).contains(&row["part"].as_i64().unwrap())
                } else {
                    true
                }
            })
        };
        let mut mail = inbox.lock().unwrap();
        match request.method.as_str() {
            "GET" => (
                200,
                json!(mail.iter().filter(|row| matches(row)).collect::<Vec<_>>()),
            ),
            "POST" => {
                for part in request.body.as_array().unwrap() {
                    let ciphertext = STANDARD.decode(part["data"].as_str().unwrap()).unwrap();
                    assert!(
                        !ciphertext
                            .windows(12)
                            .any(|window| window == b"private clip")
                    );
                    assert!(
                        !ciphertext
                            .windows(11)
                            .any(|window| window == b"example.bin")
                    );
                    if !mail.iter().any(|row| {
                        ["owner", "device", "recipient", "target", "message", "part"]
                            .into_iter()
                            .all(|field| row[field] == part[field])
                    }) {
                        mail.push(part.clone());
                    }
                }
                (201, json!({}))
            }
            "PATCH" => {
                for row in mail.iter_mut().filter(|row| matches(row)) {
                    row["receipt"] = request.body["receipt"].clone();
                }
                (200, json!({}))
            }
            "DELETE" => {
                mail.retain(|row| !matches(row));
                (200, json!({}))
            }
            method => panic!("unexpected method {method}"),
        }
    })
    .await;
    let dir = tempfile::tempdir()?;
    let a = Store::open(&dir.path().join("a"), "Sender", &[1; 32])?;
    let b = Store::open(&dir.path().join("b"), "Recipient", &[2; 32])?;
    let sender = a.device()?;
    let recipient = b.device()?;
    let account_a = Uuid::new_v4();
    let account_b = Uuid::new_v4();
    let key_a = MontgomeryPoint::mul_base_clamped(a.private_key()?).to_bytes();
    let key_b = MontgomeryPoint::mul_base_clamped(b.private_key()?).to_bytes();
    a.trust_online(&recipient, &key_b, account_a, account_b)?;
    b.trust_online(&sender, &key_a, account_b, account_a)?;

    let bytes = vec![0x51; 430_000];
    a.queue_items(
        recipient.id,
        &[
            &Item::text(Kind::Chat, "private clip")?,
            &Item::file("example.bin", bytes.clone())?,
        ],
    )?;
    assert!(a.due()?.is_empty());
    let api = Api::new(&origin, "sb_publishable_fixture".into())?;
    let session_a = serde_json::from_value::<Session>(session_json(account_a))?;
    let session_b = serde_json::from_value::<Session>(session_json(account_b))?;
    let (events, _) = broadcast::channel(16);

    relay::tick(&api, &session_a, sender.id, &a, &events).await?;
    assert_eq!(a.stats()?.queued, 2);
    assert_eq!(mail.lock().unwrap().len(), 5);
    relay::tick(&api, &session_b, recipient.id, &b, &events).await?;
    let received = b.conversation(sender.id, 10)?;
    assert_eq!(received.len(), 2);
    assert_eq!(b.item(received[1].row)?.data(), bytes);
    a.retry_queued()?;
    relay::tick(&api, &session_a, sender.id, &a, &events).await?;
    assert_eq!(a.stats()?.queued, 0);
    assert!(
        a.conversation(recipient.id, 10)?
            .iter()
            .all(|entry| entry.state == TransferState::Delivered)
    );
    assert!(mail.lock().unwrap().is_empty());
    assert!(b.mark_seen(&[received[0].row])?);
    relay::tick(&api, &session_b, recipient.id, &b, &events).await?;
    relay::tick(&api, &session_a, sender.id, &a, &events).await?;
    assert_eq!(
        a.conversation(recipient.id, 10)?[0].state,
        TransferState::Seen
    );
    server.abort();
    Ok(())
}
