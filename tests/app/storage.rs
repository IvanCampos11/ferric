//! Storage: several stores side by side, migrating between them, backups
//! and full exports.

use ferric::config::{Config, StorageConfig, StorageKind};
use rocket::http::Status;
use tempfile::TempDir;

use super::saves::{count_files, download, setup, upload, zip};
use super::TestApp;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really a png but the magic is right";

fn disk(id: &str, path: &std::path::Path) -> StorageConfig {
    StorageConfig {
        id: id.into(),
        kind: StorageKind::Local,
        path: Some(path.to_path_buf()),
        bucket: None,
        region: None,
        endpoint: None,
        access_key_id: None,
        secret_access_key: None,
        prefix: None,
        virtual_hosted_style: false,
        allow_http: false,
        redirect_downloads: true,
    }
}

/// The same config, with saves and artwork going to a second disk.
fn with_second_disk(mut config: Config, path: &std::path::Path) -> Config {
    config.storage.push(disk("disk2", path));
    config.saves.storage = "disk2".into();
    config.artwork.storage = "disk2".into();
    config
}

#[rocket::async_test]
async fn saves_and_artwork_go_to_the_configured_store() {
    let second = TempDir::new().unwrap();
    let path = second.path().to_path_buf();
    let app =
        TestApp::with_config(|config| *config = with_second_disk(config.clone(), &path)).await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;

    let (status, snapshot) = upload(&app, &token, &game_id, "", &zip("on disk two")).await;
    assert_eq!(status, Status::Created);
    let id = snapshot["id"].as_str().unwrap();
    assert!(path.join(format!("saves/{id}.zip")).is_file());
    assert_eq!(count_files(&app.config().data_dir.join("saves")), 0);
    let (status, bytes, _) = download(&app, &token, id).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(bytes, zip("on disk two"));

    let name = ferric::assets::store_image(&app.stores(), PNG)
        .await
        .unwrap();
    assert!(path.join("assets").join(&name).is_file());
}

#[rocket::async_test]
async fn switching_stores_and_migrating_keeps_everything() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let mut ids = Vec::new();
    for i in 0..2 {
        let (status, snapshot) = upload(
            &app,
            &token,
            &game_id,
            "&force=true",
            &zip(&format!("save {i}")),
        )
        .await;
        assert_eq!(status, Status::Created);
        ids.push(snapshot["id"].as_str().unwrap().to_string());
    }
    let cover = ferric::assets::store_image(&app.stores(), PNG)
        .await
        .unwrap();
    ferric::library::set_game_image(
        &app.pool,
        &app.stores(),
        &game_id,
        ferric::library::ImageKind::Cover,
        Some(&cover),
    )
    .await
    .unwrap();
    let data = app.config().data_dir;

    // Damage one save on disk: it must not be copied over as if it were fine.
    std::fs::write(
        data.join(format!("saves/{}.zip", ids[0])),
        b"PK\x03\x04garbage",
    )
    .unwrap();

    // The admin adds a second disk and points saves and artwork at it.
    let second = TempDir::new().unwrap();
    let config = with_second_disk(app.config(), second.path());
    let stores = ferric::storage::Stores::load(&app.pool, &config)
        .await
        .unwrap();

    // Before migrating, old objects are still found where they are.
    assert!(ferric::assets::open(&stores, &cover)
        .await
        .unwrap()
        .is_some());

    let saves = ferric::saves::migrate(&app.pool, &config, &stores)
        .await
        .unwrap();
    assert_eq!((saves.moved, saves.failed), (1, 1));
    let artwork = ferric::assets::migrate(&app.pool, &stores).await.unwrap();
    assert_eq!((artwork.moved, artwork.failed), (1, 0));

    assert!(second
        .path()
        .join(format!("saves/{}.zip", ids[1]))
        .is_file());
    assert!(!data.join(format!("saves/{}.zip", ids[1])).exists());
    assert!(
        data.join(format!("saves/{}.zip", ids[0])).exists(),
        "damaged one stays put"
    );
    assert!(second.path().join("assets").join(&cover).is_file());
    assert!(!data.join("assets").join(&cover).exists());

    let moved: String = sqlx::query_scalar("SELECT storage FROM save_snapshots WHERE id = ?")
        .bind(&ids[1])
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(moved, "disk2");
    let player = ferric::auth::find_user_by_username(&app.pool, "player")
        .await
        .unwrap()
        .unwrap();
    let snapshot = ferric::saves::get(&app.pool, &player.id, &ids[1])
        .await
        .unwrap();
    assert!(ferric::saves::open(&stores, &snapshot).await.is_ok());

    // A server that no longer knows "disk2" says so clearly (503, retry
    // later) instead of pretending the save doesn't exist.
    let (status, _, _) = download(&app, &token, &ids[1]).await;
    assert_eq!(status, Status::ServiceUnavailable);
}

#[rocket::async_test]
async fn scheduled_backups_are_pruned() {
    let app = TestApp::with_config(|config| config.backup.keep = 2).await;
    let stores = app.stores();
    assert!(ferric::backup::latest(&stores).await.unwrap().is_none());
    let mut keys = Vec::new();
    for _ in 0..3 {
        keys.push(
            ferric::backup::run(&app.pool, &app.config(), &stores)
                .await
                .unwrap(),
        );
        // Backup names have one-second resolution.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let backups = app.config().data_dir.join("backups");
    assert_eq!(count_files(&backups), 2);
    assert!(
        !app.config().data_dir.join(&keys[0]).exists(),
        "oldest pruned"
    );
    assert!(app.config().data_dir.join(&keys[2]).is_file());
    assert!(ferric::backup::latest(&stores).await.unwrap().is_some());

    // The backup is a working database.
    let copy = ferric::db::connect(&app.config().data_dir.join(&keys[2]))
        .await
        .unwrap();
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&copy)
        .await
        .unwrap();
    assert_eq!(users, 0);
}

#[rocket::async_test]
async fn export_copies_everything_and_flags_damage() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (_, snapshot) = upload(&app, &token, &game_id, "", &zip("keep me")).await;
    let id = snapshot["id"].as_str().unwrap().to_string();
    let cover = ferric::assets::store_image(&app.stores(), PNG)
        .await
        .unwrap();
    ferric::library::set_game_image(
        &app.pool,
        &app.stores(),
        &game_id,
        ferric::library::ImageKind::Cover,
        Some(&cover),
    )
    .await
    .unwrap();

    let out = TempDir::new().unwrap();
    let target = out.path().join("export");
    let report = ferric::backup::export(&app.pool, &app.config(), &app.stores(), &target)
        .await
        .unwrap();
    assert_eq!((report.saves, report.artwork), (1, 1));
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        std::fs::read(target.join(format!("saves/{id}.zip"))).unwrap(),
        zip("keep me")
    );
    assert!(target.join("assets").join(&cover).is_file());
    assert!(target.join("ferric.db").is_file());
    // Its records point at the copies next to it, whatever store they came from.
    let exported = ferric::db::connect(&target.join("ferric.db"))
        .await
        .unwrap();
    let storage: String = sqlx::query_scalar("SELECT storage FROM save_snapshots")
        .fetch_one(&exported)
        .await
        .unwrap();
    assert_eq!(storage, "local");

    // Refuses to write into a folder that already has things in it.
    assert!(
        ferric::backup::export(&app.pool, &app.config(), &app.stores(), &target)
            .await
            .is_err()
    );

    // A damaged save is reported, not silently copied.
    std::fs::write(
        app.config().data_dir.join(format!("saves/{id}.zip")),
        b"PK\x03\x04bit rot",
    )
    .unwrap();
    let report = ferric::backup::export(
        &app.pool,
        &app.config(),
        &app.stores(),
        &out.path().join("again"),
    )
    .await
    .unwrap();
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
}

#[rocket::async_test]
async fn the_overview_asks_for_backups_off_this_disk() {
    // Off (as in tests by default).
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (_, page) = app.get_text("/admin").await;
    assert!(
        page.contains("Automatic database backups are off"),
        "{page}"
    );

    // On, but next to the database.
    let app = TestApp::with_config(|config| config.backup.interval_hours = 24).await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (_, page) = app.get_text("/admin").await;
    assert!(
        page.contains("Database backups stay on this server"),
        "{page}"
    );

    // Somewhere else: nothing to say.
    let second = TempDir::new().unwrap();
    let path = second.path().to_path_buf();
    let app = TestApp::with_config(|config| {
        config.backup.interval_hours = 24;
        config.storage.push(disk("disk2", &path));
        config.backup.storage = "disk2".into();
    })
    .await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (_, page) = app.get_text("/admin").await;
    assert!(!page.contains("Database backups stay on this server"));
    assert!(!page.contains("Automatic database backups are off"));
}

#[rocket::async_test]
async fn a_store_holding_data_is_not_pointed_elsewhere() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (status, _) = upload(&app, &token, &game_id, "", &zip("kept")).await;
    assert_eq!(status, Status::Created);

    // Same id, same place: fine. Same id, somewhere empty: refused.
    let same = ferric::storage::build(
        &disk(ferric::storage::LOCAL, &app.config().data_dir),
        ferric::storage::Origin::Admin,
    )
    .unwrap();
    ferric::storage::settings::check_same_data(&app.pool, &same)
        .await
        .unwrap();
    let elsewhere = TempDir::new().unwrap();
    let moved = ferric::storage::build(
        &disk(ferric::storage::LOCAL, elsewhere.path()),
        ferric::storage::Origin::Admin,
    )
    .unwrap();
    let error = ferric::storage::settings::check_same_data(&app.pool, &moved)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already holds data"), "{error}");
}

#[rocket::async_test]
async fn copies_are_read_back_before_originals_go() {
    let app = TestApp::new().await;
    let store = app.stores().get(ferric::storage::LOCAL).unwrap();
    let bytes = zip("a save");
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    store
        .put_bytes("saves/save_x.zip", bytes.into())
        .await
        .unwrap();
    ferric::storage::verify_copy(&store, "saves/save_x.zip", &sha)
        .await
        .unwrap();

    // Different bytes, or nothing at all: the original must be kept.
    store
        .put_bytes("saves/save_x.zip", zip("other").into())
        .await
        .unwrap();
    assert!(
        ferric::storage::verify_copy(&store, "saves/save_x.zip", &sha)
            .await
            .is_err()
    );
    store.delete("saves/save_x.zip").await.unwrap();
    assert!(
        ferric::storage::verify_copy(&store, "saves/save_x.zip", &sha)
            .await
            .is_err()
    );
}
