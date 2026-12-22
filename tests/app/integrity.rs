//! Integrity checks: damaged game files, cloud saves and stored game data
//! are found, hidden from players, and recover once fixed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rocket::http::Status;

use super::content::{disk, version_named, write_version};
use super::saves::{cloud, setup, upload, zip};
use super::uploads::{download, layout, GAME};
use super::TestApp;

/// Run a check from the admin page and wait for it to finish.
async fn check(app: &TestApp) -> ferric::integrity::Report {
    app.post_form("/admin/integrity/check", &[]).await;
    for _ in 0..400 {
        let (_, page) = app.get_text("/admin/storage").await;
        if !page.contains("Checking…") {
            return ferric::integrity::last_report(&app.pool)
                .await
                .unwrap()
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the integrity check never finished");
}

async fn issue_kinds(app: &TestApp) -> Vec<String> {
    ferric::integrity::issues(&app.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|issue| issue.kind)
        .collect()
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if let Some(found) = find(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|file| file == name) {
            return Some(path);
        }
    }
    None
}

/// Same size, different bytes: only hashing notices.
fn corrupt(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(path, bytes).unwrap();
}

#[rocket::async_test]
async fn damaged_game_files_and_saves_are_found_and_hidden() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let version_id = ferric::library::list_versions(&app.pool, &game_id)
        .await
        .unwrap()
        .remove(0)
        .id;
    assert_eq!(app.wait_for_manifest(&version_id).await, "ready");
    let token = app.pair_client("PC").await;
    let (status, s1) = upload(&app, &token, &game_id, "", &zip("save one")).await;
    assert_eq!(status, Status::Created, "{s1}");
    let (status, s2) = upload(&app, &token, &game_id, "&force=true", &zip("save two")).await;
    assert_eq!(status, Status::Created, "{s2}");

    let report = check(&app).await;
    assert_eq!(
        (report.versions, report.snapshots, report.problems),
        (1, 2, 0)
    );

    corrupt(&app.library_path().join("Game/v1/game.exe"));
    let s2_id = s2["id"].as_str().unwrap();
    corrupt(&find(&app.config().data_dir, &format!("{s2_id}.zip")).unwrap());
    let report = check(&app).await;
    assert_eq!(report.problems, 2);
    let mut kinds = issue_kinds(&app).await;
    kinds.sort();
    assert_eq!(kinds, ["snapshot", "version"]);

    // The version is hidden from players, with a clear answer if asked for.
    let version = ferric::library::get_version(&app.pool, &version_id)
        .await
        .unwrap();
    assert!(version.damaged && !version.is_available());
    let (status, body) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/manifest"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Conflict, "{body}");
    assert!(body["message"].as_str().unwrap().contains("damaged"));
    let (_, game) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(game["versions"].as_array().map(Vec::len), Some(0), "{game}");

    // The cloud version falls back to the newest good snapshot.
    let saves = cloud(&app, &token, &game_id).await;
    assert_eq!(saves["cloud"]["id"], s1["id"]);

    // Admins are told where.
    let (_, overview) = app.get_text("/admin").await;
    assert!(overview.contains("integrity problem"), "{overview}");
    let (_, storage) = app.get_text("/admin/storage").await;
    assert!(storage.contains("2 problems"));

    // Re-indexing (the files were changed on purpose) clears it.
    app.post_form(&format!("/admin/versions/{version_id}/rescan"), &[])
        .await;
    assert_eq!(app.wait_for_manifest(&version_id).await, "ready");
    let version = ferric::library::get_version(&app.pool, &version_id)
        .await
        .unwrap();
    assert!(version.is_available());
    let report = check(&app).await;
    assert_eq!(report.problems, 1, "only the damaged save is left");
}

#[rocket::async_test]
async fn damaged_game_data_in_a_store_is_restored_by_reindexing() {
    let store_dir = tempfile::tempdir().unwrap();
    let store_path = store_dir.path().to_path_buf();
    let app = TestApp::with_config(|config| {
        config.manifest_layout = layout();
        config.storage.push(disk("disk2", &store_path));
        config.libraries[0].storage = Some("disk2".into());
    })
    .await;
    app.user("admin", true).await;
    app.login("admin").await;
    let token = app.pair_client("PC").await;
    write_version(&app, "v1", GAME);
    app.post_form("/admin/scan", &[]).await;
    let v1 = version_named(&app, "v1").await;
    assert_eq!(v1.content_store.as_deref(), Some("disk2"));
    let blobs_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let blob = walkdir::WalkDir::new(store_path.join("blobs"))
        .into_iter()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.file_type().is_file())
        .unwrap();
    corrupt(blob.path());
    let report = check(&app).await;
    assert_eq!(report.blobs as i64, blobs_before);
    assert!(issue_kinds(&app).await.contains(&"blob".to_string()));
    let version = ferric::library::get_version(&app.pool, &v1.id)
        .await
        .unwrap();
    assert!(version.damaged);
    assert!(blob.path().exists(), "left in place until it's replaced");

    // Still reported (and hidden) on the next run.
    check(&app).await;
    assert!(issue_kinds(&app).await.contains(&"version".to_string()));

    // Re-indexing from the folder stores the missing piece again.
    app.post_form(&format!("/admin/versions/{}/rescan", v1.id), &[])
        .await;
    for _ in 0..400 {
        let version = ferric::library::get_version(&app.pool, &v1.id)
            .await
            .unwrap();
        if !version.damaged && !version.reindexing && version.is_ready() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let downloaded = download(&app, &token, &v1.id).await;
    for (path, bytes) in GAME {
        assert_eq!(downloaded[*path], *bytes, "{path}");
    }
    let report = check(&app).await;
    assert_eq!(report.problems, 0, "{:?}", issue_kinds(&app).await);
}

#[rocket::async_test]
async fn a_store_that_looks_emptied_is_reported_not_forgotten() {
    // E.g. a disk that isn't mounted, or a bucket prefix changed by mistake.
    let store_dir = tempfile::tempdir().unwrap();
    let store_path = store_dir.path().join("store");
    let app = TestApp::with_config(|config| {
        config.manifest_layout = layout();
        config.storage.push(disk("disk2", &store_path));
        config.libraries[0].storage = Some("disk2".into());
    })
    .await;
    app.user("admin", true).await;
    app.login("admin").await;
    let token = app.pair_client("PC").await;
    write_version(&app, "v1", GAME);
    app.post_form("/admin/scan", &[]).await;
    let v1 = version_named(&app, "v1").await;
    assert_eq!(v1.content_store.as_deref(), Some("disk2"));
    let blobs_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert!(blobs_before >= 2, "{blobs_before}");

    let away = store_dir.path().join("unmounted");
    std::fs::rename(&store_path, &away).unwrap();
    check(&app).await;
    assert_eq!(issue_kinds(&app).await, ["store"]);
    let blobs_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(blobs_after, blobs_before, "nothing forgotten");
    let version = ferric::library::get_version(&app.pool, &v1.id)
        .await
        .unwrap();
    assert!(!version.damaged, "nothing hidden");

    // Back in place: all fine again, nothing to re-upload.
    std::fs::rename(&away, &store_path).unwrap();
    let report = check(&app).await;
    assert_eq!(report.problems, 0, "{:?}", issue_kinds(&app).await);
    let downloaded = download(&app, &token, &v1.id).await;
    for (path, bytes) in GAME {
        assert_eq!(downloaded[*path], *bytes, "{path}");
    }
}
