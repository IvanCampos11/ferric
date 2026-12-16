//! Automatic imports from ferric.version.toml / ferric.game.toml.

use super::TestApp;

#[rocket::async_test]
async fn scan_imports_described_folders_only() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;

    app.write_file(
        "auto-game/ferric.game.toml",
        b"title = \"Auto Game\"\nsteam_app_id = 42\n",
    );
    app.write_file(
        "auto-game/1.0/ferric.version.toml",
        b"platform = \"windows\"\nlaunch = \"Game.exe -w\"\nchannel = \"beta\"\n",
    );
    app.write_file("auto-game/1.0/Game.exe", b"MZ....");
    app.write_file("auto-game/1.1-wip/Game.exe", b"MZ....");
    app.write_file("Manual Game/v1/run.sh", b"#!/bin/sh");
    app.write_file(
        "Broken/v1/ferric.version.toml",
        b"platform = \"amiga\"\nlaunch = \"x\"\n",
    );

    let response = app.post_form("/admin/scan", &[]).await;
    assert_eq!(super::location(&response), "/admin/libraries");

    let games = ferric::library::list_games(&app.pool, true).await.unwrap();
    let titles: Vec<&str> = games.iter().map(|g| g.game.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Auto Game"],
        "only described folders are imported"
    );
    let game = &games[0].game;
    assert_eq!(game.steam_app_id, Some(42));

    let versions = ferric::library::list_versions(&app.pool, &game.id)
        .await
        .unwrap();
    assert_eq!(versions.len(), 1);
    let version = &versions[0];
    assert_eq!(version.platform, "windows");
    assert_eq!(version.channel, "beta");
    assert_eq!(version.launch_command, "Game.exe -w");
    assert_eq!(app.wait_for_manifest(&version.id).await, "ready");

    // The description file isn't shipped to clients.
    let manifest = ferric::library::load_manifest(&app.pool, &Default::default(), &version.id)
        .await
        .unwrap();
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["Game.exe"]);
    assert!(
        ferric::library::get_version(&app.pool, &version.id)
            .await
            .unwrap()
            .is_current
    );

    // Dashboard reports what still needs a human: "Manual Game" and the
    // undescribed 1.1-wip version; plus the broken spec as a problem.
    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(
        page.contains("2 folder(s) or file(s) need a manual import"),
        "{page}"
    );
    assert!(
        page.contains("ferric.version.toml"),
        "the TOML error should be listed"
    );

    // Scanning again changes nothing.
    app.post_form("/admin/scan", &[]).await;
    assert_eq!(
        ferric::library::list_games(&app.pool, true)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ferric::library::list_versions(&app.pool, &game.id)
            .await
            .unwrap()
            .len(),
        1
    );

    // A new described version of an imported game is picked up and,
    // asking to be current (the default), replaces the old one.
    app.write_file(
        "auto-game/1.2/ferric.version.toml",
        b"platform = \"windows\"\nlaunch = \"Game.exe\"\nchannel = \"beta\"\n",
    );
    app.write_file("auto-game/1.2/Game.exe", b"MZ.....");
    app.post_form("/admin/scan", &[]).await;
    let versions = ferric::library::list_versions(&app.pool, &game.id)
        .await
        .unwrap();
    let newest = versions.iter().find(|v| v.name == "1.2").unwrap();
    assert_eq!(app.wait_for_manifest(&newest.id).await, "ready");
    let current: Vec<String> = ferric::library::list_versions(&app.pool, &game.id)
        .await
        .unwrap()
        .into_iter()
        .filter(|v| v.is_current)
        .map(|v| v.name)
        .collect();
    assert_eq!(current, vec!["1.2"]);
}

#[rocket::async_test]
async fn folders_still_being_copied_wait_for_the_next_scan() {
    let app = TestApp::with_config(|config| config.scan.settle_seconds = 3600).await;
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Game/ferric.game.toml", b"title = \"Game\"\n");
    app.write_file(
        "Game/v1/ferric.version.toml",
        b"platform = \"linux\"\nlaunch = \"game\"\n",
    );
    app.write_file("Game/v1/game", b"half of the bytes");

    app.post_form("/admin/scan", &[]).await;
    let game = ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .remove(0)
        .game;
    assert!(ferric::library::list_versions(&app.pool, &game.id)
        .await
        .unwrap()
        .is_empty());
    let (_, page) = app.get_text("/admin/libraries").await;
    assert!(page.contains("still being copied"), "{page}");

    // An hour later nothing has changed: it's complete.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    for entry in walkdir::WalkDir::new(app.library_path().join("Game/v1")) {
        let path = entry.unwrap().into_path();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    app.post_form("/admin/scan", &[]).await;
    assert_eq!(
        ferric::library::list_versions(&app.pool, &game.id)
            .await
            .unwrap()
            .len(),
        1
    );
}
