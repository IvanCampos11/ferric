//! Cloud save snapshots uploaded in pieces, and resumable downloads.

use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use super::saves::{cloud, count_files, download, setup, sha, upload, zip};
use super::{bearer, TestApp};

/// A zip-looking snapshot of exactly `size` bytes.
fn snapshot(seed: &str, size: usize) -> Vec<u8> {
    let mut bytes = zip(seed);
    let mut next = 1u8;
    while bytes.len() < size {
        bytes.push(next);
        next = next.wrapping_mul(31).wrapping_add(7);
    }
    bytes.truncate(size);
    bytes
}

pub(super) async fn start(
    app: &TestApp,
    token: &str,
    game_id: &str,
    body: Value,
) -> (Status, Value) {
    app.api_post(
        &format!("/api/v1/client/games/{game_id}/save-uploads"),
        Some(token),
        body,
    )
    .await
}

/// Start an upload of `bytes` on top of `parent`.
async fn start_for(
    app: &TestApp,
    token: &str,
    game_id: &str,
    bytes: &[u8],
    parent: Option<&str>,
    force: bool,
) -> (Status, Value) {
    let mut body = json!({
        "platform": "windows",
        "size": bytes.len(),
        "sha256": sha(bytes),
        "force": force,
    });
    if let Some(parent) = parent {
        body["parent"] = json!(parent);
    }
    start(app, token, game_id, body).await
}

pub(super) async fn put(
    app: &TestApp,
    token: &str,
    id: &str,
    offset: u64,
    bytes: &[u8],
) -> (Status, Value) {
    let response = app
        .client
        .put(format!("/api/v1/client/save-uploads/{id}?offset={offset}"))
        .header(bearer(token))
        .header(ContentType::Binary)
        .body(bytes)
        .dispatch()
        .await;
    let status = response.status();
    let body = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn status(app: &TestApp, token: &str, id: &str) -> (Status, Value) {
    app.api_get(&format!("/api/v1/client/save-uploads/{id}"), token)
        .await
}

async fn finish(app: &TestApp, token: &str, id: &str, force: bool) -> (Status, Value) {
    app.api_post(
        &format!("/api/v1/client/save-uploads/{id}/finish"),
        Some(token),
        json!({ "force": force }),
    )
    .await
}

/// Send `bytes[from..]` in pieces of `piece` bytes.
async fn send_rest(app: &TestApp, token: &str, id: &str, bytes: &[u8], from: usize, piece: usize) {
    let mut offset = from;
    while offset < bytes.len() {
        let end = (offset + piece).min(bytes.len());
        let (status, body) = put(app, token, id, offset as u64, &bytes[offset..end]).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["received"], end);
        offset = end;
    }
}

fn id_of(body: &Value) -> String {
    body["id"].as_str().unwrap().to_string()
}

fn part_files(app: &TestApp) -> usize {
    count_files(&app.config().temp_dir().join("save-uploads"))
}

#[rocket::async_test]
async fn uploads_in_pieces_and_downloads_in_ranges() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("Desk PC").await;

    let (_, info) = app.api_get("/api/v1/client/info", &token).await;
    assert!(info["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("save_chunks")));

    let bytes = snapshot("big save", 1000);
    let (code, started) = start_for(&app, &token, &game_id, &bytes, None, false).await;
    assert_eq!(code, Status::Created, "{started}");
    assert_eq!(started["received"], 0);
    assert_eq!(started["size"], 1000);
    assert_eq!(started["chunk_size"], 16 * 1024 * 1024);
    assert_eq!(started["sha256"], sha(&bytes));
    let id = id_of(&started);

    send_rest(&app, &token, &id, &bytes, 0, 300).await;
    let (code, now) = status(&app, &token, &id).await;
    assert_eq!(code, Status::Ok);
    assert_eq!(now["received"], 1000);

    let (code, snapshot) = finish(&app, &token, &id, false).await;
    assert_eq!(code, Status::Created, "{snapshot}");
    assert_eq!(snapshot["device_name"], "Desk PC");
    assert_eq!(snapshot["platform"], "windows");
    assert_eq!(snapshot["size"], 1000);
    assert_eq!(snapshot["sha256"], sha(&bytes));
    let snapshot_id = id_of(&snapshot);
    assert_eq!(
        cloud(&app, &token, &game_id).await["cloud"]["id"],
        snapshot_id.as_str()
    );
    // The upload and its data are gone.
    assert_eq!(status(&app, &token, &id).await.0, Status::NotFound);
    assert_eq!(part_files(&app), 0);
    let (code, downloaded, _) = download(&app, &token, &snapshot_id).await;
    assert_eq!(code, Status::Ok);
    assert_eq!(downloaded, bytes);

    // The same saves again are recognised as the cloud version.
    let (_, again) = start_for(&app, &token, &game_id, &bytes, Some(&snapshot_id), false).await;
    let again = id_of(&again);
    send_rest(&app, &token, &again, &bytes, 0, 1000).await;
    let (code, same) = finish(&app, &token, &again, false).await;
    assert_eq!(code, Status::Ok);
    assert_eq!(same["id"], snapshot_id.as_str());
    assert_eq!(
        cloud(&app, &token, &game_id).await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Downloads resume with Range.
    let ranged = |range: &'static str| {
        let uri = format!("/api/v1/client/saves/{snapshot_id}");
        let token = token.clone();
        let app = &app;
        async move {
            let response = app
                .client
                .get(uri)
                .header(bearer(&token))
                .header(Header::new("Range", range))
                .dispatch()
                .await;
            let status = response.status();
            let header = |name: &str| response.headers().get_one(name).map(str::to_string);
            let (content_range, accept, hash) = (
                header("Content-Range"),
                header("Accept-Ranges"),
                header("X-Ferric-Save-Sha256"),
            );
            let body = response.into_bytes().await.unwrap_or_default();
            (status, content_range, accept, hash, body)
        }
    };
    let (code, content_range, accept, hash, body) = ranged("bytes=600-").await;
    assert_eq!(code, Status::PartialContent);
    assert_eq!(content_range.as_deref(), Some("bytes 600-999/1000"));
    assert_eq!(accept.as_deref(), Some("bytes"));
    assert_eq!(hash, Some(sha(&bytes)), "always the whole zip's hash");
    assert_eq!(body, &bytes[600..]);
    let (code, content_range, _, _, body) = ranged("bytes=10-19").await;
    assert_eq!(code, Status::PartialContent);
    assert_eq!(content_range.as_deref(), Some("bytes 10-19/1000"));
    assert_eq!(body, &bytes[10..20]);
    let (code, content_range, _, _, _) = ranged("bytes=1000-").await;
    assert_eq!(code, Status::RangeNotSatisfiable);
    assert_eq!(content_range.as_deref(), Some("bytes */1000"));
    let (code, _, accept, _, body) = ranged("bytes=0-").await;
    assert_eq!(code, Status::Ok);
    assert_eq!(accept.as_deref(), Some("bytes"));
    assert_eq!(body, bytes);

    // The web download resumes too.
    let response = app
        .client
        .get(format!("/saves/{snapshot_id}/download"))
        .header(Header::new("Range", "bytes=900-"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::PartialContent);
    assert_eq!(response.into_bytes().await.unwrap(), &bytes[900..]);
}

#[rocket::async_test]
async fn resumes_after_an_interrupted_piece() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let bytes = snapshot("resumed", 900);
    let (_, started) = start_for(&app, &token, &game_id, &bytes, None, false).await;
    let id = id_of(&started);
    send_rest(&app, &token, &id, &bytes[..400], 0, 200).await;

    // A piece that broke off midway (the server crashed, or the connection
    // dropped) left stray bytes after what was recorded.
    let part = app
        .config()
        .temp_dir()
        .join("save-uploads")
        .join(format!("{id}.part"));
    let mut stray = std::fs::read(&part).unwrap();
    stray.extend_from_slice(b"half a piece");
    std::fs::write(&part, stray).unwrap();
    // A piece announced longer than what arrived is dropped.
    let response = app
        .client
        .put(format!("/api/v1/client/save-uploads/{id}?offset=400"))
        .header(bearer(&token))
        .header(Header::new("Content-Length", "200"))
        .body(&bytes[400..500])
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);

    // The client asks where to carry on, after a restart say.
    let (code, now) = status(&app, &token, &id).await;
    assert_eq!(code, Status::Ok);
    assert_eq!(now["received"], 400);
    send_rest(&app, &token, &id, &bytes, 400, 250).await;
    let (code, snapshot) = finish(&app, &token, &id, false).await;
    assert_eq!(code, Status::Created, "{snapshot}");
    let (_, downloaded, _) = download(&app, &token, snapshot["id"].as_str().unwrap()).await;
    assert_eq!(downloaded, bytes);
}

#[rocket::async_test]
async fn refuses_pieces_at_the_wrong_place() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let bytes = snapshot("offsets", 500);
    let (_, started) = start_for(&app, &token, &game_id, &bytes, None, false).await;
    let id = id_of(&started);
    send_rest(&app, &token, &id, &bytes[..200], 0, 200).await;

    // Again from the start (its answer was lost), or skipping ahead.
    assert_eq!(
        put(&app, &token, &id, 0, &bytes[..200]).await.0,
        Status::Conflict
    );
    assert_eq!(
        put(&app, &token, &id, 300, &bytes[300..]).await.0,
        Status::Conflict
    );
    // No offset at all.
    let response = app
        .client
        .put(format!("/api/v1/client/save-uploads/{id}"))
        .header(bearer(&token))
        .body(&bytes[200..300])
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
    // More than is left.
    let mut too_long = bytes[200..].to_vec();
    too_long.push(0);
    assert_eq!(
        put(&app, &token, &id, 200, &too_long).await.0,
        Status::BadRequest
    );
    assert_eq!(put(&app, &token, &id, 200, &[]).await.0, Status::BadRequest);
    // Finishing early.
    assert_eq!(finish(&app, &token, &id, false).await.0, Status::BadRequest);
    // Nothing above moved it.
    assert_eq!(status(&app, &token, &id).await.1["received"], 200);
    send_rest(&app, &token, &id, &bytes, 200, 1000).await;
    assert_eq!(
        put(&app, &token, &id, 500, b"more").await.0,
        Status::BadRequest
    );
    assert_eq!(finish(&app, &token, &id, false).await.0, Status::Created);
}

#[rocket::async_test]
async fn checks_what_arrived() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;

    // Declared with another hash: refused at the end, and gone.
    let bytes = snapshot("hash", 300);
    let (_, started) = start(
        &app,
        &token,
        &game_id,
        json!({ "platform": "windows", "size": 300, "sha256": sha(b"something else") }),
    )
    .await;
    let id = id_of(&started);
    send_rest(&app, &token, &id, &bytes, 0, 100).await;
    assert_eq!(finish(&app, &token, &id, false).await.0, Status::BadRequest);
    assert_eq!(status(&app, &token, &id).await.0, Status::NotFound);

    // Not a zip.
    let text = vec![b'x'; 300];
    let (_, started) = start_for(&app, &token, &game_id, &text, None, false).await;
    let id = id_of(&started);
    send_rest(&app, &token, &id, &text, 0, 300).await;
    assert_eq!(finish(&app, &token, &id, false).await.0, Status::BadRequest);
    assert!(cloud(&app, &token, &game_id).await["cloud"].is_null());
    assert_eq!(part_files(&app), 0);
    assert_eq!(count_files(&app.config().data_dir.join("saves")), 0);

    // Refused up front: too large, empty, bad hash, unknown platform or game.
    let sha = sha(&bytes);
    for (game, body) in [
        (
            game_id.as_str(),
            json!({ "platform": "windows", "size": 1024 * 1024 + 1, "sha256": sha }),
        ),
        (
            game_id.as_str(),
            json!({ "platform": "windows", "size": 0, "sha256": sha }),
        ),
        (
            game_id.as_str(),
            json!({ "platform": "windows", "size": 10, "sha256": "abc" }),
        ),
        (
            game_id.as_str(),
            json!({ "platform": "amiga", "size": 10, "sha256": sha }),
        ),
    ] {
        let (code, body) = start(&app, &token, game, body).await;
        assert_eq!(code, Status::BadRequest, "{body}");
    }
    let (code, _) = start(
        &app,
        &token,
        "game_missing",
        json!({ "platform": "windows", "size": 10, "sha256": sha }),
    )
    .await;
    assert_eq!(code, Status::NotFound);
}

#[rocket::async_test]
async fn conflicts_keep_the_upload_for_the_players_choice() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let pc = app.pair_client("Desk PC").await;
    let deck = app.pair_client("Deck").await;

    let (_, first) = upload(&app, &pc, &game_id, "", &zip("first")).await;
    let first_id = id_of(&first);

    // Started on top of something other than the cloud version: refused
    // before anything is sent.
    let bytes = snapshot("deck saves", 400);
    let (code, _) = start_for(&app, &deck, &game_id, &bytes, None, false).await;
    assert_eq!(code, Status::Conflict);

    // Started on top of the cloud version, which then moves on.
    let (code, started) = start_for(&app, &deck, &game_id, &bytes, Some(&first_id), false).await;
    assert_eq!(code, Status::Created);
    let id = id_of(&started);
    send_rest(&app, &deck, &id, &bytes, 0, 150).await;
    let (status_code, second) = upload(
        &app,
        &pc,
        &game_id,
        &format!("&parent={first_id}"),
        &zip("second"),
    )
    .await;
    assert_eq!(status_code, Status::Created);
    let (code, body) = finish(&app, &deck, &id, false).await;
    assert_eq!(code, Status::Conflict);
    assert_eq!(body["error"], "conflict");
    assert_eq!(
        cloud(&app, &deck, &game_id).await["cloud"]["id"],
        second["id"]
    );

    // The upload is still there; the player keeps the Deck's saves.
    let (code, kept) = status(&app, &deck, &id).await;
    assert_eq!(code, Status::Ok);
    assert_eq!(kept["received"], 400);
    let (code, forced) = finish(&app, &deck, &id, true).await;
    assert_eq!(code, Status::Created, "{forced}");
    assert_eq!(forced["device_name"], "Deck");
    assert_eq!(forced["parent_id"], first_id.as_str());
    let saves = cloud(&app, &pc, &game_id).await;
    assert_eq!(saves["cloud"]["id"], forced["id"]);
    assert_eq!(saves["snapshots"].as_array().unwrap().len(), 3);
}

#[rocket::async_test]
async fn uploads_belong_to_one_device() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let pc = app.pair_client("PC").await;
    let laptop = app.pair_client("Laptop").await;
    let bytes = snapshot("mine", 200);
    let (_, started) = start_for(&app, &pc, &game_id, &bytes, None, false).await;
    let id = id_of(&started);

    // Not even the same player's other device sees it.
    assert_eq!(status(&app, &laptop, &id).await.0, Status::NotFound);
    assert_eq!(put(&app, &laptop, &id, 0, &bytes).await.0, Status::NotFound);
    assert_eq!(finish(&app, &laptop, &id, false).await.0, Status::NotFound);

    // A new upload of the same game replaces the old one.
    send_rest(&app, &pc, &id, &bytes[..100], 0, 100).await;
    let (_, replaced) = start_for(&app, &pc, &game_id, &bytes, None, false).await;
    assert_ne!(id_of(&replaced), id);
    assert_eq!(status(&app, &pc, &id).await.0, Status::NotFound);
    assert_eq!(part_files(&app), 1);

    // Cancelling deletes it.
    let response = app
        .client
        .delete(format!("/api/v1/client/save-uploads/{}", id_of(&replaced)))
        .header(bearer(&pc))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    assert_eq!(part_files(&app), 0);
}

#[rocket::async_test]
async fn respects_the_quota() {
    let app = TestApp::with_config(|config| config.saves.quota_mib = 1).await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (code, first) = upload(&app, &token, &game_id, "", &snapshot("first", 600 * 1024)).await;
    assert_eq!(code, Status::Created, "{first}");

    // Too much on top of what's there: refused before sending.
    let big = snapshot("big", 600 * 1024);
    let (code, body) = start_for(&app, &token, &game_id, &big, None, true).await;
    assert_eq!(code, Status::InsufficientStorage, "{body}");

    // Fits when started, but not any more when finished.
    let bytes = snapshot("later", 300 * 1024);
    let (code, started) = start_for(&app, &token, &game_id, &bytes, None, true).await;
    assert_eq!(code, Status::Created, "{started}");
    let id = id_of(&started);
    send_rest(&app, &token, &id, &bytes, 0, 100 * 1024).await;
    let (code, _) = upload(
        &app,
        &token,
        &game_id,
        "&force=true",
        &snapshot("other", 300 * 1024),
    )
    .await;
    assert_eq!(code, Status::Created);
    assert_eq!(
        finish(&app, &token, &id, false).await.0,
        Status::InsufficientStorage
    );
    // Kept, so once there's room it finishes without sending it again.
    assert_eq!(status(&app, &token, &id).await.1["received"], 300 * 1024);
    let response = app
        .client
        .delete(format!("/api/v1/client/games/{game_id}/saves"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    assert_eq!(finish(&app, &token, &id, false).await.0, Status::Created);
}

#[rocket::async_test]
async fn idle_uploads_expire() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let bytes = snapshot("idle", 300);
    let (_, started) = start_for(&app, &token, &game_id, &bytes, None, false).await;
    let idle = id_of(&started);
    send_rest(&app, &token, &idle, &bytes[..100], 0, 100).await;
    let other_game = {
        app.write_file("Other/ferric.game.toml", b"title = \"Other\"\n");
        app.write_file(
            "Other/v1/ferric.version.toml",
            b"platform = \"windows\"\nlaunch = \"x.exe\"\n",
        );
        app.write_file("Other/v1/x.exe", b"MZ");
        app.post_form("/admin/scan", &[]).await;
        ferric::library::list_games(&app.pool, true)
            .await
            .unwrap()
            .into_iter()
            .map(|item| item.game.id)
            .find(|id| *id != game_id)
            .unwrap()
    };
    let (_, started) = start_for(&app, &token, &other_game, &bytes, None, false).await;
    let active = id_of(&started);

    let dir = app.config().temp_dir().join("save-uploads");
    let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    let stale = dir.join("saveupl_00000000000000000000000000000000.part");
    std::fs::write(&stale, b"left behind").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();
    let fresh = dir.join("saveupl_11111111111111111111111111111111.part");
    std::fs::write(&fresh, b"just created").unwrap();

    let long_ago = time::OffsetDateTime::now_utc() - time::Duration::days(3);
    sqlx::query("UPDATE save_uploads SET updated_at = ? WHERE id = ?")
        .bind(long_ago)
        .bind(&idle)
        .execute(&app.pool)
        .await
        .unwrap();
    ferric::saves::chunked::expire(&app.pool, &app.config())
        .await
        .unwrap();

    assert_eq!(status(&app, &token, &idle).await.0, Status::NotFound);
    assert!(!dir.join(format!("{idle}.part")).exists());
    assert!(!stale.exists());
    assert!(fresh.exists(), "too new to be an orphan");
    assert_eq!(status(&app, &token, &active).await.0, Status::Ok);
    assert!(dir.join(format!("{active}.part")).exists());
}
