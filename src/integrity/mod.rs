//! Integrity checks: is everything Ferric stores still intact?
//!
//! * Game versions served from folders are re-hashed against their index.
//! * Data in local stores (game chunks and packs, cloud saves, artwork) is
//!   re-hashed; every object is named by, or recorded with, its SHA-256.
//! * Buckets are checked for missing objects, from a listing: S3 providers
//!   checksum their own data, and downloading everything would cost egress.
//!   A small random sample (`integrity.sample_percent`, at most
//!   `integrity.sample_max_mib` per run) is also downloaded and re-hashed.
//!
//! Reading is throttled (`integrity.max_mib_per_second`) so the check never
//! hogs the disk. What's found replaces the previous results:
//! * a damaged version is hidden from players (with a clear message) until
//!   it's re-indexed, re-uploaded or found fine again;
//! * a damaged cloud save drops out, so the cloud version falls back to the
//!   newest good snapshot;
//! * a damaged or missing game chunk is forgotten, so re-indexing the
//!   version (or uploading the game again) restores it.

mod artwork;
mod folders;
mod sample;
mod stores;
mod throttle;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use time::OffsetDateTime;

use crate::error::{Error, Result};
use crate::state::AppState;
use crate::util::now;

use sample::Sampler;
use throttle::Throttle;

const LAST_REPORT: &str = "integrity.last_report";

/// Summary of one run, kept for the admin page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub finished_at: OffsetDateTime,
    pub versions: usize,
    pub blobs: usize,
    pub snapshots: usize,
    pub artwork: usize,
    pub bytes_read: u64,
    pub problems: usize,
    /// Bucket objects downloaded and re-hashed (a random sample).
    #[serde(default)]
    pub sampled: usize,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            started_at: OffsetDateTime::UNIX_EPOCH,
            finished_at: OffsetDateTime::UNIX_EPOCH,
            versions: 0,
            blobs: 0,
            snapshots: 0,
            artwork: 0,
            bytes_read: 0,
            problems: 0,
            sampled: 0,
        }
    }
}

/// Something found broken.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Issue {
    pub kind: String,
    pub target: String,
    pub title: String,
    pub detail: String,
    #[serde(with = "time::serde::rfc3339")]
    pub found_at: OffsetDateTime,
}

pub async fn issues(pool: &SqlitePool) -> Result<Vec<Issue>> {
    Ok(sqlx::query_as(
        "SELECT kind, target, title, detail, found_at FROM integrity_issues ORDER BY kind, title",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn last_report(pool: &SqlitePool) -> Result<Option<Report>> {
    let json: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(LAST_REPORT)
        .fetch_optional(pool)
        .await?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

/// Only one check at a time (schedule and "Check now").
pub fn is_running(state: &AppState) -> bool {
    state.integrity_lock.try_lock().is_err()
}

struct Run<'a> {
    state: &'a AppState,
    throttle: Throttle,
    sampler: Sampler,
    report: Report,
    issues: Vec<Issue>,
    checked_versions: HashSet<String>,
    damaged_versions: HashSet<String>,
    checked_snapshots: HashSet<String>,
    damaged_snapshots: HashSet<String>,
}

impl Run<'_> {
    fn issue(&mut self, kind: &str, target: &str, title: String, detail: String) {
        self.issues.push(Issue {
            kind: kind.into(),
            target: target.into(),
            title,
            detail,
            found_at: now(),
        });
    }
}

/// Check everything. `None` if a check is already running.
pub async fn run(state: &AppState) -> Result<Option<Report>> {
    let Ok(_running) = state.integrity_lock.try_lock() else {
        return Ok(None);
    };
    run_locked(state).await.map(Some)
}

/// Start a check in the background; false if one is already running.
pub fn start(state: &AppState) -> bool {
    let Ok(running) = state.integrity_lock.clone().try_lock_owned() else {
        return false;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let _running = running;
        if let Err(error) = run_locked(&state).await {
            tracing::error!(%error, "integrity check failed");
        }
    });
    true
}

/// The check itself; the caller holds `integrity_lock`.
async fn run_locked(state: &AppState) -> Result<Report> {
    let mut run = Run {
        state,
        throttle: Throttle::new(state.config.integrity.max_mib_per_second),
        sampler: Sampler::new(&state.config.integrity),
        report: Report {
            started_at: now(),
            ..Default::default()
        },
        issues: Vec::new(),
        checked_versions: HashSet::new(),
        damaged_versions: HashSet::new(),
        checked_snapshots: HashSet::new(),
        damaged_snapshots: HashSet::new(),
    };
    tracing::info!("integrity check started");

    folders::check_folder_versions(&mut run).await?;
    for store in state.stores.all() {
        if store.problem().is_some() {
            continue; // reported on the Storage page already
        }
        if let Err(error) = stores::check_store(&mut run, &store).await {
            run.issue(
                "store",
                store.id(),
                format!("Storage {}", store.id()),
                format!("couldn't be checked: {error}"),
            );
        }
    }
    artwork::check_artwork(&mut run).await?;
    stores::still_damaged(&mut run).await?;

    run.report.bytes_read = run.throttle.bytes;
    run.report.problems = run.issues.len();
    run.report.finished_at = now();
    save(&run).await?;
    tracing::info!(
        problems = run.report.problems,
        bytes = run.report.bytes_read,
        sampled = run.report.sampled,
        "integrity check finished"
    );
    if run.report.problems > 0 {
        state.notify.integrity_problems(run.report.problems);
    }
    Ok(run.report)
}

/// Store the results and update what's hidden from players.
async fn save(run: &Run<'_>) -> Result<()> {
    let pool = &run.state.pool;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM integrity_issues")
        .execute(&mut *tx)
        .await?;
    for issue in &run.issues {
        sqlx::query(
            "INSERT OR REPLACE INTO integrity_issues (kind, target, title, detail, found_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&issue.kind)
        .bind(&issue.target)
        .bind(&issue.title)
        .bind(&issue.detail)
        .bind(issue.found_at)
        .execute(&mut *tx)
        .await?;
    }
    for id in &run.checked_versions {
        sqlx::query("UPDATE game_versions SET damaged = ? WHERE id = ?")
            .bind(run.damaged_versions.contains(id))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    for id in &run.checked_snapshots {
        sqlx::query("UPDATE save_snapshots SET damaged = ? WHERE id = ?")
            .bind(run.damaged_snapshots.contains(id))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let report =
        serde_json::to_string(&run.report).map_err(|error| Error::Internal(error.to_string()))?;
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(LAST_REPORT)
    .bind(report)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// When the last check finished, if ever.
pub async fn last_finished(pool: &SqlitePool) -> Result<Option<OffsetDateTime>> {
    Ok(last_report(pool).await?.map(|report| report.finished_at))
}
