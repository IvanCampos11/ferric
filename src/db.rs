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
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Apply pending migrations.
pub(crate) async fn migrate(pool: &SqlitePool) -> Result<()> {
    MIGRATOR
        .run(pool)
        .await
        .map_err(|error| Error::Internal(format!("database migration failed: {error}")))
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
