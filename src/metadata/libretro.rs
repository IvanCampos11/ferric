//! libretro-thumbnails (https://github.com/libretro-thumbnails): free box
//! art and screenshots for console games, named after the No-Intro / Redump
//! file names most ROM sets use, e.g. `Some Game (USA).png`.
//!
//! The ROM's own file name is tried first, then the title with common
//! regions, then (once per system and day) the repository's file list.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::pcgw::normalize;

const RAW: &str = "https://raw.githubusercontent.com/libretro-thumbnails";
const API: &str = "https://api.github.com/repos/libretro-thumbnails";
const LIST_TTL: Duration = Duration::from_secs(24 * 3600);
const REGIONS: [&str; 5] = ["USA", "World", "USA, Europe", "Europe", "Japan"];

/// The thumbnail repository for a Ferric console platform.
pub fn repository(platform: &str) -> Option<&'static str> {
    Some(match platform {
        "nes" => "Nintendo_-_Nintendo_Entertainment_System",
        "snes" => "Nintendo_-_Super_Nintendo_Entertainment_System",
        "n64" => "Nintendo_-_Nintendo_64",
        "gb" => "Nintendo_-_Game_Boy",
        "gbc" => "Nintendo_-_Game_Boy_Color",
        "gba" => "Nintendo_-_Game_Boy_Advance",
        "nds" => "Nintendo_-_Nintendo_DS",
        "gamecube" => "Nintendo_-_GameCube",
        "wii" => "Nintendo_-_Wii",
        "genesis" => "Sega_-_Mega_Drive_-_Genesis",
        "ps1" => "Sony_-_PlayStation",
        "ps2" => "Sony_-_PlayStation_2",
        "psp" => "Sony_-_PlayStation_Portable",
        _ => return None,
    })
}

/// libretro replaces these characters with `_` in thumbnail names.
pub fn thumbnail_name(name: &str) -> String {
    name.chars()
        .map(|c| if "&*/:`<>?\\|\"".contains(c) { '_' } else { c })
        .collect()
}

/// A name without `(…)` / `[…]` tags, for comparing.
pub fn base_name(name: &str) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    for c in name.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Names to try, best first: the ROM's file name, then the title with
/// common region tags.
pub fn candidates(rom_stem: Option<&str>, title: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(stem) = rom_stem.map(str::trim).filter(|s| !s.is_empty()) {
        names.push(thumbnail_name(stem));
    }
    let title = thumbnail_name(title.trim());
    if !title.is_empty() {
        for region in REGIONS {
            names.push(format!("{title} ({region})"));
        }
    }
    names.dedup();
    names
}

/// Best entry of a repository listing for `title`: same name once tags are
/// removed, preferring the regions in [`REGIONS`] order.
pub fn best_listed(title: &str, listing: &[String]) -> Option<String> {
    let wanted = normalize(title);
    if wanted.is_empty() {
        return None;
    }
    let matches: Vec<&String> = listing
        .iter()
        .filter(|name| normalize(&base_name(name)) == wanted)
        .collect();
    for region in REGIONS {
        let tag = format!("({region})");
        if let Some(name) = matches.iter().find(|name| name.contains(&tag)) {
            return Some((*name).clone());
        }
    }
    matches.first().map(|name| (*name).clone())
}

fn url(repository: &str, kind: &str, name: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(RAW).ok()?;
    url.path_segments_mut()
        .ok()?
        .extend([repository, "master", kind, &format!("{name}.png")]);
    Some(url)
}

/// Box art and a screenshot, by the first name that has box art.
pub struct Art {
    pub boxart: Option<Vec<u8>>,
    pub snap: Option<Vec<u8>>,
}

pub async fn find(
    http: &reqwest::Client,
    platform: &str,
    rom_stem: Option<&str>,
    title: &str,
) -> Art {
    let mut art = Art {
        boxart: None,
        snap: None,
    };
    let Some(repository) = repository(platform) else {
        return art;
    };
    for name in candidates(rom_stem, title) {
        if fetch_art(http, repository, &name, &mut art).await {
            return art;
        }
    }
    // None of the usual names: look the title up in the repository's list.
    if let Some(list) = listing(http, repository).await {
        let listed = rom_stem
            .and_then(|stem| best_listed(&base_name(stem), &list))
            .or_else(|| best_listed(title, &list));
        if let Some(name) = listed {
            fetch_art(http, repository, &name, &mut art).await;
        }
    }
    art
}

/// Box art (and, if there is box art, a screenshot) under `name`.
async fn fetch_art(http: &reqwest::Client, repository: &str, name: &str, art: &mut Art) -> bool {
    let Some(boxart) = url(repository, "Named_Boxarts", name) else {
        return false;
    };
    let Some(bytes) = super::download_image(http, boxart.as_str()).await else {
        return false;
    };
    art.boxart = Some(bytes);
    if let Some(snap) = url(repository, "Named_Snaps", name) {
        art.snap = super::download_image(http, snap.as_str()).await;
    }
    true
}

type Listings = HashMap<&'static str, (Instant, Option<Vec<String>>)>;
static LISTINGS: LazyLock<Mutex<Listings>> = LazyLock::new(Default::default);

/// Box art names in a repository (without `.png`), cached for a day. Two
/// GitHub API requests per system and day, well within the anonymous limit.
async fn listing(http: &reqwest::Client, repository: &'static str) -> Option<Vec<String>> {
    if let Some((at, list)) = LISTINGS.lock().ok()?.get(repository) {
        if at.elapsed() < LIST_TTL {
            return list.clone();
        }
    }
    let list = fetch_listing(http, repository).await;
    if let Ok(mut cache) = LISTINGS.lock() {
        cache.insert(repository, (Instant::now(), list.clone()));
    }
    list
}

async fn fetch_listing(http: &reqwest::Client, repository: &str) -> Option<Vec<String>> {
    let get = |url: String| async move {
        let response = http
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            tracing::debug!(status = %response.status(), "thumbnail listing unavailable");
            return None;
        }
        response.json::<serde_json::Value>().await.ok()
    };
    let root = get(format!("{API}/{repository}/git/trees/master")).await?;
    let sha = root["tree"]
        .as_array()?
        .iter()
        .find(|entry| entry["path"] == "Named_Boxarts")?["sha"]
        .as_str()?
        .to_string();
    let tree = get(format!("{API}/{repository}/git/trees/{sha}")).await?;
    Some(
        tree["tree"]
            .as_array()?
            .iter()
            .filter_map(|entry| entry["path"].as_str()?.strip_suffix(".png"))
            .map(str::to_string)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_libretro_rules() {
        assert_eq!(thumbnail_name("A: B & C?"), "A_ B _ C_");
        assert_eq!(base_name("Sky Pilot (USA) (Rev 1) [!]"), "Sky Pilot");
        let names = candidates(Some("Sky Pilot (Europe) (En,Fr)"), "Sky Pilot");
        assert_eq!(names[0], "Sky Pilot (Europe) (En,Fr)");
        assert_eq!(names[1], "Sky Pilot (USA)");
    }

    #[test]
    fn picks_the_preferred_region_from_a_listing() {
        let listing = vec![
            "Sky Pilot (Japan)".to_string(),
            "Sky Pilot (Europe)".to_string(),
            "Sky Pilot 2 (USA)".to_string(),
            "Sky Pilot (USA) (Rev 1)".to_string(),
        ];
        assert_eq!(
            best_listed("Sky Pilot", &listing).as_deref(),
            Some("Sky Pilot (USA) (Rev 1)")
        );
        assert_eq!(best_listed("Other", &listing), None);
    }

    #[test]
    fn urls_escape_names() {
        let url = url("Sony_-_PlayStation", "Named_Boxarts", "A Game (USA)").unwrap();
        assert!(url
            .as_str()
            .ends_with("/Named_Boxarts/A%20Game%20(USA).png"));
    }
}
