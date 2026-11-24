//! Steam store: public, no API key. Used only when a game's Steam app id is
//! known (from PCGamingWiki or set by an admin).

use serde_json::Value;

const STORE_API: &str = "https://store.steampowered.com/api/appdetails";
const CDN: &str = "https://cdn.cloudflare.steamstatic.com/steam/apps";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AppDetails {
    pub description: Option<String>,
    pub developers: Option<String>,
    pub publishers: Option<String>,
    pub genres: Option<String>,
    pub release_date: Option<String>,
}

pub async fn app_details(
    http: &reqwest::Client,
    app_id: i64,
) -> Result<Option<AppDetails>, String> {
    let response = http
        .get(STORE_API)
        .query(&[("appids", app_id.to_string()), ("l", "english".into())])
        .send()
        .await
        .map_err(|error| format!("Steam request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Steam returned {}", response.status()));
    }
    let json: Value = response
        .json()
        .await
        .map_err(|error| format!("Steam sent invalid JSON: {error}"))?;
    Ok(parse_app_details(&json, app_id))
}

pub fn parse_app_details(json: &Value, app_id: i64) -> Option<AppDetails> {
    let entry = &json[app_id.to_string()];
    if entry["success"].as_bool() != Some(true) {
        return None;
    }
    let data = &entry["data"];
    let join = |values: &Value, field: Option<&str>| -> Option<String> {
        let items: Vec<String> = values
            .as_array()?
            .iter()
            .filter_map(|item| match field {
                Some(field) => item[field].as_str(),
                None => item.as_str(),
            })
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .collect();
        (!items.is_empty()).then(|| items.join(", "))
    };
    Some(AppDetails {
        description: data["short_description"]
            .as_str()
            .map(html_to_text)
            .filter(|text| !text.is_empty()),
        developers: join(&data["developers"], None),
        publishers: join(&data["publishers"], None),
        genres: join(&data["genres"], Some("description")),
        release_date: data["release_date"]["date"]
            .as_str()
            .map(str::trim)
            .filter(|date| !date.is_empty())
            .map(str::to_string),
    })
}

/// Portrait library cover (600x900 @2x).
pub fn cover_url(app_id: i64) -> String {
    format!("{CDN}/{app_id}/library_600x900_2x.jpg")
}

/// Wide library hero image.
pub fn banner_url(app_id: i64) -> String {
    format!("{CDN}/{app_id}/library_hero.jpg")
}

/// Wide store header, used when there's no hero image.
pub fn header_url(app_id: i64) -> String {
    format!("{CDN}/{app_id}/header.jpg")
}

/// Strip tags and decode the handful of entities Steam uses.
fn html_to_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_app_details() {
        let json = json!({
            "504230": {
                "success": true,
                "data": {
                    "short_description": "Help Madeline &amp; friends <b>climb</b>.",
                    "developers": ["Maddy Makes Games Inc.", "Extremely OK Games, Ltd."],
                    "publishers": ["Maddy Makes Games Inc."],
                    "genres": [{"id": "1", "description": "Action"}, {"id": "23", "description": "Indie"}],
                    "release_date": {"coming_soon": false, "date": "Jan 25, 2018"}
                }
            }
        });
        let details = parse_app_details(&json, 504230).unwrap();
        assert_eq!(
            details.description.as_deref(),
            Some("Help Madeline & friends climb.")
        );
        assert_eq!(
            details.developers.as_deref(),
            Some("Maddy Makes Games Inc., Extremely OK Games, Ltd.")
        );
        assert_eq!(details.genres.as_deref(), Some("Action, Indie"));
        assert_eq!(details.release_date.as_deref(), Some("Jan 25, 2018"));
    }

    #[test]
    fn unknown_app_is_none() {
        assert_eq!(
            parse_app_details(&json!({"1": {"success": false}}), 1),
            None
        );
        assert_eq!(parse_app_details(&json!({}), 1), None);
    }
}
