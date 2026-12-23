//! Webhook notifications against a mock HTTP listener.

use std::time::Duration;

use ferric::notify::Notifier;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant};

use super::saves::setup;
use super::TestApp;

/// A webhook endpoint answering every request with `status`, reporting
/// each JSON body it receives.
pub(super) async fn mock_webhook(status: u16) -> (String, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook/secret", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let sender = sender.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                let body_start = loop {
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let head = String::from_utf8_lossy(&request[..body_start]).to_lowercase();
                assert!(head.starts_with("post /hook/secret "), "{head}");
                assert!(head.contains("content-type: application/json"), "{head}");
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap_or(0);
                while request.len() < body_start + length {
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let body: Value =
                    serde_json::from_slice(&request[body_start..body_start + length]).unwrap();
                let _ = sender.send(body);
                let response = format!(
                    "HTTP/1.1 {status} Whatever\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (url, receiver)
}

pub(super) async fn next(receiver: &mut mpsc::UnboundedReceiver<Value>) -> String {
    let body = timeout(Duration::from_secs(20), receiver.recv())
        .await
        .expect("no webhook request in time")
        .unwrap();
    assert_eq!(body["allowed_mentions"]["parse"], serde_json::json!([]));
    body["content"].as_str().unwrap().to_string()
}

#[rocket::async_test]
async fn sends_rate_limited_and_coalesced() {
    let (url, mut requests) = mock_webhook(204).await;
    let interval = Duration::from_millis(400);
    let notify = Notifier::start_with_interval(Some(&url), interval);
    assert!(notify.is_enabled());

    notify.game_added("Sky Pilot");
    let first_at = Instant::now();
    assert_eq!(next(&mut requests).await, "New game: Sky Pilot");

    // A burst right after goes out as one request, after the interval.
    notify.version_ready("Sky Pilot", "1.2");
    notify.integrity_problems(1);
    notify.backup_failed();
    let content = next(&mut requests).await;
    assert!(first_at.elapsed() >= interval);
    assert_eq!(
        content,
        "New version ready: Sky Pilot 1.2\n\
         Integrity check found 1 problem. See Storage in the admin pages.\n\
         Scheduled database backup failed. See the server log."
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(requests.try_recv().is_err(), "one request for the burst");

    // Titles can't ping anyone or add lines.
    notify.game_added("Moon @everyone\nBase");
    assert_eq!(
        next(&mut requests).await,
        "New game: Moon @\u{200b}everyone Base"
    );
}

#[rocket::async_test]
async fn failures_are_only_logged() {
    let (url, mut requests) = mock_webhook(500).await;
    let notify = Notifier::start_with_interval(Some(&url), Duration::from_millis(50));
    notify.game_added("Sky Pilot");
    assert_eq!(next(&mut requests).await, "New game: Sky Pilot");
    notify.game_added("Moon Base");
    assert_eq!(next(&mut requests).await, "New game: Moon Base");

    // Nobody listening: sending still never blocks or panics.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/hook", listener.local_addr().unwrap())
    };
    let notify = Notifier::start_with_interval(Some(&closed), Duration::from_millis(10));
    for _ in 0..200 {
        notify.game_added("Sky Pilot");
    }
    assert!(!Notifier::start(None).is_enabled());
    Notifier::disabled().game_added("Sky Pilot");
}

#[rocket::async_test]
async fn imports_notify_the_webhook() {
    let (url, mut requests) = mock_webhook(204).await;
    let app = TestApp::with_config(|config| {
        config.notifications.webhook_url = Some(url.clone());
    })
    .await;
    setup(&app).await; // imports "Game" with version "v1"

    let mut seen = String::new();
    while !(seen.contains("New game: Game") && seen.contains("New version ready: Game v1")) {
        seen.push_str(&next(&mut requests).await);
        seen.push('\n');
    }
    assert!(!seen.contains('/'), "no paths in messages: {seen}");
}
