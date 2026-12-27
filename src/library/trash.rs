//! The trash: deleted games wait here before they are removed for good.
//!
//! Deleting a game only marks it (`deleted_at`). Its versions, artwork, play
//! history and every player's cloud saves stay as they are, hidden from
//! players, so restoring brings everything back. The hourly cleanup removes
//! games that have been in the trash for `[trash] keep_days` with
//! [`delete_game`]; their save files then follow the usual retention of
//! deleted saves (see `saves::deleted`).
//!
//! When the admin also asked for the files to be deleted, a game folder is
//! moved to `<library>/.ferric-trash/<folder>-<date>-<id>` (a rename on the
//! same filesystem) and only removed at that point. Loose-file games keep
//! their files until then.

use super::*;

/// Folder inside a library that receives the folders of trashed games.
/// Scans skip it like every folder starting with a dot.
pub const TRASH_FOLDER: &str = ".ferric-trash";

/// A game in the trash, with what goes with it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TrashedGame {
    pub id: String,
    pub title: String,
    pub slug: String,
    #[serde(with = "time::serde::rfc3339")]
    pub deleted_at: OffsetDateTime,
    pub deleted_files: bool,
    pub trash_dir: Option<String>,
    /// Cloud save snapshots of all players.
    pub saves: i64,
    /// Players who have cloud saves for the game.
    pub players: i64,
}

/// Where the folder of a trashed game is.
pub(super) fn trashed_path(config: &Config, library_id: &str, name: &str) -> Result<PathBuf> {
    let library = config.library(library_id).ok_or_else(|| {
        Error::Conflict(format!("library {library_id:?} is no longer configured"))
    })?;
    if !is_safe_component(name) {
        return Err(Error::Internal("unsafe trash folder in database".into()));
    }
    Ok(library.path.join(TRASH_FOLDER).join(name))
}

/// Cloud save snapshots a game has, and how many players they belong to.
pub async fn game_save_counts(pool: &SqlitePool, game_id: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT COUNT(*), COUNT(DISTINCT user_id) FROM save_snapshots WHERE game_id = ?",
    )
    .bind(game_id)
    .fetch_one(pool)
    .await?)
}

/// Games in the trash, newest first.
pub async fn list_trashed(pool: &SqlitePool) -> Result<Vec<TrashedGame>> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.title, g.slug, g.deleted_at, g.deleted_files, g.trash_dir,
            (SELECT COUNT(*) FROM save_snapshots s WHERE s.game_id = g.id) AS saves,
            (SELECT COUNT(DISTINCT s.user_id) FROM save_snapshots s
             WHERE s.game_id = g.id) AS players
         FROM games g WHERE g.deleted_at IS NOT NULL
         ORDER BY g.deleted_at DESC",
    )
    .fetch_all(pool)
    .await?)
}

/// Move a game to the trash. With `delete_files`, its folder is moved aside
/// too and removed together with the game.
pub async fn trash_game(
    pool: &SqlitePool,
    config: &Config,
    id: &str,
    delete_files: bool,
) -> Result<()> {
    let game = get_game(pool, id).await?;
    if game.deleted_at.is_some() {
        return Err(Error::Conflict("the game is already in the trash".into()));
    }
    let mut moved: Option<String> = None;
    if delete_files && game.loose_dir.is_none() {
        let dir = game_dir(config, &game)?;
        if scan::is_real_dir(&dir).await {
            let name = format!("{}-{}-{}", game.folder, now().date(), short_suffix());
            let target = trashed_path(config, &game.library_id, &name)?;
            let folder_error = |error: std::io::Error| {
                Error::Conflict(format!(
                    "couldn't move the game's folder to the trash ({error}); nothing was deleted"
                ))
            };
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(folder_error)?;
            }
            tokio::fs::rename(&dir, &target)
                .await
                .map_err(folder_error)?;
            moved = Some(name);
        }
    }
    let stamp = now();
    let done = sqlx::query(
        "UPDATE games SET deleted_at = ?, deleted_files = ?, trash_dir = ?, updated_at = ?
         WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(stamp)
    .bind(delete_files)
    .bind(moved.clone())
    .bind(stamp)
    .bind(id)
    .execute(pool)
    .await;
    let failed = match &done {
        Ok(done) => done.rows_affected() == 0,
        Err(_) => true,
    };
    if failed {
        if let Some(name) = &moved {
            // Put the folder back; nothing was deleted.
            let _ = tokio::fs::rename(
                trashed_path(config, &game.library_id, name)?,
                game_dir(config, &game)?,
            )
            .await;
        }
        done?;
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Take a game out of the trash: back in the library, with its versions,
/// artwork, play history and cloud saves.
pub async fn restore_game(pool: &SqlitePool, config: &Config, id: &str) -> Result<()> {
    let game = get_game(pool, id).await?;
    if game.deleted_at.is_none() {
        return Err(Error::Conflict("the game is not in the trash".into()));
    }
    if let Some(name) = &game.trash_dir {
        let from = trashed_path(config, &game.library_id, name)?;
        let to = game_dir(config, &game)?;
        if tokio::fs::symlink_metadata(&to).await.is_ok() {
            return Err(Error::Conflict(
                "the library has a folder with the game's name again; move or rename it first"
                    .into(),
            ));
        }
        tokio::fs::rename(&from, &to).await.map_err(|error| {
            Error::Conflict(format!("couldn't move the game's folder back ({error})"))
        })?;
    }
    sqlx::query(
        "UPDATE games SET deleted_at = NULL, deleted_files = 0, trash_dir = NULL, updated_at = ?
         WHERE id = ?",
    )
    .bind(now())
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Remove a game in the trash for good, now.
pub async fn purge_game(
    pool: &SqlitePool,
    config: &Config,
    stores: &crate::storage::Stores,
    id: &str,
) -> Result<()> {
    let game = get_game(pool, id).await?;
    if game.deleted_at.is_none() {
        return Err(Error::Conflict("the game is not in the trash".into()));
    }
    delete_game(pool, config, stores, id, game.deleted_files).await
}

/// Remove the games that have been in the trash for `days` days. Returns how
/// many were removed.
pub async fn purge_due(
    pool: &SqlitePool,
    config: &Config,
    stores: &crate::storage::Stores,
    days: u32,
) -> Result<usize> {
    let cutoff = now() - time::Duration::days(i64::from(days));
    let due: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM games WHERE deleted_at IS NOT NULL AND deleted_at <= ?
         ORDER BY deleted_at LIMIT 100",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    let mut removed = 0;
    for id in due {
        match purge_game(pool, config, stores, &id).await {
            Ok(()) => removed += 1,
            Err(error) => tracing::warn!(%id, %error, "couldn't remove a game from the trash"),
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed games from the trash");
    }
    Ok(removed)
}
