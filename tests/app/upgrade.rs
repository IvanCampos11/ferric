//! Upgrading an existing database: the oldest released schema, with data in
//! it, must migrate to the current one and still be readable by the app.
//! Released migrations must never change (see migrations/CHECKSUMS).

use rocket::http::Status;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

use ferric::auth::{create_user, NewUser};

use crate::{TestApp, PASSWORD};

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The newest migration in the first release (v0.1.1-rc.1). Databases from
/// then are the oldest ones that can exist.
const FIRST_RELEASE: i64 = 10;

const GAME_ID: &str = "game_upgrade_test";
const VERSION_ID: &str = "ver_upgrade_test";

async fn pool_at(path: &std::path::Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

/// A database migrated only up to `target`, closed again.
async fn database_at(target: i64) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    let pool = pool_at(&data.path().join("ferric.db")).await;
    MIGRATOR.run_to(target, &pool).await.unwrap();
    pool.close().await;
    data
}

/// Rows a server from the first release would have: an admin, a game with a
/// Linux version, a paired client and some playtime.
async fn seed_first_release(pool: &SqlitePool) {
    let user = create_user(
        pool,
        NewUser {
            username: "admin".into(),
            display_name: None,
            password: PASSWORD.into(),
            is_admin: true,
        },
    )
    .await
    .unwrap();
    let now = "2026-12-01T00:00:00Z";
    sqlx::query(
        "INSERT INTO games (id, slug, title, library_id, folder, created_at, updated_at)
         VALUES (?, 'old-game', 'Old Game', 'main', 'Old Game', ?, ?)",
    )
    .bind(GAME_ID)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO game_versions (id, game_id, name, platform, launch_command,
                                    manifest_status, manifest_error, is_current, created_at)
         VALUES (?, ?, '1.0', 'linux', 'start.sh', 'failed', 'folder missing', 1, ?)",
    )
    .bind(VERSION_ID)
    .bind(GAME_ID)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO clients (id, user_id, name, platform, token_hash, created_at)
         VALUES ('client_upgrade_test', ?, 'Desk', 'linux', 'hash', ?)",
    )
    .bind(&user.id)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO play_sessions (id, user_id, game_id, client_id, started_at, duration_seconds)
         VALUES ('play_upgrade_test', ?, ?, 'client_upgrade_test', ?, 3600)",
    )
    .bind(&user.id)
    .bind(GAME_ID)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
}

async fn count(pool: &SqlitePool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn first_release_database_upgrades_and_is_readable() {
    let data = database_at(FIRST_RELEASE).await;
    let pool = pool_at(&data.path().join("ferric.db")).await;
    seed_first_release(&pool).await;
    pool.close().await;

    let app = TestApp::from_existing(data).await;

    // Every migration is applied and the database is consistent.
    let applied: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 1")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(applied, MIGRATOR.iter().count() as i64);
    let check: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(check, "ok");
    let broken: Vec<String> = sqlx::query_scalar("SELECT \"table\" FROM pragma_foreign_key_check")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    assert!(broken.is_empty(), "foreign key problems in {broken:?}");

    // Nothing was lost.
    assert_eq!(count(&app.pool, "users").await, 1);
    assert_eq!(count(&app.pool, "games").await, 1);
    assert_eq!(count(&app.pool, "game_versions").await, 1);
    assert_eq!(count(&app.pool, "clients").await, 1);
    assert_eq!(count(&app.pool, "play_sessions").await, 1);

    // A backup of the old database was taken before migrating.
    let backups: Vec<String> = std::fs::read_dir(app.data_path().join(ferric::upgrade::DIR))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(backups[0].starts_with("pre-upgrade-"), "{backups:?}");

    // The app reads the old rows: sign in as the old admin, open the game.
    app.login("admin").await;
    let (status, page) = app.get_text(&format!("/admin/games/{GAME_ID}")).await;
    assert_eq!(status, Status::Ok);
    assert!(
        page.contains("Old Game"),
        "game page doesn't show the title"
    );

    // Platforms the first schema didn't allow are accepted now.
    sqlx::query(
        "INSERT INTO game_versions (id, game_id, name, platform, launch_command, created_at)
         VALUES ('ver_console', ?, 'console', 'switch', '', '2026-12-02T00:00:00Z')",
    )
    .bind(GAME_ID)
    .execute(&app.pool)
    .await
    .unwrap();
}

/// A database left at any migration upgrades cleanly to the newest one.
#[tokio::test]
async fn every_schema_version_upgrades() {
    let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
    for &target in &versions[..versions.len() - 1] {
        let data = database_at(target).await;
        let config = ferric::config::Config {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        };
        let pool = ferric::upgrade::open(&config)
            .await
            .unwrap_or_else(|error| panic!("upgrade from migration {target}: {error}"));
        let applied: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(applied, versions.len() as i64, "from migration {target}");
        pool.close().await;
    }
}

/// Released migrations are never edited: servers that already ran one refuse
/// to start when its checksum changes. New migrations get a line in
/// migrations/CHECKSUMS.
#[test]
fn released_migrations_are_unchanged() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/CHECKSUMS");
    let recorded = std::fs::read_to_string(path).unwrap();
    let recorded: Vec<(i64, &str)> = recorded
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (version, checksum) = line.split_once(char::is_whitespace).unwrap();
            (version.parse().unwrap(), checksum.trim())
        })
        .collect();

    for migration in MIGRATOR.iter() {
        let checksum: String = migration
            .checksum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        match recorded
            .iter()
            .find(|(version, _)| *version == migration.version)
        {
            Some((_, expected)) => assert_eq!(
                *expected, checksum,
                "migration {} changed after it was released; add a new migration instead",
                migration.version
            ),
            None => panic!(
                "migration {} isn't in migrations/CHECKSUMS; add this line:\n{:04} {checksum}",
                migration.version, migration.version
            ),
        }
    }
    for (version, _) in &recorded {
        assert!(
            MIGRATOR
                .iter()
                .any(|migration| migration.version == *version),
            "migration {version} is listed in migrations/CHECKSUMS but its file is gone"
        );
    }
}
