//! Safety limits: free disk space and cloud save quotas.

use rocket::http::Status;
use serde_json::json;

use super::saves::{setup, upload, zip};
use super::TestApp;

#[rocket::async_test]
async fn cloud_saves_respect_the_quota() {
    let app = TestApp::with_config(|config| config.saves.quota_mib = 1).await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;

    let mut big = zip("");
    big.resize(700 * 1024, b'x');
    let (status, _) = upload(&app, &token, &game_id, "", &big).await;
    assert_eq!(status, Status::Created);
    let mut other = zip("different");
    other.resize(700 * 1024, b'y');
    let (status, body) = upload(&app, &token, &game_id, "&force=true", &other).await;
    assert_eq!(status, Status::InsufficientStorage, "{body}");
    assert_eq!(body["error"], "insufficient_storage");
    assert!(body["message"].as_str().unwrap().contains("quota"));

    let (_, page) = app.get_text("/account").await;
    assert!(
        page.contains("Cloud saves") && page.contains("700.0 KiB used of 1.0 MiB"),
        "{page}"
    );
}

#[rocket::async_test]
async fn a_nearly_full_disk_refuses_new_data() {
    // An impossible safety margin: every disk is "nearly full".
    let app =
        TestApp::with_config(|config| config.server.min_free_mib = u64::MAX / (1 << 21)).await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;

    let (status, body) = upload(&app, &token, &game_id, "", &zip("save")).await;
    assert_eq!(status, Status::InsufficientStorage, "{body}");
    assert!(body["message"]
        .as_str()
        .unwrap()
        .contains("low on disk space"));

    let (status, body) = app
        .api_post(
            "/api/v1/client/uploads",
            Some(&token),
            json!({
                "new_game": { "folder": "Big" },
                "version": { "name": "1", "platform": "linux", "launch": "game" },
                "manifest": { "format": 2, "chunk_size": 4, "total_size": 0,
                              "files": [{ "path": "game", "size": 4, "executable": false,
                                          "chunks": ["ab".repeat(32)] }],
                              "packs": [] },
            }),
        )
        .await;
    assert_eq!(status, Status::InsufficientStorage, "{body}");
}
