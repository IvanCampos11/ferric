//! Deleting cloud save snapshots, and removing their files later.
//!
//! Deleting a snapshot only removes its record. A trigger
//! (`save_snapshots_remember_deleted`) notes the file in
//! `deleted_save_objects`, also when the record goes with its game or
//! player, and the hourly cleanup removes the file
//! [`KEEP_DELETED_DAYS`] later. Until then, restoring a database backup
//! brings the snapshot back complete.

use std::time::Duration;

use sqlx::SqlitePool;

use super::{remove_stale_files, snapshot_key};
use crate::config::Config;
use crate::error::Result;
use crate::storage::Stores;

/// Days the file of a deleted snapshot is kept before the cleanup removes
/// it: restoring a database backup from within this window finds it again.
pub const KEEP_DELETED_DAYS: u32 = 30;

/// Delete every snapshot a player has for a game. Their files stay for
/// [`KEEP_DELETED_DAYS`] (see [`sweep`]).
pub async fn delete_all(pool: &SqlitePool, user_id: &str, game_id: &str) -> Result<usize> {
    let removed: Vec<(String, String)> = sqlx::query_as(
        "DELETE FROM save_snapshots WHERE user_id = ? AND game_id = ? RETURNING id, storage",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_all(pool)
    .await?;
    log_deleted(&removed);
    Ok(removed.len())
}

pub(super) fn log_deleted(removed: &[(String, String)]) {
    for (id, storage) in removed {
        tracing::info!(%id, %storage, keep_days = KEEP_DELETED_DAYS, "save snapshot deleted; its file is kept for now");
    }
}

/// Remove the files of snapshots deleted more than [`KEEP_DELETED_DAYS`]
/// ago, and stale temporary files.
///
/// Only files the database recorded as deleted are removed (a trigger notes
/// every deleted snapshot, including ones removed with their game or
/// player). A file nothing knows about is left alone: after a database
/// restore, with the wrong data folder mounted, or with two servers sharing
/// a bucket, "not in this database" doesn't mean "deleted".
pub async fn sweep(pool: &SqlitePool, config: &Config, stores: &Stores) -> Result<()> {
    remove_deleted(pool, stores, KEEP_DELETED_DAYS).await?;
    for store in stores.all() {
        if let Err(error) = store
            .remove_stale_temp_files(Duration::from_secs(24 * 3600))
            .await
        {
            tracing::warn!(storage = %store.id(), %error, "couldn't remove stale temporary files");
        }
    }
    remove_stale_files(&config.temp_dir(), Duration::from_secs(24 * 3600)).await;
    Ok(())
}

/// Delete the files of snapshots deleted more than `days` ago. Returns how
/// many were removed. A file whose store is unavailable is tried again at
/// the next sweep.
pub async fn remove_deleted(pool: &SqlitePool, stores: &Stores, days: u32) -> Result<usize> {
    // A snapshot that exists again (e.g. a restored database) wins.
    sqlx::query("DELETE FROM deleted_save_objects WHERE id IN (SELECT id FROM save_snapshots)")
        .execute(pool)
        .await?;
    let due: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, storage FROM deleted_save_objects
         WHERE deleted_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?)
         ORDER BY deleted_at LIMIT 1000",
    )
    .bind(format!("-{days} days"))
    .fetch_all(pool)
    .await?;
    let mut removed = 0;
    for (id, storage) in due {
        let result = match stores.get(&storage) {
            Ok(store) => store.delete(&snapshot_key(&id)).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%id, %storage, %error, "couldn't remove a deleted save snapshot's file; trying again later");
            continue;
        }
        sqlx::query(
            "DELETE FROM deleted_save_objects
             WHERE id = ? AND id NOT IN (SELECT id FROM save_snapshots)",
        )
        .bind(&id)
        .execute(pool)
        .await?;
        removed += 1;
    }
    if removed > 0 {
        tracing::info!(removed, "removed files of deleted save snapshots");
    }
    Ok(removed)
}
