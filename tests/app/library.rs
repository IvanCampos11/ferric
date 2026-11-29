use rocket::http::Status;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{bearer, location, TestApp};

const GAME_BYTES: &[u8] = b"0123456789"; // 3 chunks at chunk size 4

/// Admin imports "My Game" with one linux version and waits for indexing.
/// Returns (game_id, version_id).
async fn import_sample(app: &TestApp) -> (String, String) {
    app.write_file("My Game/v1.0/bin/game", GAME_BYTES);
    app.write_file("My Game/v1.0/readme.txt", b"hi");

    let (status, admin_page) = app.get_text("/admin/libraries").await;
    assert_eq!(status, Status::Ok);
    assert!(admin_page.contains("My Game"));

    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "My Game"),
                ("title", "My Game"),
            ],
        )
        .await;
    let game_page = location(&response);
    assert!(game_page.starts_with("/admin/games/game_"), "{game_page}");
    let game_id = game_page
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string();

    let (_, page) = app.get_text(&game_page).await;
    assert!(
        page.contains("v1.0"),
        "unimported version should be offered"
    );

    let response = app
        .post_form(
            &format!("/admin/games/{game_id}/versions"),
            &[
                ("name", "v1.0"),
                ("platform", "linux"),
                ("launch_command", "bin/game --fullscreen"),
                ("setup_command", ""),
            ],
        )
        .await;
    assert_eq!(location(&response), game_page);

    let versions = ferric::library::list_versions(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(versions.len(), 1);
    let version_id = versions[0].id.clone();
    assert_eq!(app.wait_for_manifest(&version_id).await, "ready");
    (game_id, version_id)
}

#[rocket::async_test]
async fn import_index_and_download() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (game_id, version_id) = import_sample(&app).await;
    let token = app.pair_client("Desktop").await;

    let (status, library) = app.api_get("/api/v1/client/library", &token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(library.as_array().unwrap().len(), 1);
    assert_eq!(library[0]["slug"], "my-game");
    assert_eq!(
        library[0]["versions"][0]["launch_command"],
        "bin/game --fullscreen"
    );
    assert_eq!(library[0]["versions"][0]["total_size"], 12);

    let (status, detail) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(detail["versions"][0]["id"], version_id.as_str());

    let (status, body) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/manifest"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Ok);
    let manifest = &body["manifest"];
    assert_eq!(manifest["chunk_size"], 4);
    let files = manifest["files"].as_array().unwrap();
    assert_eq!(files[0]["path"], "bin/game");
    assert_eq!(files[0]["chunks"].as_array().unwrap().len(), 3);

    // Download every chunk of bin/game, verify hashes, and reassemble.
    let mut assembled = Vec::new();
    for (index, expected_hash) in files[0]["chunks"].as_array().unwrap().iter().enumerate() {
        let response = app
            .client
            .get(format!(
                "/api/v1/client/versions/{version_id}/files/0/chunks/{index}"
            ))
            .header(bearer(&token))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let header_hash = response
            .headers()
            .get_one("X-Ferric-Chunk-Sha256")
            .unwrap()
            .to_string();
        let bytes = response.into_bytes().await.unwrap();
        assert_eq!(hex::encode(Sha256::digest(&bytes)), header_hash);
        assert_eq!(expected_hash.as_str().unwrap(), header_hash);
        assembled.extend(bytes);
    }
    assert_eq!(assembled, GAME_BYTES);

    // Out-of-range indexes are plain 404s.
    for uri in [
        format!("/api/v1/client/versions/{version_id}/files/0/chunks/3"),
        format!("/api/v1/client/versions/{version_id}/files/9/chunks/0"),
    ] {
        let (status, _) = app.api_get(&uri, &token).await;
        assert_eq!(status, Status::NotFound, "{uri}");
    }

    // Chunks need a client token, not just a browser session.
    let response = app
        .client
        .get(format!(
            "/api/v1/client/versions/{version_id}/files/0/chunks/0"
        ))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Unauthorized);
}

#[rocket::async_test]
async fn changed_files_are_detected_until_reindexed() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (_, version_id) = import_sample(&app).await;
    let token = app.pair_client("Desktop").await;

    app.write_file("My Game/v1.0/bin/game", b"a different size now");
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/files/0/chunks/0"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Conflict);

    app.post_form(&format!("/admin/versions/{version_id}/rescan"), &[])
        .await;
    assert_eq!(app.wait_for_manifest(&version_id).await, "ready");
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/files/0/chunks/0"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Ok);
}

#[rocket::async_test]
async fn rejects_paths_outside_the_library() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Real/v1/x", b"x");

    for folder in ["..", "../..", "Real/v1", "/etc", "Missing"] {
        let response = app
            .post_form(
                "/admin/games/import",
                &[("library_id", "main"), ("folder", folder), ("title", "t")],
            )
            .await;
        assert_eq!(
            location(&response),
            "/admin/libraries",
            "folder {folder:?} should be refused"
        );
    }
    let response = app
        .post_form(
            "/admin/games/import",
            &[("library_id", "other"), ("folder", "Real"), ("title", "t")],
        )
        .await;
    assert_eq!(location(&response), "/admin/libraries");
    assert!(ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .is_empty());

    // Version folders and launch commands are checked too.
    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "Real"),
                ("title", "Real"),
            ],
        )
        .await;
    let game_page = location(&response);
    for (name, command) in [("..", "x"), ("v1", "../../bin/sh"), ("v1", "/bin/sh")] {
        app.post_form(
            &format!("{game_page}/versions"),
            &[
                ("name", name),
                ("platform", "linux"),
                ("launch_command", command),
            ],
        )
        .await;
    }
    let game_id = game_page
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap();
    assert!(ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[rocket::async_test]
async fn symlinked_folders_are_ignored() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(outside.path().join("v1")).unwrap();
    std::os::unix::fs::symlink(outside.path(), app.library_path().join("Sneaky")).unwrap();

    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(!page.contains("Sneaky"));
    let response = app
        .post_form(
            "/admin/games/import",
            &[("library_id", "main"), ("folder", "Sneaky"), ("title", "x")],
        )
        .await;
    assert_eq!(location(&response), "/admin/libraries");
}

#[rocket::async_test]
async fn archived_games_disappear_for_clients() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (game_id, version_id) = import_sample(&app).await;
    let token = app.pair_client("Desktop").await;

    app.post_form(&format!("/admin/games/{game_id}/archive"), &[])
        .await;
    let (_, library) = app.api_get("/api/v1/client/library", &token).await;
    assert!(library.as_array().unwrap().is_empty());
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/manifest"),
            &token,
        )
        .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn playtime_is_recorded_and_shown() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (game_id, _) = import_sample(&app).await;
    let token = app.pair_client("Desktop").await;

    let (status, _) = app
        .api_post(
            "/api/v1/client/playtime",
            Some(&token),
            json!({ "game_id": game_id, "started_at": "2026-11-20T18:00:00Z", "duration_seconds": 5400 }),
        )
        .await;
    assert_eq!(status, Status::NoContent);
    let (_, page) = app.get_text("/games/my-game").await;
    assert!(page.contains("1h 30m"), "{page}");

    let (status, _) = app
        .api_post(
            "/api/v1/client/playtime",
            Some(&token),
            json!({ "game_id": "nope", "started_at": "2026-11-20T18:00:00Z", "duration_seconds": 1 }),
        )
        .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn game_details_can_be_edited() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    let (game_id, _) = import_sample(&app).await;

    app.post_form(
        &format!("/admin/games/{game_id}"),
        &[
            ("title", "My Game GOTY"),
            ("slug", "My Game GOTY"),
            ("description", "Best game."),
        ],
    )
    .await;
    let (status, page) = app.get_text("/games/my-game-goty").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Best game."));
}
