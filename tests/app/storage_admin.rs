//! Managing storage from the admin page: S3 buckets (kept encrypted in the
//! database) and where each kind of data goes.

use ferric::config::{StorageConfig, StorageKind};
use ferric::storage::settings;
use rocket::http::{ContentType, Status};

use super::uploads::{layout, GAME};
use super::{form_encode, location, TestApp};

async fn admin(app: &TestApp) {
    app.user("admin", true).await;
    app.login("admin").await;
}

/// POST a form and return (status, body text, redirect target).
async fn post(app: &TestApp, uri: &str, fields: &[(&str, &str)]) -> (Status, String, String) {
    let response = app
        .client
        .post(uri.to_string())
        .header(ContentType::Form)
        .body(form_encode(fields))
        .dispatch()
        .await;
    let status = response.status();
    let target = location(&response);
    (
        status,
        response.into_string().await.unwrap_or_default(),
        target,
    )
}

fn s3_fields<'a>(id: &'a str, endpoint: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("id", id),
        ("endpoint", endpoint),
        ("region", "garage"),
        ("bucket", "ferric"),
        ("prefix", ""),
        ("access_key_id", "GKexample"),
        ("secret_access_key", "super-secret-value"),
        ("allow_http", "true"),
        ("redirect_downloads", "true"),
    ]
}

/// An admin-added S3 store saved straight into the database (nothing
/// listens at its endpoint).
async fn insert_unreachable(app: &TestApp, id: &str) {
    let key = ferric::secrets::SecretKey::load_or_create(&app.config().data_dir).unwrap();
    settings::save_backend(
        &app.pool,
        &settings::Backend {
            id: id.into(),
            bucket: "ferric".into(),
            region: Some("garage".into()),
            endpoint: Some("http://127.0.0.1:9".into()),
            prefix: None,
            access_key_id: Some("GKexample".into()),
            secret_encrypted: Some(key.encrypt("super-secret-value").unwrap()),
            virtual_hosted_style: false,
            allow_http: true,
            redirect_downloads: true,
        },
    )
    .await
    .unwrap();
    app.stores().reload(&app.pool, &app.config()).await.unwrap();
}

#[rocket::async_test]
async fn buckets_that_fail_the_test_are_not_saved() {
    let app = TestApp::new().await;
    admin(&app).await;
    let (status, page) = app.get_text("/admin/storage/s3/new").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Add S3 storage"));

    // Nothing listens there: the form comes back with the problem.
    let (status, body, _) = post(
        &app,
        "/admin/storage/s3",
        &s3_fields("b2", "http://127.0.0.1:9"),
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert!(body.contains("nothing was saved"), "{body}");
    assert!(
        !body.contains("super-secret-value"),
        "the secret is never echoed"
    );
    assert!(settings::list_backends(&app.pool).await.unwrap().is_empty());

    for (fields, expected) in [
        (s3_fields("local", "http://127.0.0.1:9"), "already taken"),
        (
            s3_fields("bad name", "http://127.0.0.1:9"),
            "letters, digits",
        ),
        (
            s3_fields("b2", "ftp://example.com"),
            "the endpoint must start with",
        ),
    ] {
        let (_, body, _) = post(&app, "/admin/storage/s3", &fields).await;
        assert!(body.contains(expected), "{expected}: {body}");
    }
    let mut no_http = s3_fields("b2", "http://127.0.0.1:9");
    no_http.retain(|(name, _)| *name != "allow_http");
    let (_, body, _) = post(&app, "/admin/storage/s3", &no_http).await;
    assert!(body.contains("Allow http"), "{body}");
}

#[rocket::async_test]
async fn secrets_are_encrypted_and_stores_in_use_stay() {
    let app = TestApp::new().await;
    admin(&app).await;
    insert_unreachable(&app, "b2").await;

    // Encrypted at rest; the edit page never shows it.
    let stored: String = sqlx::query_scalar("SELECT secret_encrypted FROM storage_backends")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert!(!stored.contains("super-secret-value"));
    let (status, page) = app.get_text("/admin/storage/s3/b2").await;
    assert_eq!(status, Status::Ok);
    assert!(!page.contains("super-secret-value") && page.contains("unchanged"));

    // Listed with its problem; the page still renders quickly.
    let (_, page) = app.get_text("/admin/storage").await;
    assert!(page.contains("b2") && page.contains("unreachable"));

    // In use: can't be removed.
    settings::set(&app.pool, settings::BACKUP, "b2")
        .await
        .unwrap();
    app.stores().reload(&app.pool, &app.config()).await.unwrap();
    let (_, _, target) = post(&app, "/admin/storage/s3/b2/delete", &[]).await;
    assert_eq!(target, "/admin/storage");
    assert_eq!(settings::list_backends(&app.pool).await.unwrap().len(), 1);

    // Not in use any more: removed.
    let (_, _, target) = post(
        &app,
        "/admin/storage/assignments",
        &[
            ("saves", "local"),
            ("artwork", "local"),
            ("backup", "local"),
        ],
    )
    .await;
    assert_eq!(target, "/admin/storage");
    assert_eq!(app.stores().backups().id(), "local");
    post(&app, "/admin/storage/s3/b2/delete", &[]).await;
    assert!(settings::list_backends(&app.pool).await.unwrap().is_empty());
    assert!(app.stores().get("b2").is_err());
}

#[rocket::async_test]
async fn a_restored_database_without_its_key_is_reported_not_fatal() {
    let app = TestApp::new().await;
    admin(&app).await;
    insert_unreachable(&app, "b2").await;
    // A different secret.key, as after restoring a backup elsewhere.
    let key_path = ferric::secrets::key_path(&app.config().data_dir);
    std::fs::remove_file(&key_path).unwrap();
    ferric::secrets::SecretKey::load_or_create(&app.config().data_dir).unwrap();
    app.stores().reload(&app.pool, &app.config()).await.unwrap();

    let store = app.stores().get("b2").unwrap();
    assert!(store.problem().unwrap().contains("decrypted"));
    let (status, page) = app.get_text("/admin/storage").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("enter it again"), "{page}");
    // And it can't be chosen until fixed.
    let (_, _, target) = post(
        &app,
        "/admin/storage/assignments",
        &[("saves", "b2"), ("artwork", "local"), ("backup", "local")],
    )
    .await;
    assert_eq!(target, "/admin/storage");
    assert_eq!(app.stores().saves().id(), "local");
}

#[rocket::async_test]
async fn choosing_a_store_for_a_library_copies_its_games_in() {
    let disk = tempfile::tempdir().unwrap();
    let disk_path = disk.path().to_path_buf();
    let app = TestApp::with_config(|config| {
        config.manifest_layout = layout();
        config.storage.push(StorageConfig {
            id: "disk2".into(),
            kind: StorageKind::Local,
            path: Some(disk_path.clone()),
            bucket: None,
            region: None,
            endpoint: None,
            access_key_id: None,
            secret_access_key: None,
            prefix: None,
            virtual_hosted_style: false,
            allow_http: false,
            redirect_downloads: true,
        });
    })
    .await;
    admin(&app).await;
    app.write_file("Game/ferric.game.toml", b"title = \"Game\"\n");
    app.write_file(
        "Game/v1/ferric.version.toml",
        b"platform = \"linux\"\nlaunch = \"bin/game\"\n",
    );
    for (path, bytes) in GAME {
        app.write_file(&format!("Game/v1/{path}"), bytes);
    }
    app.post_form("/admin/scan", &[]).await;
    let id: String = sqlx::query_scalar("SELECT id FROM game_versions")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(app.wait_for_manifest(&id).await, "ready");

    let (_, _, target) = post(
        &app,
        "/admin/storage/assignments",
        &[
            ("saves", "disk2"),
            ("artwork", "local"),
            ("backup", "disk2"),
            ("library[main]", "disk2"),
        ],
    )
    .await;
    assert_eq!(target, "/admin/storage");
    let stores = app.stores();
    assert_eq!(stores.saves().id(), "disk2");
    assert_eq!(stores.backups().id(), "disk2");
    assert_eq!(stores.library_storage("main").as_deref(), Some("disk2"));

    for _ in 0..200 {
        let version = ferric::library::get_version(&app.pool, &id).await.unwrap();
        if version.content_store.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let version = ferric::library::get_version(&app.pool, &id).await.unwrap();
    assert_eq!(version.content_store.as_deref(), Some("disk2"));
    assert!(disk_path.join("blobs").is_dir());

    // The choices survive a restart: they're in the database.
    let reloaded = ferric::storage::Stores::load(&app.pool, &app.config())
        .await
        .unwrap();
    assert_eq!(reloaded.saves().id(), "disk2");

    // Back to folders.
    post(
        &app,
        "/admin/storage/assignments",
        &[
            ("saves", "local"),
            ("artwork", "local"),
            ("backup", "local"),
            ("library[main]", ""),
        ],
    )
    .await;
    assert_eq!(app.stores().library_storage("main"), None);
    let (_, page) = app.get_text("/admin/storage").await;
    assert!(page.contains("Served from its folders"));
}
