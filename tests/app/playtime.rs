//! Playtime reports and stats, and admin-edited save locations.

use rocket::http::Status;
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use super::{location, TestApp};

/// Admin + one described game; returns (game id, admin client token).
async fn setup(app: &TestApp) -> (String, String) {
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Game/ferric.game.toml", b"title = \"Game\"\n");
    app.write_file(
        "Game/v1/ferric.version.toml",
        b"platform = \"linux\"\nlaunch = \"game\"\n",
    );
    app.write_file("Game/v1/game", b"bytes");
    app.post_form("/admin/scan", &[]).await;
    let game = ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .remove(0)
        .game;
    let token = app.pair_client("Desktop").await;
    (game.id, token)
}

fn ago(minutes: i64) -> String {
    (OffsetDateTime::now_utc() - Duration::minutes(minutes))
        .format(&Rfc3339)
        .unwrap()
}

async fn report(app: &TestApp, token: &str, body: Value) -> Status {
    app.api_post("/api/v1/client/playtime", Some(token), body)
        .await
        .0
}

#[rocket::async_test]
async fn sessions_are_counted_once_and_summarised() {
    let app = TestApp::new().await;
    let (game_id, token) = setup(&app).await;

    let session = json!({
        "game_id": game_id, "started_at": ago(120), "duration_seconds": 3600,
        "session_id": "4f1c2a9e-session-1"
    });
    assert_eq!(
        report(&app, &token, session.clone()).await,
        Status::NoContent
    );
    // A retry after a timeout is harmless.
    assert_eq!(report(&app, &token, session).await, Status::NoContent);
    assert_eq!(
        report(
            &app,
            &token,
            json!({ "game_id": game_id, "started_at": ago(30), "duration_seconds": 600,
                    "session_id": "session-2" })
        )
        .await,
        Status::NoContent
    );

    let (status, summary) = app.api_get("/api/v1/client/playtime", &token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(summary[0]["game_id"], game_id.as_str());
    assert_eq!(summary[0]["total_seconds"], 4200);
    assert_eq!(summary[0]["sessions"], 2);
    let last =
        OffsetDateTime::parse(summary[0]["last_played_at"].as_str().unwrap(), &Rfc3339).unwrap();
    let expected = OffsetDateTime::now_utc() - Duration::minutes(20);
    assert!((last - expected).abs() < Duration::minutes(1), "{last}");

    let (_, game) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(game["playtime"]["total_seconds"], 4200);
    let (_, library) = app.api_get("/api/v1/client/library", &token).await;
    assert_eq!(library[0]["playtime"]["sessions"], 2);

    // Web: the player's game page and the admin pages.
    let (_, page) = app.get_text("/games/game").await;
    assert!(page.contains("Your playtime") && page.contains("Last played"));
    let (_, admin) = app.get_text("/admin/games").await;
    assert!(admin.contains("1 player"), "{admin}");
    let (_, overview) = app.get_text("/admin").await;
    assert!(overview.contains("1h 10m in total"), "{overview}");
    let (_, admin_game) = app
        .get_text(&format!("/admin/games/{game_id}?tab=players"))
        .await;
    assert!(admin_game.contains("1h 10m in total"));
    assert!(
        admin_game.contains(r#"<td class="num">2</td>"#),
        "sessions column"
    );
}

#[rocket::async_test]
async fn bad_reports_are_rejected() {
    let app = TestApp::new().await;
    let (game_id, token) = setup(&app).await;
    let in_the_future = (OffsetDateTime::now_utc() + Duration::hours(1))
        .format(&Rfc3339)
        .unwrap();
    let too_old = (OffsetDateTime::now_utc() - Duration::days(400))
        .format(&Rfc3339)
        .unwrap();
    for body in [
        json!({ "game_id": game_id, "started_at": in_the_future, "duration_seconds": 10 }),
        // Started in the past but "ends" two hours from now.
        json!({ "game_id": game_id, "started_at": ago(60), "duration_seconds": 3 * 3600 }),
        json!({ "game_id": game_id, "started_at": too_old, "duration_seconds": 10 }),
        json!({ "game_id": game_id, "started_at": ago(60), "duration_seconds": -1 }),
        json!({ "game_id": game_id, "started_at": ago(60), "duration_seconds": 1,
                "session_id": "has spaces" }),
    ] {
        assert_eq!(
            report(&app, &token, body.clone()).await,
            Status::BadRequest,
            "{body}"
        );
    }
    assert_eq!(
        report(
            &app,
            &token,
            json!({ "game_id": "game_nope", "started_at": ago(60), "duration_seconds": 1 })
        )
        .await,
        Status::NotFound
    );
    // Small clock skew is tolerated.
    let slightly_ahead = (OffsetDateTime::now_utc() + Duration::minutes(2))
        .format(&Rfc3339)
        .unwrap();
    assert_eq!(
        report(
            &app,
            &token,
            json!({ "game_id": game_id, "started_at": slightly_ahead, "duration_seconds": 0 })
        )
        .await,
        Status::NoContent
    );
}

#[rocket::async_test]
async fn admins_edit_save_locations_and_metadata_leaves_them() {
    let app = TestApp::new().await;
    let (game_id, token) = setup(&app).await;
    let uri = format!("/admin/games/{game_id}/saves");

    let response = app
        .post_form(&uri, &[("locations", "amiga: {home}/saves\n")])
        .await;
    assert_eq!(
        location(&response),
        format!("/admin/games/{game_id}?tab=saves")
    );
    assert!(ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap()
        .save_locations()
        .is_empty());

    app.post_form(
        &uri,
        &[(
            "locations",
            "windows: {appdata}/Game/Saves\n\n  Linux : {xdgdatahome}/Game/*.sav \n",
        )],
    )
    .await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert!(game.save_locations_custom);
    let locations = game.save_locations();
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[1].platform, "linux");
    assert_eq!(locations[1].path, "{xdgdatahome}/Game/*.sav");

    // Even a forced metadata re-fetch keeps hand-made locations.
    let fetched = ferric::metadata::Fetched {
        save_locations: vec![ferric::library::SaveLocation {
            platform: "windows".into(),
            path: "{appdata}/Wiki".into(),
        }],
        ..Default::default()
    };
    ferric::metadata::apply(&app.pool, &app.stores(), &game, fetched, true)
        .await
        .unwrap();
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert_eq!(game.save_locations(), locations);

    let (_, dto) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(dto["save_locations"][0]["path"], "{appdata}/Game/Saves");

    // Clearing hands them back to metadata lookups.
    app.post_form(&uri, &[("locations", "")]).await;
    let game = ferric::library::get_game(&app.pool, &game_id)
        .await
        .unwrap();
    assert!(!game.save_locations_custom && game.save_locations().is_empty());
}
