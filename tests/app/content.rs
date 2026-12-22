//! Libraries whose game files live in a store: copying folder versions in,
//! serving from the store, freeing the folder copy, and cleaning up.

use std::time::Duration;

use ferric::config::{StorageConfig, StorageKind};
use rocket::http::Status;

use super::uploads::{download, layout, GAME};
use super::{location, TestApp};

pub(super) fn disk(id: &str, path: &std::path::Path) -> StorageConfig {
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

fn count_blobs(root: &std::path::Path) -> usize {
    walk(&root.join("blobs"))
}

fn walk(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path)
            } else {
                1
            }
        })
        .sum()
}

pub(super) fn write_version(app: &TestApp, name: &str, files: &[(&str, &[u8])]) {
    app.write_file("Game/ferric.game.toml", b"title = \"Game\"\n");
    app.write_file(
        &format!("Game/{name}/ferric.version.toml"),
        b"platform = \"linux\"\nlaunch = \"bin/game\"\n",
    );
    for (path, bytes) in files {
        app.write_file(&format!("Game/{name}/{path}"), bytes);
    }
}

pub(super) async fn version_named(app: &TestApp, name: &str) -> ferric::library::Version {
    for _ in 0..400 {
        let versions =
            sqlx::query_scalar::<_, String>("SELECT id FROM game_versions WHERE name = ?")
                .bind(name)
                .fetch_optional(&app.pool)
                .await
                .unwrap();
        if let Some(id) = versions {
            let version = ferric::library::get_version(&app.pool, &id).await.unwrap();
            if version.content_store.is_some() || version.content_error.is_some() {
                return version;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("version {name} was never copied into storage");
}

#[rocket::async_test]
async fn folder_versions_are_copied_into_the_library_store() {
    let store_dir = tempfile::tempdir().unwrap();
    let store_path = store_dir.path().to_path_buf();
    let app = TestApp::with_config(|config| {
        config.manifest_layout = layout();
        config.storage.push(disk("disk2", &store_path));
        config.libraries[0].storage = Some("disk2".into());
    })
    .await;
    app.user("admin", true).await;
    app.login("admin").await;
    let token = app.pair_client("PC").await;

    write_version(&app, "v1", GAME);
    app.post_form("/admin/scan", &[]).await;
    let v1 = version_named(&app, "v1").await;
    assert_eq!(
        v1.content_store.as_deref(),
        Some("disk2"),
        "{:?}",
        v1.content_error
    );
    let after_v1 = count_blobs(&store_path);
    assert!(after_v1 > 0);
    let downloaded = download(&app, &token, &v1.id).await;
    for (path, bytes) in GAME {
        assert_eq!(downloaded[*path], *bytes, "{path}");
    }

    // The folder copy can go; players keep downloading from the store.
    let (_, page) = app.get_text(&format!("/admin/games/{}", v1.game_id)).await;
    assert!(page.contains("in storage disk2") && page.contains("Delete folder copy"));
    let response = app
        .post_form(&format!("/admin/versions/{}/free", v1.id), &[])
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    assert!(!app.library_path().join("Game/v1").exists());
    let downloaded = download(&app, &token, &v1.id).await;
    assert_eq!(downloaded["bin/game"], GAME[0].1);
    // Nothing left to re-index.
    app.post_form(&format!("/admin/versions/{}/rescan", v1.id), &[])
        .await;
    assert!(ferric::library::get_version(&app.pool, &v1.id)
        .await
        .unwrap()
        .is_ready());

    // A second version sharing most files only adds what's new.
    let mut v2_files: Vec<(&str, &[u8])> = GAME.to_vec();
    v2_files[0] = ("bin/game", b"01234567ABCDEFGHXYZ");
    write_version(&app, "v2", &v2_files);
    app.post_form("/admin/scan", &[]).await;
    let v2 = version_named(&app, "v2").await;
    assert_eq!(v2.content_store.as_deref(), Some("disk2"));
    assert_eq!(
        count_blobs(&store_path),
        after_v1 + 1,
        "only the changed chunk"
    );

    // Removing v1 frees what only it used, after the grace period.
    app.post_form(&format!("/admin/versions/{}/delete", v1.id), &[])
        .await;
    assert_eq!(
        ferric::library::content::collect_garbage(&app.pool, &app.stores())
            .await
            .unwrap(),
        0,
        "too recent"
    );
    sqlx::query("UPDATE blobs SET created_at = '2020-01-01T00:00:00Z'")
        .execute(&app.pool)
        .await
        .unwrap();

    // A blob something still uses is never removed, even when asked for
    // directly (the garbage list may be out of date by then).
    let store = app.stores().get("disk2").unwrap();
    let used: String =
        sqlx::query_scalar("SELECT hash FROM version_blobs WHERE version_id = ? LIMIT 1")
            .bind(&v2.id)
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert!(
        !ferric::library::content::remove_if_unused(&app.pool, &store, &used)
            .await
            .unwrap()
    );

    // Nor is one a copy into the store is relying on (pinned).
    let unused: String = sqlx::query_scalar(
        "SELECT hash FROM blobs WHERE hash NOT IN (SELECT hash FROM version_blobs)",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let pin = ferric::library::content::pin_blobs("disk2", [unused.clone()].into()).await;
    assert_eq!(
        ferric::library::content::collect_garbage(&app.pool, &app.stores())
            .await
            .unwrap(),
        0,
        "pinned"
    );
    drop(pin);

    let removed = ferric::library::content::collect_garbage(&app.pool, &app.stores())
        .await
        .unwrap();
    assert_eq!(removed, 1, "the chunk only v1 had");
    assert_eq!(count_blobs(&store_path), after_v1);
    let downloaded = download(&app, &token, &v2.id).await;
    assert_eq!(downloaded["bin/game"], b"01234567ABCDEFGHXYZ");
}

#[rocket::async_test]
async fn files_changed_after_indexing_are_not_copied() {
    let app = TestApp::with_layout(layout()).await;
    app.user("admin", true).await;
    app.login("admin").await;
    write_version(&app, "v1", GAME);
    app.post_form("/admin/scan", &[]).await;
    let id: String = sqlx::query_scalar("SELECT id FROM game_versions WHERE name = 'v1'")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(app.wait_for_manifest(&id).await, "ready");
    // Without library storage the folder is the source: nothing copied.
    let version = ferric::library::get_version(&app.pool, &id).await.unwrap();
    assert!(version.content_store.is_none() && version.content_error.is_none());

    // Edited in place, same size: the copy notices and refuses.
    app.write_file("Game/v1/bin/game", b"0123456789abcdefXYz");
    let store_dir = tempfile::tempdir().unwrap();
    let mut config = app.config();
    config.storage.push(disk("disk2", store_dir.path()));
    config.libraries[0].storage = Some("disk2".into());
    let stores = ferric::storage::Stores::load(&app.pool, &config)
        .await
        .unwrap();
    ferric::library::content::ingest(&app.pool, &config, &stores, &id)
        .await
        .unwrap();
    let version = ferric::library::get_version(&app.pool, &id).await.unwrap();
    assert!(version.content_store.is_none());
    assert!(version.content_error.unwrap().contains("changed"));
    let (status, _) = app
        .get_text(&format!("/admin/games/{}", version.game_id))
        .await;
    assert_eq!(status, Status::Ok);
}
