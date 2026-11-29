//! Uploading versions from an admin's desktop client: a manifest first,
//! then only the chunks and packs the server doesn't have.

use std::collections::HashMap;
use std::path::Path;

use ferric::library::manifest::{self, Layout, Manifest};
use rocket::http::{ContentType, Status};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{bearer, TestApp};

/// Small files (under 8 bytes) are packed; packs hold up to 32 bytes.
pub(super) fn layout() -> Layout {
    Layout {
        chunk_size: 8,
        pack_threshold: 8,
        pack_size: 32,
    }
}

pub(super) async fn app() -> TestApp {
    TestApp::with_layout(layout()).await
}

/// A game folder outside the library, as the admin has it on their PC.
pub(super) fn source(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, bytes) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    dir
}

pub(super) const GAME: &[(&str, &[u8])] = &[
    ("bin/game", b"0123456789abcdefXYZ"), // 3 chunks
    ("data/a.txt", b"aa"),                // packed
    ("data/b.txt", b"bbbb"),              // packed
    ("empty", b""),
    ("readme", b"read me!"), // exactly one chunk
];

/// Every blob of a manifest, by hash, built from the source folder the way
/// a client would.
pub(super) fn blobs(dir: &Path, manifest: &Manifest) -> HashMap<String, Vec<u8>> {
    let mut blobs = HashMap::new();
    for file in &manifest.files {
        let bytes = std::fs::read(dir.join(&file.path)).unwrap();
        for (index, hash) in file.chunks.iter().enumerate() {
            let (offset, len) = file.chunk_range(manifest.chunk_size, index).unwrap();
            blobs.insert(
                hash.clone(),
                bytes[offset as usize..(offset + len) as usize].to_vec(),
            );
        }
    }
    for pack in &manifest.packs {
        let mut bytes = Vec::new();
        for &member in &pack.files {
            bytes.extend(std::fs::read(dir.join(&manifest.files[member].path)).unwrap());
        }
        blobs.insert(pack.sha256.clone(), bytes);
    }
    blobs
}

pub(super) async fn admin_client(app: &TestApp) -> String {
    app.user("admin", true).await;
    app.login("admin").await;
    app.pair_client("Uploader").await
}

pub(super) async fn create(app: &TestApp, token: &str, body: Value) -> (Status, Value) {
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

pub(super) fn new_game(folder: &str, version: &str, manifest: &Manifest) -> Value {
    json!({
        "new_game": { "folder": folder, "title": "Uploaded Game" },
        "version": { "name": version, "platform": "linux", "launch": "bin/game --fullscreen" },
        "manifest": manifest,
    })
}

pub(super) async fn put(app: &TestApp, token: &str, id: &str, hash: &str, bytes: &[u8]) -> Status {
    app.client
        .put(format!("/api/v1/client/uploads/{id}/blobs/{hash}"))
        .header(bearer(token))
        .body(bytes)
        .dispatch()
        .await
        .status()
}

pub(super) fn missing(upload: &Value) -> Vec<String> {
    let mut hashes: Vec<String> = upload["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|blob| blob["hash"].as_str().unwrap().to_string())
        .collect();
    hashes.sort();
    hashes
}

/// Upload everything the server asks for and finish. Returns the response.
pub(super) async fn upload_all(
    app: &TestApp,
    token: &str,
    body: Value,
    blobs: &HashMap<String, Vec<u8>>,
) -> Value {
    let (status, upload) = create(app, token, body).await;
    assert_eq!(status, Status::Created, "{upload}");
    let id = upload["id"].as_str().unwrap();
    for hash in missing(&upload) {
        assert_eq!(
            put(app, token, id, &hash, &blobs[&hash]).await,
            Status::NoContent
        );
    }
    let (status, finished) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Ok, "{finished}");
    finished
}

async fn get_bytes(app: &TestApp, token: &str, uri: &str) -> Vec<u8> {
    let response = app
        .client
        .get(uri.to_string())
        .header(bearer(token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok, "{uri}");
    response.into_bytes().await.unwrap()
}

/// Download a version like a client: every chunk and pack, verified, and
/// rebuilt into files. Returns path → bytes.
pub(super) async fn download(
    app: &TestApp,
    token: &str,
    version_id: &str,
) -> HashMap<String, Vec<u8>> {
    let (status, body) = app
        .api_get(
            &format!("/api/v1/client/versions/{version_id}/manifest"),
            token,
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let manifest: Manifest = serde_json::from_value(body["manifest"].clone()).unwrap();
    let mut packs = Vec::new();
    for (index, pack) in manifest.packs.iter().enumerate() {
        let bytes = get_bytes(
            app,
            token,
            &format!("/api/v1/client/versions/{version_id}/packs/{index}"),
        )
        .await;
        assert_eq!(hex::encode(Sha256::digest(&bytes)), pack.sha256);
        packs.push(bytes);
    }
    let mut files = HashMap::new();
    for (index, file) in manifest.files.iter().enumerate() {
        let mut bytes = Vec::new();
        if let Some(packed) = &file.pack {
            let start = packed.offset as usize;
            bytes.extend_from_slice(&packs[packed.index][start..start + file.size as usize]);
        } else {
            for (chunk, hash) in file.chunks.iter().enumerate() {
                let piece = get_bytes(
                    app,
                    token,
                    &format!("/api/v1/client/versions/{version_id}/files/{index}/chunks/{chunk}"),
                )
                .await;
                assert_eq!(&hex::encode(Sha256::digest(&piece)), hash);
                bytes.extend(piece);
            }
        }
        assert_eq!(bytes.len() as u64, file.size);
        files.insert(file.path.clone(), bytes);
    }
    files
}

#[rocket::async_test]
async fn upload_a_new_game_and_install_it() {
    let app = app().await;
    let token = admin_client(&app).await;
    let dir = source(GAME);
    let manifest = manifest::generate(dir.path(), layout()).unwrap();
    assert!(!manifest.packs.is_empty(), "the sample exercises packs");
    let blobs = blobs(dir.path(), &manifest);

    let (status, upload) = create(&app, &token, new_game("Uploaded", "1.0", &manifest)).await;
    assert_eq!(status, Status::Created, "{upload}");
    let id = upload["id"].as_str().unwrap().to_string();
    assert_eq!(upload["storage"], "library-main");
    assert_eq!(upload["total_size"], 33);
    let needed = missing(&upload);
    assert_eq!(needed.len() as i64, upload["blob_count"].as_i64().unwrap());
    let mut expected: Vec<String> = blobs.keys().cloned().collect();
    expected.sort();
    assert_eq!(needed, expected);

    // The same target can't be uploaded twice at once.
    let (status, _) = create(&app, &token, new_game("Uploaded", "1.0", &manifest)).await;
    assert_eq!(status, Status::Conflict);

    // Bad blobs are refused and nothing is recorded.
    let first = &needed[0];
    let mut wrong = blobs[first].clone();
    wrong[0] ^= 1;
    assert_eq!(
        put(&app, &token, &id, first, &wrong).await,
        Status::BadRequest
    );
    assert_eq!(
        put(&app, &token, &id, first, &blobs[first][1..]).await,
        Status::BadRequest,
        "short"
    );
    let stranger = "ab".repeat(32);
    assert_eq!(
        put(&app, &token, &id, &stranger, b"x").await,
        Status::BadRequest
    );
    assert_eq!(
        put(&app, &token, &id, "NOT-A-HASH", b"x").await,
        Status::BadRequest
    );

    // Send all but one, with a retry: resumable from the status.
    for hash in &needed[1..] {
        assert_eq!(
            put(&app, &token, &id, hash, &blobs[hash]).await,
            Status::NoContent
        );
    }
    assert_eq!(
        put(&app, &token, &id, &needed[1], &blobs[&needed[1]]).await,
        Status::NoContent
    );
    let (_, status_body) = app
        .api_get(&format!("/api/v1/client/uploads/{id}"), &token)
        .await;
    assert_eq!(missing(&status_body), vec![first.clone()]);
    let (status, _) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Conflict, "a blob is still missing");

    // Admins see it in progress; a scan meanwhile imports nothing.
    let (_, dashboard) = app.get_text("/admin/uploads").await;
    assert!(dashboard.contains("desktop client") && dashboard.contains("Uploaded Game"));
    app.post_form("/admin/scan", &[]).await;
    assert!(ferric::library::list_games(&app.pool, true)
        .await
        .unwrap()
        .is_empty());

    assert_eq!(
        put(&app, &token, &id, first, &blobs[first]).await,
        Status::NoContent
    );
    let (status, finished) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Ok, "{finished}");
    let game_id = finished["game_id"].as_str().unwrap();
    let version_id = finished["version_id"].as_str().unwrap();
    let (status, _) = app
        .api_get(&format!("/api/v1/client/uploads/{id}"), &token)
        .await;
    assert_eq!(status, Status::NotFound);

    // Ready at once, served from the library's hidden store, no folder.
    let version = ferric::library::get_version(&app.pool, version_id)
        .await
        .unwrap();
    assert!(version.is_ready() && version.is_current);
    assert_eq!(version.content_store.as_deref(), Some("library-main"));
    assert!(!app.library_path().join("Uploaded").exists());
    let downloaded = download(&app, &token, version_id).await;
    for (path, bytes) in GAME {
        assert_eq!(downloaded[*path], *bytes, "{path}");
    }
    let (_, game) = app
        .api_get(&format!("/api/v1/client/games/{game_id}"), &token)
        .await;
    assert_eq!(game["title"], "Uploaded Game");
    assert_eq!(
        game["versions"][0]["launch_command"],
        "bin/game --fullscreen"
    );

    // Scans don't trip over a game without a folder.
    app.post_form("/admin/scan", &[]).await;
    let report = app.get_text("/admin/libraries").await.1;
    assert!(!report.contains("No such file"), "{report}");
    let (_, admin_game) = app.get_text(&format!("/admin/games/{game_id}")).await;
    assert!(admin_game.contains("in storage library-main"));
    assert!(!admin_game.contains("Re-index"), "nothing to re-index");

    // Same version name again: refused. Same folder as a new game: refused.
    let (status, _) = create(
        &app,
        &token,
        json!({
            "game_id": game_id,
            "version": { "name": "1.0", "platform": "linux", "launch": "bin/game" },
            "manifest": manifest,
        }),
    )
    .await;
    assert_eq!(status, Status::Conflict);
    let (status, _) = create(&app, &token, new_game("Uploaded", "2.0", &manifest)).await;
    assert_eq!(
        status,
        Status::Conflict,
        "folder is already a game: use game_id"
    );

    let (_, targets) = app.api_get("/api/v1/client/uploads/targets", &token).await;
    assert_eq!(targets["layout"]["chunk_size"], 8);
    assert_eq!(targets["libraries"][0]["storage"], "library-main");
    assert_eq!(targets["games"][0]["versions"], json!(["1.0"]));
}

#[rocket::async_test]
async fn patches_only_send_what_changed() {
    let app = app().await;
    let token = admin_client(&app).await;
    let v1 = source(GAME);
    let m1 = manifest::generate(v1.path(), layout()).unwrap();
    let finished = upload_all(
        &app,
        &token,
        new_game("Game", "1.0", &m1),
        &blobs(v1.path(), &m1),
    )
    .await;
    let game_id = finished["game_id"].as_str().unwrap().to_string();

    // 1.1 changes the middle chunk of bin/game and nothing else.
    let mut patched: Vec<(&str, &[u8])> = GAME.to_vec();
    patched[0] = ("bin/game", b"01234567ABCDEFGHXYZ");
    let v2 = source(&patched);
    let m2 = manifest::generate(v2.path(), layout()).unwrap();
    let blobs2 = blobs(v2.path(), &m2);
    let (status, upload) = create(
        &app,
        &token,
        json!({
            "game_id": game_id,
            "version": { "name": "1.1", "platform": "linux", "launch": "bin/game" },
            "manifest": m2,
        }),
    )
    .await;
    assert_eq!(status, Status::Created, "{upload}");
    assert_eq!(
        missing(&upload),
        vec![hex::encode(Sha256::digest(b"ABCDEFGH"))]
    );
    assert_eq!(upload["missing_bytes"], 8);
    let id = upload["id"].as_str().unwrap();
    for hash in missing(&upload) {
        assert_eq!(
            put(&app, &token, id, &hash, &blobs2[&hash]).await,
            Status::NoContent
        );
    }
    let (status, finished) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let downloaded = download(&app, &token, finished["version_id"].as_str().unwrap()).await;
    assert_eq!(downloaded["bin/game"], b"01234567ABCDEFGHXYZ");
    assert_eq!(downloaded["data/a.txt"], b"aa");
}

#[rocket::async_test]
async fn packs_are_checked_file_by_file() {
    let app = app().await;
    let token = admin_client(&app).await;
    let dir = source(GAME);
    let mut manifest = manifest::generate(dir.path(), layout()).unwrap();
    let blobs = blobs(dir.path(), &manifest);
    // Lie about one packed file's hash: the pack's own hash still matches.
    let packed = manifest
        .files
        .iter_mut()
        .find(|f| f.pack.is_some())
        .unwrap();
    packed.pack.as_mut().unwrap().sha256 = "cd".repeat(32);
    let pack_hash = manifest.packs[packed.pack.as_ref().unwrap().index]
        .sha256
        .clone();

    let (status, upload) = create(&app, &token, new_game("Liar", "1.0", &manifest)).await;
    assert_eq!(status, Status::Created);
    let id = upload["id"].as_str().unwrap();
    assert_eq!(
        put(&app, &token, id, &pack_hash, &blobs[&pack_hash]).await,
        Status::BadRequest
    );
}

#[rocket::async_test]
async fn validation_permissions_cancelling_and_expiry() {
    let app = app().await;
    let token = admin_client(&app).await;
    let dir = source(GAME);
    let manifest = manifest::generate(dir.path(), layout()).unwrap();

    let mut wrong_chunk_size = manifest.clone();
    wrong_chunk_size.chunk_size = 4;
    let mut escape = manifest.clone();
    escape.files[0].path = "../escape".into();
    for broken in [wrong_chunk_size, escape] {
        let (status, body) = create(&app, &token, new_game("Bad", "1.0", &broken)).await;
        assert_eq!(status, Status::BadRequest, "{body}");
    }
    for (folder, version) in [(".hidden", "1.0"), ("Game", "../1.0"), ("a/b", "1.0")] {
        let (status, _) = create(&app, &token, new_game(folder, version, &manifest)).await;
        assert_eq!(status, Status::BadRequest, "{folder} {version}");
    }

    // Cancel from the client and from the dashboard.
    let (_, upload) = create(&app, &token, new_game("Cancelled", "1.0", &manifest)).await;
    let id = upload["id"].as_str().unwrap();
    let response = app
        .client
        .delete(format!("/api/v1/client/uploads/{id}"))
        .header(bearer(&token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    assert_eq!(
        put(&app, &token, id, &"ab".repeat(32), b"x").await,
        Status::NotFound
    );
    let (_, upload) = create(&app, &token, new_game("Stuck", "1.0", &manifest)).await;
    let id = upload["id"].as_str().unwrap();
    let response = app
        .post_form(&format!("/admin/uploads/{id}/cancel"), &[])
        .await;
    assert_eq!(super::location(&response), "/admin/uploads");

    // Idle uploads expire; staging folders of the old protocol go too.
    let (_, idle) = create(&app, &token, new_game("Idle", "1.0", &manifest)).await;
    sqlx::query("UPDATE uploads SET updated_at = '2020-01-01T00:00:00Z' WHERE id = ?")
        .bind(idle["id"].as_str().unwrap())
        .execute(&app.pool)
        .await
        .unwrap();
    let legacy = app.library_path().join(".ferric-uploads/upl_old");
    std::fs::create_dir_all(&legacy).unwrap();
    ferric::uploads::expire(&app.pool, &app.config())
        .await
        .unwrap();
    assert!(ferric::uploads::list(&app.pool).await.unwrap().is_empty());
    assert!(!app.library_path().join(".ferric-uploads").exists());

    // Players can't upload.
    app.logout().await;
    app.user("player", false).await;
    app.login("player").await;
    let player = app.pair_client("Player PC").await;
    let (status, _) = app.api_get("/api/v1/client/uploads/targets", &player).await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = create(&app, &player, new_game("Nope", "1.0", &manifest)).await;
    assert_eq!(status, Status::Forbidden);
}
