use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::{Error, Result};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Open (creating if needed) the database file and apply pending migrations.
pub async fn connect(path: &Path) -> Result<SqlitePool> {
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

    MIGRATOR
        .run(&pool)
        .await
        .map_err(|error| Error::Internal(format!("database migration failed: {error}")))?;

    Ok(pool)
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
