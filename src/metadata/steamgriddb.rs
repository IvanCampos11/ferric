//! SteamGridDB (https://www.steamgriddb.com): community artwork for PC and
//! console games. Needs a free API key (`[metadata] steamgriddb_api_key` or
//! `FERRIC_STEAMGRIDDB_API_KEY`); without one it's skipped.
//!
//! Covers are 600x900 "grids", banners are "heroes". Only static images,
//! nothing marked NSFW, humor or epilepsy, highest score first.

use serde_json::Value;

const API: &str = "https://www.steamgriddb.com/api/v2";

pub struct Art {
    pub cover_url: Option<String>,
    pub banner_url: Option<String>,
}

async fn get(http: &reqwest::Client, key: &str, path: &str) -> Result<Option<Value>, String> {
    let response = http
        .get(format!("{API}{path}"))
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
    let json: Value = response
        .json()
        .await
        .map_err(|error| format!("SteamGridDB sent invalid JSON: {error}"))?;
    Ok((json["success"] == true).then(|| json["data"].clone()))
}

/// The SteamGridDB game id: by Steam app id when known, else by name.
pub async fn find_game(
    http: &reqwest::Client,
    key: &str,
    steam_app_id: Option<i64>,
    title: &str,
) -> Result<Option<i64>, String> {
    if let Some(app_id) = steam_app_id {
        if let Some(game) = get(http, key, &format!("/games/steam/{app_id}")).await? {
            if let Some(id) = game["id"].as_i64() {
                return Ok(Some(id));
            }
        }
    }
    let term = title.trim();
    if term.is_empty() {
        return Ok(None);
    }
    let path = format!("/search/autocomplete/{}", encode_segment(term));
    let Some(results) = get(http, key, &path).await? else {
        return Ok(None);
    };
    Ok(pick(
        title,
        results.as_array().map(Vec::as_slice).unwrap_or_default(),
    ))
}

/// The result whose name matches `title`, by the same rules as Wikipedia
/// (exact, or a longer name with the same sequel numbers).
pub fn pick(title: &str, results: &[Value]) -> Option<i64> {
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

const FILTERS: &str = "types=static&nsfw=false&humor=false&epilepsy=false";

/// Best cover and banner for a SteamGridDB game.
pub async fn art(http: &reqwest::Client, key: &str, game_id: i64) -> Result<Art, String> {
    let covers = get(
        http,
        key,
        &format!("/grids/game/{game_id}?dimensions=600x900&{FILTERS}"),
    )
    .await?;
    let heroes = get(http, key, &format!("/heroes/game/{game_id}?{FILTERS}")).await?;
    Ok(Art {
        cover_url: covers.as_ref().and_then(best_url),
        banner_url: heroes.as_ref().and_then(best_url),
    })
}

/// Highest-scored image's URL (the list order breaks ties).
pub fn best_url(images: &Value) -> Option<String> {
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
            {"id": 1, "name": "Sky Pilot"},
            {"id": 2, "name": "Sky Pilot Adventure 2"},
            {"id": 3, "name": "Sky Pilot Adventure"},
        ]);
        let results = results.as_array().unwrap();
        assert_eq!(pick("Sky Pilot Adventure", results), Some(3));
        assert_eq!(pick("Sky Pilot Adventure 3", results), None);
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
