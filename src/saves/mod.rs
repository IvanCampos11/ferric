//! Cloud saves: versioned zips of a player's save files, per game.
//!
//! The server never looks inside a snapshot beyond checking it's a zip; the
//! desktop client decides what goes in (see docs/client-api.md, "Cloud
//! saves"). Each player and game has a history of snapshots; the newest is
//! the *cloud* version clients sync against.
//!
//! Conflicts are caught with a compare-and-set: an upload names the
//! snapshot it was based on (`parent`), and is refused if the cloud has
//! moved on since. The client then asks the player which copy to keep, and
//! uploads again with `force` if they pick the local one. The check and the
//! insert are one SQL statement, so two devices can't both win.

pub mod api;
pub mod chunked;
pub mod history;
pub mod routes;

use sqlx::AssertSqlSafe;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use time::OffsetDateTime;
use tokio::io::AsyncReadExt;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::storage::{SizedReader, Stores};
use crate::util::{new_id, now, short_suffix};

/// Objects younger than this are never treated as orphans: an upload puts
/// its object in place a moment before recording it in the database.
const ORPHAN_GRACE: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Snapshot {
    pub id: String,
    #[serde(skip)]
    pub user_id: String,
    pub game_id: String,
    /// The snapshot the uploading device had synced before, if any.
    pub parent_id: Option<String>,
    /// Name of the device (paired client) that uploaded it.
    pub device_name: String,
    /// Platform of the installed game version the saves belong to.
    pub platform: String,
    pub size: i64,
    pub sha256: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Which store holds the zip.
    #[serde(skip)]
    pub storage: String,
}

const SNAPSHOT_COLUMNS: &str =
    "id, user_id, game_id, parent_id, device_name, platform, size, sha256, created_at, storage";

/// Key of a snapshot's zip inside its store.
pub fn snapshot_key(id: &str) -> String {
    format!("saves/{id}.zip")
}

/// Snapshots of one player's saves for a game, newest (the cloud version)
/// first.
pub async fn list(pool: &SqlitePool, user_id: &str, game_id: &str) -> Result<Vec<Snapshot>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots
         WHERE user_id = ? AND game_id = ? AND damaged = 0 ORDER BY seq DESC"
    )))
    .bind(user_id)
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}

/// A snapshot owned by `user_id`. Other players' snapshots don't exist as
/// far as the caller is concerned.
pub async fn get(pool: &SqlitePool, user_id: &str, id: &str) -> Result<Snapshot> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots WHERE id = ? AND user_id = ? AND damaged = 0"
    )))
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Open a snapshot's zip for downloading.
pub async fn open(stores: &Stores, snapshot: &Snapshot) -> Result<SizedReader> {
    let store = stores.get(&snapshot.storage)?;
    match store.get(&snapshot_key(&snapshot.id)).await? {
        Some(reader) => Ok(reader),
        None => {
            tracing::error!(
                snapshot = %snapshot.id,
                storage = %snapshot.storage,
                "save snapshot is recorded but missing from its store"
            );
            Err(Error::NotFound)
        }
    }
}

/// Open bytes `start..end` of a snapshot's zip (resuming a download).
pub async fn open_range(
    stores: &Stores,
    snapshot: &Snapshot,
    start: u64,
    end: u64,
) -> Result<SizedReader> {
    let store = stores.get(&snapshot.storage)?;
    match store
        .get_range(&snapshot_key(&snapshot.id), start, end)
        .await?
    {
        Some(reader) => Ok(reader),
        None => {
            tracing::error!(
                snapshot = %snapshot.id,
                storage = %snapshot.storage,
                "save snapshot is recorded but missing from its store"
            );
            Err(Error::NotFound)
        }
    }
}

pub struct NewSnapshot<'a> {
    pub user_id: &'a str,
    /// The paired client that uploaded it (`None`: restored on the web).
    pub client_id: Option<&'a str>,
    pub device_name: &'a str,
    pub game_id: &'a str,
    pub platform: Platform,
    /// The snapshot this device last synced, or None if it never synced.
    pub parent_id: Option<&'a str>,
    /// Replace the cloud version even if it isn't `parent_id` (the player
    /// chose their local saves in a conflict).
    pub force: bool,
    /// SHA-256 the client computed; the upload is refused if it differs.
    pub sha256: &'a str,
}

pub enum Stored {
    Created(Snapshot),
    /// Identical to the cloud version already; nothing was added.
    Unchanged(Snapshot),
}

/// Where an upload is written while it arrives, before it goes to a store.
pub fn temp_path(config: &Config) -> PathBuf {
    config
        .temp_dir()
        .join(format!("save-{}-{}.tmp", new_id("t"), short_suffix()))
}

/// Turn a fully received upload at `temp` into a snapshot. `temp` is
/// always consumed (moved into a store or deleted).
pub async fn store(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    temp: &Path,
    new: NewSnapshot<'_>,
) -> Result<Stored> {
    let result = store_inner(pool, config, stores, temp, new).await;
    // Gone already if it was moved into place.
    let _ = tokio::fs::remove_file(temp).await;
    result
}

async fn store_inner(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    temp: &Path,
    new: NewSnapshot<'_>,
) -> Result<Stored> {
    let received = check_received(temp, new.sha256).await?;
    if let Some(head) = head(pool, new.user_id, new.game_id)
        .await?
        .filter(|head| head.sha256 == received.sha256)
    {
        return Ok(Stored::Unchanged(head));
    }
    commit(pool, config, stores, temp, &new, &received).await
}

/// A fully received upload that passed [`check_received`].
pub struct Received {
    pub size: u64,
    pub sha256: String,
}

/// Check that the upload at `temp` is a non-empty zip whose SHA-256 is
/// `expected` (what the client said it sent).
pub async fn check_received(temp: &Path, expected: &str) -> Result<Received> {
    let (size, sha256, is_zip) = {
        let temp = temp.to_path_buf();
        tokio::task::spawn_blocking(move || hash_file(&temp))
            .await
            .map_err(|error| Error::Internal(error.to_string()))??
    };
    if size == 0 || !is_zip {
        return Err(Error::bad_request("a save snapshot must be a zip file"));
    }
    if !sha256.eq_ignore_ascii_case(expected.trim()) {
        return Err(Error::bad_request(
            "the snapshot doesn't match the SHA-256 sent with it; upload it again",
        ));
    }
    Ok(Received { size, sha256 })
}

/// The cloud version: the newest undamaged snapshot.
pub async fn head(pool: &SqlitePool, user_id: &str, game_id: &str) -> Result<Option<Snapshot>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots
         WHERE user_id = ? AND game_id = ? AND damaged = 0 ORDER BY seq DESC LIMIT 1"
    )))
    .bind(user_id)
    .bind(game_id)
    .fetch_optional(pool)
    .await?)
}

/// Refusal of an upload based on saves the cloud has moved on from.
pub fn conflict() -> Error {
    Error::Conflict(
        "the cloud has newer saves than the ones this device started from; \
         ask the player which to keep"
            .into(),
    )
}

/// Would an upload of `sha256` on top of `parent_id` be refused as a
/// conflict right now? (The insert in [`commit`] decides for good.)
pub fn conflicts(
    head: Option<&Snapshot>,
    parent_id: Option<&str>,
    force: bool,
    sha256: &str,
) -> bool {
    match head {
        _ if force => false,
        Some(head) if head.sha256.eq_ignore_ascii_case(sha256) => false,
        Some(head) => parent_id != Some(head.id.as_str()),
        None => parent_id.is_some(),
    }
}

/// Turn a checked upload at `temp` into a snapshot: quota, the object into
/// the saves store, then the record (only if the cloud version is still the
/// one the client started from, unless forced), then pruning. `temp` may be
/// moved into the store; callers delete it afterwards if it's still there.
pub async fn commit(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    temp: &Path,
    new: &NewSnapshot<'_>,
    received: &Received,
) -> Result<Stored> {
    let (size, sha256) = (received.size, &received.sha256);
    check_quota(pool, config, new.user_id, new.game_id, size).await?;

    // The object goes in first (durably), then the record. A crash in
    // between leaves an orphan object, which the sweep removes later.
    let id = new_id("save");
    let store = stores.saves();
    store.ensure_room(size, config.server.min_free_mib)?;
    let key = snapshot_key(&id);
    store.put_file(&key, temp).await?;

    // Insert only if the cloud version is still the one the client started
    // from (`IS` also matches NULL = "no snapshot yet").
    let inserted = sqlx::query_as::<_, Snapshot>(AssertSqlSafe(format!(
        "INSERT INTO save_snapshots
             (id, user_id, game_id, parent_id, client_id, device_name, platform, size,
              sha256, created_at, storage)
         SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
         WHERE ? OR (SELECT id FROM save_snapshots WHERE user_id = ? AND game_id = ?
                     AND damaged = 0 ORDER BY seq DESC LIMIT 1) IS ?
         RETURNING {SNAPSHOT_COLUMNS}"
    )))
    .bind(&id)
    .bind(new.user_id)
    .bind(new.game_id)
    .bind(new.parent_id)
    .bind(new.client_id)
    .bind(new.device_name)
    .bind(new.platform.as_str())
    .bind(size as i64)
    .bind(sha256)
    .bind(now())
    .bind(store.id())
    .bind(new.force)
    .bind(new.user_id)
    .bind(new.game_id)
    .bind(new.parent_id)
    .fetch_optional(pool)
    .await;

    let snapshot = match inserted {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            store.delete(&key).await?;
            return Err(conflict());
        }
        Err(error) => {
            let _ = store.delete(&key).await;
            return Err(match &error {
                sqlx::Error::Database(db) if db.is_foreign_key_violation() => Error::NotFound,
                _ => error.into(),
            });
        }
    };

    prune(pool, config, stores, new.user_id, new.game_id).await?;
    Ok(Stored::Created(snapshot))
}

/// Cloud save data a player keeps, over all games.
pub async fn usage(pool: &SqlitePool, user_id: &str) -> Result<u64> {
    let bytes: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(size), 0) FROM save_snapshots WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    Ok(bytes.max(0) as u64)
}

/// Refuse a snapshot that would take the player over `saves.quota_mib`,
/// counting the oldest snapshot it would push out of the history.
pub async fn check_quota(
    pool: &SqlitePool,
    config: &Config,
    user_id: &str,
    game_id: &str,
    size: u64,
) -> Result<()> {
    if config.saves.quota_mib == 0 {
        return Ok(());
    }
    let quota = config.saves.quota_mib.saturating_mul(1024 * 1024);
    let (count, oldest): (i64, Option<i64>) = sqlx::query_as(
        "SELECT COUNT(*), (SELECT size FROM save_snapshots WHERE user_id = ?1 AND game_id = ?2
                           ORDER BY seq LIMIT 1)
         FROM save_snapshots WHERE user_id = ?1 AND game_id = ?2",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_one(pool)
    .await?;
    let freed = if count >= i64::from(config.saves.keep) {
        oldest.unwrap_or(0).max(0) as u64
    } else {
        0
    };
    let after = usage(pool, user_id).await?.saturating_sub(freed) + size;
    if after > quota {
        return Err(Error::InsufficientStorage(format!(
            "this would take you over your cloud save quota ({} MiB); \
             delete cloud saves for games you no longer play on the game's page",
            config.saves.quota_mib
        )));
    }
    Ok(())
}

/// `(size, sha256 hex, looks like a zip)`.
fn hash_file(path: &Path) -> std::io::Result<(u64, String, bool)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut size = 0u64;
    let mut head = Vec::with_capacity(4);
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if head.len() < 4 {
            let take = (4 - head.len()).min(read);
            head.extend_from_slice(&buffer[..take]);
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    // Local file header, or the end record of an empty archive.
    let is_zip = head == b"PK\x03\x04" || head == b"PK\x05\x06";
    Ok((size, hex::encode(hasher.finalize()), is_zip))
}

/// Keep only the newest `saves.keep` snapshots for a player and game.
async fn prune(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    user_id: &str,
    game_id: &str,
) -> Result<()> {
    let removed: Vec<(String, String)> = sqlx::query_as(
        "DELETE FROM save_snapshots
         WHERE user_id = ?1 AND game_id = ?2 AND seq NOT IN (
             SELECT seq FROM save_snapshots WHERE user_id = ?1 AND game_id = ?2
             ORDER BY seq DESC LIMIT ?3)
         RETURNING id, storage",
    )
    .bind(user_id)
    .bind(game_id)
    .bind(i64::from(config.saves.keep))
    .fetch_all(pool)
    .await?;
    remove_objects(stores, &removed).await;
    Ok(())
}

/// Delete every snapshot a player has for a game.
pub async fn delete_all(
    pool: &SqlitePool,
    stores: &Stores,
    user_id: &str,
    game_id: &str,
) -> Result<usize> {
    let removed: Vec<(String, String)> = sqlx::query_as(
        "DELETE FROM save_snapshots WHERE user_id = ? AND game_id = ? RETURNING id, storage",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_all(pool)
    .await?;
    remove_objects(stores, &removed).await;
    Ok(removed.len())
}

/// Best effort: anything left behind is caught by the sweep.
async fn remove_objects(stores: &Stores, removed: &[(String, String)]) {
    for (id, storage) in removed {
        let result = match stores.get(storage) {
            Ok(store) => store.delete(&snapshot_key(id)).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%id, %error, "couldn't delete save snapshot");
        }
    }
}

/// Delete snapshot objects no record refers to (their game or player was
/// deleted, or an upload crashed half-way) in every store, and stale
/// temporary files. Objects younger than an hour are left alone, so an
/// upload that is just being recorded is never mistaken for an orphan.
pub async fn sweep(pool: &SqlitePool, config: &Config, stores: &Stores) -> Result<()> {
    let live: HashSet<(String, String)> =
        sqlx::query_as::<_, (String, String)>("SELECT storage, id FROM save_snapshots")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let cutoff = now() - ORPHAN_GRACE;
    for store in stores.all() {
        let objects = match store.list("saves/").await {
            Ok(objects) => objects,
            Err(error) => {
                tracing::warn!(%error, "couldn't list saves for cleanup");
                continue;
            }
        };
        for object in objects {
            let Some(id) = object
                .key
                .strip_prefix("saves/")
                .and_then(|name| name.strip_suffix(".zip"))
            else {
                continue;
            };
            let recorded = live.contains(&(store.id().to_string(), id.to_string()));
            if !recorded && object.modified < cutoff {
                tracing::info!(storage = %store.id(), %id, "removing orphaned save snapshot");
                store.delete(&object.key).await?;
            }
        }
        store
            .remove_stale_temp_files(Duration::from_secs(24 * 3600))
            .await?;
    }
    remove_stale_files(&config.temp_dir(), Duration::from_secs(24 * 3600)).await;
    Ok(())
}

/// Delete files in `dir` (not recursive) older than `age`.
pub async fn remove_stale_files(dir: &Path, age: Duration) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - age;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let old = entry
            .metadata()
            .await
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff);
        if old {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Outcome of [`migrate`].
#[derive(Debug, Default)]
pub struct Migrated {
    pub moved: usize,
    pub failed: usize,
}

/// Move every snapshot that isn't in the configured `[saves] storage` into
/// it, checking the original's SHA-256 and reading the copy back from the
/// target before switching the record over and deleting the original.
pub async fn migrate(pool: &SqlitePool, config: &Config, stores: &Stores) -> Result<Migrated> {
    let target = stores.saves();
    let pending: Vec<Snapshot> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots WHERE storage <> ? ORDER BY seq"
    )))
    .bind(target.id())
    .fetch_all(pool)
    .await?;

    let mut report = Migrated::default();
    for snapshot in pending {
        match move_snapshot(pool, config, stores, &snapshot).await {
            Ok(()) => report.moved += 1,
            Err(error) => {
                report.failed += 1;
                tracing::error!(snapshot = %snapshot.id, %error, "couldn't move save snapshot");
            }
        }
    }
    Ok(report)
}

async fn move_snapshot(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    snapshot: &Snapshot,
) -> Result<()> {
    let source = stores.get(&snapshot.storage)?;
    let target = stores.saves();
    let key = snapshot_key(&snapshot.id);
    let mut reader = source
        .get(&key)
        .await?
        .ok_or_else(|| Error::Internal(format!("{key} is missing from {}", source.id())))?;

    // Through a temp file, checking the hash on the way.
    tokio::fs::create_dir_all(config.temp_dir()).await?;
    let temp = temp_path(config);
    let result = async {
        let mut file = tokio::fs::File::create(&temp).await?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let read = reader.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            tokio::io::AsyncWriteExt::write_all(&mut file, &buffer[..read]).await?;
        }
        drop(file);
        if hex::encode(hasher.finalize()) != snapshot.sha256 {
            return Err(Error::Internal(format!(
                "{key} in {} doesn't match its recorded SHA-256; left where it is",
                source.id()
            )));
        }
        target.put_file(&key, &temp).await?;
        crate::storage::verify_copy(&target, &key, &snapshot.sha256).await
    }
    .await;
    let _ = tokio::fs::remove_file(&temp).await;
    result?;

    sqlx::query("UPDATE save_snapshots SET storage = ? WHERE id = ?")
        .bind(target.id())
        .bind(&snapshot.id)
        .execute(pool)
        .await?;
    source.delete(&key).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_recognises_zips() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        std::fs::write(&zip, b"PK\x03\x04rest of the archive").unwrap();
        let (size, sha, is_zip) = hash_file(&zip).unwrap();
        assert_eq!(size, 23);
        assert_eq!(
            sha,
            hex::encode(Sha256::digest(b"PK\x03\x04rest of the archive"))
        );
        assert!(is_zip);

        let empty_zip = dir.path().join("e.zip");
        std::fs::write(
            &empty_zip,
            b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        )
        .unwrap();
        assert!(hash_file(&empty_zip).unwrap().2);

        let text = dir.path().join("t.txt");
        std::fs::write(&text, b"not a zip").unwrap();
        assert!(!hash_file(&text).unwrap().2);
    }
}
