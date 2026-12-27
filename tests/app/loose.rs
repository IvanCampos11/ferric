//! Games stored as loose files: ROMs and disc images, one game per file.

use rocket::http::Status;

use super::{bearer, location, TestApp};

async fn scan(app: &TestApp) {
    let response = app.post_form("/admin/scan", &[]).await;
    assert_eq!(location(&response), "/admin/libraries");
}

async fn game_titled(app: &TestApp, title: &str) -> ferric::library::Game {
    ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.game)
        .find(|game| game.title == title)
        .unwrap_or_else(|| panic!("no game titled {title}"))
}

async fn only_version(app: &TestApp, game_id: &str) -> ferric::library::Version {
    let mut versions = ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap();
    assert_eq!(versions.len(), 1);
    versions.remove(0)
}

async fn manifest_paths(app: &TestApp, version_id: &str) -> Vec<String> {
    assert_eq!(app.wait_for_manifest(version_id).await, "ready");
    ferric::library::load_manifest(&app.pool, &Default::default(), version_id)
        .await
        .unwrap()
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect()
}

#[rocket::async_test]
async fn scan_imports_each_game_file_as_a_game() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;

    app.write_file("Sky Pilot (USA) [!].sfc", b"sky-pilot");
    app.write_file("Moss Garden (Europe).gba", b"moss");
    app.write_file("notes.txt", b"not a game");
    app.write_file(
        "ps1/Tide Runner (USA).cue",
        b"FILE \"Tide Runner (USA).bin\" BINARY\n",
    );
    app.write_file("ps1/Tide Runner (USA).bin", b"tide-data");
    app.write_file("ps1/Other Disc.bin", b"stray track");
    app.write_file("Hidden Signal (Japan).iso", b"iso!");
    app.write_file("Manual Game/v1/run.sh", b"#!/bin/sh");
    scan(&app).await;

    let mut titles: Vec<String> = ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.game.title)
        .collect();
    titles.sort();
    assert_eq!(titles, vec!["Moss Garden", "Sky Pilot", "Tide Runner"]);

    let sky = game_titled(&app, "Sky Pilot").await;
    assert_eq!(sky.loose_dir.as_deref(), Some(""));
    assert_eq!(sky.folder, "Sky Pilot (USA) [!].sfc");
    let version = only_version(&app, &sky.id).await;
    assert_eq!(version.platform, "snes");
    assert_eq!(version.launch_command, "\"Sky Pilot (USA) [!].sfc\"");
    assert_eq!(
        manifest_paths(&app, &version.id).await,
        vec!["Sky Pilot (USA) [!].sfc"],
        "only the game's own file, not the rest of the library"
    );
    assert!(
        ferric::library::get_version(&app.pool, &version.id)
            .await
            .unwrap()
            .is_current
    );

    // The console folder decides; the .cue brings its track along.
    let tide = game_titled(&app, "Tide Runner").await;
    assert_eq!(tide.loose_dir.as_deref(), Some("ps1"));
    let version = only_version(&app, &tide.id).await;
    assert_eq!(version.platform, "ps1");
    assert_eq!(
        manifest_paths(&app, &version.id).await,
        vec!["Tide Runner (USA).bin", "Tide Runner (USA).cue"]
    );

    // Downloads serve the file from the console folder.
    let token = app.pair_client("Deck").await;
    let (status, body) = app
        .api_get(
            &format!("/api/v1/client/versions/{}/manifest", version.id),
            &token,
        )
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(
        body["manifest"]["files"][0]["path"],
        "Tide Runner (USA).bin"
    );
    let chunks = body["manifest"]["files"][0]["chunks"]
        .as_array()
        .unwrap()
        .len();
    let mut bytes = Vec::new();
    for index in 0..chunks {
        let response = app
            .client
            .get(format!(
                "/api/v1/client/versions/{}/files/0/chunks/{index}",
                version.id
            ))
            .header(bearer(&token))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        bytes.extend(response.into_bytes().await.unwrap());
    }
    assert_eq!(bytes, b"tide-data");

    // The ambiguous .iso waits for a console; the ps1 folder isn't offered
    // as a game folder, the plain game folder still is.
    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(page.contains("Hidden Signal (Japan).iso"), "{page}");
    assert!(page.contains("needs a console"), "{page}");
    assert!(page.contains("value=\"Manual Game\""), "{page}");
    assert!(!page.contains("name=\"folder\" value=\"ps1\""), "{page}");
    assert!(
        page.contains("2 folder(s) or file(s) need a manual import"),
        "{page}"
    );

    // Scanning again imports nothing new.
    scan(&app).await;
    assert_eq!(
        ferric::library::list_games(&app.pool, true)
            .await
            .unwrap()
            .len(),
        3
    );

    // Importing it by hand with a console.
    let form = [
        ("library_id", "main"),
        ("path", "Hidden Signal (Japan).iso"),
        ("platform", ""),
        ("title", "Hidden Signal"),
    ];
    let response = app.post_form("/admin/libraries/import-file", &form).await;
    assert_eq!(
        location(&response),
        "/admin/libraries",
        "a console is required"
    );
    let mut form = form;
    form[2] = ("platform", "ps2");
    let response = app.post_form("/admin/libraries/import-file", &form).await;
    assert!(location(&response).starts_with("/admin/games/game_"));
    let hidden = game_titled(&app, "Hidden Signal").await;
    let version = only_version(&app, &hidden.id).await;
    assert_eq!(version.platform, "ps2");
    assert_eq!(
        manifest_paths(&app, &version.id).await,
        vec!["Hidden Signal (Japan).iso"]
    );

    // Paths outside the library or not game files are refused.
    for path in ["../etc/passwd", "notes.txt", "ps1/Other Disc.bin"] {
        let response = app
            .post_form(
                "/admin/libraries/import-file",
                &[
                    ("library_id", "main"),
                    ("path", path),
                    ("platform", "ps1"),
                    ("title", "x"),
                ],
            )
            .await;
        assert_eq!(location(&response), "/admin/libraries", "{path}");
    }
    assert_eq!(
        ferric::library::list_games(&app.pool, true)
            .await
            .unwrap()
            .len(),
        4
    );
}

#[rocket::async_test]
async fn deleting_a_loose_game_removes_only_its_files() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("gba/Sky Pilot.gba", b"sky");
    app.write_file("gba/Moss Garden.gba", b"moss");
    scan(&app).await;
    let sky = game_titled(&app, "Sky Pilot").await;
    let version = only_version(&app, &sky.id).await;
    assert_eq!(app.wait_for_manifest(&version.id).await, "ready");

    let response = app
        .post_form(
            &format!("/admin/games/{}/delete", sky.id),
            &[("confirm", &sky.slug), ("delete_files", "true")],
        )
        .await;
    assert_eq!(location(&response), "/admin/games");
    // A loose game's files go when it is removed for good.
    assert!(app.library_path().join("gba/Sky Pilot.gba").exists());
    ferric::library::trash::purge_game(&app.pool, &app.config(), &app.stores(), &sky.id)
        .await
        .unwrap();
    assert!(!app.library_path().join("gba/Sky Pilot.gba").exists());
    assert!(app.library_path().join("gba/Moss Garden.gba").exists());

    // Deleting without the files keeps it out of automatic import.
    let moss = game_titled(&app, "Moss Garden").await;
    app.post_form(
        &format!("/admin/games/{}/delete", moss.id),
        &[("confirm", &moss.slug)],
    )
    .await;
    ferric::library::trash::purge_game(&app.pool, &app.config(), &app.stores(), &moss.id)
        .await
        .unwrap();
    scan(&app).await;
    assert!(ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .is_empty());
    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(page.contains("Moss Garden.gba") && page.contains("deleted earlier"));
}
