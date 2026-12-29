//! Sample responses for every JSON endpoint of the client API, written by
//! the real handlers and compared with the copies in `docs/api-fixtures/`.
//!
//! A change to a response shape fails this test until the fixtures are
//! regenerated, so it shows up in review, and Ferric Desktop's CI checks it
//! can still read every file:
//!
//! ```sh
//! FERRIC_UPDATE_FIXTURES=1 cargo test --test app fixtures
//! ```
//!
//! Ids, tokens, pairing codes, timestamps and the server version change on
//! every run, so they're replaced with stable values of the same shape (ids
//! stay consistent across files within one run).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use ferric::library::manifest;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use super::{collections, location, save_chunks, saves, uploads, TestApp};

const UPDATE_ENV: &str = "FERRIC_UPDATE_FIXTURES";
const FIXED_TIME: &str = "2026-01-01T00:00:00Z";

/// Collects responses and swaps volatile values for stable ones.
#[derive(Default)]
struct Fixtures {
    files: BTreeMap<String, Value>,
    ids: HashMap<String, String>,
}

impl Fixtures {
    fn add(&mut self, name: &str, status: Status, expected: Status, body: Value) {
        assert_eq!(status, expected, "{name}: {body}");
        assert!(!body.is_null(), "{name}: empty body");
        let body = self.normalize(None, body);
        assert!(
            self.files.insert(name.to_string(), body).is_none(),
            "duplicate fixture {name}"
        );
    }

    fn normalize(&mut self, key: Option<&str>, value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| {
                        let v = self.normalize(Some(&k), v);
                        (k, v)
                    })
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|v| self.normalize(key, v)).collect())
            }
            Value::String(text) => Value::String(self.normalize_str(key.unwrap_or(""), text)),
            other => other,
        }
    }

    fn normalize_str(&mut self, key: &str, text: String) -> String {
        if let Some((prefix, rest)) = text.split_once('_') {
            if !prefix.is_empty()
                && prefix.bytes().all(|b| b.is_ascii_lowercase())
                && rest.len() == 32
                && rest.bytes().all(|b| b.is_ascii_hexdigit())
            {
                let stable = format!("{prefix}_{:032x}", self.ids.len() + 1);
                return self.ids.entry(text).or_insert(stable).clone();
            }
        }
        match key {
            "token" | "poll_token" => "<token>".into(),
            "user_code" => "ABCD-EFGH".into(),
            "verification_url_complete" => match text.split_once("?code=") {
                Some((base, _)) => format!("{base}?code=ABCD-EFGH"),
                None => text,
            },
            "version" if text == env!("CARGO_PKG_VERSION") => "0.0.0".into(),
            _ if key.ends_with("_at") && is_timestamp(&text) => FIXED_TIME.into(),
            _ => text,
        }
    }

    fn dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/api-fixtures")
    }

    /// Write the fixtures (with FERRIC_UPDATE_FIXTURES set) or compare them
    /// with the committed ones.
    fn finish(self) {
        let dir = Self::dir();
        let update = std::env::var_os(UPDATE_ENV).is_some();
        if update {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let mut problems = Vec::new();
        for (name, body) in &self.files {
            let path = dir.join(format!("{name}.json"));
            let text = format!("{}\n", serde_json::to_string_pretty(body).unwrap());
            if update {
                std::fs::write(&path, &text).unwrap();
            } else {
                match std::fs::read_to_string(&path) {
                    Ok(committed) if committed == text => {}
                    Ok(committed) => problems.push(format!(
                        "{name}.json changed:\n--- committed\n{committed}--- now\n{text}"
                    )),
                    Err(_) => problems.push(format!("{name}.json is missing:\n{text}")),
                }
            }
        }
        // Fixtures for responses that no longer exist.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
            else {
                continue;
            };
            if !self.files.contains_key(name) {
                if update {
                    std::fs::remove_file(&path).unwrap();
                } else {
                    problems.push(format!("{name}.json has no matching response"));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "client API responses differ from docs/api-fixtures. If the change is \
             intended, run `{UPDATE_ENV}=1 cargo test --test app fixtures` and commit \
             the result.\n\n{}",
            problems.join("\n\n")
        );
    }
}

fn is_timestamp(text: &str) -> bool {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).is_ok()
}

async fn import_version(app: &TestApp, game_id: &str, name: &str) -> String {
    let response = app
        .post_form(
            &format!("/admin/games/{game_id}/versions"),
            &[
                ("name", name),
                ("platform", "linux"),
                ("launch_command", "bin/game --fullscreen"),
                ("setup_command", ""),
            ],
        )
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    let version = ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.name == name)
        .unwrap();
    assert_eq!(app.wait_for_manifest(&version.id).await, "ready");
    version.id
}

/// Pairing, account, library, downloads, playtime, cloud saves and errors.
async fn player_fixtures(fixtures: &mut Fixtures) {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.login("admin").await;
    app.write_file("Sample Game/v1/bin/game", b"aaaabbbbcccc");
    app.write_file("Sample Game/v1/data.bin", b"same");
    app.write_file("Sample Game/v2/bin/game", b"aaaaBBBBcccc");
    app.write_file("Sample Game/v2/data.bin", b"same");
    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "Sample Game"),
                ("title", "Sample Game"),
            ],
        )
        .await;
    let game_id = location(&response)
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string();
    let v1 = import_version(&app, &game_id, "v1").await;
    let v2 = import_version(&app, &game_id, "v2").await;

    // Pairing, step by step.
    let (status, started) = app
        .api_post(
            "/api/v1/client/pair/start",
            None,
            json!({ "name": "Desktop", "platform": "linux" }),
        )
        .await;
    let poll = json!({ "poll_token": started["poll_token"] });
    let code = started["user_code"].as_str().unwrap().to_string();
    fixtures.add("pair_start", status, Status::Ok, started);
    let (status, pending) = app
        .api_post("/api/v1/client/pair/poll", None, poll.clone())
        .await;
    fixtures.add("pair_poll_pending", status, Status::Ok, pending);
    app.post_form("/device/approve", &[("code", &code)]).await;
    let (status, approved) = app.api_post("/api/v1/client/pair/poll", None, poll).await;
    let token = approved["token"].as_str().unwrap().to_string();
    fixtures.add("pair_poll_approved", status, Status::Ok, approved);

    let (status, body) = app.api_get("/api/v1/client/me", &token).await;
    fixtures.add("me", status, Status::Ok, body);

    // Played once, so playtime is filled in everywhere.
    let (status, _) = app
        .api_post(
            "/api/v1/client/playtime",
            Some(&token),
            json!({
                "game_id": game_id,
                "started_at": "2026-01-01T10:00:00Z",
                "duration_seconds": 3600,
                "session_id": "fixture-session",
            }),
        )
        .await;
    assert_eq!(status, Status::NoContent);

    for (name, uri) in [
        ("library", "/api/v1/client/library".to_string()),
        ("game", format!("/api/v1/client/games/{game_id}")),
        ("manifest", format!("/api/v1/client/versions/{v2}/manifest")),
        (
            "delta",
            format!("/api/v1/client/versions/{v2}/delta?from={v1}"),
        ),
        ("playtime", "/api/v1/client/playtime".to_string()),
    ] {
        let (status, body) = app.api_get(&uri, &token).await;
        fixtures.add(name, status, Status::Ok, body);
    }

    // A favourite and one custom collection.
    let base = "/api/v1/client/collections";
    let collection = format!("{base}/7d9f2a54-3c1e-4b8a-9f60-2e5d8c1a4b37");
    let name = json!({ "name": "Couch co-op" });
    let (status, _) = collections::put(&app, &collection, &token, Some(name.clone())).await;
    assert_eq!(status, Status::Ok);
    for uri in [format!("{base}/favourites"), collection.clone()] {
        let member = format!("{uri}/games/{game_id}");
        let (status, _) = collections::put(&app, &member, &token, None).await;
        assert_eq!(status, Status::NoContent);
    }
    let (status, body) = collections::put(&app, &collection, &token, Some(name)).await;
    fixtures.add("collection", status, Status::Ok, body);
    let (status, body) = app.api_get(base, &token).await;
    fixtures.add("collections", status, Status::Ok, body);

    // Cloud saves: empty, one snapshot, a conflict.
    let saves_uri = format!("/api/v1/client/games/{game_id}/saves");
    let (status, body) = app.api_get(&saves_uri, &token).await;
    fixtures.add("saves_empty", status, Status::Ok, body);
    let save = |bytes: Vec<u8>, query: String| {
        let uri = format!("{saves_uri}?platform=linux{query}");
        let hash = saves::sha(&bytes);
        let token = token.clone();
        let app = &app;
        async move {
            let response = app
                .client
                .post(uri)
                .header(super::bearer(&token))
                .header(ContentType::ZIP)
                .header(Header::new("X-Ferric-Save-Sha256", hash))
                .body(bytes)
                .dispatch()
                .await;
            let status = response.status();
            let body = response.into_string().await.unwrap_or_default();
            (status, serde_json::from_str(&body).unwrap_or(Value::Null))
        }
    };
    let (status, first) = save(saves::zip("save 1"), String::new()).await;
    let first_id = first["id"].as_str().unwrap().to_string();
    fixtures.add("save_upload", status, Status::Created, first);
    let (status, _) = save(saves::zip("save 2"), format!("&parent={first_id}")).await;
    assert_eq!(status, Status::Created);
    let (status, body) = save(saves::zip("stale"), format!("&parent={first_id}")).await;
    fixtures.add("save_conflict", status, Status::Conflict, body);
    let (status, body) = app.api_get(&saves_uri, &token).await;
    fixtures.add("saves", status, Status::Ok, body);

    // Every error has the same body.
    let (status, body) = app.api_get("/api/v1/client/me", "not-a-token").await;
    fixtures.add("error_unauthorized", status, Status::Unauthorized, body);
    let (status, body) = app
        .api_get("/api/v1/client/games/game_missing", &token)
        .await;
    fixtures.add("error_not_found", status, Status::NotFound, body);
}

/// Uploading a version from an admin's client.
async fn upload_fixtures(fixtures: &mut Fixtures) {
    let app = uploads::app().await;
    let token = uploads::admin_client(&app).await;
    let (status, body) = app.api_get("/api/v1/client/uploads/targets", &token).await;
    fixtures.add("upload_targets", status, Status::Ok, body);

    let dir = uploads::source(uploads::GAME);
    let manifest = manifest::generate(dir.path(), uploads::layout()).unwrap();
    let blobs = uploads::blobs(dir.path(), &manifest);
    let (status, upload) = uploads::create(
        &app,
        &token,
        uploads::new_game("Uploaded", "1.0", &manifest),
    )
    .await;
    let id = upload["id"].as_str().unwrap().to_string();
    let mut needed = uploads::missing(&upload);
    fixtures.add("upload_created", status, Status::Created, upload);

    let last = needed.pop().unwrap();
    for hash in &needed {
        assert_eq!(
            uploads::put(&app, &token, &id, hash, &blobs[hash]).await,
            Status::NoContent
        );
    }
    let (status, body) = app
        .api_get(&format!("/api/v1/client/uploads/{id}"), &token)
        .await;
    fixtures.add("upload_status", status, Status::Ok, body);
    let (status, body) = app.api_get("/api/v1/client/uploads", &token).await;
    fixtures.add("uploads", status, Status::Ok, body);

    assert_eq!(
        uploads::put(&app, &token, &id, &last, &blobs[&last]).await,
        Status::NoContent
    );
    let (status, body) = app
        .api_post(
            &format!("/api/v1/client/uploads/{id}/finish"),
            Some(&token),
            json!({}),
        )
        .await;
    fixtures.add("upload_finished", status, Status::Ok, body);
}

/// Uploading a save snapshot in pieces.
async fn save_chunk_fixtures(fixtures: &mut Fixtures) {
    let app = TestApp::new().await;
    let game_id = saves::setup(&app).await;
    let token = app.pair_client("Desktop").await;
    let bytes = saves::zip("a save sent in pieces");
    let (status, started) = save_chunks::start(
        &app,
        &token,
        &game_id,
        json!({ "platform": "linux", "size": bytes.len(), "sha256": saves::sha(&bytes) }),
    )
    .await;
    let id = started["id"].as_str().unwrap().to_string();
    fixtures.add("save_upload_started", status, Status::Created, started);
    let (status, body) = save_chunks::put(&app, &token, &id, 0, &bytes[..8]).await;
    fixtures.add("save_upload_progress", status, Status::Ok, body);
}

/// A problem report, and the admin view of it.
async fn problem_fixtures(fixtures: &mut Fixtures) {
    let app = TestApp::new().await;
    let game_id = saves::setup(&app).await;
    let token = app.pair_client("Desktop").await;
    let (status, _) = app
        .api_post(
            "/api/v1/client/reports",
            Some(&token),
            json!({
                "id": "6f0b8c1e-6a4d-4c3e-9d2a-1b7f5e9c0a42",
                "kind": "game_exit",
                "occurred_at": FIXED_TIME,
                "game_id": game_id,
                "exit_code": 1,
                "runtime_seconds": 0.5,
                "runner": "umu",
                "runner_version": "1.2.6",
                "os": "Arch Linux",
                "kernel": "6.12.4-arch1-1",
                "app_version": "0.9.0",
                "hint": "umu-python-mismatch",
                "summary": "Your system's umu-launcher and Python packages are out of sync. Run a full system update.",
                "error_line": "ImportError: ~/x/_zstd.so: undefined symbol: ZSTD_defaultCLevel",
                "game_log": "Traceback (most recent call last):\nImportError: undefined symbol\n",
                "app_log": "game exited with code 1 after 0.5 s\n"
            }),
        )
        .await;
    assert_eq!(status, Status::NoContent);
    let (status, body) = app.api_get("/api/v1/client/problems", &token).await;
    let id = body["problems"][0]["id"].as_str().unwrap().to_string();
    fixtures.add("problems", status, Status::Ok, body);
    let (status, body) = app
        .api_get(&format!("/api/v1/client/problems/{id}"), &token)
        .await;
    fixtures.add("problem", status, Status::Ok, body);
}

#[rocket::async_test]
async fn client_api_responses_match_the_fixtures() {
    let mut fixtures = Fixtures::default();
    player_fixtures(&mut fixtures).await;
    upload_fixtures(&mut fixtures).await;
    save_chunk_fixtures(&mut fixtures).await;
    problem_fixtures(&mut fixtures).await;
    fixtures.finish();
}
