//! English Wikipedia: free, no API key. Used for console games, which
//! PCGamingWiki and Steam don't cover. Text is CC BY-SA; pages link back.
//!
//! The search adds the console's name, then only accepts a result whose
//! title matches the game and whose page has a video game infobox.

use serde_json::Value;

use super::pcgw::{normalize, strip_markup, strip_tags, template_at};

const API: &str = "https://en.wikipedia.org/w/api.php";
const SITE: &str = "Wikipedia";
/// Longest description kept (the lead section can be several paragraphs).
const MAX_DESCRIPTION: usize = 2000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Article {
    /// Page title, e.g. "Some Game (video game)".
    pub page: String,
    /// The game's name: the page title without a "(… video game)" part.
    pub title: String,
    pub description: Option<String>,
    pub developers: Option<String>,
    pub publishers: Option<String>,
    pub genres: Option<String>,
    pub release_date: Option<String>,
    pub cover_file: Option<String>,
}

async fn api(http: &reqwest::Client, params: &[(&str, &str)]) -> Result<Value, String> {
    super::pcgw::api_get_at(http, API, SITE, params).await
}

/// Find the game's article. `page` (set by an admin) is used as is;
/// otherwise search for `title` on `platform` (e.g. "GameCube").
pub async fn find(
    http: &reqwest::Client,
    page: Option<&str>,
    title: &str,
    platform: &str,
) -> Result<Option<Article>, String> {
    if let Some(page) = page.map(str::trim).filter(|p| !p.is_empty()) {
        return fetch(http, page).await;
    }
    let query = format!("{title} {platform} video game");
    let json = api(
        http,
        &[
            ("action", "query"),
            ("list", "search"),
            ("srsearch", &query),
            ("srnamespace", "0"),
            ("srlimit", "8"),
        ],
    )
    .await?;
    let titles: Vec<String> = json["query"]["search"]
        .as_array()
        .map(|results| {
            results
                .iter()
                .filter_map(|r| r["title"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut fallback = None;
    for candidate in ranked(title, &titles) {
        let Some(article) = fetch_raw(http, &candidate).await? else {
            continue;
        };
        if article.platforms_mention(platform) {
            return Ok(Some(article.into_article()));
        }
        fallback.get_or_insert(article);
    }
    Ok(fallback.map(Fetched::into_article))
}

/// Search results whose game name matches `title`: exact matches first, then
/// longer names that contain it (subtitles, editions). Never a shorter name
/// or one with different numbers: that's another game in the series. At
/// most three, to stay polite.
pub fn ranked(title: &str, results: &[String]) -> Vec<String> {
    let wanted = normalize(title);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut exact = Vec::new();
    let mut close = Vec::new();
    for page in results {
        let have = normalize(&game_name(page));
        if have.is_empty() {
            continue;
        }
        if have == wanted {
            exact.push(page.clone());
        } else if have.contains(&wanted) && numbers(&game_name(page)) == numbers(title) {
            close.push(page.clone());
        }
    }
    exact.into_iter().chain(close).take(3).collect()
}

/// Sequel markers in a name: digit groups and roman numerals II-XX.
fn numbers(name: &str) -> Vec<String> {
    const ROMAN: [&str; 19] = [
        "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii", "xiv", "xv",
        "xvi", "xvii", "xviii", "xix", "xx",
    ];
    let mut found: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .flat_map(|token| {
            let lower = token.to_lowercase();
            if ROMAN.contains(&lower.as_str()) {
                return vec![lower];
            }
            // "Game2" or "4K": keep each digit group.
            lower
                .split(|c: char| !c.is_ascii_digit())
                .filter(|d| !d.is_empty())
                .map(|d| d.trim_start_matches('0').to_string())
                .collect()
        })
        .collect();
    found.sort();
    found
}

/// "Some Game (2004 video game)" -> "Some Game".
pub fn game_name(page: &str) -> String {
    match page.rfind(" (") {
        Some(i) if page.ends_with(')') && page[i..].to_ascii_lowercase().contains("game") => {
            page[..i].to_string()
        }
        _ => page.to_string(),
    }
}

/// A fetched page with a video game infobox.
struct Fetched {
    article: Article,
    platforms: String,
}

impl Fetched {
    fn platforms_mention(&self, platform: &str) -> bool {
        let wanted = normalize(platform);
        !wanted.is_empty() && normalize(&self.platforms).contains(&wanted)
    }

    fn into_article(self) -> Article {
        self.article
    }
}

async fn fetch_raw(http: &reqwest::Client, page: &str) -> Result<Option<Fetched>, String> {
    let json = api(
        http,
        &[
            ("action", "parse"),
            ("page", page),
            ("prop", "wikitext"),
            ("redirects", "1"),
        ],
    )
    .await?;
    if let Some(code) = json["error"]["code"].as_str() {
        return if code == "missingtitle" || code == "invalidtitle" {
            Ok(None)
        } else {
            Err(format!("Wikipedia error: {code}"))
        };
    }
    let (Some(page), Some(wikitext)) = (
        json["parse"]["title"].as_str(),
        json["parse"]["wikitext"].as_str(),
    ) else {
        return Err("Wikipedia response was missing the page".into());
    };
    let Some(fields) = infobox(wikitext) else {
        return Ok(None);
    };
    let mut article = parse_fields(page, &fields);
    article.description = extract(http, page).await?;
    let platforms = field(&fields, "platforms")
        .or_else(|| field(&fields, "platform"))
        .unwrap_or_default()
        .to_string();
    Ok(Some(Fetched { article, platforms }))
}

async fn fetch(http: &reqwest::Client, page: &str) -> Result<Option<Article>, String> {
    Ok(fetch_raw(http, page).await?.map(Fetched::into_article))
}

/// The lead section as plain text.
async fn extract(http: &reqwest::Client, page: &str) -> Result<Option<String>, String> {
    let json = api(
        http,
        &[
            ("action", "query"),
            ("prop", "extracts"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("titles", page),
            ("redirects", "1"),
        ],
    )
    .await?;
    let text = json["query"]["pages"][0]["extract"]
        .as_str()
        .unwrap_or_default()
        .trim();
    Ok((!text.is_empty()).then(|| shorten(text, MAX_DESCRIPTION)))
}

/// Cut at the last paragraph (or sentence) break before `max` characters.
fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    let end = cut
        .rfind("\n")
        .or_else(|| cut.rfind(". ").map(|i| i + 1))
        .unwrap_or(cut.len());
    cut[..end].trim().to_string()
}

/// `key = value` pairs of the page's `{{Infobox video game}}`.
pub fn infobox(wikitext: &str) -> Option<Vec<(String, String)>> {
    let mut from = 0;
    while let Some(offset) = wikitext[from..].find("{{") {
        let start = from + offset;
        if let Some((_, parts)) = template_at(wikitext, start) {
            let name = parts[0].trim().to_ascii_lowercase().replace('_', " ");
            if name == "infobox video game" {
                return Some(
                    parts[1..]
                        .iter()
                        .filter_map(|part| {
                            let (key, value) = part.split_once('=')?;
                            Some((key.trim().to_ascii_lowercase(), value.trim().to_string()))
                        })
                        .collect(),
                );
            }
        }
        from = start + 2;
    }
    None
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

pub fn parse_fields(page: &str, fields: &[(String, String)]) -> Article {
    let list = |key: &str| {
        let items = field(fields, key).map(list_items).unwrap_or_default();
        (!items.is_empty()).then(|| items.join(", "))
    };
    Article {
        page: page.to_string(),
        title: game_name(page),
        description: None,
        developers: list("developer"),
        publishers: list("publisher"),
        genres: list("genre"),
        release_date: field(fields, "released").and_then(first_release),
        cover_file: field(fields, "image").and_then(image_file),
    }
}

/// Names in a list-like value: `{{Unbulleted list|a|b}}`, `{{ubl|…}}`,
/// `{{plainlist|* a * b}}`, `<br />` or newline separated. Footnotes and
/// other templates are dropped.
pub fn list_items(value: &str) -> Vec<String> {
    let value = strip_tags(value);
    let mut pieces: Vec<String> = Vec::new();
    let mut rest = value.as_str();
    let mut plain = String::new();
    while let Some(start) = rest.find("{{") {
        plain.push_str(&rest[..start]);
        match template_at(rest, start) {
            Some((end, parts)) => {
                let name = parts[0].trim().to_ascii_lowercase();
                match name.as_str() {
                    "unbulleted list" | "ubl" | "plainlist" | "plain list" | "flatlist"
                    | "flat list" | "hlist" | "collapsible list" => {
                        for part in &parts[1..] {
                            if part.contains('=') && !part.contains("[[") {
                                continue; // title=…, style=…
                            }
                            pieces.extend(list_items(part));
                        }
                    }
                    "nowrap" | "nobr" => {
                        if let Some(inner) = parts.get(1) {
                            plain.push_str(inner);
                        }
                    }
                    _ => {} // efn, refn, citation needed, …
                }
                rest = &rest[end..];
            }
            None => rest = "",
        }
    }
    plain.push_str(rest);
    let plain = plain
        .replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n");
    for line in plain.split(['\n', '*']) {
        let item = strip_markup(line)
            .trim_matches(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .replace("''", "");
        if !item.is_empty() {
            pieces.push(item);
        }
    }
    let mut unique: Vec<String> = Vec::new();
    for piece in pieces {
        if !unique.contains(&piece) {
            unique.push(piece);
        }
    }
    unique
}

/// The first date in a `released` value: `{{Video game release|NA|date|…}}`
/// or plain text.
pub fn first_release(value: &str) -> Option<String> {
    let value = strip_tags(value);
    let mut from = 0;
    while let Some(offset) = value[from..].find("{{") {
        let start = from + offset;
        if let Some((_, parts)) = template_at(&value, start) {
            let name = parts[0].trim().to_ascii_lowercase();
            if name == "video game release" || name == "vgrelease" || name == "vgr" {
                if let Some(date) = parts.get(2).map(|d| strip_markup(d)) {
                    if !date.is_empty() {
                        return Some(date);
                    }
                }
            }
            if name == "start date" || name == "release date" {
                let numbers: Vec<&str> = parts[1..]
                    .iter()
                    .map(|p| p.trim())
                    .filter(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
                    .collect();
                if !numbers.is_empty() {
                    return Some(numbers.join("-"));
                }
            }
        }
        from = start + 2;
    }
    list_items(&value)
        .into_iter()
        .find(|item| item.chars().any(|c| c.is_ascii_digit()))
}

/// `Cover.jpg`, `File:Cover.jpg` or `[[File:Cover.jpg|250px]]` -> `Cover.jpg`.
fn image_file(value: &str) -> Option<String> {
    let value = strip_tags(value);
    let value = value.trim().trim_start_matches("[[");
    let value = value.split('|').next().unwrap_or_default();
    let value = value.trim_end_matches("]]").trim();
    let value = value
        .strip_prefix("File:")
        .or_else(|| value.strip_prefix("Image:"))
        .unwrap_or(value)
        .trim();
    (!value.is_empty() && value.contains('.')).then(|| value.to_string())
}

/// URL of a resized copy of an article image.
pub async fn image_url(
    http: &reqwest::Client,
    file_name: &str,
    width: u32,
) -> Result<Option<String>, String> {
    let title = format!("File:{file_name}");
    let width = width.to_string();
    let json = api(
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

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"Intro text.
{{Infobox video game
| title       = Sky Pilot Adventure
| image       = Sky Pilot cover.jpg
| caption     = Box art
| developer   = [[Example Studio]]{{efn|With help from [[Other Studio]].<ref>{{Cite web |title=x}}</ref>}}
| publisher   = {{Unbulleted list|[[Example Publisher]]|Second Publisher (JP)}}
| genre       = [[Action-adventure game|Action-adventure]], [[Platform game|platformer]]
| platforms   = {{Unbulleted list|[[GameCube]]|[[Wii]]}}
| released    = {{Collapsible list |title=November 1, 2002
| '''GameCube'''
| {{Video game release|NA|November 1, 2002|JP|February 2, 2003}}
}}
| modes       = [[Single-player video game|Single-player]]
}}
'''Sky Pilot Adventure''' is a game."#;

    #[test]
    fn parses_the_infobox() {
        let fields = infobox(PAGE).unwrap();
        let article = parse_fields("Sky Pilot Adventure (2002 video game)", &fields);
        assert_eq!(article.title, "Sky Pilot Adventure");
        assert_eq!(article.developers.as_deref(), Some("Example Studio"));
        assert_eq!(
            article.publishers.as_deref(),
            Some("Example Publisher, Second Publisher (JP)")
        );
        assert_eq!(
            article.genres.as_deref(),
            Some("Action-adventure, platformer")
        );
        assert_eq!(article.release_date.as_deref(), Some("November 1, 2002"));
        assert_eq!(article.cover_file.as_deref(), Some("Sky Pilot cover.jpg"));
    }

    #[test]
    fn pages_without_a_game_infobox_are_ignored() {
        assert!(infobox("{{Infobox person|name=x}} text").is_none());
    }

    #[test]
    fn ranks_matching_results_only() {
        let results = vec![
            "Sky Pilot".to_string(),
            "Sky Pilot Adventure 2".to_string(),
            "Sky Pilot Adventure: Deluxe Edition".to_string(),
            "Sky Pilot Adventure (video game)".to_string(),
            "Unrelated".to_string(),
        ];
        assert_eq!(
            ranked("Sky Pilot Adventure", &results),
            vec![
                "Sky Pilot Adventure (video game)".to_string(),
                "Sky Pilot Adventure: Deluxe Edition".to_string(),
            ]
        );
        assert!(ranked("Nothing Alike", &results).is_empty());
        // A sequel never matches the first game, or the other way round.
        let series = vec!["Sky Pilot".to_string(), "Sky Pilot III".to_string()];
        assert!(ranked("Sky Pilot 6 - Return", &series).is_empty());
        assert_eq!(ranked("Sky Pilot II", &series), Vec::<String>::new());
        assert_eq!(
            ranked("Sky Pilot III", &series),
            vec!["Sky Pilot III".to_string()]
        );
    }

    #[test]
    fn plain_release_dates() {
        assert_eq!(
            first_release("{{Start date|2001|9|14}}").as_deref(),
            Some("2001-9-14")
        );
        assert_eq!(
            first_release("[[North America|NA]]: March 3, 1999<br />EU: 1999").as_deref(),
            Some("NA: March 3, 1999")
        );
    }

    #[test]
    fn shortens_at_a_break() {
        let text = "First paragraph.\nSecond paragraph that is long.";
        assert_eq!(shorten(text, 25), "First paragraph.");
    }
}
