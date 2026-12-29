use sqlx::AssertSqlSafe;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::{Error, Result};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Open (creating if needed) the database file and apply pending migrations.
///
/// For the server's own database use [`crate::upgrade::open`], which also
/// takes a backup before an upgrade migrates it.
pub async fn connect(path: &Path) -> Result<SqlitePool> {
    let pool = open_pool(path).await?;
    migrate(&pool).await?;
    Ok(pool)
}

/// Open (creating if needed) the database file without migrating it.
pub(crate) async fn open_pool(path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let options = SqliteConnectOptions::from_str("sqlite://")?
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        // FULL: a commit is on disk once it returns. Ferric deletes files
        // and bucket objects right after committing that they're unused;
        // with NORMAL a power cut could undo that commit while the delete
        // stayed done, leaving records that point at nothing.
        .synchronous(SqliteSynchronous::Full)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Open an existing database for reading only: nothing is created, migrated
/// or changed. Safe beside a running server.
pub(crate) async fn connect_read_only(path: &Path) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Apply pending migrations.
pub(crate) async fn migrate(pool: &SqlitePool) -> Result<()> {
    MIGRATOR
        .run(pool)
        .await
        .map_err(|error| Error::Internal(format!("database migration failed: {error}")))?;
    relax_platform_check(pool).await
}

/// The first schema only allowed `windows`, `linux` and `macos` as a version's
/// platform. Console platforms (emulated games) are validated by the app
/// instead (`library::Platform`), so the CHECK is dropped from the table
/// definition.
///
/// SQLite can't alter a CHECK, and rebuilding the table would cascade-delete
/// every row that references a version. Removing a CHECK doesn't change how
/// rows are stored, so this uses SQLite's documented `writable_schema`
/// procedure: edit the stored `CREATE TABLE` text and bump `schema_version`,
/// which makes every other connection reload the schema. The connection that
/// did the edit is closed rather than returned to the pool.
async fn relax_platform_check(pool: &SqlitePool) -> Result<()> {
    const CHECK: &str = "CHECK (platform IN ('windows', 'linux', 'macos'))";
    let sql: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'game_versions'",
    )
    .fetch_optional(pool)
    .await?;
    let Some(sql) = sql.filter(|sql| sql.contains(CHECK)) else {
        return Ok(());
    };
    let relaxed = sql.replacen(CHECK, "", 1);
    let mut conn = pool.acquire().await?;
    let version: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .fetch_one(&mut *conn)
        .await?;
    let result = async {
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        sqlx::query("PRAGMA writable_schema = ON")
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "UPDATE sqlite_schema SET sql = ? WHERE type = 'table' AND name = 'game_versions'",
        )
        .bind(&relaxed)
        .execute(&mut *conn)
        .await?;
        // A PRAGMA value can't be a bound parameter; `version` is an integer.
        let bump = format!("PRAGMA schema_version = {}", version + 1);
        sqlx::query(AssertSqlSafe(bump)).execute(&mut *conn).await?;
        sqlx::query("PRAGMA writable_schema = OFF")
            .execute(&mut *conn)
            .await?;
        sqlx::query("COMMIT").execute(&mut *conn).await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = result {
        let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        return Err(Error::Internal(format!(
            "could not allow console platforms in the database: {error}"
        )));
    }
    use sqlx::Connection;
    let _ = conn.detach().close().await;
    let ok: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(pool)
        .await?;
    if ok != "ok" {
        return Err(Error::Internal(format!(
            "database check after schema change: {ok}"
        )));
    }
    tracing::info!("database now accepts console platforms for game versions");
    Ok(())
}

/// Whether this binary has migrations that aren't in `applied` yet.
pub(crate) fn has_pending(applied: &[i64]) -> bool {
    MIGRATOR
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .any(|migration| !applied.contains(&migration.version))
}

/// Write a consistent snapshot of the database to `destination`.
/// Safe to run while the server is up.
pub async fn backup(pool: &SqlitePool, destination: &Path) -> Result<()> {
    if destination.exists() {
        return Err(Error::bad_request(format!(
            "{} already exists",
            destination.display()
        )));
    }
    let destination = destination
        .to_str()
        .ok_or_else(|| Error::bad_request("backup path must be valid UTF-8"))?;
    sqlx::query("VACUUM INTO ?")
        .bind(destination)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn commits_are_flushed_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_pool(&dir.path().join("ferric.db")).await.unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        // 2 = FULL: every commit is synced before it returns.
        let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(synchronous, 2);
    }
}
