//! Problem reports from desktop clients.
//!
//! When a game closes right after starting, an install or save sync fails,
//! or the app itself crashes, Ferric Desktop sends a short report: what
//! happened, ids of the game and version, the runner and OS, and the end of
//! the game's log, with the player's home folder, user name and secrets
//! already removed on the device. The server scrubs obvious secrets again
//! (`scrub`), groups reports by kind and cause (the client's hint, or the
//! top error line with numbers taken out), and shows the groups on the
//! admin "Problems" page. A group seen for the first time, or again after
//! it was marked resolved, sends a webhook notification.
//!
//! Reports are kept for `reports.keep_days` (pruned by the hourly cleanup).

pub mod api;
mod scrub;
mod store;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};

use crate::config::ConfigError;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::util::{new_id, now};

pub use store::{get_group, list_groups, list_reports, prune, report_logs, set_resolved};
pub use store::{GroupFilter, ProblemGroup, ProblemReport, ReportLogs};

/// Largest accepted report body.
pub const MAX_BODY_KIB: u64 = 256;
/// Kept from the end of the logs; anything before is cut.
const MAX_GAME_LOG: usize = 64 * 1024;
const MAX_APP_LOG: usize = 32 * 1024;
/// One-line fields (summary, error line, runner, OS...).
const MAX_LINE: usize = 300;
/// Reports from one client per hour; more get `429` and are retried later.
pub const REPORTS_PER_HOUR: u32 = 30;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReportsConfig {
    /// Accept problem reports from desktop clients (announced to them as
    /// the `problem_reports` capability).
    pub enabled: bool,
    /// Days reports are kept. A group goes away with its last report.
    pub keep_days: u32,
}

impl Default for ReportsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_days: 90,
        }
    }
}

impl ReportsConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(1..=3650).contains(&self.keep_days) {
            return Err(ConfigError::Invalid(
                "reports.keep_days must be between 1 and 3650".into(),
            ));
        }
        Ok(())
    }
}

/// A report as sent by a client (`POST /api/v1/client/reports`). Unknown
/// fields are ignored so newer clients can add some.
#[derive(Debug, Deserialize)]
pub struct NewReport {
    /// Random id chosen by the client; a resent report is stored once.
    pub id: String,
    /// `game_exit`, `launch_failed`, `install_failed`, `save_sync_failed`,
    /// `app_panic`... Any short snake_case word is accepted.
    pub kind: String,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
    /// How often the client saw this before sending (it joins repeats).
    #[serde(default)]
    pub count: Option<u32>,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub runtime_seconds: Option<f64>,
    pub runner: Option<String>,
    pub runner_version: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub app_version: Option<String>,
    /// Id of the client's known-cause rule that matched, if any.
    pub hint: Option<String>,
    /// Plain-language line the player was shown.
    pub summary: Option<String>,
    /// The line of the log that best names the error.
    pub error_line: Option<String>,
    pub game_log: Option<String>,
    pub app_log: Option<String>,
}

/// A report after validation and cleaning, ready to store.
#[derive(Debug, Clone)]
pub struct CleanReport {
    pub client_report_id: String,
    pub kind: String,
    pub occurred_at: OffsetDateTime,
    pub occurrences: i64,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub runtime_seconds: Option<f64>,
    pub runner: Option<String>,
    pub runner_version: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub app_version: Option<String>,
    pub hint: Option<String>,
    pub summary: Option<String>,
    pub error_line: Option<String>,
    pub game_log: Option<String>,
    pub app_log: Option<String>,
}

fn is_word(text: &str, max: usize, extra: &[u8]) -> bool {
    (1..=max).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
}

impl NewReport {
    pub fn clean(self) -> Result<CleanReport> {
        let id_ok = (1..=64).contains(&self.id.len())
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !id_ok {
            return Err(Error::bad_request(
                "id must be 1-64 letters, digits, '-' or '_'",
            ));
        }
        if !is_word(&self.kind, 32, b"_") {
            return Err(Error::bad_request(
                "kind must be 1-32 lowercase letters, digits or '_'",
            ));
        }
        let hint = self.hint.filter(|hint| !hint.is_empty());
        if hint
            .as_deref()
            .is_some_and(|hint| !is_word(hint, 64, b"_-"))
        {
            return Err(Error::bad_request(
                "hint must be 1-64 lowercase letters, digits, '-' or '_'",
            ));
        }
        let id = |value: Option<String>| -> Result<Option<String>> {
            match value.filter(|v| !v.is_empty()) {
                Some(v) if v.len() > 64 || v.chars().any(|c| c.is_control()) => {
                    Err(Error::bad_request("game_id and version_id must be ids"))
                }
                other => Ok(other),
            }
        };
        let line = |value: Option<String>| {
            value
                .map(|v| scrub::one_line(&scrub::scrub(&v), MAX_LINE))
                .filter(|v| !v.is_empty())
        };
        let log = |value: Option<String>, max: usize| {
            value
                .map(|v| scrub::keep_tail(&scrub::scrub(&v), max))
                .filter(|v| !v.trim().is_empty())
        };
        let now = now();
        let occurred_at = self
            .occurred_at
            .to_offset(UtcOffset::UTC)
            .replace_nanosecond(0)
            .unwrap_or(now)
            .min(now);
        Ok(CleanReport {
            client_report_id: self.id,
            kind: self.kind,
            occurred_at,
            occurrences: i64::from(self.count.unwrap_or(1).clamp(1, 10_000)),
            game_id: id(self.game_id)?,
            version_id: id(self.version_id)?,
            exit_code: self.exit_code,
            signal: line(self.signal),
            runtime_seconds: self
                .runtime_seconds
                .filter(|s| s.is_finite() && *s >= 0.0)
                .map(|s| s.min(1e9)),
            runner: line(self.runner),
            runner_version: line(self.runner_version),
            os: line(self.os),
            kernel: line(self.kernel),
            app_version: line(self.app_version),
            hint,
            summary: line(self.summary),
            error_line: line(self.error_line),
            game_log: log(self.game_log, MAX_GAME_LOG),
            app_log: log(self.app_log, MAX_APP_LOG),
        })
    }
}

/// Plain-language name of a report kind, for pages and notifications.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "game_exit" => "Game closed right after starting",
        "game_crash" => "Game crashed",
        "launch_failed" => "Game didn't start",
        "install_failed" => "Install failed",
        "update_failed" => "Update failed",
        "verify_failed" => "Verify failed",
        "save_sync_failed" => "Cloud save sync failed",
        "app_panic" => "Ferric Desktop crashed",
        other => other,
    }
}

/// Reports with the same signature are one problem: the same kind with the
/// same cause, whatever the game, device or numbers in the message.
pub fn signature(report: &CleanReport) -> String {
    let cause = match (&report.hint, &report.error_line, &report.summary) {
        (Some(hint), _, _) => format!("hint:{hint}"),
        (None, Some(line), _) => format!("line:{}", normalize(line)),
        (None, None, Some(summary)) => format!("summary:{}", normalize(summary)),
        (None, None, None) => String::new(),
    };
    let digest = Sha256::digest(format!("v1\n{}\n{cause}", report.kind).as_bytes());
    hex::encode(&digest[..16])
}

/// Lowercase, numbers and hex values (addresses, ids) as `#`, single
/// spaces. So "pid 4123 at 0x7f3a…" and "pid 977 at 0x55e1…" match.
pub fn normalize(line: &str) -> String {
    let mut words = Vec::new();
    for word in line.split_whitespace().take(40) {
        let lower = word.to_lowercase();
        let core = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let body = core.strip_prefix("0x").unwrap_or(core);
        let is_hex = !body.is_empty()
            && body.chars().all(|c| c.is_ascii_hexdigit())
            && body.chars().any(|c| c.is_ascii_digit())
            && (core.starts_with("0x") || body.len() >= 8);
        if is_hex {
            words.push(lower.replacen(core, "#", 1));
            continue;
        }
        let mut out = String::new();
        for c in lower.chars() {
            let c = if c.is_ascii_digit() { '#' } else { c };
            if c != '#' || !out.ends_with('#') {
                out.push(c);
            }
        }
        words.push(out);
    }
    words.join(" ")
}

/// What `record` did with a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// First report with this signature.
    NewProblem,
    /// The problem was marked resolved and happened again.
    Reopened,
    /// Added to an open problem.
    Added,
    /// Already stored (the client sent it again).
    Duplicate,
}

/// Store a report from `client_id` and notify about new problems.
pub async fn record(
    state: &AppState,
    user_id: &str,
    client_id: &str,
    report: CleanReport,
) -> Result<Recorded> {
    let signature = signature(&report);
    let outcome = store::insert(&state.pool, user_id, client_id, &signature, &report).await?;
    let headline = report.summary.as_deref().filter(|_| report.hint.is_some());
    match outcome {
        Recorded::NewProblem => {
            tracing::info!(kind = %report.kind, %signature, "new problem reported");
            state
                .notify
                .problem_reported(kind_label(&report.kind), headline, false);
        }
        Recorded::Reopened => {
            state
                .notify
                .problem_reported(kind_label(&report.kind), headline, true);
        }
        Recorded::Added | Recorded::Duplicate => {}
    }
    Ok(outcome)
}

pub(crate) fn new_group_id() -> String {
    new_id("prb")
}

pub(crate) fn new_report_id() -> String {
    new_id("rep")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(kind: &str, hint: Option<&str>, line: Option<&str>) -> CleanReport {
        NewReport {
            id: "r1".into(),
            kind: kind.into(),
            occurred_at: OffsetDateTime::now_utc(),
            count: None,
            game_id: None,
            version_id: None,
            exit_code: None,
            signal: None,
            runtime_seconds: None,
            runner: None,
            runner_version: None,
            os: None,
            kernel: None,
            app_version: None,
            hint: hint.map(Into::into),
            summary: None,
            error_line: line.map(Into::into),
            game_log: None,
            app_log: None,
        }
        .clean()
        .unwrap()
    }

    #[test]
    fn signatures_ignore_numbers_but_not_causes() {
        let a = report(
            "game_exit",
            None,
            Some("Segmentation fault at 0x7f3a2b1c00 (pid 4123)"),
        );
        let b = report(
            "game_exit",
            None,
            Some("Segmentation fault at 0x55e1aa0000 (pid 977)"),
        );
        assert_eq!(signature(&a), signature(&b));
        let other_kind = report("launch_failed", None, a.error_line.as_deref());
        assert_ne!(signature(&a), signature(&other_kind));
        let other_line = report("game_exit", None, Some("ImportError: no module"));
        assert_ne!(signature(&a), signature(&other_line));
        // A hint decides the group on its own.
        let x = report("game_exit", Some("umu-python"), Some("line one"));
        let y = report("game_exit", Some("umu-python"), Some("line two"));
        assert_eq!(signature(&x), signature(&y));
        assert_eq!(signature(&x).len(), 32);
    }

    #[test]
    fn normalizes_lines() {
        assert_eq!(
            normalize("ImportError:  libfoo.so.12  deadbeef00 at 0x1F"),
            "importerror: libfoo.so.# # at #"
        );
    }

    #[test]
    fn rejects_bad_fields() {
        let base = || NewReport {
            id: "abc".into(),
            kind: "game_exit".into(),
            occurred_at: OffsetDateTime::now_utc() + time::Duration::days(3),
            count: Some(0),
            game_id: Some("gam_1".into()),
            version_id: None,
            exit_code: Some(1),
            signal: None,
            runtime_seconds: Some(f64::NAN),
            runner: Some("umu\nlauncher".into()),
            runner_version: None,
            os: None,
            kernel: None,
            app_version: None,
            hint: Some(String::new()),
            summary: None,
            error_line: None,
            game_log: Some("   ".into()),
            app_log: None,
        };
        let clean = base().clean().unwrap();
        assert!(clean.occurred_at <= now());
        assert_eq!(clean.occurrences, 1);
        assert_eq!(clean.runtime_seconds, None);
        assert_eq!(clean.runner.as_deref(), Some("umu launcher"));
        assert_eq!(clean.hint, None);
        assert_eq!(clean.game_log, None);

        let mut bad = base();
        bad.id = "a b".into();
        assert!(bad.clean().is_err());
        let mut bad = base();
        bad.kind = "Game Exit".into();
        assert!(bad.clean().is_err());
        let mut bad = base();
        bad.hint = Some("../x".into());
        assert!(bad.clean().is_err());
        let mut bad = base();
        bad.game_id = Some("x".repeat(65));
        assert!(bad.clean().is_err());
    }

    #[test]
    fn config_bounds() {
        assert!(ReportsConfig::default().validate().is_ok());
        let config = ReportsConfig {
            keep_days: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }
}
