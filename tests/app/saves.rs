//! Cloud saves: snapshots, conflicts between devices, and retention.

use rocket::http::{ContentType, Header, Status};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{bearer, location, TestApp};

pub(super) fn zip(content: &str) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend_from_slice(content.as_bytes());
    bytes
}

/// Files in a folder (0 if it doesn't exist yet).
pub(super) fn count_files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| entries.count())
        .unwrap_or(0)
}

pub(super) fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) async fn setup(app: &TestApp) -> String {
    app.user("player", true).await;
    app.login("player").await;
    app.write_file("Game/ferric.game.toml", b"title = \"Game\"\n");
    app.write_file(
        "Game/v1/ferric.version.toml",
        b"platform = \"windows\"\nlaunch = \"game.exe\"\n",
    );
    app.write_file("Game/v1/game.exe", b"MZ");
    app.post_form("/admin/scan", &[]).await;
    ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .remove(0)
        .game
        .id
}

pub(super) async fn upload_with_hash(
    app: &TestApp,
    token: &str,
    game_id: &str,
    query: &str,
    bytes: &[u8],
    hash: &str,
) -> (Status, Value) {
    let response = app
        .client
        .post(format!(
            "/api/v1/client/games/{game_id}/saves?platform=windows{query}"
        ))
        .header(bearer(token))
        .header(ContentType::ZIP)
        .header(Header::new("X-Ferric-Save-Sha256", hash.to_string()))
        .body(bytes)
        .dispatch()
        .await;
    let status = response.status();
    let body = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

pub(super) async fn upload(
    app: &TestApp,
    token: &str,
    game_id: &str,
    query: &str,
    bytes: &[u8],
) -> (Status, Value) {
    upload_with_hash(app, token, game_id, query, bytes, &sha(bytes)).await
}

pub(super) async fn cloud(app: &TestApp, token: &str, game_id: &str) -> Value {
    let (status, body) = app
        .api_get(&format!("/api/v1/client/games/{game_id}/saves"), token)
        .await;
    assert_eq!(status, Status::Ok);
    body
}

pub(super) async fn download(
    app: &TestApp,
    token: &str,
    id: &str,
) -> (Status, Vec<u8>, Option<String>) {
    let response = app
        .client
        .get(format!("/api/v1/client/saves/{id}"))
        .header(bearer(token))
        .dispatch()
        .await;
    let status = response.status();
    let hash = response
        .headers()
        .get_one("X-Ferric-Save-Sha256")
        .map(str::to_string);
    (
        status,
        response.into_bytes().await.unwrap_or_default(),
        hash,
    )
}

#[rocket::async_test]
async fn two_devices_sync_and_resolve_conflicts() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let pc = app.pair_client("Desk PC").await;
    let deck = app.pair_client("Steam Deck").await;

    let (_, me) = app.api_get("/api/v1/client/me", &pc).await;
    assert_eq!(me["server"]["cloud_saves"], true);
    assert_eq!(me["server"]["max_save_snapshot_bytes"], 1024 * 1024);
    assert!(cloud(&app, &pc, &game_id).await["cloud"].is_null());

    // The PC uploads first: no parent needed.
    let (status, s1) = upload(&app, &pc, &game_id, "", &zip("pc save 1")).await;
    assert_eq!(status, Status::Created, "{s1}");
    assert_eq!(s1["device_name"], "Desk PC");
    assert_eq!(s1["platform"], "windows");
    let s1_id = s1["id"].as_str().unwrap();
    assert!(s1["parent_id"].is_null());

    // Uploading identical saves again adds nothing.
    let (status, same) = upload(
        &app,
        &pc,
        &game_id,
        &format!("&parent={s1_id}"),
        &zip("pc save 1"),
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(same["id"], s1_id);

    // The Deck has its own saves and never synced: that's a conflict.
    let (status, _) = upload(&app, &deck, &game_id, "", &zip("deck save")).await;
    assert_eq!(status, Status::Conflict);
    // It sees the cloud version from the PC...
    let saves = cloud(&app, &deck, &game_id).await;
    assert_eq!(saves["cloud"]["id"], s1_id);
    assert_eq!(saves["cloud"]["device_name"], "Desk PC");
    // ...the player picks "cloud", so it downloads and restores that...
    let (status, bytes, hash) = download(&app, &deck, s1_id).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(bytes, zip("pc save 1"));
    assert_eq!(hash.as_deref(), Some(sha(&bytes).as_str()));
    // ...plays, and uploads on top of it.
    let (status, s2) = upload(
        &app,
        &deck,
        &game_id,
        &format!("&parent={s1_id}"),
        &zip("deck save 2"),
    )
    .await;
    assert_eq!(status, Status::Created);
    let s2_id = s2["id"].as_str().unwrap();
    assert_eq!(s2["parent_id"], s1_id);

    // Meanwhile the PC played offline from s1: conflict again.
    let (status, _) = upload(
        &app,
        &pc,
        &game_id,
        &format!("&parent={s1_id}"),
        &zip("pc offline"),
    )
    .await;
    assert_eq!(status, Status::Conflict);
    // This time the player keeps the local saves.
    let (status, s3) = upload(
        &app,
        &pc,
        &game_id,
        &format!("&parent={s1_id}&force=true"),
        &zip("pc offline"),
    )
    .await;
    assert_eq!(status, Status::Created);
    let saves = cloud(&app, &pc, &game_id).await;
    assert_eq!(saves["cloud"]["id"], s3["id"]);
    let history: Vec<&str> = saves["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(history, vec![s3["id"].as_str().unwrap(), s2_id, s1_id]);
    assert_eq!(saves["keep"], 3);
}

#[rocket::async_test]
async fn bad_uploads_privacy_and_retention() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;

    let bytes = zip("save");
    let (status, _) = upload_with_hash(&app, &token, &game_id, "", &bytes, &sha(b"other")).await;
    assert_eq!(status, Status::BadRequest, "hash mismatch");
    let (status, _) = upload(&app, &token, &game_id, "", b"plain text, not a zip").await;
    assert_eq!(status, Status::BadRequest);
    let mut too_big = zip("");
    too_big.resize(1024 * 1024 + 1, 0);
    let (status, _) = upload(&app, &token, &game_id, "", &too_big).await;
    assert_eq!(status, Status::BadRequest, "over max_snapshot_mib");
    let (status, _) = upload(&app, &token, "game_missing", "", &bytes).await;
    assert_eq!(status, Status::NotFound);
    let response = app
        .client
        .post(format!(
            "/api/v1/client/games/{game_id}/saves?platform=amiga"
        ))
        .header(bearer(&token))
        .header(Header::new("X-Ferric-Save-Sha256", sha(&bytes)))
        .body(&bytes)
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
    // Nothing was kept from the failed attempts.
    let saves_dir = app.config().data_dir.join("saves");
    assert_eq!(count_files(&saves_dir), 0);

    // Only the newest `keep` (3) snapshots stay, files included.
    let mut ids = Vec::new();
    for i in 0..5 {
        let (status, snapshot) = upload(
            &app,
            &token,
            &game_id,
            "&force=true",
            &zip(&format!("save {i}")),
        )
        .await;
        assert_eq!(status, Status::Created);
        ids.push(snapshot["id"].as_str().unwrap().to_string());
    }
    let saves = cloud(&app, &token, &game_id).await;
    assert_eq!(saves["snapshots"].as_array().unwrap().len(), 3);
    assert_eq!(saves["cloud"]["id"], ids[4].as_str());
    assert_eq!(download(&app, &token, &ids[0]).await.0, Status::NotFound);
    // The pruned files stay for a while, then go.
    assert_eq!(count_files(&saves_dir), 5);
    sweep(&app).await;
    assert_eq!(count_files(&saves_dir), 5, "kept for KEEP_DELETED_DAYS");
    age_deleted(&app).await;
    sweep(&app).await;
    assert_eq!(count_files(&saves_dir), 3);

    // Other players can't see or fetch them.
    app.logout().await;
    app.user("other", false).await;
    app.login("other").await;
    let other = app.pair_client("Other PC").await;
    assert!(cloud(&app, &other, &game_id).await["cloud"].is_null());
    assert_eq!(download(&app, &other, &ids[4]).await.0, Status::NotFound);
    let (status, _) = app.get_text(&format!("/saves/{}/download", ids[4])).await;
    assert_eq!(status, Status::NotFound);

    // Deleting the game deletes its saves. Their files are kept for
    // KEEP_DELETED_DAYS (a database backup restored meanwhile finds them),
    // then removed by the hourly sweep.
    app.logout().await;
    app.login("player").await;
    ferric::library::delete_game(&app.pool, &app.config(), &app.stores(), &game_id, false)
        .await
        .unwrap();
    make_old(&saves_dir);
    sweep(&app).await;
    assert_eq!(count_files(&saves_dir), 3, "deleted just now");
    age_deleted(&app).await;
    sweep(&app).await;
    assert_eq!(count_files(&saves_dir), 0);
}

/// Pretend every deleted snapshot was deleted long ago.
pub(super) async fn age_deleted(app: &TestApp) {
    sqlx::query("UPDATE deleted_save_objects SET deleted_at = '2020-01-01T00:00:00.000Z'")
        .execute(&app.pool)
        .await
        .unwrap();
}

pub(super) async fn sweep(app: &TestApp) {
    ferric::saves::sweep(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
}

/// Backdate every file in a folder by a year.
fn make_old(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let file = std::fs::File::options()
            .write(true)
            .open(entry.unwrap().path())
            .unwrap();
        file.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(365 * 86400),
        )
        .unwrap();
    }
}

#[rocket::async_test]
async fn files_no_record_knows_about_are_never_swept() {
    // E.g. a database restored from an older backup, the wrong data folder,
    // or another server using the same bucket: not "deleted", just unknown.
    let app = TestApp::new().await;
    let saves_dir = app.config().data_dir.join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("save_unknown.zip"), zip("someone's save")).unwrap();
    make_old(&saves_dir);
    sweep(&app).await;
    assert!(saves_dir.join("save_unknown.zip").is_file());

    // A deleted snapshot that is back (restored database) isn't removed.
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (_, snapshot) = upload(&app, &token, &game_id, "", &zip("mine")).await;
    let id = snapshot["id"].as_str().unwrap().to_string();
    sqlx::query(
        "INSERT INTO deleted_save_objects (id, storage, deleted_at)
         VALUES (?, 'local', '2020-01-01T00:00:00.000Z')",
    )
    .bind(&id)
    .execute(&app.pool)
    .await
    .unwrap();
    sweep(&app).await;
    assert_eq!(download(&app, &token, &id).await.0, Status::Ok);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deleted_save_objects")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[rocket::async_test]
async fn players_manage_cloud_saves_on_the_web() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("Desk PC").await;
    let (_, snapshot) = upload(&app, &token, &game_id, "", &zip("web save")).await;
    let id = snapshot["id"].as_str().unwrap();

    let (_, page) = app.get_text("/games/game").await;
    assert!(page.contains("Your cloud saves") && page.contains("Desk PC"));

    let response = app
        .client
        .get(format!("/saves/{id}/download"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    assert_eq!(response.content_type(), Some(ContentType::ZIP));
    let disposition = response.headers().get_one("Content-Disposition").unwrap();
    assert!(
        disposition.starts_with("attachment; filename=\"game-saves-"),
        "{disposition}"
    );
    assert_eq!(response.into_bytes().await.unwrap(), zip("web save"));

    // Deleting needs the confirmation box.
    let response = app.post_form("/games/game/saves/delete", &[]).await;
    assert_eq!(location(&response), "/games/game");
    assert_eq!(
        cloud(&app, &token, &game_id).await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    app.post_form("/games/game/saves/delete", &[("confirm", "true")])
        .await;
    assert!(cloud(&app, &token, &game_id).await["cloud"].is_null());
    assert_eq!(
        count_files(&app.config().data_dir.join("saves")),
        1,
        "kept for a while"
    );
    age_deleted(&app).await;
    sweep(&app).await;
    assert_eq!(count_files(&app.config().data_dir.join("saves")), 0);
}

#[rocket::async_test]
async fn cloud_saves_can_be_switched_off() {
    let app = TestApp::with_config(|config| config.saves.enabled = false).await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (_, me) = app.api_get("/api/v1/client/me", &token).await;
    assert_eq!(me["server"]["cloud_saves"], false);
    let (status, _) = app
        .api_get(&format!("/api/v1/client/games/{game_id}/saves"), &token)
        .await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = upload(&app, &token, &game_id, "", &zip("x")).await;
    assert_eq!(status, Status::NotFound);
}
