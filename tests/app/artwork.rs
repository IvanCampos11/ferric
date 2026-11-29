//! Artwork uploads, serving, and applying fetched metadata.

use rocket::http::{ContentType, Status};

use super::{bearer, location, TestApp};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot-really-a-png-but-the-magic-is-right";

fn multipart(parts: &[(&str, &str, &[u8])]) -> (ContentType, Vec<u8>) {
    let boundary = "ferric-test-boundary";
    let mut body = Vec::new();
    for (name, filename, bytes) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (
        ContentType::new("multipart", "form-data").with_params(("boundary", boundary)),
        body,
    )
}

async fn import(app: &TestApp) -> String {
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Game/v1/x", b"x");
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

#[rocket::async_test]
async fn upload_serve_and_remove_artwork() {
    let app = TestApp::new().await;
    let game_id = import(&app).await;

    let (content_type, body) = multipart(&[("cover", "cover.png", PNG), ("banner", "", b"")]);
    let response = app
        .client
        .post(format!("/admin/games/{game_id}/images"))
        .header(content_type)
        .body(body)
        .dispatch()
        .await;
    assert_eq!(
        location(&response),
        format!("/admin/games/{game_id}?tab=artwork")
    );

    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    let cover = game.cover_image.clone().expect("cover stored");
    assert!(cover.ends_with(".png"));
    assert!(game.banner_image.is_none(), "empty file input is ignored");

    // Signed-in browsers and paired clients can fetch it; strangers can't.
    let (status, _) = app.get_text(&format!("/assets/{cover}")).await;
    assert_eq!(status, Status::Ok);
    let token = app.pair_client("Desktop").await;
    let (_, library) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(library["cover_url"], format!("/assets/{cover}"));
    app.logout().await;
    let response = app
        .client
        .get(format!("/assets/{cover}"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    assert!(response
        .headers()
        .get_one("Cache-Control")
        .unwrap()
        .contains("immutable"));
    // Browsers without a session are sent to the login page instead.
    let response = app.client.get(format!("/assets/{cover}")).dispatch().await;
    assert_eq!(response.status(), Status::SeeOther);

    // Non-images are refused.
    app.login("admin").await;
    let (content_type, body) = multipart(&[("cover", "x.svg", b"<svg onload=alert(1)>")]);
    let response = app
        .client
        .post(format!("/admin/games/{game_id}/images"))
        .header(content_type)
        .body(body)
        .dispatch()
        .await;
    assert_eq!(
        location(&response),
        format!("/admin/games/{game_id}?tab=artwork")
    );
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.cover_image.as_deref(), Some(cover.as_str()));

    // Removing deletes the unused file.
    app.post_form(&format!("/admin/games/{game_id}/images/cover/remove"), &[])
        .await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert!(game.cover_image.is_none());
    let (status, _) = app.get_text(&format!("/assets/{cover}")).await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn fetched_metadata_fills_gaps_unless_overwriting() {
    let app = TestApp::new().await;
    let game_id = import(&app).await;
    app.post_form(
        &format!("/admin/games/{game_id}"),
        &[
            ("title", "Game"),
            ("slug", "game"),
            ("description", "Written by hand."),
        ],
    )
    .await;

    // The title was never changed from the folder name, so the official one
    // is adopted; a title someone typed is kept.
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    ferric::metadata::apply(
        &app.pool,
        &app.stores(),
        &game,
        ferric::metadata::Fetched {
            title: Some("Game: Official Edition".into()),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.title, "Game: Official Edition");
    app.post_form(
        &format!("/admin/games/{game_id}"),
        &[
            ("title", "My Game"),
            ("slug", "game"),
            ("description", "Written by hand."),
        ],
    )
    .await;

    let fetched = || ferric::metadata::Fetched {
        title: Some("Game: Official Edition".into()),
        description: Some("From Steam.".into()),
        developers: Some("Studio".into()),
        steam_app_id: Some(7),
        save_locations: vec![ferric::library::SaveLocation {
            platform: "linux".into(),
            path: "{xdgdatahome}/Game/saves".into(),
        }],
        cover: Some(PNG.to_vec()),
        ..Default::default()
    };

    // Automatic lookups keep manual edits.
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    let stores = app.stores();
    ferric::metadata::apply(&app.pool, &stores, &game, fetched(), false)
        .await
        .unwrap();
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.description.as_deref(), Some("Written by hand."));
    assert_eq!(game.title, "My Game", "an admin-chosen title is kept");
    assert_eq!(game.developers.as_deref(), Some("Studio"));
    assert_eq!(game.steam_app_id, Some(7));
    assert!(game.cover_image.is_some());

    let (_, page) = app.get_text("/games/game").await;
    // Tera escapes "/" as &#x2F; in HTML.
    assert!(
        page.contains("{xdgdatahome}&#x2F;Game&#x2F;saves"),
        "{page}"
    );
    assert!(page.contains("Studio"));

    // An explicit re-fetch replaces them.
    ferric::metadata::apply(&app.pool, &stores, &game, fetched(), true)
        .await
        .unwrap();
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.description.as_deref(), Some("From Steam."));
}

#[rocket::async_test]
async fn metadata_hints_are_saved_even_when_fetching_is_off() {
    let app = TestApp::new().await;
    let game_id = import(&app).await;
    let response = app
        .post_form(
            &format!("/admin/games/{game_id}/metadata"),
            &[
                ("pcgamingwiki_page", "Game (2024)"),
                ("steam_app_id", "123"),
            ],
        )
        .await;
    assert_eq!(
        location(&response),
        format!("/admin/games/{game_id}?tab=details")
    );
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.pcgamingwiki_page.as_deref(), Some("Game (2024)"));
    assert_eq!(game.steam_app_id, Some(123));
    assert_eq!(game.metadata_status, "none", "no lookup when disabled");

    app.post_form(
        &format!("/admin/games/{game_id}/metadata"),
        &[("steam_app_id", "abc")],
    )
    .await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.steam_app_id, Some(123), "invalid id is rejected");
}
