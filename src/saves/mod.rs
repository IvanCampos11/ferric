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
pub mod routes;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use time::OffsetDateTime;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::util::{new_id, now, short_suffix};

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
}

const SNAPSHOT_COLUMNS: &str =
    "id, user_id, game_id, parent_id, device_name, platform, size, sha256, created_at";

pub fn snapshot_path(config: &Config, id: &str) -> PathBuf {
    config.saves_dir().join(format!("{id}.zip"))
}

/// Snapshots of one player's saves for a game, newest (the cloud version)
/// first.
pub async fn list(pool: &SqlitePool, user_id: &str, game_id: &str) -> Result<Vec<Snapshot>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots
         WHERE user_id = ? AND game_id = ? ORDER BY seq DESC"
    ))
    .bind(user_id)
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}

/// A snapshot owned by `user_id`. Other players' snapshots don't exist as
/// far as the caller is concerned.
pub async fn get(pool: &SqlitePool, user_id: &str, id: &str) -> Result<Snapshot> {
    sqlx::query_as(&format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots WHERE id = ? AND user_id = ?"
    ))
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub struct NewSnapshot<'a> {
    pub user_id: &'a str,
    pub client_id: &'a str,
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

/// Where an upload is written while it arrives. Same folder as the
/// snapshots, so moving it into place is a rename.
pub fn temp_path(config: &Config) -> PathBuf {
    config
        .saves_dir()
        .join(format!(".upload-{}-{}.tmp", new_id("t"), short_suffix()))
}

/// Turn a fully received upload at `temp` into a snapshot. `temp` is
/// always consumed (moved into place or deleted).
pub async fn store(
    pool: &SqlitePool,
    config: &Config,
    temp: &Path,
    new: NewSnapshot<'_>,
) -> Result<Stored> {
    let result = store_inner(pool, config, temp, new).await;
    // Gone already if it was moved into place.
    let _ = tokio::fs::remove_file(temp).await;
    result
}

async fn store_inner(
    pool: &SqlitePool,
    config: &Config,
    temp: &Path,
    new: NewSnapshot<'_>,
) -> Result<Stored> {
    let (size, sha256, is_zip) = {
        let temp = temp.to_path_buf();
        tokio::task::spawn_blocking(move || hash_file(&temp))
            .await
            .map_err(|error| Error::Internal(error.to_string()))??
    };
    if size == 0 || !is_zip {
        return Err(Error::bad_request("a save snapshot must be a zip file"));
    }
    if !sha256.eq_ignore_ascii_case(new.sha256.trim()) {
        return Err(Error::bad_request(
            "the snapshot doesn't match X-Ferric-Save-Sha256; upload it again",
        ));
    }

    let history = list(pool, new.user_id, new.game_id).await?;
    if let Some(head) = history.first() {
        if head.sha256 == sha256 {
            return Ok(Stored::Unchanged(head.clone()));
        }
    }

    let id = new_id("save");
    let path = snapshot_path(config, &id);
    tokio::fs::rename(temp, &path).await?;

    // Insert only if the cloud version is still the one the client started
    // from (`IS` also matches NULL = "no snapshot yet").
    let inserted: Option<Snapshot> = sqlx::query_as(&format!(
        "INSERT INTO save_snapshots
             (id, user_id, game_id, parent_id, client_id, device_name, platform, size,
              sha256, created_at)
         SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
         WHERE ? OR (SELECT id FROM save_snapshots WHERE user_id = ? AND game_id = ?
                     ORDER BY seq DESC LIMIT 1) IS ?
         RETURNING {SNAPSHOT_COLUMNS}"
    ))
    .bind(&id)
    .bind(new.user_id)
    .bind(new.game_id)
    .bind(new.parent_id)
    .bind(new.client_id)
    .bind(new.device_name)
    .bind(new.platform.as_str())
    .bind(size as i64)
    .bind(&sha256)
    .bind(now())
    .bind(new.force)
    .bind(new.user_id)
    .bind(new.game_id)
    .bind(new.parent_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| match &error {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => Error::NotFound,
        _ => error.into(),
    })
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })?;

    let Some(snapshot) = inserted else {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(Error::Conflict(
            "the cloud has newer saves than the ones this device started from; \
             ask the player which to keep"
                .into(),
        ));
    };

    prune(pool, config, new.user_id, new.game_id).await?;
    Ok(Stored::Created(snapshot))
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
async fn prune(pool: &SqlitePool, config: &Config, user_id: &str, game_id: &str) -> Result<()> {
    let removed: Vec<String> = sqlx::query_scalar(
        "DELETE FROM save_snapshots
         WHERE user_id = ?1 AND game_id = ?2 AND seq NOT IN (
             SELECT seq FROM save_snapshots WHERE user_id = ?1 AND game_id = ?2
             ORDER BY seq DESC LIMIT ?3)
         RETURNING id",
    )
    .bind(user_id)
    .bind(game_id)
    .bind(i64::from(config.saves.keep))
    .fetch_all(pool)
    .await?;
    remove_files(config, &removed).await;
    Ok(())
}

/// Delete every snapshot a player has for a game.
pub async fn delete_all(
    pool: &SqlitePool,
    config: &Config,
    user_id: &str,
    game_id: &str,
) -> Result<usize> {
    let removed: Vec<String> = sqlx::query_scalar(
        "DELETE FROM save_snapshots WHERE user_id = ? AND game_id = ? RETURNING id",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_all(pool)
    .await?;
    remove_files(config, &removed).await;
    Ok(removed.len())
}

async fn remove_files(config: &Config, ids: &[String]) {
    for id in ids {
        if let Err(error) = tokio::fs::remove_file(snapshot_path(config, id)).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%id, %error, "couldn't delete save snapshot file");
            }
        }
    }
}

/// Delete snapshot files no row refers to (their game or player was
/// deleted) and uploads abandoned mid-transfer.
pub async fn sweep(pool: &SqlitePool, config: &Config) -> Result<()> {
    let live: HashSet<String> = sqlx::query_scalar("SELECT id FROM save_snapshots")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let Ok(mut entries) = tokio::fs::read_dir(config.saves_dir()).await else {
        return Ok(());
    };
    let stale_temp = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600);
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let orphan = match name.strip_suffix(".zip") {
            Some(id) => !live.contains(id),
            None if name.starts_with(".upload-") => entry
                .metadata()
                .await
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified < stale_temp),
            None => false,
        };
        if orphan {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
    Ok(())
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
