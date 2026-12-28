//! Deleted users wait in the trash before they are removed for good.
//!
//! Deleting a user disables them (signed out, devices revoked) and marks the
//! account. Their cloud saves, play history and everything else stay, so
//! restoring brings the account back as it was. The hourly cleanup removes
//! accounts that have been in the trash for `[trash] keep_days`; their save
//! files then follow the usual retention of deleted saves.

use super::*;

/// A user in the trash, with what goes with them.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TrashedUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub deleted_at: OffsetDateTime,
    /// Cloud save snapshots.
    pub saves: i64,
    /// Games those snapshots are for.
    pub games: i64,
}

/// Cloud save snapshots a user has, and how many games they are for.
pub async fn save_counts(pool: &SqlitePool, user_id: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT COUNT(*), COUNT(DISTINCT game_id) FROM save_snapshots WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?)
}

/// Users in the trash, newest first.
pub async fn list_trashed(pool: &SqlitePool) -> Result<Vec<TrashedUser>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.deleted_at,
            (SELECT COUNT(*) FROM save_snapshots s WHERE s.user_id = u.id) AS saves,
            (SELECT COUNT(DISTINCT s.game_id) FROM save_snapshots s
             WHERE s.user_id = u.id) AS games
         FROM users u WHERE u.deleted_at IS NOT NULL
         ORDER BY u.deleted_at DESC",
    )
    .fetch_all(pool)
    .await?)
}

/// Move a user to the trash: disabled and signed out everywhere.
pub async fn trash_user(pool: &SqlitePool, id: &str) -> Result<()> {
    set_disabled(pool, id, true).await?;
    sqlx::query("UPDATE users SET deleted_at = ? WHERE id = ? AND deleted_at IS NULL")
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Take a user out of the trash. They can sign in again.
pub async fn restore_user(pool: &SqlitePool, id: &str) -> Result<()> {
    let done = sqlx::query(
        "UPDATE users SET deleted_at = NULL, disabled_at = NULL
         WHERE id = ? AND deleted_at IS NOT NULL",
    )
    .bind(id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Remove a user in the trash for good, with their saves and history.
pub async fn purge_user(pool: &SqlitePool, id: &str) -> Result<()> {
    let done = sqlx::query("DELETE FROM users WHERE id = ? AND deleted_at IS NOT NULL")
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Remove the users that have been in the trash for `days` days. Returns how
/// many were removed.
pub async fn purge_due(pool: &SqlitePool, days: u32) -> Result<u64> {
    let cutoff = now() - Duration::days(i64::from(days));
    let done = sqlx::query("DELETE FROM users WHERE deleted_at IS NOT NULL AND deleted_at <= ?")
        .bind(cutoff)
        .execute(pool)
        .await?;
    if done.rows_affected() > 0 {
        tracing::info!(
            removed = done.rows_affected(),
            "removed users from the trash"
        );
    }
    Ok(done.rows_affected())
}
