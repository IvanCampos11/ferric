//! Removing old versions: the confirmation page, what it frees, and the
//! "keep the newest N" settings.

use ferric::library::cleanup;

use super::content::{disk, version_named, write_version};
use super::uploads::{download, layout, GAME};
use super::{location, TestApp};

async fn total_blob_bytes(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(SUM(size), 0) FROM blobs")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

async fn version_blob_bytes(app: &TestApp, version_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(b.size), 0) FROM version_blobs vb
         JOIN blobs b ON b.hash = vb.hash WHERE vb.version_id = ?",
    )
    .bind(version_id)
    .fetch_one(&app.pool)
    .await
    .unwrap()
}

async fn version_names(app: &TestApp, game_id: &str) -> Vec<String> {
    ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .map(|v| v.name)
        .collect()
}

#[rocket::async_test]
async fn deleting_an_old_version_frees_only_what_it_alone_used() {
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
    let mut v2_files: Vec<(&str, &[u8])> = GAME.to_vec();
    v2_files[0] = ("bin/game", b"01234567ABCDEFGHXYZ");
    write_version(&app, "v2", &v2_files);
    app.post_form("/admin/scan", &[]).await;
    let v2 = version_named(&app, "v2").await;
    assert!(
        ferric::library::get_version(&app.pool, &v2.id)
            .await
            .unwrap()
            .is_current
    );

    // Shared blobs don't count; both together free everything.
    let freed_v1 = cleanup::freed_bytes(&app.pool, std::slice::from_ref(&v1.id))
        .await
        .unwrap();
    assert!(freed_v1 > 0);
    assert!(freed_v1 < version_blob_bytes(&app, &v1.id).await);
    let both = cleanup::freed_bytes(&app.pool, &[v1.id.clone(), v2.id.clone()])
        .await
        .unwrap();
    assert_eq!(both, total_blob_bytes(&app).await);

    // The confirmation page says what goes.
    let (_, page) = app
        .get_text(&format!("/admin/versions/{}/delete", v1.id))
        .await;
    assert!(page.contains("Delete version v1"), "{page}");
    assert!(page.contains("Frees in storage"), "{page}");
    assert!(page.contains("Also delete the folder"), "{page}");
    let (_, game_page) = app.get_text(&format!("/admin/games/{}", v1.game_id)).await;
    assert!(game_page.contains(&format!("/admin/versions/{}/delete", v1.id)));

    let response = app
        .post_form(
            &format!("/admin/versions/{}/delete", v1.id),
            &[("delete_folder", "true")],
        )
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    assert!(!app.library_path().join("Game/v1").exists());
    assert!(app.library_path().join("Game/v2").exists());
    assert_eq!(version_names(&app, &v1.game_id).await, vec!["v2"]);

    // The regular garbage collection then frees exactly that.
    let before = total_blob_bytes(&app).await;
    sqlx::query("UPDATE blobs SET created_at = '2020-01-01T00:00:00Z'")
        .execute(&app.pool)
        .await
        .unwrap();
    ferric::library::content::collect_garbage(&app.pool, &app.stores())
        .await
        .unwrap();
    assert_eq!(total_blob_bytes(&app).await, before - freed_v1);
    let downloaded = download(&app, &token, &v2.id).await;
    assert_eq!(downloaded["bin/game"], b"01234567ABCDEFGHXYZ");
}

#[rocket::async_test]
async fn keeping_the_newest_versions() {
    let app = TestApp::with_layout(layout()).await;
    app.user("admin", true).await;
    app.login("admin").await;
    for (name, body) in [
        ("v1", b"sky-1".as_slice()),
        ("v2", b"sky-2"),
        ("v3", b"sky-3"),
    ] {
        write_version(&app, name, &[("bin/game", body)]);
        app.post_form("/admin/scan", &[]).await;
        let id: String = sqlx::query_scalar("SELECT id FROM game_versions WHERE name = ?")
            .bind(name)
            .fetch_one(&app.pool)
            .await
            .unwrap();
        assert_eq!(app.wait_for_manifest(&id).await, "ready");
    }
    let game_id: String = sqlx::query_scalar("SELECT id FROM games")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    let back = format!("/admin/games/{game_id}?tab=versions");

    // Nothing is removed by default.
    assert_eq!(
        cleanup::prune_all(&app.pool, &app.config()).await.unwrap(),
        0
    );

    // Bad values are refused.
    let response = app
        .post_form(
            &format!("/admin/games/{game_id}/keep-versions"),
            &[("keep", "lots")],
        )
        .await;
    assert_eq!(location(&response), back);
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.keep_versions, None);

    // The server-wide default applies to games without their own setting.
    app.post_form("/admin/old-versions/keep", &[("keep", "2")])
        .await;
    assert_eq!(cleanup::default_keep(&app.pool).await.unwrap(), 2);
    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(page.contains("1 old version(s) of 1 game(s)"), "{page}");
    let (_, page) = app.get_text(&back).await;
    assert!(page.contains("Would remove <strong>v1</strong>"), "{page}");
    app.post_form("/admin/old-versions/prune", &[]).await;
    assert_eq!(version_names(&app, &game_id).await, vec!["v3", "v2"]);

    // A game's own setting wins. The current version always stays, even
    // when it isn't among the newest.
    app.post_form(
        &format!("/admin/games/{game_id}/keep-versions"),
        &[("keep", "1")],
    )
    .await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.keep_versions, Some(1));
    // Two steps: one current version per platform/channel is enforced row
    // by row, so clear first.
    let set_current = |name: &'static str| {
        let pool = app.pool.clone();
        async move {
            sqlx::query("UPDATE game_versions SET is_current = 0")
                .execute(&pool)
                .await?;
            sqlx::query("UPDATE game_versions SET is_current = 1 WHERE name = ?")
                .bind(name)
                .execute(&pool)
                .await
        }
    };
    set_current("v2").await.unwrap();
    let prune = format!("/admin/games/{game_id}/prune-versions");
    let response = app.post_form(&prune, &[]).await;
    assert_eq!(location(&response), back);
    assert_eq!(version_names(&app, &game_id).await, vec!["v3", "v2"]);
    set_current("v3").await.unwrap();
    app.post_form(&prune, &[]).await;
    assert_eq!(version_names(&app, &game_id).await, vec!["v3"]);

    // Folders of removed versions stay on disk, skipped by auto-import.
    assert!(app.library_path().join("Game/v1").exists());
    assert!(app.library_path().join("Game/v2").exists());
    app.post_form("/admin/scan", &[]).await;
    assert_eq!(version_names(&app, &game_id).await, vec!["v3"]);

    // Empty: back to the server-wide default.
    app.post_form(
        &format!("/admin/games/{game_id}/keep-versions"),
        &[("keep", "")],
    )
    .await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.keep_versions, None);
}
