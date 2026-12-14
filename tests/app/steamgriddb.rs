//! SteamGridDB artwork, against a local stand-in for its API.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ferric::metadata::provider::{Context, Found, MetadataProvider, Pipeline, Supplement};
use ferric::metadata::steamgriddb::SteamGridDb;
use ferric::metadata::Fetched;

use super::{location, TestApp};

const KEY: &str = "test-api-key";
const COVER: &[u8] = b"\x89PNG\r\n\x1a\ncover";
const BANNER: &[u8] = b"\x89PNG\r\n\x1a\nbanner";
const OTHER: &[u8] = b"\x89PNG\r\n\x1a\nother";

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

/// Run a lookup for a game titled "Game" through the given sources.
async fn lookup(api: &str, providers: Vec<Box<dyn MetadataProvider>>) -> Option<Fetched> {
    let app = TestApp::new().await;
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
    let game = ferric::library::get_game(&app.pool, &id).await.unwrap();
    let http = reqwest::Client::new();
    let ctx = Context {
        http: &http,
        game: &game,
        target: None,
    };
    let artwork: Vec<Box<dyn Supplement>> = vec![Box::new(SteamGridDb::with_api(KEY, api))];
    Pipeline::new(providers, Vec::new(), artwork)
        .fetch(&ctx)
        .await
        .unwrap()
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
