//! Deleting games and versions, and keeping auto-import from undoing it.

use ferric::library::{self, ImageKind};
use rocket::http::Status;

use super::{location, TestApp};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really a png but the magic is right";

fn describe(app: &TestApp, folder: &str, versions: &[&str]) {
    app.write_file(
        &format!("{folder}/ferric.game.toml"),
        format!("title = \"{folder}\"\n").as_bytes(),
    );
    for version in versions {
        app.write_file(
            &format!("{folder}/{version}/ferric.version.toml"),
            b"platform = \"linux\"\nlaunch = \"game\"\n",
        );
        app.write_file(&format!("{folder}/{version}/game"), b"bytes");
    }
}

async fn scan(app: &TestApp) {
    let response = app.post_form("/admin/scan", &[]).await;
    assert_eq!(location(&response), "/admin/libraries");
}

async fn games(app: &TestApp) -> Vec<library::Game> {
    library::list_games(&app.pool, true)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.game)
        .collect()
}

async fn version_names(app: &TestApp, game_id: &str) -> Vec<String> {
    let mut names: Vec<String> = library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .map(|v| v.name)
        .collect();
    names.sort();
    names
}

#[rocket::async_test]
async fn deleting_a_game_keeps_files_and_stops_auto_import() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    describe(&app, "Doomed", &["v1", "v2"]);
    scan(&app).await;
    let game = games(&app).await.remove(0);
    assert_eq!(version_names(&app, &game.id).await, vec!["v1", "v2"]);

    let cover = ferric::assets::store_image(&app.stores(), PNG)
        .await
        .unwrap();
    library::set_game_image(
        &app.pool,
        &app.stores(),
        &game.id,
        ImageKind::Cover,
        Some(&cover),
    )
    .await
    .unwrap();
    let cover_path = app.config().data_dir.join("assets").join(&cover);
    assert!(cover_path.exists());

    // The slug must be typed to confirm.
    let uri = format!("/admin/games/{}/delete", game.id);
    let response = app.post_form(&uri, &[("confirm", "nope")]).await;
    assert_eq!(
        location(&response),
        format!("/admin/games/{}?tab=settings", game.id)
    );
    assert_eq!(games(&app).await.len(), 1);

    let response = app.post_form(&uri, &[("confirm", &game.slug)]).await;
    assert_eq!(location(&response), "/admin/games");
    assert!(games(&app).await.is_empty());
    assert!(
        cover_path.exists(),
        "artwork stays while the game is in the trash"
    );
    library::trash::purge_game(&app.pool, &app.config(), &app.stores(), &game.id)
        .await
        .unwrap();
    assert!(!cover_path.exists(), "unused artwork is removed");
    assert!(app.library_path().join("Doomed/v1/game").exists());
    let (status, _) = app.get_text(&format!("/admin/games/{}", game.id)).await;
    assert_eq!(status, Status::NotFound);

    // Auto-import leaves it alone, and the dashboard says why.
    scan(&app).await;
    assert!(games(&app).await.is_empty());
    let (_, libraries) = app.get_text("/admin/libraries").await;
    assert!(libraries.contains("Doomed") && libraries.contains("deleted earlier</span>"));

    // Importing by hand brings it back, with all its versions.
    let response = app
        .post_form(
            "/admin/games/import",
            &[("library_id", "main"), ("folder", "Doomed"), ("title", "")],
        )
        .await;
    assert!(location(&response).starts_with("/admin/games/game_"));
    scan(&app).await;
    let game = games(&app).await.remove(0);
    assert_eq!(version_names(&app, &game.id).await, vec!["v1", "v2"]);
    let (_, libraries) = app.get_text("/admin/libraries").await;
    assert!(!libraries.contains("deleted earlier</span>"));
}

#[rocket::async_test]
async fn deleting_a_game_with_its_files() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    describe(&app, "Gone", &["v1"]);
    describe(&app, "Stays", &["v1"]);
    scan(&app).await;
    let gone = games(&app)
        .await
        .into_iter()
        .find(|g| g.folder == "Gone")
        .unwrap();

    let response = app
        .post_form(
            &format!("/admin/games/{}/delete", gone.id),
            &[("confirm", &gone.slug), ("delete_files", "true")],
        )
        .await;
    assert_eq!(location(&response), "/admin/games");
    assert!(!app.library_path().join("Gone").exists());
    // The folder waits in the library's trash folder until the game is
    // removed for good.
    let trash = app.library_path().join(".ferric-trash");
    assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 1);
    assert!(app.library_path().join("Stays/v1/game").exists());
    let titles: Vec<String> = games(&app).await.into_iter().map(|g| g.title).collect();
    assert_eq!(titles, vec!["Stays"]);

    library::trash::purge_game(&app.pool, &app.config(), &app.stores(), &gone.id)
        .await
        .unwrap();
    assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 0);

    // Nothing is left on the ignore list: a new folder with that name is
    // imported normally.
    describe(&app, "Gone", &["v1"]);
    scan(&app).await;
    assert_eq!(games(&app).await.len(), 2);
}

#[rocket::async_test]
async fn deleted_versions_are_not_re_imported() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    describe(&app, "Game", &["v1", "v2"]);
    scan(&app).await;
    let game = games(&app).await.remove(0);
    let v1 = library::list_versions(&app.pool, &game.id)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.name == "v1")
        .unwrap();

    app.post_form(&format!("/admin/versions/{}/delete", v1.id), &[])
        .await;
    scan(&app).await;
    assert_eq!(version_names(&app, &game.id).await, vec!["v2"]);

    // A manual import works and clears the ignore.
    let response = app
        .post_form(
            &format!("/admin/games/{}/versions", game.id),
            &[
                ("name", "v1"),
                ("platform", "linux"),
                ("launch_command", "game"),
            ],
        )
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    assert_eq!(version_names(&app, &game.id).await, vec!["v1", "v2"]);
    let ignored = library::ignored_folders(&app.pool, "main").await.unwrap();
    assert!(ignored.is_empty(), "{ignored:?}");
}

#[rocket::async_test]
async fn restoring_a_game_moves_its_folder_back() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    describe(&app, "Back", &["v1"]);
    scan(&app).await;
    let game = games(&app).await.remove(0);

    let uri = format!("/admin/games/{}/delete", game.id);
    app.post_form(&uri, &[("confirm", &game.slug), ("delete_files", "true")])
        .await;
    assert!(!app.library_path().join("Back").exists());
    assert!(games(&app).await.is_empty());
    let (_, page) = app.get_text("/admin/trash").await;
    assert!(page.contains("Back"), "{page}");

    // A new folder with the same name blocks the restore; nothing is lost.
    app.write_file("Back/other", b"x");
    let response = app
        .post_form(&format!("/admin/trash/games/{}/restore", game.id), &[])
        .await;
    assert_eq!(location(&response), "/admin/trash");
    assert!(games(&app).await.is_empty());
    std::fs::remove_dir_all(app.library_path().join("Back")).unwrap();

    let response = app
        .post_form(&format!("/admin/trash/games/{}/restore", game.id), &[])
        .await;
    assert_eq!(location(&response), format!("/admin/games/{}", game.id));
    assert!(app.library_path().join("Back/v1/game").exists());
    assert_eq!(version_names(&app, &game.id).await, vec!["v1"]);
    assert_eq!(games(&app).await.len(), 1);
}
