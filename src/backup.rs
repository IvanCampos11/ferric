//! Backups.
//!
//! * Scheduled: a consistent copy of the database every
//!   `backup.interval_hours`, kept in the `[backup]` store (pick a bucket
//!   so a dead disk doesn't take the backups with it), newest `keep` kept.
//! * `ferric backup <folder>`: a full export (database, every cloud save and
//!   all artwork, from whichever stores hold them), checked against their
//!   hashes on the way. The folder has the same layout as a data directory.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::storage::{SizedReader, Store, Stores};
use crate::util::{new_id, now};

const PREFIX: &str = "backups/";

fn backup_key(at: OffsetDateTime) -> String {
    let stamp = at
        .format(format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .unwrap_or_else(|_| at.unix_timestamp().to_string());
    format!("{PREFIX}ferric-{stamp}.db")
}

fn is_backup_key(key: &str) -> bool {
    key.strip_prefix(PREFIX)
        .is_some_and(|name| name.starts_with("ferric-") && name.ends_with(".db"))
}

/// When a backup was made, from its key. `None` if the name has no time.
pub fn made_at(key: &str) -> Option<OffsetDateTime> {
    let stamp = key
        .strip_prefix(PREFIX)?
        .strip_prefix("ferric-")?
        .strip_suffix(".db")?;
    let format = format_description!("[year][month][day]-[hour][minute][second]");
    PrimitiveDateTime::parse(stamp, format)
        .ok()
        .map(PrimitiveDateTime::assume_utc)
}

/// The newest database backup in the `[backup]` store: its key and when the
/// store says it was written. Keys sort by time.
pub async fn latest_backup(stores: &Stores) -> Result<Option<(String, OffsetDateTime)>> {
    Ok(stores
        .backups()
        .list(PREFIX)
        .await?
        .into_iter()
        .filter(|object| is_backup_key(&object.key))
        .max_by(|a, b| a.key.cmp(&b.key))
        .map(|object| (object.key, object.modified)))
}

/// Back up the database to the `[backup]` store now and prune old backups.
/// Returns the new backup's key.
pub async fn run(pool: &SqlitePool, config: &Config, stores: &Stores) -> Result<String> {
    tokio::fs::create_dir_all(config.temp_dir()).await?;
    let temp = config.temp_dir().join(format!("backup-{}.db", new_id("t")));
    let result = async {
        let database = tokio::fs::metadata(config.database_path())
            .await
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        crate::util::ensure_free(&config.temp_dir(), database, config.server.min_free_mib)?;
        crate::db::backup(pool, &temp).await?;
        let key = backup_key(now());
        stores.backups().put_file(&key, &temp).await?;
        Ok::<_, Error>(key)
    }
    .await;
    let _ = tokio::fs::remove_file(&temp).await;
    let key = result?;
    prune(&stores.backups(), config.backup.keep).await?;
    tracing::info!(storage = %stores.backups().id(), %key, "database backed up");
    Ok(key)
}

/// Keep the newest `keep` backups. Keys sort by time.
async fn prune(store: &Store, keep: u32) -> Result<()> {
    let mut keys: Vec<String> = store
        .list(PREFIX)
        .await?
        .into_iter()
        .map(|object| object.key)
        .filter(|key| is_backup_key(key))
        .collect();
    keys.sort_unstable_by(|a, b| b.cmp(a));
    for key in keys.into_iter().skip(keep as usize) {
        store.delete(&key).await?;
    }
    Ok(())
}

/// When the newest backup in the `[backup]` store was made, if any.
pub async fn latest(stores: &Stores) -> Result<Option<OffsetDateTime>> {
    Ok(stores
        .backups()
        .list(PREFIX)
        .await?
        .into_iter()
        .filter(|object| is_backup_key(&object.key))
        .map(|object| object.modified)
        .max())
}

/// What [`export`] wrote.
#[derive(Debug, Default)]
pub struct Exported {
    pub saves: usize,
    pub artwork: usize,
    /// Objects that were missing or didn't match their hash.
    pub problems: Vec<String>,
}

/// Write a full, self-contained copy of Ferric's data to `destination`
/// (a new or empty folder): `ferric.db`, `saves/` and `assets/`.
pub async fn export(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    destination: &Path,
) -> Result<Exported> {
    if destination.exists()
        && std::fs::read_dir(destination)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(true)
    {
        return Err(Error::bad_request(format!(
            "{} must be a new or empty folder",
            destination.display()
        )));
    }
    tokio::fs::create_dir_all(destination.join("saves")).await?;
    tokio::fs::create_dir_all(destination.join("assets")).await?;
    crate::db::backup(pool, &destination.join("ferric.db")).await?;

    let mut report = Exported::default();

    let snapshots: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, storage, sha256 FROM save_snapshots ORDER BY seq")
            .fetch_all(pool)
            .await?;
    for (id, storage, sha256) in snapshots {
        let key = crate::saves::snapshot_key(&id);
        let reader = match stores.get(&storage) {
            Ok(store) => store.get(&key).await?,
            Err(error) => {
                report.problems.push(error.to_string());
                continue;
            }
        };
        let target = destination.join(&key);
        match copy_checked(reader, &target, &sha256).await? {
            Ok(()) => report.saves += 1,
            Err(problem) => report
                .problems
                .push(format!("{key} ({storage}): {problem}")),
        }
    }

    let names: Vec<String> = sqlx::query_scalar(
        "SELECT cover_image FROM games WHERE cover_image IS NOT NULL
         UNION SELECT banner_image FROM games WHERE banner_image IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    for name in names
        .iter()
        .filter(|name| crate::assets::is_valid_name(name))
    {
        let expected = name.split('.').next().unwrap_or_default();
        let reader = crate::assets::open(stores, name).await?;
        let target = destination.join("assets").join(name);
        match copy_checked(reader, &target, expected).await? {
            Ok(()) => report.artwork += 1,
            Err(problem) => report.problems.push(format!("assets/{name}: {problem}")),
        }
    }
    // Bucket credentials added on the admin page are encrypted with this
    // key; the export is meant to restore everything, so it comes along.
    let key = crate::secrets::key_path(&config.data_dir);
    if tokio::fs::try_exists(&key).await? {
        tokio::fs::copy(&key, crate::secrets::key_path(destination)).await?;
    }

    // The export is a complete data directory on its own: point its
    // records at the files next to it, so it can be restored as is.
    let exported = crate::db::connect(&destination.join("ferric.db")).await?;
    sqlx::query("UPDATE save_snapshots SET storage = ?")
        .bind(crate::storage::LOCAL)
        .execute(&exported)
        .await?;
    exported.close().await;
    Ok(report)
}

/// Copy an object to `target`, checking its SHA-256. The inner result is a
/// problem with the object itself (missing, wrong hash), reported rather
/// than aborting the export.
async fn copy_checked(
    reader: Option<SizedReader>,
    target: &PathBuf,
    sha256: &str,
) -> Result<std::result::Result<(), String>> {
    let Some(mut reader) = reader else {
        return Ok(Err("missing from its store".into()));
    };
    let mut file = tokio::fs::File::create(target).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).await?;
    }
    file.sync_all().await?;
    if hex::encode(hasher.finalize()) != sha256 {
        return Ok(Err("doesn't match its SHA-256 (corrupted?)".into()));
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_keys_sort_by_time() {
        let earlier = backup_key(time::macros::datetime!(2026-01-02 03:04:05 UTC));
        let later = backup_key(time::macros::datetime!(2026-11-28 00:00:00 UTC));
        assert_eq!(earlier, "backups/ferric-20260102-030405.db");
        assert!(later > earlier);
        assert!(is_backup_key(&earlier));
        assert!(!is_backup_key("backups/other.db"));
        assert_eq!(
            made_at(&earlier),
            Some(time::macros::datetime!(2026-01-02 03:04:05 UTC))
        );
        assert_eq!(made_at("backups/ferric-old.db"), None);
    }
}
