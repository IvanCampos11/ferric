//! SteamGridDB (https://www.steamgriddb.com): community artwork for PC and
//! console games. Needs a free API key (see `artwork_key`); without one it
//! does nothing.
//!
//! Covers are 600x900 "grids", banners are "heroes". Only static images,
//! nothing marked NSFW, humor or epilepsy, highest score first. The key is
//! only sent to the API, never with image downloads.

use async_trait::async_trait;
use serde_json::Value;

use super::artwork_key::SteamGridDbKey;
use super::provider::{Context, Supplement};
use super::{download_image, Fetched};

const API: &str = "https://www.steamgriddb.com/api/v2";
const FILTERS: &str = "types=static&nsfw=false&humor=false&epilepsy=false";

struct Art {
    cover_url: Option<String>,
    banner_url: Option<String>,
}

pub struct SteamGridDb {
    key: SteamGridDbKey,
    api: String,
}

impl SteamGridDb {
    pub fn new(key: SteamGridDbKey) -> Self {
        Self::with_api(key, API)
    }

    /// Talk to another API address (tests use a local stand-in).
    pub fn with_api(key: SteamGridDbKey, api: &str) -> Self {
        Self {
            key,
            api: api.to_string(),
        }
    }

    /// `Ok(None)` when SteamGridDB has nothing at `path`.
    async fn get(
        &self,
        http: &reqwest::Client,
        key: &str,
        path: &str,
    ) -> Result<Option<Value>, String> {
        let response = http
            .get(format!("{}{path}", self.api))
            .bearer_auth(key)
            .send()
            .await
            .map_err(|error| format!("SteamGridDB request failed: {error}"))?;
        match response.status().as_u16() {
            200 => {}
            404 => return Ok(None),
            401 | 403 => return Err("SteamGridDB rejected the API key".into()),
            status => return Err(format!("SteamGridDB returned {status}")),
        }
        let mut json: Value = response
            .json()
            .await
            .map_err(|error| format!("SteamGridDB sent invalid JSON: {error}"))?;
        Ok((json["success"] == true).then(|| json["data"].take()))
    }

    /// The SteamGridDB game id: by Steam app id when known, else by name.
    async fn find_game(
        &self,
        http: &reqwest::Client,
        key: &str,
        steam_app_id: Option<i64>,
        title: &str,
    ) -> Result<Option<i64>, String> {
        if let Some(app_id) = steam_app_id {
            let path = format!("/games/steam/{app_id}");
            if let Some(game) = self.get(http, key, &path).await? {
                if let Some(id) = game["id"].as_i64() {
                    return Ok(Some(id));
                }
            }
        }
        let term = title.trim();
        // Dots alone would be read as a relative path.
        if term.trim_matches('.').is_empty() {
            return Ok(None);
        }
        let path = format!("/search/autocomplete/{}", encode_segment(term));
        let Some(results) = self.get(http, key, &path).await? else {
            return Ok(None);
        };
        Ok(pick(
            title,
            results.as_array().map(Vec::as_slice).unwrap_or_default(),
        ))
    }

    /// Best cover and banner for a SteamGridDB game.
    async fn art(&self, http: &reqwest::Client, key: &str, game_id: i64) -> Result<Art, String> {
        let path = format!("/grids/game/{game_id}?dimensions=600x900&{FILTERS}");
        let covers = self.get(http, key, &path).await?;
        let path = format!("/heroes/game/{game_id}?{FILTERS}");
        let heroes = self.get(http, key, &path).await?;
        Ok(Art {
            cover_url: covers.as_ref().and_then(best_url),
            banner_url: heroes.as_ref().and_then(best_url),
        })
    }
}

/// Replaces the other sources' cover and banner with SteamGridDB's. What it
/// doesn't have (or can't deliver) is left as it was.
#[async_trait]
impl Supplement for SteamGridDb {
    fn name(&self) -> &'static str {
        "steamgriddb"
    }

    async fn fill(&self, ctx: &Context<'_>, fetched: &mut Option<Fetched>) -> Result<(), String> {
        // Read once, so one lookup doesn't mix two keys.
        let Some(key) = self.key.get() else {
            return Ok(());
        };
        let title = fetched
            .as_ref()
            .and_then(|f| f.title.as_deref())
            .unwrap_or(&ctx.game.title);
        let app_id = fetched
            .as_ref()
            .and_then(|f| f.steam_app_id)
            .or(ctx.game.steam_app_id);
        let Some(id) = self.find_game(ctx.http, &key, app_id, title).await? else {
            return Ok(());
        };
        let art = self.art(ctx.http, &key, id).await?;
        let cover = match art.cover_url {
            Some(url) => download_image(ctx.http, &url).await,
            None => None,
        };
        let banner = match art.banner_url {
            Some(url) => download_image(ctx.http, &url).await,
            None => None,
        };
        if cover.is_none() && banner.is_none() {
            return Ok(());
        }
        let fetched = fetched.get_or_insert_with(Fetched::default);
        if cover.is_some() {
            fetched.cover = cover;
        }
        if banner.is_some() {
            fetched.banner = banner;
        }
        Ok(())
    }
}

/// The result whose name matches `title`, by the same rules as Wikipedia
/// (exact, or a longer name with the same sequel numbers).
fn pick(title: &str, results: &[Value]) -> Option<i64> {
    let names: Vec<String> = results
        .iter()
        .filter_map(|r| r["name"].as_str().map(str::to_string))
        .collect();
    let best = super::wikipedia::ranked(title, &names).into_iter().next()?;
    results
        .iter()
        .find(|r| r["name"].as_str() == Some(best.as_str()))?["id"]
        .as_i64()
}

fn encode_segment(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Highest-scored image's URL (the list order breaks ties).
fn best_url(images: &Value) -> Option<String> {
    images
        .as_array()?
        .iter()
        .enumerate()
        .filter(|(_, image)| image["url"].as_str().is_some())
        .max_by_key(|(index, image)| (image["score"].as_i64().unwrap_or(0), -(*index as i64)))
        .and_then(|(_, image)| image["url"].as_str().map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_matching_games_only() {
        let results = json!([
            {"id": 1, "name": "Game"},
            {"id": 2, "name": "Game Story 2"},
            {"id": 3, "name": "Game Story"},
        ]);
        let results = results.as_array().unwrap();
        assert_eq!(pick("Game Story", results), Some(3));
        assert_eq!(pick("Game Story 3", results), None);
    }

    #[test]
    fn best_image_by_score() {
        let images = json!([
            {"url": "https://a/1.png", "score": 2},
            {"url": "https://a/2.png", "score": 5},
            {"url": "https://a/3.png", "score": 5},
        ]);
        assert_eq!(best_url(&images).as_deref(), Some("https://a/2.png"));
        assert_eq!(best_url(&json!([])), None);
    }

    #[test]
    fn encodes_search_terms() {
        assert_eq!(encode_segment("A: B/C"), "A%3A%20B%2FC");
    }
}
