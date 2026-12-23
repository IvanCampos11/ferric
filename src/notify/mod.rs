//! Webhook notifications: a short message to a Discord-compatible webhook
//! (`POST {"content": "..."}`) when something happens an admin may want to
//! know about:
//!
//! * a new game was added (import, scan or upload)
//! * a new version finished (indexed after an import, or uploaded)
//! * an integrity check found problems
//! * a scheduled database backup failed
//! * a local store's disk is running low on space (see `space`)
//! * a desktop client reported a new problem, or one marked resolved came
//!   back (see `reports`)
//!
//! Messages go through a small queue to one background task, so nothing
//! waits on the webhook. It sends at most one request per `MIN_INTERVAL`;
//! messages arriving meanwhile are joined into the next one. A full queue
//! drops messages, and failed requests are only logged.
//!
//! Messages name games and versions, never paths, users or devices. Problem
//! notices only carry the kind and the client's plain-language hint; details
//! are on the admin Problems page.

pub mod space;

use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::ConfigError;

/// At most one webhook request this often.
pub const MIN_INTERVAL: Duration = Duration::from_secs(5);
/// Messages waiting to be sent; more are dropped.
const QUEUE: usize = 64;
/// Discord refuses longer messages.
const MAX_CONTENT: usize = 2000;
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsConfig {
    /// Discord-compatible webhook URL. `FERRIC_WEBHOOK_URL` overrides it
    /// (an empty value turns notifications off).
    pub webhook_url: Option<String>,
    /// Warn when a local store has less free space than this, in MiB.
    pub low_space_mib: u64,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            webhook_url: None,
            low_space_mib: 10 * 1024,
        }
    }
}

impl NotificationsConfig {
    /// Apply `FERRIC_WEBHOOK_URL` (passed in, so tests needn't touch the
    /// process environment). The variable wins over the file.
    pub fn apply_env(&mut self, value: Option<String>) {
        if let Some(value) = value {
            self.webhook_url = Some(value);
        }
    }

    pub fn validate(&mut self) -> Result<(), ConfigError> {
        let url = self
            .webhook_url
            .take()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        if let Some(url) = &url {
            if !url.starts_with("https://") && !url.starts_with("http://") {
                return Err(ConfigError::Invalid(
                    "notifications.webhook_url must start with https:// or http://".into(),
                ));
            }
        }
        self.webhook_url = url;
        Ok(())
    }
}

/// Handle for sending notifications. Cheap to clone; does nothing when no
/// webhook is configured.
#[derive(Clone, Default)]
pub struct Notifier {
    sender: Option<mpsc::Sender<String>>,
}

impl Notifier {
    /// A notifier that drops everything.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Start the sending task for `url` (none: disabled). Needs a Tokio
    /// runtime.
    pub fn start(url: Option<&str>) -> Self {
        Self::start_with_interval(url, MIN_INTERVAL)
    }

    pub fn start_with_interval(url: Option<&str>, interval: Duration) -> Self {
        let Some(url) = url else {
            return Self::disabled();
        };
        let http = match reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("Ferric/", env!("CARGO_PKG_VERSION")))
            .build()
        {
            Ok(http) => http,
            Err(error) => {
                tracing::error!(%error, "couldn't set up webhook notifications");
                return Self::disabled();
            }
        };
        let (sender, receiver) = mpsc::channel(QUEUE);
        tokio::spawn(deliver(http, url.to_string(), receiver, interval));
        Self {
            sender: Some(sender),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.sender.is_some()
    }

    /// Queue a message. Never waits.
    pub fn send(&self, message: impl Into<String>) {
        let Some(sender) = &self.sender else {
            return;
        };
        if let Err(error) = sender.try_send(message.into()) {
            tracing::warn!(%error, "webhook notification dropped");
        }
    }

    pub fn game_added(&self, title: &str) {
        self.send(format!("New game: {}", clean(title)));
    }

    pub fn version_ready(&self, title: &str, version: &str) {
        self.send(format!(
            "New version ready: {} {}",
            clean(title),
            clean(version)
        ));
    }

    pub fn integrity_problems(&self, problems: usize) {
        self.send(format!(
            "Integrity check found {problems} problem{}. See Storage in the admin pages.",
            if problems == 1 { "" } else { "s" }
        ));
    }

    pub fn backup_failed(&self) {
        self.send("Scheduled database backup failed. See the server log.");
    }

    /// `hint` is the plain-language cause when the client recognised it.
    pub fn problem_reported(&self, kind: &str, hint: Option<&str>, again: bool) {
        let what = match hint {
            Some(hint) => format!("{}: {}", clean(kind), clean(hint)),
            None => clean(kind),
        };
        self.send(format!(
            "{} reported by a desktop client: {what}. See Problems in the admin pages.",
            if again {
                "Resolved problem again"
            } else {
                "New problem"
            }
        ));
    }

    pub fn storage_low(&self, store: &str, free: u64) {
        self.send(format!(
            "Storage {} is low on space: {} free.",
            clean(store),
            crate::util::format_bytes(free.min(i64::MAX as u64) as i64)
        ));
    }
}

/// One line of plain text: no newlines, no markdown links or mentions
/// sneaking in through a title.
fn clean(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(200)
        .collect();
    line.replace('@', "@\u{200b}")
}

/// Join queued messages into one request body's content, within Discord's
/// length limit.
pub fn join_messages(messages: &[String]) -> String {
    let mut content = String::new();
    for (index, message) in messages.iter().enumerate() {
        let more = messages.len() - index;
        let suffix = format!("\n…and {more} more");
        let needed = message.len() + usize::from(!content.is_empty());
        if content.len() + needed + suffix.len() > MAX_CONTENT && index > 0 {
            content.push_str(&suffix);
            return content;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(message);
    }
    if content.len() > MAX_CONTENT {
        let mut end = MAX_CONTENT;
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        content.truncate(end);
    }
    content
}

async fn deliver(
    http: reqwest::Client,
    url: String,
    mut receiver: mpsc::Receiver<String>,
    interval: Duration,
) {
    let mut last_sent: Option<Instant> = None;
    while let Some(first) = receiver.recv().await {
        if let Some(last) = last_sent {
            tokio::time::sleep_until(last + interval).await;
        }
        let mut messages = vec![first];
        while let Ok(message) = receiver.try_recv() {
            messages.push(message);
        }
        let body = serde_json::json!({
            "content": join_messages(&messages),
            // Discord: never ping anyone, whatever a title contains.
            "allowed_mentions": { "parse": [] },
        });
        last_sent = Some(Instant::now());
        match http.post(&url).json(&body).send().await {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => {
                tracing::warn!(status = %response.status(), "webhook notification was refused")
            }
            // Without the URL: it holds the webhook's secret token.
            Err(error) => tracing::warn!(
                error = %error.without_url(),
                "couldn't send webhook notification"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_wins_and_empty_turns_off() {
        let mut config = NotificationsConfig {
            webhook_url: Some("https://example.com/file".into()),
            ..Default::default()
        };
        config.apply_env(Some(" https://example.com/env ".into()));
        config.validate().unwrap();
        assert_eq!(
            config.webhook_url.as_deref(),
            Some("https://example.com/env")
        );

        config.apply_env(None);
        config.validate().unwrap();
        assert_eq!(
            config.webhook_url.as_deref(),
            Some("https://example.com/env")
        );

        config.apply_env(Some(String::new()));
        config.validate().unwrap();
        assert_eq!(config.webhook_url, None);

        config.apply_env(Some("ftp://example.com".into()));
        assert!(config.validate().is_err());
    }

    #[test]
    fn parses_the_config_section() {
        let config = crate::config::Config::from_toml(
            "[notifications]\nwebhook_url = \"https://discord.com/api/webhooks/1/x\"\nlow_space_mib = 2048\n",
        )
        .unwrap();
        assert_eq!(
            config.notifications.webhook_url.as_deref(),
            Some("https://discord.com/api/webhooks/1/x")
        );
        assert_eq!(config.notifications.low_space_mib, 2048);
        let config = crate::config::Config::from_toml("").unwrap();
        assert_eq!(config.notifications.webhook_url, None);
        assert!(crate::config::Config::from_toml("[notifications]\nurl = \"x\"\n").is_err());
    }

    #[test]
    fn messages_are_one_clean_line() {
        assert_eq!(clean("Sky\nPilot @everyone"), "Sky Pilot @\u{200b}everyone");
    }

    #[test]
    fn long_bursts_are_cut_short() {
        let messages: Vec<String> = (0..500).map(|i| format!("New game: Game {i}")).collect();
        let content = join_messages(&messages);
        assert!(content.len() <= MAX_CONTENT);
        assert!(content.starts_with("New game: Game 0\nNew game: Game 1\n"));
        assert!(content.contains("more"));
        assert_eq!(join_messages(&["a".into(), "b".into()]), "a\nb");
    }
}
