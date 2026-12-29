//! Restore drill: restore the newest database backup into a scratch folder
//! and check that it is usable, without writing to the live database or any
//! store.
//!
//! The store is the one the scheduled backup job uses, so the live database
//! is read (read-only) for the buckets and choices made on the admin page.
//!
//! What it checks:
//!
//! * the newest backup in that store is recent, and can be downloaded;
//! * it has users, if the live database does;
//! * it opens and migrates like a real restore would (on a scratch copy);
//! * SQLite's integrity check passes, and the row counts are plausible;
//! * a random sample of cloud saves and game blobs can be read back from
//!   the stores the restored database names, and matches its SHA-256;
//! * `secret.key` exists, since without it S3 credentials added on the admin
//!   page can't be decrypted.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use time::OffsetDateTime;
use tokio::io::AsyncReadExt;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::storage::Stores;
use crate::util::new_id;

#[derive(Debug, Clone)]
pub struct Options {
    /// Objects to read back for each kind (cloud saves, game blobs).
    pub sample: usize,
    /// Stop reading samples once this many MiB have been read.
    pub max_mib: u64,
    /// Where the scratch folder goes. Default: the system temp folder.
    pub work_dir: Option<PathBuf>,
    /// Fail if the newest backup is older than this many days. Default: 3,
    /// or two backup intervals if that is longer.
    pub max_age_days: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sample: 5,
            max_mib: 256,
            work_dir: None,
            max_age_days: None,
        }
    }
}

/// What the drill found. It passed when there are no `problems`.
#[derive(Debug, Default, Clone)]
pub struct Report {
    /// The store searched for backups: its id and location.
    pub store: Option<String>,
    /// Key of the backup that was restored.
    pub backup: Option<String>,
    pub backup_made_at: Option<OffsetDateTime>,
    pub backup_bytes: u64,
    /// Rows in the main tables of the restored database.
    pub counts: Vec<(&'static str, i64)>,
    pub sampled_saves: usize,
    pub sampled_blobs: usize,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.problems.is_empty()
    }

    /// Plain text for the terminal.
    pub fn render(&self) -> String {
        let mut lines = Vec::new();
        if let Some(store) = &self.store {
            lines.push(format!("backup store: {store}"));
        }
        if let Some(key) = &self.backup {
            let made = self
                .backup_made_at
                .map(|at| format!(", made {at}"))
                .unwrap_or_default();
            lines.push(format!(
                "backup: {key} ({}{made})",
                crate::util::format_bytes(self.backup_bytes as i64)
            ));
        }
        for (table, count) in &self.counts {
            lines.push(format!("rows in {table}: {count}"));
        }
        lines.push(format!(
            "objects read back: {} cloud saves, {} game blobs",
            self.sampled_saves, self.sampled_blobs
        ));
        for warning in &self.warnings {
            lines.push(format!("warning: {warning}"));
        }
        for problem in &self.problems {
            lines.push(format!("PROBLEM: {problem}"));
        }
        lines.push(if self.passed() {
            "restore drill passed".into()
        } else {
            "restore drill FAILED".into()
        });
        lines.join("\n")
    }
}

/// Run the drill. Only fails on errors that stop it from running at all;
/// everything it finds wrong is in the report.
pub async fn run(config: &Config, options: &Options) -> Result<Report> {
    let base = options.work_dir.clone().unwrap_or_else(std::env::temp_dir);
    let scratch = base.join(format!("ferric-restore-drill-{}", new_id("d")));
    tokio::fs::create_dir_all(&scratch).await?;
    let result = drill(config, options, &scratch).await;
    let _ = tokio::fs::remove_dir_all(&scratch).await;
    result
}

async fn drill(config: &Config, options: &Options, scratch: &Path) -> Result<Report> {
    let mut report = Report::default();

    let database = config.database_path();
    if !tokio::fs::try_exists(&database).await? {
        report.problems.push(format!(
            "no database at {}, so where backups go isn't known (run the drill with the \
             server's configuration and data folder)",
            database.display()
        ));
        return Ok(report);
    }
    let (stores, live_users) = match read_live(config).await {
        Ok(live) => live,
        Err(error) => {
            report.problems.push(format!(
                "couldn't work out where backups go from {}: {error}",
                database.display()
            ));
            return Ok(report);
        }
    };
    let store = stores.backups();
    let location = format!("{} ({})", store.id(), store.describe());
    report.store = Some(location.clone());
    let key = match crate::backup::latest_backup(&stores).await {
        Ok(Some((key, modified))) => {
            // The name says when it was made; a copied file has a newer date.
            let made_at = crate::backup::made_at(&key).unwrap_or(modified);
            report.backup_made_at = Some(made_at);
            check_age(made_at, config, options, &mut report);
            key
        }
        Ok(None) => {
            report
                .problems
                .push(format!("no database backup in {location}"));
            return Ok(report);
        }
        Err(error) => {
            report
                .problems
                .push(format!("couldn't list backups in {location}: {error}"));
            return Ok(report);
        }
    };
    report.backup = Some(key.clone());

    let restored_path = scratch.join("ferric.db");
    match download(&stores, &key, &restored_path).await {
        Ok(bytes) => report.backup_bytes = bytes,
        Err(error) => {
            report
                .problems
                .push(format!("couldn't download {key}: {error}"));
            return Ok(report);
        }
    }
    // Like a real restore: the newer server opens the old file and migrates it.
    let pool = match crate::db::connect(&restored_path).await {
        Ok(pool) => pool,
        Err(error) => {
            report.problems.push(format!(
                "the backup can't be opened and migrated by this version: {error}"
            ));
            return Ok(report);
        }
    };
    check_database(&pool, live_users, &mut report).await?;
    match Stores::load_read_only(&pool, config).await {
        Ok(stores) => sample_objects(&pool, &stores, options, &mut report).await?,
        Err(error) => report
            .problems
            .push(format!("the stores in the backup can't be set up: {error}")),
    }
    pool.close().await;

    if !tokio::fs::try_exists(crate::secrets::key_path(&config.data_dir)).await? {
        report.warnings.push(
            "secret.key is missing from the data folder: S3 credentials added on the admin page can't be decrypted"
                .into(),
        );
    }
    Ok(report)
}

/// The stores as the running server sees them, and how many users it has.
async fn read_live(config: &Config) -> Result<(Stores, i64)> {
    let pool = crate::db::connect_read_only(&config.database_path()).await?;
    let live = async {
        let stores = Stores::load_read_only(&pool, config).await?;
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&pool)
            .await?;
        Ok((stores, users))
    }
    .await;
    pool.close().await;
    live
}

fn check_age(made_at: OffsetDateTime, config: &Config, options: &Options, report: &mut Report) {
    let hours = match options.max_age_days {
        Some(days) => days.saturating_mul(24),
        None => u64::from(config.backup.interval_hours)
            .saturating_mul(2)
            .max(3 * 24),
    };
    let age = crate::util::now() - made_at;
    if age.whole_seconds() > i64::try_from(hours.saturating_mul(3600)).unwrap_or(i64::MAX) {
        report.problems.push(format!(
            "the newest backup is {} days old (limit: {hours} hours): are backups still running?",
            age.whole_days()
        ));
    }
}

async fn download(stores: &Stores, key: &str, target: &Path) -> Result<u64> {
    let Some(mut reader) = stores.backups().get(key).await? else {
        return Err(Error::Internal("the backup is gone".into()));
    };
    let mut file = tokio::fs::File::create(target).await?;
    let copied = tokio::io::copy(&mut reader, &mut file).await?;
    file.sync_all().await?;
    Ok(copied)
}

/// Tables whose row counts go in the report.
const COUNTED: [(&str, &str); 7] = [
    ("users", "SELECT COUNT(*) FROM users"),
    ("clients", "SELECT COUNT(*) FROM clients"),
    ("games", "SELECT COUNT(*) FROM games"),
    ("game_versions", "SELECT COUNT(*) FROM game_versions"),
    ("blobs", "SELECT COUNT(*) FROM blobs"),
    ("save_snapshots", "SELECT COUNT(*) FROM save_snapshots"),
    ("play_sessions", "SELECT COUNT(*) FROM play_sessions"),
];

async fn check_database(pool: &SqlitePool, live_users: i64, report: &mut Report) -> Result<()> {
    let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(pool)
        .await?;
    if integrity.len() != 1 || integrity[0] != "ok" {
        report.problems.extend(
            integrity
                .into_iter()
                .take(5)
                .map(|line| format!("database integrity check: {line}")),
        );
    }
    let dangling: Vec<String> = sqlx::query_scalar("PRAGMA foreign_key_check")
        .fetch_all(pool)
        .await?;
    if !dangling.is_empty() {
        report.warnings.push(format!(
            "{} rows point at records that don't exist (first in {})",
            dangling.len(),
            dangling[0]
        ));
    }
    for (table, query) in COUNTED {
        let count: i64 = sqlx::query_scalar(query).fetch_one(pool).await?;
        report.counts.push((table, count));
    }
    if report.counts.first().is_some_and(|(_, users)| *users == 0) {
        if live_users > 0 {
            report.problems.push(format!(
                "the backup has no users, but the live database has {live_users}"
            ));
        } else {
            report
                .warnings
                .push("the backup has no users (a server nobody has set up yet?)".into());
        }
    }
    Ok(())
}

async fn sample_objects(
    pool: &SqlitePool,
    stores: &Stores,
    options: &Options,
    report: &mut Report,
) -> Result<()> {
    let mut budget = options.max_mib.saturating_mul(1024 * 1024);
    let limit = i64::try_from(options.sample).unwrap_or(i64::MAX);

    let saves: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, storage, sha256 FROM save_snapshots WHERE damaged = 0
         ORDER BY RANDOM() LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    for (id, storage, sha256) in saves {
        let key = crate::saves::snapshot_key(&id);
        match read_back(stores, &storage, &key, &sha256, &mut budget).await {
            Ok(true) => report.sampled_saves += 1,
            Ok(false) => break,
            Err(problem) => report
                .problems
                .push(format!("cloud save {key} ({storage}): {problem}")),
        }
    }

    let blobs: Vec<(String, String)> =
        sqlx::query_as("SELECT store, hash FROM blobs ORDER BY RANDOM() LIMIT ?")
            .bind(limit)
            .fetch_all(pool)
            .await?;
    for (store, hash) in blobs {
        let key = crate::library::content::blob_key(&hash);
        match read_back(stores, &store, &key, &hash, &mut budget).await {
            Ok(true) => report.sampled_blobs += 1,
            Ok(false) => break,
            Err(problem) => report
                .problems
                .push(format!("game data {key} ({store}): {problem}")),
        }
    }
    Ok(())
}

/// Read one object completely and compare its SHA-256. `Ok(false)` when the
/// read budget is used up and nothing was read.
async fn read_back(
    stores: &Stores,
    storage: &str,
    key: &str,
    expected: &str,
    budget: &mut u64,
) -> std::result::Result<bool, String> {
    if *budget == 0 {
        return Ok(false);
    }
    let store = stores.get(storage).map_err(|error| error.to_string())?;
    let mut reader = store
        .get(key)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "missing from the store".to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        *budget = budget.saturating_sub(read as u64);
    }
    if hex::encode(hasher.finalize()) != expected {
        return Err("doesn't match its SHA-256 (corrupted?)".into());
    }
    Ok(true)
}
