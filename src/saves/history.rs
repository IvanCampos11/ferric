//! Cloud save history on the web: every snapshot a player has, per game,
//! and restoring an older one.
//!
//! Restoring never rewrites history. It stores a copy of the old snapshot
//! as a new one (new id, created now, parent = the cloud version it
//! replaces), so it becomes the cloud version and every device sees "the
//! cloud changed" exactly as if another device had uploaded it. The client
//! API is unchanged, and quota and `saves.keep` apply as for any upload.

use std::path::Path;

use serde::Serialize;
use sqlx::{AssertSqlSafe, SqlitePool};
use tokio::io::AsyncWriteExt;

use super::{NewSnapshot, Snapshot, Stored, SNAPSHOT_COLUMNS};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::storage::Stores;

/// Any player's snapshot (for admins).
pub async fn get_any(pool: &SqlitePool, id: &str) -> Result<Snapshot> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM save_snapshots WHERE id = ? AND damaged = 0"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// One game's snapshots for a player.
#[derive(Debug, Serialize)]
pub struct GameSaves {
    pub game_id: String,
    pub title: String,
    pub slug: String,
    pub total_bytes: i64,
    /// Newest (the cloud version) first.
    pub snapshots: Vec<Snapshot>,
}

/// Every snapshot a player has, grouped by game (by title).
pub async fn by_game(pool: &SqlitePool, user_id: &str) -> Result<Vec<GameSaves>> {
    let columns = SNAPSHOT_COLUMNS
        .split(", ")
        .map(|column| format!("s.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows: Vec<SnapshotRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT g.title AS game_title, g.slug AS game_slug, {columns}
         FROM save_snapshots s JOIN games g ON g.id = s.game_id
         WHERE s.user_id = ? AND s.damaged = 0 AND g.deleted_at IS NULL
         ORDER BY g.title COLLATE NOCASE, g.id, s.seq DESC"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    let mut games: Vec<GameSaves> = Vec::new();
    for SnapshotRow {
        game_title: title,
        game_slug: slug,
        snapshot,
    } in rows
    {
        match games.last_mut() {
            Some(game) if game.game_id == snapshot.game_id => {
                game.total_bytes += snapshot.size;
                game.snapshots.push(snapshot);
            }
            _ => games.push(GameSaves {
                game_id: snapshot.game_id.clone(),
                title,
                slug,
                total_bytes: snapshot.size,
                snapshots: vec![snapshot],
            }),
        }
    }
    Ok(games)
}

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    game_title: String,
    game_slug: String,
    #[sqlx(flatten)]
    snapshot: Snapshot,
}

/// The device name a restored snapshot shows (clients display it in their
/// conflict dialog).
pub fn restored_device_name(original: &Snapshot) -> String {
    let date = original
        .created_at
        .format(time::macros::format_description!(
            "[year]-[month]-[day] [hour]:[minute]"
        ))
        .unwrap_or_default();
    let device: String = original.device_name.chars().take(60).collect();
    format!("Restored from {device}, {date} UTC")
}

/// Make `original` the cloud version again by storing a copy of it as the
/// newest snapshot of its player and game.
pub async fn restore(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    original: &Snapshot,
) -> Result<Snapshot> {
    let head_id = super::list(pool, &original.user_id, &original.game_id)
        .await?
        .into_iter()
        .next()
        .map(|head| head.id);
    if head_id.as_deref() == Some(original.id.as_str()) {
        return Err(Error::bad_request(
            "That snapshot is the cloud version already.",
        ));
    }
    let platform = Platform::parse(&original.platform)
        .ok_or_else(|| Error::Internal("snapshot has an unknown platform".into()))?;

    let temp = super::temp_path(config);
    if let Err(error) = copy_to(stores, original, &temp).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error);
    }
    let device_name = restored_device_name(original);
    let stored = super::store(
        pool,
        config,
        stores,
        &temp,
        NewSnapshot {
            user_id: &original.user_id,
            client_id: None,
            device_name: &device_name,
            game_id: &original.game_id,
            platform,
            parent_id: head_id.as_deref(),
            // Chosen on purpose; a device uploading in between still keeps
            // its snapshot in the history.
            force: true,
            // Checked again while storing, so a damaged copy is refused.
            sha256: &original.sha256,
        },
    )
    .await?;
    match stored {
        Stored::Created(snapshot) => Ok(snapshot),
        Stored::Unchanged(_) => Err(Error::bad_request(
            "The cloud version already has exactly these saves.",
        )),
    }
}

async fn copy_to(stores: &Stores, snapshot: &Snapshot, temp: &Path) -> Result<()> {
    if let Some(parent) = temp.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut reader = super::open(stores, snapshot).await?;
    let mut file = tokio::fs::File::create(temp).await?;
    tokio::io::copy(&mut reader, &mut file).await?;
    file.flush().await?;
    file.sync_all().await?;
    Ok(())
}
