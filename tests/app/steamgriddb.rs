//! SteamGridDB artwork and its key, against a local stand-in for the API.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ferric::library::Game;
use ferric::metadata::artwork_key::{KeySource, SteamGridDbKey, SETTING};
use ferric::metadata::provider::{Context, Found, MetadataProvider, Pipeline, Supplement};
use ferric::metadata::steamgriddb::SteamGridDb;
use ferric::metadata::Fetched;
use ferric::state::AppState;
use rocket::http::Status;

use super::{location, TestApp};

const KEY: &str = "test-api-key";
const COVER: &[u8] = b"\x89PNG\r\n\x1a\ncover";
const BANNER: &[u8] = b"\x89PNG\r\n\x1a\nbanner";
const OTHER: &[u8] = b"\x89PNG\r\n\x1a\nother";
const SAVE: &str = "/admin/artwork/steamgriddb";
const REMOVE: &str = "/admin/artwork/steamgriddb/delete";

struct Request {
    path: String,
    authorization: Option<String>,
}

/// Serves the API and its images; returns the base URL and what was asked.
/// With `status` other than 200, every request fails with it.
fn stand_in(status: u16) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (seen, origin) = (Arc::clone(&requests), base.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let Some(first) = lines.next() else { continue };
            let path = first.split(' ').nth(1).unwrap_or("").to_string();
            let mut authorization = None;
            for line in lines.take_while(|line| !line.is_empty()) {
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        authorization = Some(value.trim().to_string());
                    }
                }
            }
            let (code, body) = respond(&origin, &path, status);
            seen.lock().unwrap().push(Request {
                path,
                authorization,
            });
            let head = format!(
                "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (base, requests)
}

fn respond(origin: &str, path: &str, status: u16) -> (u16, Vec<u8>) {
    if status != 200 {
        return (status, Vec::new());
    }
    let data = |data: String| {
        let body = format!(r#"{{"success":true,"data":{data}}}"#);
        (200, body.into_bytes())
    };
    let images = |name: &str| data(format!(r#"[{{"url":"{origin}/img/{name}","score":1}}]"#));
    match path.split('?').next().unwrap() {
        "/games/steam/7" => data(r#"{"id":1}"#.into()),
        "/search/autocomplete/Game" => data(r#"[{"id":1,"name":"Game"}]"#.into()),
        "/grids/game/1" => images("cover"),
        "/heroes/game/1" => images("banner"),
        "/img/cover" => (200, COVER.to_vec()),
        "/img/banner" => (200, BANNER.to_vec()),
        _ => (404, br#"{"success":false}"#.to_vec()),
    }
}

/// A primary source whose match is final, like a console one.
struct Complete {
    steam_app_id: Option<i64>,
}

#[async_trait]
impl MetadataProvider for Complete {
    fn name(&self) -> &'static str {
        "complete"
    }

    async fn lookup(&self, _ctx: &Context<'_>) -> Result<Option<Found>, String> {
        Ok(Some(Found {
            fetched: Fetched {
                steam_app_id: self.steam_app_id,
                cover: Some(OTHER.to_vec()),
                ..Default::default()
            },
            complete: true,
        }))
    }
}

/// Import a game titled "Game" as a new, signed-in admin.
async fn import(app: &TestApp) -> Game {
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
    let id = location(&response)
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string();
    ferric::library::get_game(&app.pool, &id).await.unwrap()
}

fn pipeline(key: SteamGridDbKey, api: &str, providers: Vec<Box<dyn MetadataProvider>>) -> Pipeline {
    let artwork: Vec<Box<dyn Supplement>> = vec![Box::new(SteamGridDb::with_api(key, api))];
    Pipeline::new(providers, Vec::new(), artwork)
}

async fn run(pipeline: &Pipeline, game: &Game) -> Option<Fetched> {
    let http = reqwest::Client::new();
    let ctx = Context {
        http: &http,
        game,
        target: None,
    };
    pipeline.fetch(&ctx).await.unwrap()
}

/// One lookup with a fixed key through the given sources.
async fn lookup(api: &str, providers: Vec<Box<dyn MetadataProvider>>) -> Option<Fetched> {
    let app = TestApp::new().await;
    let game = import(&app).await;
    let key = SteamGridDbKey::configured(Some(KEY));
    run(&pipeline(key, api, providers), &game).await
}

/// The running app's key handle.
fn key_of(app: &TestApp) -> SteamGridDbKey {
    let state = app.client.rocket().state::<AppState>().unwrap();
    state.steamgriddb_key.clone()
}

async fn stored(app: &TestApp) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_optional(&app.pool)
        .await
        .unwrap()
}

/// Whether `/info` lists the capability.
async fn listed(app: &TestApp) -> bool {
    let (_, info) = app.api_get("/api/v1/client/info", "").await;
    let capabilities = info["capabilities"].as_array().unwrap();
    capabilities.iter().any(|c| c == "steamgriddb_artwork")
}

#[rocket::async_test]
async fn replaces_art_from_a_complete_match() {
    let (api, requests) = stand_in(200);
    let provider = Complete {
        steam_app_id: Some(7),
    };
    let fetched = lookup(&api, vec![Box::new(provider)]).await.unwrap();
    assert_eq!(fetched.cover.as_deref(), Some(COVER));
    assert_eq!(fetched.banner.as_deref(), Some(BANNER));

    let requests = requests.lock().unwrap();
    assert!(requests.iter().all(|r| !r.path.starts_with("/search/")));
    for request in requests.iter() {
        // The key goes to the API only, never to where the images are.
        let expected = (!request.path.starts_with("/img/")).then(|| format!("Bearer {KEY}"));
        assert_eq!(request.authorization, expected, "{}", request.path);
    }
}

#[rocket::async_test]
async fn searches_by_name_when_the_app_id_is_unknown() {
    let (api, _) = stand_in(200);
    let provider = Complete {
        steam_app_id: Some(8),
    };
    let fetched = lookup(&api, vec![Box::new(provider)]).await.unwrap();
    assert_eq!(fetched.cover.as_deref(), Some(COVER));

    // Also when no other source knew the game.
    let fetched = lookup(&api, Vec::new()).await.unwrap();
    assert_eq!(fetched.banner.as_deref(), Some(BANNER));
    assert!(fetched.title.is_none());
}

#[rocket::async_test]
async fn failures_keep_the_other_sources_art() {
    for status in [401, 500] {
        let (api, _) = stand_in(status);
        let provider = Complete { steam_app_id: None };
        let fetched = lookup(&api, vec![Box::new(provider)]).await.unwrap();
        assert_eq!(fetched.cover.as_deref(), Some(OTHER));
        assert!(fetched.banner.is_none());
        assert!(lookup(&api, Vec::new()).await.is_none());
    }
}

#[rocket::async_test]
async fn admin_key_is_stored_encrypted_and_never_shown() {
    // Lookups are on so the capability can show; nothing gets queued here.
    let app = TestApp::with_config(|config| config.metadata.enabled = true).await;
    app.user("admin", true).await;
    app.login("admin").await;
    assert!(!listed(&app).await);

    let response = app.post_form(SAVE, &[("api_key", " admin-key-1 ")]).await;
    assert_eq!(location(&response), "/admin/artwork");
    let (status, page) = app.get_text("/admin/artwork").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Replace key") && page.contains("Remove saved key"));
    assert!(!page.contains("admin-key-1"), "{page}");
    let sealed = stored(&app).await.unwrap();
    assert!(!sealed.contains("admin-key-1"));
    assert!(listed(&app).await);

    // It's read back after a restart.
    let loaded = SteamGridDbKey::load(&app.pool, &app.config).await.unwrap();
    assert_eq!(loaded.get().as_deref(), Some("admin-key-1"));
    assert_eq!(loaded.source(), KeySource::Admin);

    // A bad entry changes nothing and isn't repeated back.
    let response = app.post_form(SAVE, &[("api_key", "two words")]).await;
    assert_eq!(location(&response), "/admin/artwork");
    let (_, page) = app.get_text("/admin/artwork").await;
    assert!(!page.contains("two words"), "{page}");
    assert_eq!(stored(&app).await.unwrap(), sealed);

    app.post_form(REMOVE, &[]).await;
    assert_eq!(stored(&app).await, None);
    assert!(!listed(&app).await);
}

#[rocket::async_test]
async fn admin_key_wins_over_the_configured_one_without_a_restart() {
    let (api, requests) = stand_in(200);
    let app = TestApp::with_config(|config| {
        config.metadata.steamgriddb_api_key = Some("file-key".into());
    })
    .await;
    let game = import(&app).await;
    // Built once, like the worker's: it must notice later changes.
    let pipeline = pipeline(key_of(&app), &api, Vec::new());
    let used = || {
        let mut requests = requests.lock().unwrap();
        let used = requests[0].authorization.clone().unwrap();
        requests.clear();
        used
    };

    run(&pipeline, &game).await.unwrap();
    assert_eq!(used(), "Bearer file-key");
    for key in ["first-key", "second-key"] {
        app.post_form(SAVE, &[("api_key", key)]).await;
        run(&pipeline, &game).await.unwrap();
        assert_eq!(used(), format!("Bearer {key}"));
    }
    app.post_form(REMOVE, &[]).await;
    assert_eq!(key_of(&app).source(), KeySource::Config);
    run(&pipeline, &game).await.unwrap();
    assert_eq!(used(), "Bearer file-key");
}

#[rocket::async_test]
async fn without_a_key_nothing_is_asked() {
    let (api, requests) = stand_in(200);
    let app = TestApp::new().await;
    let game = import(&app).await;
    let found = run(&pipeline(key_of(&app), &api, Vec::new()), &game).await;
    assert!(found.is_none());
    assert!(requests.lock().unwrap().is_empty());
}

#[rocket::async_test]
async fn an_unreadable_saved_key_falls_back_to_the_configured_one() {
    let app = TestApp::new().await;
    ferric::storage::settings::set(&app.pool, SETTING, "00ff")
        .await
        .unwrap();
    let mut config = app.config.clone();
    config.metadata.steamgriddb_api_key = Some("file-key".into());
    let key = SteamGridDbKey::load(&app.pool, &config).await.unwrap();
    assert!(key.is_unreadable() && key.is_saved());
    assert_eq!(key.get().as_deref(), Some("file-key"));
    assert_eq!(key.source(), KeySource::Config);
}

#[rocket::async_test]
async fn only_admins_manage_the_key() {
    let app = TestApp::new().await;
    app.user("member", false).await;
    for signed_in in [false, true] {
        if signed_in {
            app.login("member").await;
        }
        let (status, _) = app.get_text("/admin/artwork").await;
        assert_ne!(status, Status::Ok);
        for uri in [SAVE, REMOVE] {
            let response = app.post_form(uri, &[("api_key", "member-key")]).await;
            let target = response.headers().get_one("Location");
            assert_ne!(target, Some("/admin/artwork"));
        }
        assert_eq!(stored(&app).await, None);
    }
}
