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

struct Request<Body = Value> {
    method: String,
    url: reqwest::Url,
    headers: String,
    body: Body,
}

impl<Body> Request<Body> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

impl Request<Vec<u8>> {
    fn into_json(self) -> Request {
        Request {
            method: self.method,
            url: self.url,
            headers: self.headers,
            body: if self.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&self.body).unwrap()
            },
        }
    }
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: serde_json::to_vec(&value).unwrap(),
        }
    }
}

async fn mock(
    mut respond: impl FnMut(Request) -> (u16, Value) + Send + 'static,
) -> (String, JoinHandle<()>) {
    mock_http(move |request| {
        let (status, value) = respond(request.into_json());
        Response::json(status, value)
    })
    .await
}

async fn mock_http(
    mut respond: impl FnMut(Request<Vec<u8>>) -> Response + Send + 'static,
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
            let Response {
                status,
                content_type,
                body,
            } = respond(Request {
                method,
                url,
                headers,
                body,
            });
            let headers = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

#[test]
fn new_password_requires_every_character_class() {
    for password in [
        "mixed-case1!", // Uppercase
        "MIXED-CASE1!", // Lowercase
        "Mixed-Case!",  // Number
        "Mixed Case1",  // Symbol
        "Ab1!cde",      // Length
    ] {
        assert!(new_password(password).is_err(), "{password}");
    }
    assert!(new_password("Mixed-Case1!").is_ok());
    assert!(new_password(&format!("Ab1!{}", "é".repeat(34))).is_ok());
    assert!(new_password(&format!("Ab1!{}", "é".repeat(35))).is_err());
}

#[tokio::test]
async fn signup_confirmation_and_password_recovery_use_native_auth() -> Result<()> {
    let account = Uuid::new_v4();
    let mut resends = 0;
    let mut resets = 0;
    let mut verified_recovery = false;
    let (origin, server) = mock(move |request| {
        assert!(request.headers.contains("apikey: sb_publishable_fixture"));
        let path = request.url.path();
        match (request.method.as_str(), path) {
            ("POST", "/auth/v1/signup") => {
                assert_eq!(request.body["password"], "Signup-Test1!");
                if request.body["email"] == "unavailable@example.test" {
                    return (
                        503,
                        json!({ "message": "Supabase request failed at demo.supabase.co." }),
                    );
                }
                (200, json!({ "id": account }))
            }
            ("POST", "/auth/v1/resend") => {
                assert_eq!(request.body["email"], "test@example.test");
                assert_eq!(request.body["type"], "signup");
                resends += 1;
                if resends == 1 {
                    (
                        429,
                        json!({
                            "error_code": "over_email_send_rate_limit",
                            "message": "Try again after 43 seconds.",
                        }),
                    )
                } else {
                    (200, json!({}))
                }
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
                assert_eq!(request.body["password"], "Better-Pass2!");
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
                    assert_eq!(request.body["password"], "Better-Pass2!");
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
    let failure = online
        .perform(OnlineAction::Register {
            email: "unavailable@example.test".into(),
            password: "Signup-Test1!".into(),
        })
        .await;
    assert!(
        matches!(failure, Err(error) if error.to_string() == "The online request could not be completed. (HTTP 503)")
    );
    assert!(matches!(
        online
            .perform(OnlineAction::Register {
                email: email(),
                password: "Signup-Test1!".into(),
            })
            .await?,
        OnlineReply::ConfirmEmail
    ));
    let first_resend = online
        .perform(OnlineAction::Resend { email: email() })
        .await;
    assert!(
        matches!(first_resend, Err(error) if error.to_string() == "Try again after 43 seconds.")
    );
    let expired = online
        .perform(OnlineAction::Verify {
            email: email(),
            code: "654321".into(),
        })
        .await;
    assert!(matches!(expired, Err(error) if error.to_string().contains("invalid or expired")));
    assert!(matches!(
        online
            .perform(OnlineAction::Resend { email: email() })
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
    assert!(online.perform(reset("Signup-Test1!")).await.is_err());
    assert!(
        online
            .perform(OnlineAction::Reset {
                email: email(),
                code: "654321".into(),
                password: "Better-Pass2!".into(),
            })
            .await
            .is_err()
    );
    online.perform(reset("Better-Pass2!")).await?;
    assert!(online.status().account.is_none());
    online
        .perform(OnlineAction::Login {
            email: email(),
            password: "Better-Pass2!".into(),
        })
        .await?;
    assert_eq!(online.status().account, Some(account));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn changing_password_requires_a_verified_email_code() -> Result<()> {
    let account = Uuid::new_v4();
    let mut sends = 0;
    let mut logged_in = false;
    let mut updates = 0;
    let mut consumed = false;
    let (origin, server) =
        mock(
            move |request| match (request.method.as_str(), request.url.path()) {
                ("POST", "/auth/v1/token") => {
                    assert_eq!(request.url.query(), Some("grant_type=password"));
                    assert_eq!(request.body["email"], "test@example.test");
                    assert!(!logged_in);
                    logged_in = true;
                    assert_eq!(request.body["password"], "current-password");
                    let mut session = session_json(account);
                    session["access_token"] = json!("active-session");
                    (200, session)
                }
                ("POST", "/auth/v1/recover") => {
                    sends += 1;
                    assert_eq!(request.body["email"], "test@example.test");
                    (200, json!({}))
                }
                ("POST", "/auth/v1/verify") => {
                    assert_eq!(sends, 1);
                    assert_eq!(request.body["email"], "test@example.test");
                    assert_eq!(request.body["type"], "recovery");
                    if request.body["token"] != "123456" {
                        return (403, json!({ "error_code": "otp_expired" }));
                    }
                    assert!(!consumed);
                    consumed = true;
                    (200, session_json(account))
                }
                ("PUT", "/auth/v1/user") => {
                    assert!(consumed);
                    assert!(request.body.get("current_password").is_none());
                    assert!(request.body.get("code").is_none());
                    assert!(
                        request
                            .headers
                            .contains("authorization: Bearer test-access-token")
                    );
                    updates += 1;
                    if updates == 1 {
                        (422, json!({ "error_code": "weak_password" }))
                    } else {
                        assert_eq!(updates, 2);
                        assert_eq!(request.body["password"], "Stronger-Pass2!");
                        (200, json!({ "id": account }))
                    }
                }
                _ => panic!("unexpected endpoint {}", request.url.path()),
            },
        )
        .await;
    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path(), "Test", &[1; 32])?);
    let api = Api::new(&origin, "sb_publishable_fixture".into())?;
    let (events, _) = broadcast::channel(8);
    let online = Online::with_api(Arc::clone(&store), events, Ok(Some(api)));
    assert!(
        online
            .perform(OnlineAction::SendPasswordChangeCode)
            .await
            .is_err()
    );
    online
        .perform(OnlineAction::Login {
            email: "test@example.test".into(),
            password: "current-password".into(),
        })
        .await?;
    assert!(matches!(
        online.perform(OnlineAction::SendPasswordChangeCode).await?,
        OnlineReply::PasswordChangeCodeSent
    ));
    let change = |password: &str| OnlineAction::ChangePassword {
        password: password.into(),
    };
    let verify_code = |code: &str| OnlineAction::VerifyPasswordChangeCode { code: code.into() };
    assert!(online.perform(change("Stronger-Pass2!")).await.is_err());
    assert!(online.perform(verify_code("000000")).await.is_err());
    assert!(matches!(
        online.perform(verify_code("123456")).await?,
        OnlineReply::PasswordChangeVerified
    ));
    assert!(online.perform(change("Weaker-Pass1!")).await.is_err());
    online.perform(change("Stronger-Pass2!")).await?;
    assert!(online.perform(change("Another-Pass3!")).await.is_err());
    assert_eq!(online.status().account, Some(account));
    let saved = store.online_session(&format!("{origin}/"))?.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&saved)?["access_token"],
        "test-access-token"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn two_paired_profiles_exchange_encrypted_text_and_multichunk_files() -> Result<()> {
    const PART_BYTES: usize = 4 * 1024 * 1024;
    const TAIL: &[u8] = b"private file payload tail";
    const BUCKET: &str = "n4tsuclip-files";
    let dir = tempfile::tempdir()?;
    let a = Arc::new(Store::open(&dir.path().join("a"), "Sender", &[1; 32])?);
    let b = Arc::new(Store::open(&dir.path().join("b"), "Recipient", &[2; 32])?);
    let sender = a.device()?.id;
    let recipient = b.device()?.id;
    let account_a = Uuid::new_v4();
    let account_b = Uuid::new_v4();
    let mail = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let inbox = Arc::clone(&mail);
    let removals = Arc::new(StdMutex::new(Option::<Value>::None));
    let removal_inbox = Arc::clone(&removals);
    let mut removal_upload_failed = false;
    let mut removal_ack_failed = false;
    let mut links = Vec::<Value>::new();
    let mut file: Option<Value> = None;
    let mut objects: [Option<Vec<u8>>; 2] = [None, None];
    let mut downloaded = [false; 2];
    let mut upload_failed = false;
    let mut cleanup_failed = false;
    let (origin, server) = mock_http(move |request| {
        assert_eq!(request.header("apikey"), Some("sb_publishable_fixture"));
        let auth = request.header("authorization");
        let sender_auth = Some("Bearer sender-token");
        let recipient_auth = Some("Bearer recipient-token");

        if let Some(path) = request.url.path().strip_prefix("/storage/v1/object/") {
            let file = file
                .as_ref()
                .expect("create the manifest before accessing Storage");
            let message: Uuid = file["message"].as_str().unwrap().parse().unwrap();
            let keys = [0, 1].map(|part| {
                format!("{account_a}/{sender}/{account_b}/{recipient}/{message}/{part}")
            });
            return match request.method.as_str() {
                "POST" => {
                    assert_eq!(auth, sender_auth);
                    assert_eq!(file["ready"], false);
                    assert_eq!(
                        request.header("content-type"),
                        Some("application/octet-stream")
                    );
                    assert_eq!(request.header("cache-control"), Some("no-store"));
                    assert_eq!(request.header("x-upsert"), Some("false"));
                    let part = keys
                        .iter()
                        .position(|key| path == format!("{BUCKET}/{key}"))
                        .unwrap_or_else(|| panic!("unexpected Storage upload path {path}"));
                    let (size, plaintext) = if part == 0 {
                        (PART_BYTES, &[0x51; 32][..])
                    } else {
                        (TAIL.len(), TAIL)
                    };
                    assert_eq!(request.body.len(), size + 16);
                    assert!(
                        !request
                            .body
                            .windows(plaintext.len())
                            .any(|window| window == plaintext)
                    );
                    if part == 1 && !upload_failed {
                        upload_failed = true;
                        return Response::json(503, json!({"message": "Upload interrupted"}));
                    }
                    if objects[part].is_some() {
                        return Response::json(409, json!({"code": "Duplicate"}));
                    }
                    objects[part] = Some(request.body);
                    Response::json(200, json!({}))
                }
                "GET" => {
                    assert_eq!(auth, recipient_auth);
                    assert_eq!(file["ready"], true);
                    let part = keys
                        .iter()
                        .position(|key| path == format!("authenticated/{BUCKET}/{key}"))
                        .unwrap_or_else(|| panic!("unexpected Storage download path {path}"));
                    assert!(
                        !downloaded[part],
                        "downloaded part {part} again during cleanup retry"
                    );
                    downloaded[part] = true;
                    Response {
                        status: 200,
                        content_type: "application/octet-stream",
                        body: objects[part].as_ref().unwrap().clone(),
                    }
                }
                "DELETE" => {
                    assert_eq!(path, BUCKET);
                    assert_eq!(auth, recipient_auth);
                    assert_eq!(downloaded, [true, true]);
                    assert!(file["receipt"].is_null());
                    assert_eq!(request.into_json().body, json!({"prefixes": keys}));
                    if !cleanup_failed {
                        cleanup_failed = true;
                        return Response::json(503, json!({"message": "Cleanup interrupted"}));
                    }
                    assert!(objects.iter().all(Option::is_some));
                    objects = [None, None];
                    Response::json(200, json!([]))
                }
                method => panic!("unexpected Storage method {method}"),
            };
        }

        let request = request.into_json();
        let auth = request.header("authorization");
        let matches = |row: &Value| {
            request.url.query_pairs().all(|(field, filter)| {
                if let Some(value) = filter.strip_prefix("eq.") {
                    row.get(field.as_ref()).is_some_and(|actual| {
                        actual.as_str() == Some(value)
                            || actual
                                .as_bool()
                                .is_some_and(|actual| value.parse() == Ok(actual))
                            || actual
                                .as_i64()
                                .is_some_and(|actual| value.parse() == Ok(actual))
                    })
                } else if field == "receipt" && filter == "is.null" {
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
        let path = request.url.path();
        let method = request.method.as_str();
        let (status, body) = match (method, path) {
            ("POST", "/auth/v1/token") => {
                assert_eq!(request.url.query(), Some("grant_type=password"));
                assert_eq!(request.body["password"], "Relay-Test1!");
                let (account, token) = match request.body["email"].as_str().unwrap() {
                    "sender@example.test" => (account_a, "sender-token"),
                    "recipient@example.test" => (account_b, "recipient-token"),
                    email => panic!("unexpected test email {email}"),
                };
                let mut session = session_json(account);
                session["access_token"] = json!(token);
                session["user"]["email"] = request.body["email"].clone();
                (200, session)
            }
            ("POST", "/auth/v1/logout") => {
                assert_eq!(auth, sender_auth);
                (200, json!({}))
            }
            ("POST", "/rest/v1/n4tsuclip_links") => {
                let (owner, device, peer, target) = if auth == sender_auth {
                    (account_a, sender, account_b, recipient)
                } else {
                    assert_eq!(auth, recipient_auth);
                    (account_b, recipient, account_a, sender)
                };
                assert_eq!(
                    request.body,
                    json!({
                        "owner": owner, "device": device, "recipient": peer, "target": target,
                        "storage_relay": true,
                    })
                );
                links.push(request.body.clone());
                (201, json!({}))
            }
            ("GET", "/rest/v1/n4tsuclip_links") => (
                200,
                json!(links.iter().filter(|row| matches(row)).collect::<Vec<_>>()),
            ),
            ("GET", "/rest/v1/n4tsuclip_files") => (
                200,
                json!(file.iter().filter(|row| matches(row)).collect::<Vec<_>>()),
            ),
            ("POST", "/rest/v1/n4tsuclip_files") => {
                assert_eq!(auth, sender_auth);
                let mut staged = request.body.clone();
                assert_eq!(staged["owner"], json!(account_a));
                assert_eq!(staged["device"], json!(sender));
                assert_eq!(staged["recipient"], json!(account_b));
                assert_eq!(staged["target"], json!(recipient));
                assert_eq!(staged["total"], 2);
                assert!(staged["ready"].is_null());
                assert!(staged["receipt"].is_null());
                let manifest = STANDARD
                    .decode(staged["manifest"].as_str().unwrap())
                    .unwrap();
                assert!(!manifest.windows(11).any(|window| window == b"example.bin"));
                assert!(!staged.to_string().contains("example.bin"));
                staged["ready"] = json!(false);
                file.get_or_insert(staged);
                (201, json!({}))
            }
            ("PATCH", "/rest/v1/n4tsuclip_files") => {
                let row = file.as_mut().filter(|row| matches(row)).unwrap();
                assert!(row["receipt"].is_null());
                if request.body == json!({"ready": true}) {
                    assert_eq!(auth, sender_auth);
                    assert_eq!(row["ready"], false);
                    assert!(
                        objects.iter().all(Option::is_some),
                        "ready before all parts were uploaded"
                    );
                    row["ready"] = json!(true);
                } else {
                    assert_eq!(auth, recipient_auth);
                    assert_eq!(row["ready"], true);
                    assert!(
                        cleanup_failed && objects.iter().all(Option::is_none),
                        "receipt before cleanup"
                    );
                    let receipt = request.body["receipt"].as_str().unwrap();
                    assert!(blake3::Hash::from_hex(receipt).is_ok());
                    row["receipt"] = json!(receipt);
                }
                (200, json!({}))
            }
            ("DELETE", "/rest/v1/n4tsuclip_files") => {
                assert_eq!(auth, sender_auth);
                let row = file.take().unwrap();
                assert!(matches(&row));
                assert!(row["receipt"].is_string());
                (200, json!({}))
            }
            (_, "/rest/v1/n4tsuclip_removals") => {
                let mut command = removal_inbox.lock().unwrap();
                match method {
                    "GET" => (
                        200,
                        json!(
                            command
                                .iter()
                                .filter(|row| matches(row))
                                .collect::<Vec<_>>()
                        ),
                    ),
                    "POST" => {
                        assert_eq!(auth, sender_auth);
                        assert_eq!(request.body["owner"], json!(account_a));
                        assert_eq!(request.body["recipient"], json!(account_b));
                        assert!(request.body["receipt"].is_null());
                        let bytes = STANDARD
                            .decode(request.body["data"].as_str().unwrap())
                            .unwrap();
                        assert!(serde_json::from_slice::<Value>(&bytes).is_err());
                        if !removal_upload_failed {
                            removal_upload_failed = true;
                            return Response::json(503, json!({"message": "Removal interrupted"}));
                        }
                        command.get_or_insert(request.body.clone());
                        (201, json!({}))
                    }
                    "PATCH" => {
                        assert_eq!(auth, recipient_auth);
                        let row = command.as_mut().filter(|row| matches(row)).unwrap();
                        assert!(row["receipt"].is_null());
                        if !removal_ack_failed {
                            removal_ack_failed = true;
                            return Response::json(503, json!({"message": "Receipt interrupted"}));
                        }
                        row["receipt"] = request.body["receipt"].clone();
                        (200, json!({}))
                    }
                    "DELETE" => {
                        assert_eq!(auth, sender_auth);
                        let row = command.take().unwrap();
                        assert!(matches(&row));
                        assert!(
                            row["receipt"].is_string(),
                            "removed without an acknowledgment"
                        );
                        (200, json!({}))
                    }
                    method => panic!("unexpected removal method {method}"),
                }
            }
            (_, "/rest/v1/n4tsuclip_mail") => {
                let mut mail = inbox.lock().unwrap();
                match method {
                    "GET" => (
                        200,
                        json!(mail.iter().filter(|row| matches(row)).collect::<Vec<_>>()),
                    ),
                    "POST" => {
                        for part in request.body.as_array().unwrap() {
                            let ciphertext =
                                STANDARD.decode(part["data"].as_str().unwrap()).unwrap();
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
            }
            _ => panic!("unexpected endpoint {method} {path}"),
        };
        Response::json(status, body)
    })
    .await;
    let (events, _) = broadcast::channel(16);
    let profile = |store: &Arc<Store>| {
        Online::with_api(
            Arc::clone(store),
            events.clone(),
            Api::new(&origin, "sb_publishable_fixture".into()).map(Some),
        )
    };
    let online_a = profile(&a);
    let online_b = profile(&b);
    let login = |email: &str| OnlineAction::Login {
        email: email.into(),
        password: "Relay-Test1!".into(),
    };
    online_a.perform(login("sender@example.test")).await?;
    online_b.perform(login("recipient@example.test")).await?;
    for (local, remote) in [(&online_a, &online_b), (&online_b, &online_a)] {
        let OnlineReply::Invite(invite) = remote.perform(OnlineAction::Invite).await? else {
            panic!("expected an Online invite");
        };
        local.perform(OnlineAction::Pair { invite }).await?;
    }
    online_a.perform(OnlineAction::Logout).await?;
    assert!(online_a.status().account.is_none());

    let mut bytes = vec![0x51; PART_BYTES];
    bytes.extend_from_slice(TAIL);
    let file_row = a.queue_items(
        recipient,
        &[
            &Item::text(Kind::Chat, "private clip")?,
            &Item::file("example.bin", bytes.clone())?,
        ],
    )?;
    assert!(a.due()?.is_empty());
    assert_eq!(a.stats()?.queued, 2);
    assert!(
        a.item(file_row)?.data() == bytes,
        "staged file differs from the original"
    );
    assert!(mail.lock().unwrap().is_empty());
    online_a.perform(login("sender@example.test")).await?;
    let api_a = online_a.api.as_ref().unwrap();
    let api_b = online_b.api.as_ref().unwrap();
    let session_a = online_a
        .session(api_a, &mut *online_a.auth.lock().await)
        .await?;
    let session_b = online_b
        .session(api_b, &mut *online_b.auth.lock().await)
        .await?;

    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    let queued = a.conversation(recipient, 10)?;
    assert_eq!(queued[1].row, file_row);
    assert_eq!(queued[1].state, TransferState::Queued);
    assert_eq!(
        queued[1].last_error.as_deref(),
        Some("Upload interrupted (HTTP 503)")
    );
    assert_eq!(mail.lock().unwrap().len(), 2);
    relay::tick(api_b, &session_b, recipient, &b, &events).await?;
    let text = b.conversation(sender, 10)?;
    assert_eq!(text.len(), 1, "the recipient saw an incomplete upload");
    assert_eq!(b.item(text[0].row)?.data(), b"private clip");

    a.retry_queued()?;
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    assert_eq!(a.conversation(recipient, 10)?[1].state, TransferState::Sent);
    let cleanup_error = relay::tick(api_b, &session_b, recipient, &b, &events)
        .await
        .expect_err("the first cleanup fails after saving the file");
    assert_eq!(cleanup_error.to_string(), "Cleanup interrupted (HTTP 503)");
    let received = b.conversation(sender, 10)?;
    assert_eq!(received.len(), 2);
    let received_file = b.item(received[1].row)?;
    assert_eq!(received_file.preview, "example.bin");
    assert!(
        received_file.data() == bytes,
        "received file differs from the original"
    );

    a.retry_queued()?;
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    assert_eq!(a.stats()?.queued, 1);
    assert_eq!(a.conversation(recipient, 10)?[1].state, TransferState::Sent);
    relay::tick(api_b, &session_b, recipient, &b, &events).await?;
    let retried = b.conversation(sender, 10)?;
    assert_eq!(retried.len(), 2);
    assert_eq!(retried[1].row, received[1].row);

    a.retry_queued()?;
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    assert_eq!(a.stats()?.queued, 0);
    assert!(
        a.conversation(recipient, 10)?
            .iter()
            .all(|entry| entry.state == TransferState::Delivered)
    );
    assert!(mail.lock().unwrap().is_empty());
    assert!(b.mark_seen(&[received[0].row])?);
    relay::tick(api_b, &session_b, recipient, &b, &events).await?;
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    assert_eq!(a.conversation(recipient, 10)?[0].state, TransferState::Seen);

    let group = queued[0].message_group.unwrap();
    online_a.perform(OnlineAction::Logout).await?;
    a.unsend(file_row, true)?;
    assert!(a.conversation(recipient, 10)?.is_empty());
    assert!(removals.lock().unwrap().is_none());
    assert_eq!(b.conversation(sender, 10)?.len(), 2);
    online_a.perform(login("sender@example.test")).await?;
    let session_a = online_a
        .session(api_a, &mut *online_a.auth.lock().await)
        .await?;
    let upload_error = relay::tick(api_a, &session_a, sender, &a, &events)
        .await
        .expect_err("the first publication fails before reaching the relay");
    assert_eq!(upload_error.to_string(), "Removal interrupted (HTTP 503)");
    assert!(removals.lock().unwrap().is_none());
    a.retry_queued()?;
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    {
        let saved = removals.lock().unwrap();
        let command = saved.as_ref().expect("queued command reached the relay");
        assert_ne!(command["message"], json!(group));
        assert!(command["receipt"].is_null());
    }

    online_a.perform(OnlineAction::Logout).await?;
    let receipt_error = relay::tick(api_b, &session_b, recipient, &b, &events)
        .await
        .expect_err("the first acknowledgment fails after saving the removal");
    assert_eq!(receipt_error.to_string(), "Receipt interrupted (HTTP 503)");
    assert!(b.conversation(sender, 10)?.is_empty());
    assert!(b.item(received[1].row).is_err());
    assert!(removals.lock().unwrap().as_ref().unwrap()["receipt"].is_null());
    relay::tick(api_b, &session_b, recipient, &b, &events).await?;
    assert!(removals.lock().unwrap().as_ref().unwrap()["receipt"].is_string());

    online_a.perform(login("sender@example.test")).await?;
    let session_a = online_a
        .session(api_a, &mut *online_a.auth.lock().await)
        .await?;
    let peer = a.peer(recipient)?.unwrap();
    a.retry_queued()?;
    assert_eq!(a.pending_removals(&peer)?.len(), 1);
    relay::tick(api_a, &session_a, sender, &a, &events).await?;
    assert!(removals.lock().unwrap().is_none());
    a.retry_queued()?;
    assert!(a.pending_removals(&peer)?.is_empty());
    server.abort();
    Ok(())
}
