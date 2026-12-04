//! Release channels, the "current" version, deltas and Content-Length.

use rocket::http::Status;

use super::{bearer, location, TestApp};

async fn import_version(app: &TestApp, game_id: &str, fields: &[(&str, &str)]) -> String {
    let mut all = vec![("platform", "linux"), ("launch_command", "game")];
    all.extend_from_slice(fields);
    let response = app
        .post_form(&format!("/admin/games/{game_id}/versions"), &all)
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    let name = fields.iter().find(|(k, _)| *k == "name").unwrap().1;
    let version = ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.name == name)
        .unwrap();
    assert_eq!(app.wait_for_manifest(&version.id).await, "ready");
    version.id
}

async fn current_flags(app: &TestApp, game_id: &str) -> Vec<(String, String, bool)> {
    let mut flags: Vec<_> = ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .map(|v| (v.name, v.channel, v.is_current))
        .collect();
    flags.sort();
    flags
}

async fn setup(app: &TestApp) -> String {
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Game/v1/game", b"aaaabbbbcccc");
    app.write_file("Game/v1/data.bin", b"same");
    app.write_file("Game/v2/game", b"aaaaBBBBcccc");
    app.write_file("Game/v2/data.bin", b"same");
    app.write_file("Game/v3-beta/game", b"zzzz");
    app.write_file("Game/v4/game", b"aaaa");
    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "Game"),
                ("title", "Game"),
            ],
        )
        .await;
    location(&response)
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string()
}

fn flag(name: &str, channel: &str, current: bool) -> (String, String, bool) {
    (name.into(), channel.into(), current)
}

#[rocket::async_test]
async fn current_versions_follow_imports_and_admin_choices() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;

    // The first ready version becomes current even without asking.
    let v1 = import_version(&app, &game_id, &[("name", "v1")]).await;
    // A new version that asks to be current replaces it.
    import_version(&app, &game_id, &[("name", "v2"), ("make_current", "true")]).await;
    // Beta has its own current version.
    import_version(&app, &game_id, &[("name", "v3-beta"), ("channel", "beta")]).await;
    // Not asking to be current leaves stable alone.
    let v4 = import_version(&app, &game_id, &[("name", "v4")]).await;

    assert_eq!(
        current_flags(&app, &game_id).await,
        vec![
            flag("v1", "stable", false),
            flag("v2", "stable", true),
            flag("v3-beta", "beta", true),
            flag("v4", "stable", false),
        ]
    );

    // Admin picks v4; then removes it, so the newest remaining stable (v2)
    // takes over automatically.
    app.post_form(&format!("/admin/versions/{v4}/current"), &[])
        .await;
    assert!(current_flags(&app, &game_id)
        .await
        .contains(&flag("v4", "stable", true)));
    app.post_form(&format!("/admin/versions/{v4}/delete"), &[])
        .await;
    assert!(current_flags(&app, &game_id)
        .await
        .contains(&flag("v2", "stable", true)));

    // Moving v1 to beta doesn't steal beta's current version.
    app.post_form(
        &format!("/admin/versions/{v1}"),
        &[("channel", "beta"), ("launch_command", "game --safe")],
    )
    .await;
    let v1_row = ferric::library::get_version(&app.pool, &v1).await.unwrap();
    assert_eq!(v1_row.launch_command, "game --safe");
    assert_eq!(
        current_flags(&app, &game_id).await,
        vec![
            flag("v1", "beta", false),
            flag("v2", "stable", true),
            flag("v3-beta", "beta", true),
        ]
    );

    // Clients see the flags.
    let token = app.pair_client("Desktop").await;
    let (_, game) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    let current: Vec<&str> = game["versions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["is_current"] == true)
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(current.len(), 2);
    assert!(current.contains(&"v2") && current.contains(&"v3-beta"));
}

#[rocket::async_test]
async fn delta_lists_changed_chunks_only() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let v1 = import_version(&app, &game_id, &[("name", "v1")]).await;
    let v2 = import_version(&app, &game_id, &[("name", "v2")]).await;
    let token = app.pair_client("Desktop").await;

    let (status, delta) = app
        .api_get(
            &format!("/api/v1/client/versions/{v2}/delta?from={v1}"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Ok, "{delta}");
    assert_eq!(delta["from"], v1.as_str());
    assert_eq!(delta["download_bytes"], 4);
    let files = delta["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "game");
    assert_eq!(files[0]["chunks"], serde_json::json!([1]));
    assert!(delta["removed"].as_array().unwrap().is_empty());

    // Versions of different games can't be compared.
    app.write_file("Other/v1/x", b"x");
    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "Other"),
                ("title", "Other"),
            ],
        )
        .await;
    let other = location(&response)
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string();
    let other_v1 = import_version(&app, &other, &[("name", "v1")]).await;
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{v2}/delta?from={other_v1}"),
            &token,
        )
        .await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn chunks_have_content_length() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let v1 = import_version(&app, &game_id, &[("name", "v1")]).await;
    let token = app.pair_client("Desktop").await;

    // data.bin is file 0 (sorted), "game" is file 1 with chunks of 4 bytes.
    let response = app
        .client
        .get(format!("/api/v1/client/versions/{v1}/files/1/chunks/2"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    // The body is sized, so hyper sends `Content-Length: 4` on the wire
    // (the local test client doesn't materialise that header).
    assert_eq!(response.body().preset_size(), Some(4));
    assert_eq!(
        response.headers().get_one("X-Ferric-Chunk-Length"),
        Some("4")
    );
    assert_eq!(response.into_bytes().await.unwrap(), b"cccc");
}

#[rocket::async_test]
async fn reindexing_keeps_versions_downloadable_and_newest_request_wins() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let v1 = import_version(&app, &game_id, &[("name", "v1")]).await;

    // A ready version stays ready while it's re-indexed.
    ferric::library::request_reindex(&app.pool, &v1)
        .await
        .unwrap();
    let version = ferric::library::get_version(&app.pool, &v1).await.unwrap();
    assert!(version.is_ready() && version.reindexing);
    let token = app.pair_client("PC").await;
    let (status, _) = app
        .api_get(&format!("/api/v1/client/versions/{v1}/manifest"), &token)
        .await;
    assert_eq!(status, Status::Ok, "still downloadable");

    // A build for an older request is thrown away; the newest one is kept.
    let generation = version.index_generation;
    ferric::library::request_reindex(&app.pool, &v1)
        .await
        .unwrap();
    let dir = app.library_path().join("Game/v1");
    let manifest = ferric::library::manifest::generate(&dir, app.config().manifest_layout).unwrap();
    assert!(
        !ferric::library::store_indexed_manifest(&app.pool, &v1, &manifest, generation)
            .await
            .unwrap()
    );
    ferric::library::store_manifest_failure(&app.pool, &v1, "stale build", generation)
        .await
        .unwrap();
    let version = ferric::library::get_version(&app.pool, &v1).await.unwrap();
    assert!(
        version.is_ready() && version.reindexing,
        "stale results change nothing"
    );
    assert!(ferric::library::store_indexed_manifest(
        &app.pool,
        &v1,
        &manifest,
        version.index_generation
    )
    .await
    .unwrap());
    assert!(
        !ferric::library::get_version(&app.pool, &v1)
            .await
            .unwrap()
            .reindexing
    );
}
