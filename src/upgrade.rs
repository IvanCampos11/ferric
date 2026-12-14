//! Backups before upgrades.
//!
//! When the server's database is opened by a different Ferric version than
//! the one that last opened it, or this version has migrations the database
//! hasn't had yet, a copy is written to
//! `<data_dir>/backups/pre-upgrade-<from>-<to>-<timestamp>.db` *before* any
//! migration runs. Rolling back is then: pin the old image tag and put that
//! file back as `ferric.db` (see docs/UPGRADING.md).
//!
//! If the backup can't be written, nothing is migrated and startup fails.
//! `FERRIC_SKIP_UPGRADE_BACKUP=1` skips it (take your own backup first).

use std::path::{Path, PathBuf};

use sqlx::SqlitePool;
use time::macros::format_description;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::util::now;

/// Folder (inside the data directory) the backups are written to.
pub const DIR: &str = "backups";
/// How many pre-upgrade backups are kept; older ones are removed.
pub const KEEP: usize = 5;
/// Set to `1` to migrate without taking a backup first.
pub const SKIP_ENV: &str = "FERRIC_SKIP_UPGRADE_BACKUP";

const PREFIX: &str = "pre-upgrade-";
const VERSION_KEY: &str = "server_version";
/// Free space to leave on the disk on top of the backup itself.
const MARGIN_MIB: u64 = 64;

/// The version of this binary (release builds stamp it from the tag).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Open the server's database: back it up if this is an upgrade, apply
/// pending migrations and record which version opened it.
pub async fn open(config: &Config) -> Result<SqlitePool> {
    open_as(config, current_version()).await
}

async fn open_as(config: &Config, version: &str) -> Result<SqlitePool> {
    let path = config.database_path();
    let existed = tokio::fs::metadata(&path)
        .await
        .is_ok_and(|metadata| metadata.len() > 0);
    let pool = crate::db::open_pool(&path).await?;

    if existed {
        let state = inspect(&pool).await?;
        if state.is_upgrade(version) {
            if skip_requested() {
                tracing::warn!(
                    from = state.label(),
                    to = version,
                    "{SKIP_ENV} is set: migrating without a pre-upgrade backup"
                );
            } else {
                let backup = back_up(&pool, config, &path, state.label(), version).await?;
                tracing::info!(
                    from = state.label(),
                    to = version,
                    backup = %backup.display(),
                    "database backed up before upgrade"
                );
            }
        }
    }

    crate::db::migrate(&pool).await?;
    record_version(&pool, version).await?;
    Ok(pool)
}

/// What an existing database says about the version that last opened it.
#[derive(Debug)]
struct State {
    /// The database has been migrated before (it isn't just an empty file).
    initialised: bool,
    /// Recorded by an earlier run (missing before migration 0011).
    last_version: Option<String>,
    /// This binary has migrations the database hasn't had yet.
    pending: bool,
}

impl State {
    fn is_upgrade(&self, version: &str) -> bool {
        self.initialised && (self.pending || self.last_version.as_deref() != Some(version))
    }

    fn label(&self) -> &str {
        self.last_version.as_deref().unwrap_or("unknown")
    }
}

async fn table_exists(pool: &SqlitePool, name: &str) -> Result<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(name)
            .fetch_optional(pool)
            .await?;
    Ok(found.is_some())
}

async fn inspect(pool: &SqlitePool) -> Result<State> {
    if !table_exists(pool, "_sqlx_migrations").await? {
        return Ok(State {
            initialised: false,
            last_version: None,
            pending: true,
        });
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(pool)
            .await?;
    let last_version = if table_exists(pool, "server_meta").await? {
        sqlx::query_scalar("SELECT value FROM server_meta WHERE key = ?")
            .bind(VERSION_KEY)
            .fetch_optional(pool)
            .await?
    } else {
        None
    };
    Ok(State {
        initialised: !applied.is_empty(),
        last_version,
        pending: crate::db::has_pending(&applied),
    })
}

async fn record_version(pool: &SqlitePool, version: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO server_meta (key, value) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )
    .bind(VERSION_KEY)
    .bind(version)
    .execute(pool)
    .await?;
    Ok(())
}

fn skip_requested() -> bool {
    std::env::var(SKIP_ENV).is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

/// Keep version strings safe to use in a file name.
fn file_part(version: &str) -> String {
    version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn backup_name(from: &str, to: &str) -> String {
    let at = now();
    let stamp = at
        .format(format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .unwrap_or_else(|_| at.unix_timestamp().to_string());
    format!("{PREFIX}{}-{}-{stamp}.db", file_part(from), file_part(to))
}

async fn back_up(
    pool: &SqlitePool,
    config: &Config,
    database: &Path,
    from: &str,
    to: &str,
) -> Result<PathBuf> {
    let dir = config.data_dir.join(DIR);
    tokio::fs::create_dir_all(&dir).await?;
    let size = tokio::fs::metadata(database)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let destination = dir.join(backup_name(from, to));
    let result = async {
        crate::util::ensure_free(&dir, size, MARGIN_MIB)?;
        crate::db::backup(pool, &destination).await
    }
    .await;
    if let Err(error) = result {
        return Err(Error::Internal(format!(
            "could not back up the database before upgrading from {from} to {to} \
             ({error}); nothing was migrated. Fix the problem, or take your own backup \
             and start with {SKIP_ENV}=1"
        )));
    }
    if let Err(error) = prune(&dir, KEEP).await {
        tracing::warn!(%error, "could not remove old pre-upgrade backups");
    }
    Ok(destination)
}

/// Keep the newest `keep` pre-upgrade backups in `dir`.
async fn prune(dir: &Path, keep: usize) -> Result<()> {
    let mut backups = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with(PREFIX) && name.ends_with(".db")) {
            continue;
        }
        let metadata = entry.metadata().await?;
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified()?;
        backups.push((modified, name, entry.path()));
    }
    backups.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, path) in backups.into_iter().skip(keep) {
        tokio::fs::remove_file(&path).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn config(dir: &Path) -> Config {
        Config {
            data_dir: dir.to_path_buf(),
            ..Config::default()
        }
    }

    fn backups(config: &Config) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(config.data_dir.join(DIR)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    async fn recorded(pool: &SqlitePool) -> Option<String> {
        sqlx::query_scalar("SELECT value FROM server_meta WHERE key = ?")
            .bind(VERSION_KEY)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn console_platforms_are_accepted_after_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let pool = open_as(&config, "1.0.0").await.unwrap();
        let sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'game_versions'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!sql.contains("CHECK (platform IN"));
        let game = crate::library::insert_game(&pool, "main", "Demo", "Demo", false, None, None)
            .await
            .unwrap();
        // Every pooled connection sees the new schema, not just a fresh one.
        for _ in 0..3 {
            sqlx::query(
                "INSERT INTO game_versions (id, game_id, name, platform, launch_command, created_at)
                 VALUES (?, ?, ?, 'gamecube', 'game.iso', '2026-01-01T00:00:00Z')",
            )
            .bind(crate::util::new_id("ver"))
            .bind(&game.id)
            .bind(crate::util::new_id("name"))
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
        // Reopening doesn't try again (and still works).
        open_as(&config, "1.0.0").await.unwrap().close().await;
    }

    #[tokio::test]
    async fn fresh_install_records_version_without_backup() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let pool = open_as(&config, "1.0.0").await.unwrap();
        assert_eq!(recorded(&pool).await.as_deref(), Some("1.0.0"));
        assert!(backups(&config).is_empty());
    }

    #[tokio::test]
    async fn same_version_does_not_back_up() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        open_as(&config, "1.0.0").await.unwrap().close().await;
        open_as(&config, "1.0.0").await.unwrap().close().await;
        assert!(backups(&config).is_empty());
    }

    #[tokio::test]
    async fn version_change_backs_up_before_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let pool = open_as(&config, "1.0.0").await.unwrap();
        sqlx::query("INSERT INTO server_meta (key, value) VALUES ('marker', 'old')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let pool = open_as(&config, "1.1.0-rc.1").await.unwrap();
        assert_eq!(recorded(&pool).await.as_deref(), Some("1.1.0-rc.1"));
        let names = backups(&config);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(
            names[0].starts_with("pre-upgrade-1.0.0-1.1.0-rc.1-"),
            "{names:?}"
        );

        // The backup is the database as the old version left it.
        let copy = crate::db::open_pool(&config.data_dir.join(DIR).join(&names[0]))
            .await
            .unwrap();
        let marker: String =
            sqlx::query_scalar("SELECT value FROM server_meta WHERE key = 'marker'")
                .fetch_one(&copy)
                .await
                .unwrap();
        assert_eq!(marker, "old");
        assert_eq!(recorded(&copy).await.as_deref(), Some("1.0.0"));
    }

    #[tokio::test]
    async fn database_from_before_version_tracking_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        // Simulate a database last opened before migration 0011 existed.
        let pool = open_as(&config, "1.0.0").await.unwrap();
        sqlx::query("DROP TABLE server_meta")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 11")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let pool = open_as(&config, "1.0.0").await.unwrap();
        assert_eq!(recorded(&pool).await.as_deref(), Some("1.0.0"));
        let names = backups(&config);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(
            names[0].starts_with("pre-upgrade-unknown-1.0.0-"),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn prune_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let base = SystemTime::now() - Duration::from_secs(3600);
        for i in 0..7u64 {
            let path = dir.path().join(format!("{PREFIX}a-b-{i}.db"));
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(base + Duration::from_secs(i * 60))
                .unwrap();
        }
        std::fs::write(dir.path().join("unrelated.db"), b"keep me").unwrap();

        prune(dir.path(), 5).await.unwrap();

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "pre-upgrade-a-b-2.db",
                "pre-upgrade-a-b-3.db",
                "pre-upgrade-a-b-4.db",
                "pre-upgrade-a-b-5.db",
                "pre-upgrade-a-b-6.db",
                "unrelated.db",
            ]
        );
    }

    #[test]
    fn version_file_part_is_safe() {
        assert_eq!(file_part("0.1.1-rc.2"), "0.1.1-rc.2");
        assert_eq!(file_part("../x y"), ".._x_y");
    }
}
