//! Uploading versions from an admin's desktop client.

use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{bearer, TestApp};

/// (path, contents, executable). Concatenated: 18 bytes = 3 parts of 8.
const FILES: &[(&str, &[u8], bool)] = &[
    ("bin/game", b"0123456789", true),
    ("data/a.txt", b"abc", false),
    ("empty", b"", false),
    ("data/b.txt", b"hello", false),
];

fn stream() -> Vec<u8> {
    FILES
        .iter()
        .flat_map(|(_, bytes, _)| bytes.iter().copied())
        .collect()
}

fn file_list() -> Value {
    FILES
        .iter()
        .map(|(path, bytes, executable)| {
            json!({ "path": path, "size": bytes.len(), "executable": executable })
        })
        .collect()
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

async fn admin_client(app: &TestApp) -> String {
    app.user("admin", true).await;
    app.login("admin").await;
    app.pair_client("Uploader").await
}

async fn create(app: &TestApp, token: &str, body: Value) -> (Status, Value) {
    let response = app
        .client
        .post("/api/v1/client/uploads")
        .header(ContentType::JSON)
        .header(bearer(token))
        .body(body.to_string())
        .dispatch()
        .await;
    let status = response.status();
    let body = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

fn new_game_upload(folder: &str, version: &str) -> Value {
    json!({
        "new_game": { "folder": folder, "title": "Uploaded Game" },
        "version": { "name": version, "platform": "linux", "launch": "bin/game --fullscreen" },
        "files": file_list(),
    })
}

async fn put_part(
    app: &TestApp,
    token: &str,
    id: &str,
    part: u64,
    bytes: &[u8],
    hash: &str,
) -> Status {
    app.client
        .put(format!("/api/v1/client/uploads/{id}/parts/{part}"))
        .header(bearer(token))
        .header(Header::new("X-Ferric-Part-Sha256", hash.to_string()))
        .body(bytes)
        .dispatch()
        .await
        .status()
}

async fn send_part(app: &TestApp, token: &str, id: &str, part: u64) -> Status {
    let stream = stream();
    let start = (part as usize * 8).min(stream.len());
    let bytes = &stream[start..(start + 8).min(stream.len())];
    put_part(app, token, id, part, bytes, &sha(bytes)).await
}

#[rocket::async_test]
async fn upload_a_new_game_and_install_it() {
    let app = TestApp::new().await;
    let token = admin_client(&app).await;

    let (status, upload) = create(&app, &token, new_game_upload("Uploaded", "1.0")).await;
    assert_eq!(status, Status::Created, "{upload}");
    let id = upload["id"].as_str().unwrap().to_string();
    assert_eq!(upload["total_size"], 18);
    assert_eq!(upload["part_size"], 8);
    assert_eq!(upload["part_count"], 3);
    assert_eq!(upload["received_parts"], json!([]));
    let staging = app.library_path().join(".ferric-uploads").join(&id);
    assert!(staging.join("bin/game").exists());

    // The same target can't be uploaded twice at once.
    let (status, _) = create(&app, &token, new_game_upload("Uploaded", "1.0")).await;
    assert_eq!(status, Status::Conflict);

    // Bad parts are rejected without being recorded.
    let stream = stream();
    assert_eq!(
        put_part(&app, &token, &id, 1, &stream[8..16], &sha(b"wrong")).await,
        Status::BadRequest
    );
    assert_eq!(
        put_part(&app, &token, &id, 1, &stream[8..15], &sha(&stream[8..15])).await,
        Status::BadRequest,
        "short part"
    );
    assert_eq!(
        put_part(&app, &token, &id, 1, &stream[8..18], &sha(&stream[8..18])).await,
        Status::BadRequest,
        "long part"
    );
    assert_eq!(send_part(&app, &token, &id, 3).await, Status::NotFound);

    // Out of order, with a retry, and resumable status in between.
    assert_eq!(send_part(&app, &token, &id, 2).await, Status::NoContent);
    assert_eq!(send_part(&app, &token, &id, 0).await, Status::NoContent);
    let (_, status_body) = app
        .api_get(&format!("/api/v1/client/uploads/{id}"), &token)
        .await;
    assert_eq!(status_body["received_parts"], json!([0, 2]));
    assert_eq!(status_body["received_bytes"], 10);

    let (status, _) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Conflict, "a part is still missing");

    // Admins see it in progress, and a scan meanwhile ignores the staging folder.
    let (_, dashboard) = app.get_text("/admin").await;
    assert!(dashboard.contains("desktop client"));
    assert!(
        dashboard.contains("Uploaded Game") && dashboard.contains("66%"),
        "{dashboard}"
    );
    app.post_form("/admin/scan", &[]).await;
    assert!(ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .is_empty());

    assert_eq!(send_part(&app, &token, &id, 1).await, Status::NoContent);
    assert_eq!(
        send_part(&app, &token, &id, 1).await,
        Status::NoContent,
        "retries are fine"
    );

    let (status, finished) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Ok, "{finished}");
    let version_id = finished["version_id"].as_str().unwrap();
    assert_eq!(app.wait_for_manifest(version_id).await, "ready");
    assert!(!staging.exists());
    let (status, _) = app
        .api_get(&format!("/api/v1/client/uploads/{id}"), &token)
        .await;
    assert_eq!(status, Status::NotFound);

    // The files are in the library, described, and installable.
    let version_dir = app.library_path().join("Uploaded/1.0");
    for (path, bytes, _) in FILES {
        assert_eq!(
            std::fs::read(version_dir.join(path)).unwrap(),
            *bytes,
            "{path}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(version_dir.join("bin/game"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "executable bit kept");
    }
    let spec = std::fs::read_to_string(version_dir.join("ferric.version.toml")).unwrap();
    assert!(
        spec.contains("launch = \"bin/game --fullscreen\""),
        "{spec}"
    );
    let game_spec =
        std::fs::read_to_string(app.library_path().join("Uploaded/ferric.game.toml")).unwrap();
    assert!(game_spec.contains("Uploaded Game"));

    let game_id = finished["game_id"].as_str().unwrap();
    let (_, game) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(game["title"], "Uploaded Game");
    assert_eq!(game["versions"][0]["is_current"], true);
    assert_eq!(
        game["versions"][0]["launch_command"],
        "bin/game --fullscreen"
    );
    let (_, manifest) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/manifest"),
            &token,
        )
        .await;
    let paths: Vec<&str> = manifest["manifest"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["bin/game", "data/a.txt", "data/b.txt", "empty"]);

    // Uploading the same version name to the existing game is refused;
    // a new one is fine and shows up next to it.
    let (status, _) = create(
        &app,
        &token,
        json!({
            "game_id": game_id,
            "version": { "name": "1.0", "platform": "linux", "launch": "bin/game" },
            "files": file_list(),
        }),
    )
    .await;
    assert_eq!(status, Status::Conflict);
    let (status, _) = create(&app, &token, new_game_upload("Uploaded", "2.0")).await;
    assert_eq!(
        status,
        Status::Conflict,
        "folder is already a game: use game_id"
    );

    let (_, targets) = app.api_get("/api/v1/client/uploads/targets", &token).await;
    assert_eq!(targets["libraries"], json!(["main"]));
    assert_eq!(targets["games"][0]["id"], game_id);
    assert_eq!(targets["games"][0]["versions"], json!(["1.0"]));
}

#[rocket::async_test]
async fn cancelling_and_validation() {
    let app = TestApp::new().await;
    let token = admin_client(&app).await;

    let (status, upload) = create(&app, &token, new_game_upload("Cancelled", "1.0")).await;
    assert_eq!(status, Status::Created);
    let id = upload["id"].as_str().unwrap();
    assert_eq!(send_part(&app, &token, id, 0).await, Status::NoContent);
    let staging = app.library_path().join(".ferric-uploads").join(id);
    assert!(staging.exists());
    let response = app
        .client
        .delete(format!("/api/v1/client/uploads/{id}"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    assert!(!staging.exists());
    assert_eq!(send_part(&app, &token, id, 1).await, Status::NotFound);

    // Admins can cancel stuck uploads from the dashboard too.
    let (_, upload) = create(&app, &token, new_game_upload("Stuck", "1.0")).await;
    let id = upload["id"].as_str().unwrap();
    let response = app
        .post_form(&format!("/admin/uploads/{id}/cancel"), &[])
        .await;
    assert_eq!(super::location(&response), "/admin");
    assert!(!app.library_path().join(".ferric-uploads").join(id).exists());

    for files in [
        json!([{ "path": "../escape", "size": 1 }]),
        json!([{ "path": "/etc/passwd", "size": 1 }]),
        json!([{ "path": "a", "size": 1 }, { "path": "a/b", "size": 1 }]),
        json!([{ "path": "ferric.version.toml", "size": 1 }]),
        json!([]),
    ] {
        let (status, body) = create(
            &app,
            &token,
            json!({
                "new_game": { "folder": "Bad" },
                "version": { "name": "1.0", "platform": "linux", "launch": "game" },
                "files": files,
            }),
        )
        .await;
        assert_eq!(status, Status::BadRequest, "{files} {body}");
    }
    for (folder, version) in [(".hidden", "1.0"), ("Game", "../1.0"), ("a/b", "1.0")] {
        let (status, _) = create(&app, &token, new_game_upload(folder, version)).await;
        assert_eq!(status, Status::BadRequest, "{folder} {version}");
    }
    assert!(!app.library_path().join("Bad").exists());
}

#[rocket::async_test]
async fn only_admin_clients_can_upload() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.user("player", false).await;
    app.login("player").await;
    let token = app.pair_client("Player PC").await;

    let (status, _) = app.api_get("/api/v1/client/uploads/targets", &token).await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = create(&app, &token, new_game_upload("Nope", "1.0")).await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = app
        .api_get("/api/v1/client/uploads/targets", "not-a-token")
        .await;
    assert_eq!(status, Status::Unauthorized);
}

#[rocket::async_test]
async fn idle_uploads_and_orphaned_folders_are_cleaned_up() {
    let app = TestApp::new().await;
    let token = admin_client(&app).await;
    let (_, idle) = create(&app, &token, new_game_upload("Idle", "1.0")).await;
    let (_, active) = create(&app, &token, new_game_upload("Active", "1.0")).await;
    let staging = app.library_path().join(".ferric-uploads");
    let orphan = staging.join("upl_left_over_from_a_crash");
    std::fs::create_dir_all(orphan.join("deep")).unwrap();

    sqlx::query("UPDATE uploads SET updated_at = '2020-01-01T00:00:00Z' WHERE id = ?")
        .bind(idle["id"].as_str().unwrap())
        .execute(&app.pool)
        .await
        .unwrap();
    ferric::uploads::expire(&app.pool, &app.config())
        .await
        .unwrap();

    assert!(!staging.join(idle["id"].as_str().unwrap()).exists());
    assert!(!orphan.exists());
    assert!(staging.join(active["id"].as_str().unwrap()).exists());
    let remaining = ferric::uploads::list(&app.pool).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].game_folder, "Active");
}
