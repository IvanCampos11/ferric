//! Folders removed from Ferric but kept on disk, skipped by auto-import.

use super::*;

/// Folders deleted from Ferric but kept on disk, for one library:
/// `(game folder, version folder)`, where the version is "" for a whole game.
pub async fn ignored_folders(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<HashSet<(String, String)>> {
    Ok(
        sqlx::query_as("SELECT folder, version FROM ignored_folders WHERE library_id = ?")
            .bind(library_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

pub(super) async fn ignore_folder(
    conn: &mut SqliteConnection,
    library_id: &str,
    folder: &str,
    version: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO ignored_folders (library_id, folder, version, created_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(library_id)
    .bind(folder)
    .bind(version)
    .bind(now())
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn unignore_folder(
    pool: &SqlitePool,
    library_id: &str,
    folder: &str,
    version: &str,
) -> Result<()> {
    sqlx::query("DELETE FROM ignored_folders WHERE library_id = ? AND folder = ? AND version = ?")
        .bind(library_id)
        .bind(folder)
        .bind(version)
        .execute(pool)
        .await?;
    Ok(())
}
