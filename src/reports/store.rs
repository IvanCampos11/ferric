//! Problem reports and groups in the database.

use serde::Serialize;
use sqlx::{FromRow, SqlitePool};
use time::{Duration, OffsetDateTime};

use super::{CleanReport, Recorded};
use crate::error::{Error, Result};
use crate::util::now;

/// A group of reports with the same signature, with counts.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ProblemGroup {
    pub id: String,
    pub kind: String,
    pub hint: Option<String>,
    pub headline: String,
    #[serde(with = "time::serde::rfc3339")]
    pub first_seen_at: OffsetDateTime,
    /// When the server last received a report for it.
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub resolved_at: Option<OffsetDateTime>,
    /// Stored reports (one per device and occurrence the device sent).
    pub reports: i64,
    /// Occurrences, counting repeats a device joined into one report.
    pub occurrences: i64,
    pub clients: i64,
    pub games: i64,
}

/// One report, without its logs, with names for the ids.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ProblemReport {
    pub id: String,
    pub group_id: String,
    pub client_id: String,
    pub client_name: Option<String>,
    pub username: Option<String>,
    pub game_id: Option<String>,
    pub game_title: Option<String>,
    pub version_id: Option<String>,
    pub version_name: Option<String>,
    pub occurrences: i64,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub runtime_seconds: Option<f64>,
    pub runner: Option<String>,
    pub runner_version: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub app_version: Option<String>,
    pub summary: Option<String>,
    pub error_line: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
}

/// The (scrubbed) log excerpts of one report.
#[derive(Debug, Clone, Default, Serialize, FromRow)]
pub struct ReportLogs {
    pub game_log: Option<String>,
    pub app_log: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct GroupFilter {
    /// Include groups marked resolved.
    pub resolved: bool,
    /// Only groups that received a report after this.
    pub since: Option<OffsetDateTime>,
    pub limit: i64,
}

const GROUP_SELECT: &str = "SELECT g.id, g.kind, g.hint, g.headline, g.first_seen_at,
        g.last_seen_at, g.resolved_at,
        COUNT(r.id) AS reports,
        COALESCE(SUM(r.occurrences), 0) AS occurrences,
        COUNT(DISTINCT r.client_id) AS clients,
        COUNT(DISTINCT r.game_id) AS games
     FROM problem_groups g LEFT JOIN problem_reports r ON r.group_id = g.id";

/// Groups, most recently seen first.
pub async fn list_groups(pool: &SqlitePool, filter: &GroupFilter) -> Result<Vec<ProblemGroup>> {
    // A date no report can be older than stands in for "no lower bound".
    let since = filter
        .since
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .replace_nanosecond(0)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{GROUP_SELECT}
         WHERE (? OR g.resolved_at IS NULL) AND g.last_seen_at > ?
         GROUP BY g.id ORDER BY g.last_seen_at DESC, g.id LIMIT ?"
    )))
    .bind(filter.resolved)
    .bind(since)
    .bind(filter.limit.clamp(1, 500))
    .fetch_all(pool)
    .await?)
}

pub async fn get_group(pool: &SqlitePool, id: &str) -> Result<ProblemGroup> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{GROUP_SELECT} WHERE g.id = ? GROUP BY g.id"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// A group's reports, newest first.
pub async fn list_reports(
    pool: &SqlitePool,
    group_id: &str,
    limit: i64,
) -> Result<Vec<ProblemReport>> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.group_id, r.client_id, c.name AS client_name, u.username,
                r.game_id, g.title AS game_title, r.version_id, v.name AS version_name,
                r.occurrences, r.exit_code, r.signal, r.runtime_seconds, r.runner,
                r.runner_version, r.os, r.kernel, r.app_version, r.summary, r.error_line,
                r.occurred_at, r.received_at
         FROM problem_reports r
         LEFT JOIN clients c ON c.id = r.client_id
         LEFT JOIN users u ON u.id = r.user_id
         LEFT JOIN games g ON g.id = r.game_id
         LEFT JOIN game_versions v ON v.id = r.version_id
         WHERE r.group_id = ?
         ORDER BY r.received_at DESC, r.id LIMIT ?",
    )
    .bind(group_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?)
}

pub async fn report_logs(pool: &SqlitePool, group_id: &str, report_id: &str) -> Result<ReportLogs> {
    sqlx::query_as("SELECT game_log, app_log FROM problem_reports WHERE id = ? AND group_id = ?")
        .bind(report_id)
        .bind(group_id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn set_resolved(pool: &SqlitePool, id: &str, resolved: bool) -> Result<()> {
    let done = sqlx::query("UPDATE problem_groups SET resolved_at = ? WHERE id = ?")
        .bind(resolved.then(now))
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Delete reports received more than `keep_days` ago, and groups left
/// without reports. Returns the number of reports deleted.
pub async fn prune(pool: &SqlitePool, keep_days: u32) -> Result<u64> {
    let cutoff = now() - Duration::days(i64::from(keep_days));
    let mut tx = pool.begin().await?;
    let deleted = sqlx::query("DELETE FROM problem_reports WHERE received_at < ?")
        .bind(cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query(
        "DELETE FROM problem_groups
         WHERE NOT EXISTS (SELECT 1 FROM problem_reports r WHERE r.group_id = problem_groups.id)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(deleted)
}

/// Store a report in its group (created on first sight) in one transaction.
pub(super) async fn insert(
    pool: &SqlitePool,
    user_id: &str,
    client_id: &str,
    signature: &str,
    report: &CleanReport,
) -> Result<Recorded> {
    let received = now();
    let headline = report
        .summary
        .as_deref()
        .filter(|_| report.hint.is_some())
        .or(report.error_line.as_deref())
        .or(report.summary.as_deref())
        .unwrap_or_else(|| super::kind_label(&report.kind))
        .to_string();

    // Start with a write so the transaction holds the write lock from the
    // beginning (a read first can fail with SQLITE_BUSY under load).
    let mut tx = pool.begin().await?;
    let created = sqlx::query(
        "INSERT INTO problem_groups
            (id, signature, kind, hint, headline, first_seen_at, last_seen_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(signature) DO NOTHING",
    )
    .bind(super::new_group_id())
    .bind(signature)
    .bind(&report.kind)
    .bind(&report.hint)
    .bind(&headline)
    .bind(received)
    .bind(received)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    let (group_id, resolved_at): (String, Option<OffsetDateTime>) =
        sqlx::query_as("SELECT id, resolved_at FROM problem_groups WHERE signature = ?")
            .bind(signature)
            .fetch_one(&mut *tx)
            .await?;

    let stored = sqlx::query(
        "INSERT INTO problem_reports
            (id, group_id, user_id, client_id, client_report_id, game_id, version_id,
             occurrences, exit_code, signal, runtime_seconds, runner, runner_version, os,
             kernel, app_version, summary, error_line, game_log, app_log, occurred_at,
             received_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(client_id, client_report_id) DO NOTHING",
    )
    .bind(super::new_report_id())
    .bind(&group_id)
    .bind(user_id)
    .bind(client_id)
    .bind(&report.client_report_id)
    .bind(&report.game_id)
    .bind(&report.version_id)
    .bind(report.occurrences)
    .bind(report.exit_code)
    .bind(&report.signal)
    .bind(report.runtime_seconds)
    .bind(&report.runner)
    .bind(&report.runner_version)
    .bind(&report.os)
    .bind(&report.kernel)
    .bind(&report.app_version)
    .bind(&report.summary)
    .bind(&report.error_line)
    .bind(&report.game_log)
    .bind(&report.app_log)
    .bind(report.occurred_at)
    .bind(received)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !stored {
        tx.rollback().await?;
        return Ok(Recorded::Duplicate);
    }

    // Only something that happened after the fix reopens a problem; an
    // older report that was stuck in a client's queue doesn't.
    let reopen = resolved_at.is_some_and(|at| report.occurred_at > at);
    sqlx::query(
        "UPDATE problem_groups
         SET last_seen_at = ?, resolved_at = CASE WHEN ? THEN NULL ELSE resolved_at END
         WHERE id = ?",
    )
    .bind(received)
    .bind(reopen)
    .bind(&group_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(if created {
        Recorded::NewProblem
    } else if reopen {
        Recorded::Reopened
    } else {
        Recorded::Added
    })
}
