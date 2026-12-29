//! Favourites and custom collections: privacy, safe retries, limits and
//! hidden games.

use rocket::http::{ContentType, Status};
use serde_json::{json, Value};

use super::{bearer, TestApp};

const BASE: &str = "/api/v1/client/collections";

pub async fn put(app: &TestApp, uri: &str, token: &str, body: Option<Value>) -> (Status, Value) {
    let mut request = app.client.put(uri.to_string()).header(bearer(token));
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let body = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn delete(app: &TestApp, uri: &str, token: &str) -> Status {
    app.client
        .delete(uri.to_string())
        .header(bearer(token))
        .dispatch()
        .await
        .status()
}

async fn name(app: &TestApp, uri: &str, token: &str, name: &str) -> Status {
    put(app, uri, token, Some(json!({ "name": name }))).await.0
}

async fn all(app: &TestApp, token: &str) -> Value {
    let (status, body) = app.api_get(BASE, token).await;
    assert_eq!(status, Status::Ok, "{body}");
    body["collections"].clone()
}

async fn count(app: &TestApp, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

async fn game(app: &TestApp, id: &str) {
    sqlx::query(
        "INSERT INTO games (id, slug, title, library_id, folder, created_at, updated_at)
         VALUES (?1, ?1, ?1, 'main', ?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(id)
    .execute(&app.pool)
    .await
    .unwrap();
}

/// Two games, and a player's client token.
async fn setup(app: &TestApp) -> String {
    app.user("player", false).await;
    app.login("player").await;
    game(app, "game_a").await;
    game(app, "game_b").await;
    app.pair_client("Desktop").await
}

#[rocket::async_test]
async fn writes_can_be_repeated_and_are_shared_between_devices() {
    let app = TestApp::new().await;
    let desk = setup(&app).await;
    let laptop = app.pair_client("Laptop").await;
    assert_eq!(
        all(&app, &desk).await,
        json!([{ "id": "favourites", "name": "Favourites", "game_ids": [] }])
    );

    let rpg = format!("{BASE}/rpg-1");
    for _ in 0..2 {
        assert_eq!(name(&app, &rpg, &desk, "  Role playing ").await, Status::Ok);
        for member in [
            format!("{BASE}/favourites/games/game_a"),
            format!("{rpg}/games/game_b"),
            format!("{rpg}/games/game_a"),
        ] {
            assert_eq!(
                put(&app, &member, &desk, None).await.0,
                Status::NoContent,
                "{member}"
            );
        }
    }
    assert_eq!(
        all(&app, &laptop).await,
        json!([
            { "id": "favourites", "name": "Favourites", "game_ids": ["game_a"] },
            { "id": "rpg-1", "name": "Role playing", "game_ids": ["game_b", "game_a"] },
        ])
    );

    // Renaming keeps the games.
    let (status, renamed) = put(&app, &rpg, &laptop, Some(json!({ "name": "RPG" }))).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(renamed["game_ids"], json!(["game_b", "game_a"]));

    let member = format!("{rpg}/games/game_b");
    for _ in 0..2 {
        assert_eq!(delete(&app, &member, &laptop).await, Status::NoContent);
    }
    assert_eq!(all(&app, &desk).await[1]["game_ids"], json!(["game_a"]));

    for _ in 0..2 {
        assert_eq!(delete(&app, &rpg, &laptop).await, Status::NoContent);
    }
    // What the other device queued while offline can't bring it back.
    assert_eq!(name(&app, &rpg, &desk, "RPG").await, Status::NotFound);
    assert_eq!(put(&app, &member, &desk, None).await.0, Status::NotFound);
    assert_eq!(delete(&app, &member, &desk).await, Status::NoContent);
    assert_eq!(all(&app, &desk).await.as_array().unwrap().len(), 1);
}

#[rocket::async_test]
async fn players_only_see_and_change_their_own() {
    let app = TestApp::new().await;
    let first = setup(&app).await;
    app.logout().await;
    // Being an admin makes no difference.
    app.user("other", true).await;
    app.login("other").await;
    let other = app.pair_client("Other").await;

    let uri = format!("{BASE}/shared-id");
    assert_eq!(name(&app, &uri, &first, "Mine").await, Status::Ok);
    for member in [
        format!("{uri}/games/game_a"),
        format!("{BASE}/favourites/games/game_a"),
    ] {
        assert_eq!(put(&app, &member, &first, None).await.0, Status::NoContent);
    }
    let before = all(&app, &first).await;

    assert_eq!(all(&app, &other).await.as_array().unwrap().len(), 1);
    assert_eq!(all(&app, &other).await[0]["game_ids"], json!([]));
    let member = format!("{uri}/games/game_b");
    assert_eq!(put(&app, &member, &other, None).await.0, Status::NotFound);
    for target in [
        format!("{uri}/games/game_a"),
        format!("{BASE}/favourites/games/game_a"),
        uri.clone(),
    ] {
        assert_eq!(delete(&app, &target, &other).await, Status::NoContent);
    }
    // The same id is a separate collection for someone else.
    assert_eq!(name(&app, &uri, &other, "Theirs").await, Status::Ok);
    assert_eq!(all(&app, &other).await[1]["game_ids"], json!([]));
    assert_eq!(all(&app, &first).await, before);

    let (status, _) = app.api_get(BASE, "not-a-token").await;
    assert_eq!(status, Status::Unauthorized);
}

#[rocket::async_test]
async fn hidden_games_keep_their_place() {
    let app = TestApp::new().await;
    let token = setup(&app).await;
    let member = format!("{BASE}/favourites/games/game_a");
    assert_eq!(put(&app, &member, &token, None).await.0, Status::NoContent);

    for column in ["deleted_at", "archived_at"] {
        let hide = format!("UPDATE games SET {column} = ? WHERE id = 'game_a'");
        sqlx::query(sqlx::AssertSqlSafe(hide.clone()))
            .bind("2026-01-02T00:00:00Z")
            .execute(&app.pool)
            .await
            .unwrap();
        assert_eq!(all(&app, &token).await[0]["game_ids"], json!([]));
        assert_eq!(put(&app, &member, &token, None).await.0, Status::NotFound);
        sqlx::query(sqlx::AssertSqlSafe(hide))
            .bind(None::<String>)
            .execute(&app.pool)
            .await
            .unwrap();
        assert_eq!(all(&app, &token).await[0]["game_ids"], json!(["game_a"]));
    }

    // A hidden game can still be taken out.
    sqlx::query("UPDATE games SET deleted_at = '2026-01-02T00:00:00Z' WHERE id = 'game_a'")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(delete(&app, &member, &token).await, Status::NoContent);
    sqlx::query("UPDATE games SET deleted_at = NULL WHERE id = 'game_a'")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(all(&app, &token).await[0]["game_ids"], json!([]));

    // Removing a game or a player for good takes the entries along.
    assert_eq!(put(&app, &member, &token, None).await.0, Status::NoContent);
    sqlx::query("DELETE FROM games WHERE id = 'game_a'")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(count(&app, "collection_games").await, 0);
    sqlx::query("DELETE FROM users WHERE username = 'player'")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(count(&app, "collections").await, 0);
}

#[rocket::async_test]
async fn input_and_limits_are_checked() {
    let app = TestApp::new().await;
    let token = setup(&app).await;
    let uri = format!("{BASE}/first");

    let long = "x".repeat(65);
    for bad in ["", "   ", "two\nlines", long.as_str()] {
        assert_eq!(
            name(&app, &uri, &token, bad).await,
            Status::BadRequest,
            "{bad:?}"
        );
    }
    assert_eq!(name(&app, &uri, &token, &long[..64]).await, Status::Ok);
    for bad in [
        format!("{BASE}/favourites"),
        format!("{BASE}/has.dot"),
        format!("{BASE}/{long}"),
    ] {
        assert_eq!(name(&app, &bad, &token, "Name").await, Status::BadRequest);
        assert_eq!(delete(&app, &bad, &token).await, Status::BadRequest);
    }
    let missing = format!("{uri}/games/game_missing");
    assert_eq!(put(&app, &missing, &token, None).await.0, Status::NotFound);

    // Favourites doesn't count towards the limit.
    let favourite = format!("{BASE}/favourites/games/game_a");
    assert_eq!(
        put(&app, &favourite, &token, None).await.0,
        Status::NoContent
    );
    for number in 1..100 {
        let extra = format!("{BASE}/extra-{number}");
        assert_eq!(name(&app, &extra, &token, "Extra").await, Status::Ok);
    }
    let over = format!("{BASE}/one-too-many");
    assert_eq!(name(&app, &over, &token, "Over").await, Status::Conflict);
    // Existing ones can still be renamed, and deleting makes room.
    assert_eq!(name(&app, &uri, &token, "Renamed").await, Status::Ok);
    assert_eq!(delete(&app, &uri, &token).await, Status::NoContent);
    assert_eq!(name(&app, &over, &token, "Over").await, Status::Ok);

    // Fill one collection to the brim: game_a and 999 more.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 999)
         INSERT INTO games (id, slug, title, library_id, folder, created_at, updated_at)
         SELECT 'fill_' || i, 'fill-' || i, 'Fill', 'main', 'fill-' || i,
                '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z' FROM n",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO collection_games (user_id, collection_id, game_id, added_at)
         SELECT c.user_id, c.id, g.id, '2026-01-01T00:00:00Z'
         FROM collections c, games g WHERE c.id = 'favourites' AND g.id LIKE 'fill%'",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let extra = format!("{BASE}/favourites/games/game_b");
    assert_eq!(put(&app, &extra, &token, None).await.0, Status::Conflict);
    // Sending one that is already there is still fine.
    assert_eq!(
        put(&app, &favourite, &token, None).await.0,
        Status::NoContent
    );
}
