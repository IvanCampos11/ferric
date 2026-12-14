//! PCGamingWiki (https://www.pcgamingwiki.com): free, no API key.
//!
//! We read a game's page wikitext through the MediaWiki API and pull out
//! the infobox (developers, release date, Steam app id, cover) and the
//! "Save game data location" templates.

use serde_json::Value;

use crate::library::SaveLocation;

const API: &str = "https://www.pcgamingwiki.com/w/api.php";

pub struct Page {
    pub title: String,
    pub wikitext: String,
}

/// Look up a page by exact title (following redirects), falling back to a
/// search. Search results are only accepted when the title clearly matches,
/// to avoid attaching the wrong game's metadata.
pub async fn find_page(http: &reqwest::Client, query: &str) -> Result<Option<Page>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    if let Some(page) = fetch_page(http, query).await? {
        return Ok(Some(page));
    }
    let titles = search(http, query).await?;
    match pick_search_result(query, &titles) {
        Some(title) => fetch_page(http, &title).await,
        None => Ok(None),
    }
}

async fn api_get(http: &reqwest::Client, params: &[(&str, &str)]) -> Result<Value, String> {
    api_get_at(http, API, "PCGamingWiki", params).await
}

/// A MediaWiki API request against `api` (JSON, format version 2).
pub(crate) async fn api_get_at(
    http: &reqwest::Client,
    api: &str,
    site: &str,
    params: &[(&str, &str)],
) -> Result<Value, String> {
    let response = http
        .get(api)
        .query(params)
        .query(&[("format", "json"), ("formatversion", "2")])
        .send()
        .await
        .map_err(|error| format!("{site} request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("{site} returned {}", response.status()));
    }
    response
        .json()
        .await
        .map_err(|error| format!("{site} sent invalid JSON: {error}"))
}

async fn fetch_page(http: &reqwest::Client, title: &str) -> Result<Option<Page>, String> {
    let json = api_get(
        http,
        &[
            ("action", "parse"),
            ("page", title),
            ("prop", "wikitext"),
            ("redirects", "1"),
        ],
    )
    .await?;
    if let Some(code) = json["error"]["code"].as_str() {
        return if code == "missingtitle" || code == "invalidtitle" {
            Ok(None)
        } else {
            Err(format!("PCGamingWiki error: {code}"))
        };
    }
    let title = json["parse"]["title"].as_str();
    let wikitext = json["parse"]["wikitext"].as_str();
    match (title, wikitext) {
        (Some(title), Some(wikitext)) => Ok(Some(Page {
            title: title.to_string(),
            wikitext: wikitext.to_string(),
        })),
        _ => Err("PCGamingWiki response was missing the page".into()),
    }
}

async fn search(http: &reqwest::Client, query: &str) -> Result<Vec<String>, String> {
    let json = api_get(
        http,
        &[
            ("action", "query"),
            ("list", "search"),
            ("srsearch", query),
            ("srnamespace", "0"),
            ("srlimit", "5"),
        ],
    )
    .await?;
    Ok(json["query"]["search"]
        .as_array()
        .map(|results| {
            results
                .iter()
                .filter_map(|result| result["title"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

pub(crate) fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Exact (normalized) title match first, then the first result whose title
/// contains the query or vice versa.
pub fn pick_search_result(query: &str, titles: &[String]) -> Option<String> {
    let wanted = normalize(query);
    if wanted.is_empty() {
        return None;
    }
    titles
        .iter()
        .find(|title| normalize(title) == wanted)
        .or_else(|| {
            titles.iter().find(|title| {
                let have = normalize(title);
                have.contains(&wanted) || wanted.contains(&have)
            })
        })
        .cloned()
}

/// URL of a resized copy of a wiki image (covers are often several MB).
pub async fn image_url(
    http: &reqwest::Client,
    file_name: &str,
    width: u32,
) -> Result<Option<String>, String> {
    let title = format!("File:{file_name}");
    let width = width.to_string();
    let json = api_get(
        http,
        &[
            ("action", "query"),
            ("titles", &title),
            ("prop", "imageinfo"),
            ("iiprop", "url"),
            ("iiurlwidth", &width),
        ],
    )
    .await?;
    let info = &json["query"]["pages"][0]["imageinfo"][0];
    Ok(info["thumburl"]
        .as_str()
        .or_else(|| info["url"].as_str())
        .map(str::to_string))
}

// ---------------------------------------------------------- wikitext parsing

/// One template invocation: `parts[0]` is the name, the rest its arguments.
pub(crate) fn template_at(text: &str, start: usize) -> Option<(usize, Vec<&str>)> {
    let bytes = text.as_bytes();
    let mut i = start + 2;
    let mut depth = 1usize;
    let mut links = 0usize;
    let mut segment_start = i;
    let mut parts = Vec::new();
    while i < bytes.len() {
        if bytes[i..].starts_with(b"{{") {
            depth += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"}}") {
            depth -= 1;
            if depth == 0 {
                parts.push(&text[segment_start..i]);
                return Some((i + 2, parts));
            }
            i += 2;
        } else if bytes[i..].starts_with(b"[[") {
            links += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"]]") {
            links = links.saturating_sub(1);
            i += 2;
        } else {
            if bytes[i] == b'|' && depth == 1 && links == 0 {
                parts.push(&text[segment_start..i]);
                segment_start = i + 1;
            }
            i += 1;
        }
    }
    None
}

/// Arguments (without the name) of every `{{name|...}}` in `text`,
/// including nested ones. Names compare case-insensitively.
pub fn templates<'a>(text: &'a str, name: &str) -> Vec<Vec<&'a str>> {
    let mut found = Vec::new();
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find("{{") {
        let start = search_from + offset;
        if let Some((_, parts)) = template_at(text, start) {
            if parts[0].trim().eq_ignore_ascii_case(name) {
                found.push(parts[1..].to_vec());
            }
        }
        search_from = start + 2;
    }
    found
}

/// `|key = value` line inside an infobox.
fn infobox_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (name, value) = line.trim_start().strip_prefix('|')?.split_once('=')?;
        (name.trim().eq_ignore_ascii_case(key) && !value.trim().is_empty()).then(|| value.trim())
    })
}

fn unique_join(values: impl Iterator<Item = String>) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for value in values {
        let value = value.trim().to_string();
        if !value.is_empty() && !seen.contains(&value) {
            seen.push(value);
        }
    }
    (!seen.is_empty()).then(|| seen.join(", "))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Infobox {
    pub cover_file: Option<String>,
    pub developers: Option<String>,
    pub publishers: Option<String>,
    pub genres: Option<String>,
    pub release_date: Option<String>,
    pub steam_app_id: Option<i64>,
}

pub fn parse_infobox(wikitext: &str) -> Infobox {
    let first_arg = |template: &str, index: usize| {
        unique_join(
            templates(wikitext, template)
                .into_iter()
                .filter_map(|args| args.get(index).map(|arg| strip_markup(arg))),
        )
    };
    Infobox {
        cover_file: infobox_field(wikitext, "cover").map(str::to_string),
        developers: first_arg("Infobox game/row/developer", 0),
        publishers: first_arg("Infobox game/row/publisher", 0),
        genres: first_arg("Infobox game/row/taxonomy/genres", 0),
        release_date: templates(wikitext, "Infobox game/row/date")
            .into_iter()
            .find_map(|args| args.get(1).map(|date| strip_markup(date)))
            .filter(|date| !date.is_empty()),
        steam_app_id: infobox_field(wikitext, "steam appid")
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.trim().parse().ok()),
    }
}

/// Save game locations for the platforms Ferric supports.
pub fn parse_save_locations(wikitext: &str) -> Vec<SaveLocation> {
    let mut locations = Vec::new();
    for args in templates(wikitext, "Game data/saves") {
        let Some(platform) = args.first().and_then(|name| map_platform(name.trim())) else {
            continue;
        };
        for raw in &args[1..] {
            let path = clean_path(raw);
            if !path.is_empty() {
                let location = SaveLocation {
                    platform: platform.to_string(),
                    path,
                };
                if !locations.contains(&location) {
                    locations.push(location);
                }
            }
        }
    }
    locations
}

fn map_platform(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "windows" => Some("windows"),
        "linux" => Some("linux"),
        "os x" | "macos" | "mac os" | "mac os x" => Some("macos"),
        _ => None, // Steam, Microsoft Store, GOG, … are store-specific
    }
}

/// Turn `{{p|localappdata}}\Game` into `{localappdata}\Game`, dropping refs,
/// comments and any other templates.
fn clean_path(raw: &str) -> String {
    let without_refs = strip_tags(raw);
    let mut out = String::new();
    let mut rest = without_refs.as_str();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        match template_at(rest, start) {
            Some((end, parts)) => {
                let name = parts[0].trim();
                if name.eq_ignore_ascii_case("p") {
                    if let Some(variable) = parts.get(1) {
                        out.push('{');
                        out.push_str(&variable.trim().to_lowercase());
                        out.push('}');
                    }
                }
                rest = &rest[end..];
            }
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove `<ref>…</ref>`, `<ref …/>` and `<!-- … -->`.
pub(crate) fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    loop {
        let next_comment = rest.find("<!--");
        let next_ref = rest.find("<ref");
        let start = match (next_comment, next_ref) {
            (None, None) => break,
            (Some(a), None) | (None, Some(a)) => a,
            (Some(a), Some(b)) => a.min(b),
        };
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = if tail.starts_with("<!--") {
            tail.find("-->").map(|i| i + 3)
        } else {
            let open_end = tail.find('>');
            match open_end {
                Some(i) if tail[..i].ends_with('/') => Some(i + 1),
                Some(_) => tail.find("</ref>").map(|i| i + 6),
                None => None,
            }
        };
        match end {
            Some(end) => rest = &tail[end..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Plain text from a short wikitext value: drop refs/templates, unwrap links.
pub(crate) fn strip_markup(text: &str) -> String {
    let cleaned = clean_path(text); // also removes templates and refs
    let mut out = String::new();
    let mut rest = cleaned.as_str();
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        match tail.find("]]") {
            Some(end) => {
                let link = &tail[..end];
                out.push_str(link.rsplit('|').next().unwrap_or(link));
                rest = &tail[end + 2..];
            }
            None => {
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELESTE: &str = r#"{{Infobox game
|cover        = Celeste cover.png
|developers   =
{{Infobox game/row/developer|Extremely OK Games}}
{{Infobox game/row/porter|Ethan Lee|Linux}}
|publishers   =
{{Infobox game/row/publisher|[[Company:Maddy Makes Games|Maddy Makes Games]]}}
|release dates=
{{Infobox game/row/date|Windows|January 25, 2018}}
{{Infobox game/row/date|Linux|January 25, 2018}}
|taxonomy     =
{{Infobox game/row/taxonomy/genres            | Action, Platform }}
|steam appid  = 504230
|gogcom id    =
}}

===Save game data location===
{{Game data|
{{Game data/saves|Windows|{{p|game}}\Saves\*.celeste|{{p|game}}\Saves\debug.celeste}}
{{Game data/saves|Microsoft Store|{{p|localappdata}}\Packages\Celeste\}}
{{Game data/saves|OS X|{{p|osxhome}}/Library/Application Support/Celeste/Saves}}
{{Game data/saves|Linux|{{P|xdgdatahome}}/Celeste/Saves/*.celeste<ref>{{Refcheck|user=X|date=2020}}</ref>}}
}}"#;

    #[test]
    fn parses_infobox() {
        let infobox = parse_infobox(CELESTE);
        assert_eq!(infobox.cover_file.as_deref(), Some("Celeste cover.png"));
        assert_eq!(infobox.developers.as_deref(), Some("Extremely OK Games"));
        assert_eq!(infobox.publishers.as_deref(), Some("Maddy Makes Games"));
        assert_eq!(infobox.genres.as_deref(), Some("Action, Platform"));
        assert_eq!(infobox.release_date.as_deref(), Some("January 25, 2018"));
        assert_eq!(infobox.steam_app_id, Some(504230));
    }

    #[test]
    fn parses_save_locations() {
        let saves = parse_save_locations(CELESTE);
        let pairs: Vec<(&str, &str)> = saves
            .iter()
            .map(|s| (s.platform.as_str(), s.path.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("windows", r"{game}\Saves\*.celeste"),
                ("windows", r"{game}\Saves\debug.celeste"),
                (
                    "macos",
                    "{osxhome}/Library/Application Support/Celeste/Saves"
                ),
                ("linux", "{xdgdatahome}/Celeste/Saves/*.celeste"),
            ]
        );
    }

    #[test]
    fn empty_page_parses_to_nothing() {
        assert_eq!(parse_infobox(""), Infobox::default());
        assert!(parse_save_locations("{{broken").is_empty());
    }

    #[test]
    fn strips_comments_and_self_closing_refs() {
        assert_eq!(
            clean_path("{{p|appdata}}\\X<!-- note --><ref name=\"a\"/>\\Y"),
            "{appdata}\\X\\Y"
        );
    }

    #[test]
    fn picks_matching_search_results_only() {
        let titles = vec![
            "Hollow Knight: Silksong".to_string(),
            "Hollow Knight".to_string(),
        ];
        assert_eq!(
            pick_search_result("hollow knight", &titles).as_deref(),
            Some("Hollow Knight")
        );
        assert_eq!(
            pick_search_result("silksong", &titles).as_deref(),
            Some("Hollow Knight: Silksong")
        );
        assert_eq!(pick_search_result("Celeste", &titles), None);
    }
}
