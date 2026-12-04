//! Integrity checks: is everything Ferric stores still intact?
//!
//! * Game versions served from folders are re-hashed against their index.
//! * Data in local stores (game chunks and packs, cloud saves, artwork) is
//!   re-hashed; every object is named by, or recorded with, its SHA-256.
//! * Buckets are only checked for missing objects, from a listing: S3
//!   providers checksum their own data, and downloading everything would
//!   cost egress.
//!
//! Reading is throttled (`integrity.max_mib_per_second`) so the check never
//! hogs the disk. What's found replaces the previous results:
//! * a damaged version is hidden from players (with a clear message) until
//!   it's re-indexed, re-uploaded or found fine again;
//! * a damaged cloud save drops out, so the cloud version falls back to the
//!   newest good snapshot;
//! * a damaged or missing game chunk is forgotten, so re-indexing the
//!   version (or uploading the game again) restores it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use time::OffsetDateTime;
use tokio::io::AsyncReadExt;

use crate::error::{Error, Result};
use crate::library::content::blob_key;
use crate::library::manifest::{self, ManifestFile};
use crate::state::AppState;
use crate::storage::{SizedReader, Store};
use crate::util::now;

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

/// Reads at most `max_per_second` bytes per second, on average.
struct Throttle {
    max_per_second: u64,
    started: Instant,
    bytes: u64,
}

impl Throttle {
    fn new(max_mib_per_second: u64) -> Self {
        Self {
            max_per_second: max_mib_per_second.saturating_mul(1024 * 1024),
            started: Instant::now(),
            bytes: 0,
        }
    }

    async fn consumed(&mut self, bytes: u64) {
        self.bytes += bytes;
        if self.max_per_second == 0 {
            return;
        }
        let due = Duration::from_secs_f64(self.bytes as f64 / self.max_per_second as f64);
        if let Some(wait) = due.checked_sub(self.started.elapsed()) {
            tokio::time::sleep(wait).await;
        }
    }
}

struct Run<'a> {
    state: &'a AppState,
    throttle: Throttle,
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

    check_folder_versions(&mut run).await?;
    for store in state.stores.all() {
        if store.problem().is_some() {
            continue; // reported on the Storage page already
        }
        if let Err(error) = check_store(&mut run, &store).await {
            run.issue(
                "store",
                store.id(),
                format!("Storage {}", store.id()),
                format!("couldn't be checked: {error}"),
            );
        }
    }
    check_artwork(&mut run).await?;
    still_damaged(&mut run).await?;

    run.report.bytes_read = run.throttle.bytes;
    run.report.problems = run.issues.len();
    run.report.finished_at = now();
    save(&run).await?;
    tracing::info!(
        problems = run.report.problems,
        bytes = run.report.bytes_read,
        "integrity check finished"
    );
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

/// SHA-256 of a stream, throttled.
async fn hash_reader(reader: &mut SizedReader, throttle: &mut Throttle) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        throttle.consumed(read as u64).await;
    }
    Ok(hex::encode(hasher.finalize()))
}

// ------------------------------------------------------ folder versions

async fn check_folder_versions(run: &mut Run<'_>) -> Result<()> {
    let versions: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT v.id, v.name, g.id, g.title FROM game_versions v JOIN games g ON g.id = v.game_id
         WHERE v.manifest_status = 'ready' AND v.reindexing = 0 AND v.content_store IS NULL",
    )
    .fetch_all(&run.state.pool)
    .await?;
    for (version_id, name, game_id, title) in versions {
        let Ok((_, manifest)) =
            crate::library::load_manifest_with_build(&run.state.pool, &version_id).await
        else {
            continue; // deleted or re-indexed meanwhile
        };
        let game = crate::library::get_game(&run.state.pool, &game_id).await?;
        let root = crate::library::version_dir(&run.state.config, &game, &name)?;
        run.checked_versions.insert(version_id.clone());
        run.report.versions += 1;
        for file in &manifest.files {
            if let Some(problem) = check_file(run, &root, file, manifest.chunk_size).await {
                run.damaged_versions.insert(version_id.clone());
                run.issue(
                    "version",
                    &version_id,
                    format!("{title} {name}"),
                    format!(
                        "{}: {problem}. Hidden from players until it's re-indexed (if the files \
                         were changed on purpose) or the files are restored.",
                        file.path
                    ),
                );
                break;
            }
        }
    }
    Ok(())
}

/// What's wrong with one file of a folder version, if anything.
async fn check_file(
    run: &mut Run<'_>,
    root: &std::path::Path,
    file: &ManifestFile,
    chunk_size: u64,
) -> Option<String> {
    let path = manifest::resolve(root, &file.path)?;
    let metadata = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return Some("missing".into()),
    };
    if metadata.len() != file.size {
        return Some(format!(
            "size changed ({} bytes, indexed as {})",
            metadata.len(),
            file.size
        ));
    }
    if let Some(packed) = &file.pack {
        let reader = tokio::fs::File::open(&path).await.ok()?;
        let mut reader = SizedReader::new(reader, file.size);
        let hash = hash_reader(&mut reader, &mut run.throttle).await.ok()?;
        return (hash != packed.sha256).then(|| "contents changed or damaged".into());
    }
    for (index, expected) in file.chunks.iter().enumerate() {
        let (offset, length) = file.chunk_range(chunk_size, index)?;
        let mut handle = tokio::fs::File::open(&path).await.ok()?;
        tokio::io::AsyncSeekExt::seek(&mut handle, std::io::SeekFrom::Start(offset))
            .await
            .ok()?;
        let mut reader = SizedReader::new(handle.take(length), length);
        let hash = hash_reader(&mut reader, &mut run.throttle).await.ok()?;
        if &hash != expected {
            return Some(format!("chunk {index} changed or damaged"));
        }
    }
    None
}

// --------------------------------------------------------------- stores

async fn check_store(run: &mut Run<'_>, store: &Store) -> Result<()> {
    let pool = run.state.pool.clone();
    // On buckets, only what's missing (from a listing).
    let listed: Option<HashSet<String>> = if store.is_local() {
        None
    } else {
        let mut keys: HashSet<String> = store
            .list("blobs/")
            .await?
            .into_iter()
            .map(|object| object.key)
            .collect();
        keys.extend(
            store
                .list("saves/")
                .await?
                .into_iter()
                .map(|object| object.key),
        );
        Some(keys)
    };

    // Game chunks and packs.
    let blobs: Vec<String> = sqlx::query_scalar("SELECT hash FROM blobs WHERE store = ?")
        .bind(store.id())
        .fetch_all(&pool)
        .await?;
    for hash in blobs {
        let key = blob_key(&hash);
        let problem = match &listed {
            Some(keys) => (!keys.contains(&key)).then(|| "missing from the bucket".to_string()),
            None => match store.get(&key).await? {
                None => Some("missing".into()),
                Some(mut reader) => {
                    let actual = hash_reader(&mut reader, &mut run.throttle).await?;
                    (actual != hash).then(|| "damaged (doesn't match its SHA-256)".into())
                }
            },
        };
        run.report.blobs += 1;
        if let Some(problem) = problem {
            blob_damaged(run, store, &hash, &problem).await?;
        }
    }

    // Cloud saves.
    let snapshots: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT s.id, s.sha256, COALESCE(u.username, 'a deleted user'), COALESCE(g.title, '?')
         FROM save_snapshots s
         LEFT JOIN users u ON u.id = s.user_id
         LEFT JOIN games g ON g.id = s.game_id
         WHERE s.storage = ?",
    )
    .bind(store.id())
    .fetch_all(&pool)
    .await?;
    for (id, sha256, username, title) in snapshots {
        let key = crate::saves::snapshot_key(&id);
        let problem = match &listed {
            Some(keys) => (!keys.contains(&key)).then(|| "missing from the bucket".to_string()),
            None => match store.get(&key).await? {
                None => Some("missing".into()),
                Some(mut reader) => {
                    let actual = hash_reader(&mut reader, &mut run.throttle).await?;
                    (actual != sha256).then(|| "damaged (doesn't match its SHA-256)".into())
                }
            },
        };
        run.report.snapshots += 1;
        run.checked_snapshots.insert(id.clone());
        if let Some(problem) = problem {
            run.damaged_snapshots.insert(id.clone());
            run.issue(
                "snapshot",
                &id,
                format!("{username}'s cloud save for {title}"),
                format!(
                    "{problem} in storage {}. Skipped: the cloud version falls back to the \
                     newest good snapshot.",
                    store.id()
                ),
            );
        }
    }
    Ok(())
}

/// A game chunk or pack is gone or wrong: hide the versions that need it,
/// and forget it so re-indexing or a new upload stores it again.
async fn blob_damaged(run: &mut Run<'_>, store: &Store, hash: &str, problem: &str) -> Result<()> {
    let pool = run.state.pool.clone();
    let versions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT v.id, g.title, v.name FROM version_blobs vb
         JOIN game_versions v ON v.id = vb.version_id
         JOIN games g ON g.id = v.game_id
         WHERE vb.hash = ? AND v.content_store = ?",
    )
    .bind(hash)
    .bind(store.id())
    .fetch_all(&pool)
    .await?;
    sqlx::query("DELETE FROM blobs WHERE store = ? AND hash = ?")
        .bind(store.id())
        .bind(hash)
        .execute(&pool)
        .await?;
    if store.is_local() {
        store.delete(&blob_key(hash)).await?;
    }
    run.issue(
        "blob",
        &format!("{}/{hash}", store.id()),
        format!("Game data in storage {}", store.id()),
        format!("{} is {problem}", &hash[..12.min(hash.len())]),
    );
    for (id, title, name) in versions {
        run.checked_versions.insert(id.clone());
        run.damaged_versions.insert(id.clone());
        run.issue(
            "version",
            &id,
            format!("{title} {name}"),
            format!(
                "part of its files is {problem} in storage {}. Hidden from players until it's \
                 re-indexed from its folder or the game is uploaded again.",
                store.id()
            ),
        );
    }
    Ok(())
}

/// Versions flagged by an earlier run whose missing game data was forgotten
/// then: still hidden until they're re-indexed or uploaded again.
async fn still_damaged(run: &mut Run<'_>) -> Result<()> {
    let versions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT v.id, g.title, v.name FROM game_versions v JOIN games g ON g.id = v.game_id
         WHERE v.damaged = 1",
    )
    .fetch_all(&run.state.pool)
    .await?;
    for (id, title, name) in versions {
        if run.checked_versions.contains(&id) {
            continue;
        }
        run.issue(
            "version",
            &id,
            format!("{title} {name}"),
            "part of its files was found damaged or missing by an earlier check. Hidden from \
             players until it's re-indexed from its folder or the game is uploaded again."
                .into(),
        );
    }
    Ok(())
}

// -------------------------------------------------------------- artwork

async fn check_artwork(run: &mut Run<'_>) -> Result<()> {
    let names: Vec<(String, String)> = sqlx::query_as(
        "SELECT cover_image, title FROM games WHERE cover_image IS NOT NULL
         UNION ALL SELECT banner_image, title FROM games WHERE banner_image IS NOT NULL",
    )
    .fetch_all(&run.state.pool)
    .await?;
    let mut by_name: HashMap<String, String> = HashMap::new();
    for (name, title) in names {
        by_name.entry(name).or_insert(title);
    }
    for (name, title) in by_name {
        if !crate::assets::is_valid_name(&name) {
            continue;
        }
        run.report.artwork += 1;
        let expected = name.split('.').next().unwrap_or_default().to_string();
        let mut problem = Some("missing from every store".to_string());
        for store in run.state.stores.artwork_search_order() {
            if store.problem().is_some() {
                continue;
            }
            let key = format!("assets/{name}");
            if store.is_local() {
                if let Some(mut reader) = store.get(&key).await? {
                    let actual = hash_reader(&mut reader, &mut run.throttle).await?;
                    problem = (actual != expected).then(|| "damaged".to_string());
                    break;
                }
            } else if store.exists(&key).await? {
                problem = None;
                break;
            }
        }
        if let Some(problem) = problem {
            run.issue(
                "artwork",
                &name,
                format!("Artwork of {title}"),
                format!("{problem}; upload it again on the game's Artwork tab"),
            );
        }
    }
    Ok(())
}

/// When the last check finished, if ever.
pub async fn last_finished(pool: &SqlitePool) -> Result<Option<OffsetDateTime>> {
    Ok(last_report(pool).await?.map(|report| report.finished_at))
}
