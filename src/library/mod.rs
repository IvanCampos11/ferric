//! Games and their versions, backed by folders in configured libraries.
//!
//! On-disk layout: `<library path>/<game folder>/<version folder>/...files`.
//! Games and versions are imported by an admin or by a scan (see `spec`).
//! Ferric writes to library folders only when an admin uploads a version
//! from the desktop client or deletes a game together with its files.

pub mod cleanup;
pub mod content;
mod games;
mod ignored;
mod index;
pub mod loose;
pub mod loose_import;
pub mod manifest;
mod playtime;
pub mod routes;
pub mod scan;
pub mod spec;
pub mod trash;
mod versions;
pub mod worker;

pub use games::*;
pub use ignored::*;
pub use index::*;
pub use playtime::*;
pub use versions::*;

use sqlx::AssertSqlSafe;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rocket::FromFormField;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use time::OffsetDateTime;

use crate::config::Config;
use crate::error::{is_unique_violation, Error, Result};
use crate::util::{is_safe_component, new_id, now, short_suffix, slugify};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, FromFormField)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    Macos,
    // Consoles: played through an emulator on the client.
    Switch,
    Gamecube,
    Wii,
    Nes,
    Snes,
    N64,
    Gb,
    Gbc,
    Gba,
    Nds,
    Genesis,
    Ps1,
    Ps2,
    Psp,
}

impl Platform {
    pub const ALL: [Platform; 17] = [
        Platform::Windows,
        Platform::Linux,
        Platform::Macos,
        Platform::Switch,
        Platform::Gamecube,
        Platform::Wii,
        Platform::Nes,
        Platform::Snes,
        Platform::N64,
        Platform::Gb,
        Platform::Gbc,
        Platform::Gba,
        Platform::Nds,
        Platform::Genesis,
        Platform::Ps1,
        Platform::Ps2,
        Platform::Psp,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
            Platform::Macos => "macos",
            Platform::Switch => "switch",
            Platform::Gamecube => "gamecube",
            Platform::Wii => "wii",
            Platform::Nes => "nes",
            Platform::Snes => "snes",
            Platform::N64 => "n64",
            Platform::Gb => "gb",
            Platform::Gbc => "gbc",
            Platform::Gba => "gba",
            Platform::Nds => "nds",
            Platform::Genesis => "genesis",
            Platform::Ps1 => "ps1",
            Platform::Ps2 => "ps2",
            Platform::Psp => "psp",
        }
    }

    /// Consoles, played through an emulator rather than run directly.
    pub fn is_emulated(self) -> bool {
        !matches!(self, Platform::Windows | Platform::Linux | Platform::Macos)
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|platform| platform.as_str().eq_ignore_ascii_case(value.trim()))
    }
}

/// Release channel. Clients follow `stable` unless the user opts into `beta`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, FromFormField)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Beta,
}

impl Channel {
    pub const ALL: [Channel; 2] = [Channel::Stable, Channel::Beta];

    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }
}

/// Where a game keeps its saves on one platform, from PCGamingWiki or typed
/// in by an admin. `path` uses PCGamingWiki path variables such as
/// `{localappdata}` or `{xdgdatahome}` (see docs/client-api.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveLocation {
    pub platform: String,
    pub path: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Game {
    pub id: String,
    pub slug: String,
    pub title: String,
    /// A person chose this title (import form, ferric.game.toml or edit).
    pub title_is_custom: bool,
    pub description: Option<String>,
    pub library_id: String,
    pub folder: String,
    pub developers: Option<String>,
    pub publishers: Option<String>,
    pub genres: Option<String>,
    pub release_date: Option<String>,
    pub steam_app_id: Option<i64>,
    /// Console ID (Switch title ID, GameCube/Wii game ID, PSP disc ID...).
    pub title_id: Option<String>,
    pub pcgamingwiki_page: Option<String>,
    /// Wikipedia article used for metadata (console games, PC gaps).
    pub wikipedia_page: Option<String>,
    pub cover_image: Option<String>,
    pub banner_image: Option<String>,
    pub save_locations_json: Option<String>,
    /// An admin set the save locations; metadata lookups leave them alone.
    pub save_locations_custom: bool,
    pub metadata_status: String,
    pub metadata_error: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub metadata_fetched_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub archived_at: Option<OffsetDateTime>,
    /// Versions kept per platform and channel (`None`: server default).
    pub keep_versions: Option<i64>,
    /// For a game imported from a loose file (a ROM or disc image): the
    /// folder holding it, relative to the library ("" for the library
    /// itself). `folder` is then the file's path inside the library.
    pub loose_dir: Option<String>,
    /// Set while the game is in the trash (see `trash`).
    #[serde(with = "time::serde::rfc3339::option")]
    pub deleted_at: Option<OffsetDateTime>,
    /// Its files are deleted too when it is removed for good.
    pub deleted_files: bool,
    /// Where its folder was moved to inside the library's trash folder.
    pub trash_dir: Option<String>,
}

impl Game {
    pub fn save_locations(&self) -> Vec<SaveLocation> {
        self.save_locations_json
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default()
    }
}

const MAX_SAVE_LOCATIONS: usize = 50;

/// Parse the admin form's save locations: one `platform: path` per line.
pub fn parse_save_locations(text: &str) -> Result<Vec<SaveLocation>> {
    let mut locations = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed = line.split_once(':').and_then(|(platform, path)| {
            let platform = Platform::parse(platform)?;
            let path = path.trim();
            (!path.is_empty() && path.len() <= 1024 && !path.contains('\0')).then(|| SaveLocation {
                platform: platform.as_str().to_string(),
                path: path.to_string(),
            })
        });
        match parsed {
            Some(location) => locations.push(location),
            None => {
                return Err(Error::bad_request(format!(
                    "save locations line {}: write it as \"platform: path\" with platform \
                     windows, linux or macos",
                    number + 1
                )))
            }
        }
    }
    if locations.len() > MAX_SAVE_LOCATIONS {
        return Err(Error::bad_request(format!(
            "at most {MAX_SAVE_LOCATIONS} save locations"
        )));
    }
    Ok(locations)
}

/// Set save locations by hand. An empty list clears them, and lets metadata
/// lookups fill them in again.
pub async fn set_save_locations(
    pool: &SqlitePool,
    id: &str,
    locations: &[SaveLocation],
) -> Result<()> {
    let json = (!locations.is_empty())
        .then(|| serde_json::to_string(locations))
        .transpose()
        .map_err(|error| Error::Internal(error.to_string()))?;
    let done = sqlx::query(
        "UPDATE games SET save_locations_json = ?, save_locations_custom = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&json)
    .bind(json.is_some())
    .bind(now())
    .bind(id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// A game plus the platforms it has downloadable versions for.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct GameListItem {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub game: Game,
    /// Comma-separated platforms with a ready version, if any.
    pub platforms: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Version {
    pub id: String,
    pub game_id: String,
    pub name: String,
    pub platform: String,
    pub channel: String,
    pub is_current: bool,
    pub promote_when_ready: bool,
    pub launch_command: String,
    pub setup_command: Option<String>,
    pub manifest_status: String,
    pub manifest_error: Option<String>,
    pub total_size: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Store holding the version's files; `None` = served from its folder.
    pub content_store: Option<String>,
    /// Why copying the files into the library's store last failed.
    pub content_error: Option<String>,
    /// Bumped by every re-index request (see [`request_reindex`]).
    pub index_generation: i64,
    /// Being re-indexed while staying downloadable.
    pub reindexing: bool,
    /// The integrity check found its files damaged; hidden from players.
    pub damaged: bool,
    /// JSON list of the files that make up a version of a loose-file game,
    /// relative to the game's `loose_dir`. `None`: the whole version folder.
    pub source_files: Option<String>,
}

impl Version {
    pub fn is_ready(&self) -> bool {
        self.manifest_status == "ready"
    }

    /// Ready and not found damaged: what players can download.
    pub fn is_available(&self) -> bool {
        self.is_ready() && !self.damaged
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Cover,
    Banner,
}

impl ImageKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cover" => Some(Self::Cover),
            "banner" => Some(Self::Banner),
            _ => None,
        }
    }

    fn column(self) -> &'static str {
        match self {
            ImageKind::Cover => "cover_image",
            ImageKind::Banner => "banner_image",
        }
    }
}

const GAME_COLUMNS: &str =
    "id, slug, title, title_is_custom, description, library_id, folder, developers, \
     publishers, genres, release_date, steam_app_id, title_id, pcgamingwiki_page, wikipedia_page, cover_image, \
     banner_image, save_locations_json, save_locations_custom, metadata_status, metadata_error, metadata_fetched_at, \
     created_at, updated_at, archived_at, keep_versions, loose_dir, \
     deleted_at, deleted_files, trash_dir";
const VERSION_COLUMNS: &str = "id, game_id, name, platform, channel, is_current, \
     promote_when_ready, launch_command, setup_command, manifest_status, manifest_error, \
     total_size, created_at, content_store, content_error, index_generation, reindexing, \
     damaged, source_files";

fn prefixed(columns: &str, alias: &str) -> String {
    columns
        .split(',')
        .map(|column| format!("{alias}.{}", column.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------- paths

pub fn game_dir(config: &Config, game: &Game) -> Result<PathBuf> {
    let library = config.library(&game.library_id).ok_or_else(|| {
        Error::Conflict(format!(
            "library {:?} is no longer configured",
            game.library_id
        ))
    })?;
    if let Some(loose_dir) = &game.loose_dir {
        return loose::dir_in_library(&library.path, loose_dir);
    }
    if !is_safe_component(&game.folder) {
        return Err(Error::Internal("unsafe game folder in database".into()));
    }
    Ok(library.path.join(&game.folder))
}

pub fn version_dir(config: &Config, game: &Game, version_name: &str) -> Result<PathBuf> {
    if !is_safe_component(version_name) {
        return Err(Error::Internal("unsafe version folder in database".into()));
    }
    Ok(game_dir(config, game)?.join(version_name))
}

/// Where a version's files are on disk: its version folder, or for a
/// loose-file game the folder holding the file.
pub fn version_root(config: &Config, game: &Game, version: &Version) -> Result<PathBuf> {
    if version.source_files.is_some() {
        return game_dir(config, game);
    }
    version_dir(config, game, &version.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_validation() {
        assert!(validate_command("bin/game.x86_64 --fullscreen").is_ok());
        assert!(validate_command("Game.exe").is_ok());
        assert!(validate_command("/usr/bin/rm -rf").is_err());
        assert!(validate_command("C:\\Windows\\cmd.exe").is_err());
        assert!(validate_command("../escape.sh").is_err());
        assert!(validate_command("bin/../../x").is_err());
        assert!(validate_command("a\nb").is_err());
        assert!(validate_command("  ").is_err());
    }

    #[test]
    fn platform_parse() {
        assert_eq!(Platform::parse("Linux"), Some(Platform::Linux));
        assert_eq!(Platform::parse("amiga"), None);
        assert_eq!(Platform::parse("GameCube"), Some(Platform::Gamecube));
        assert!(Platform::Switch.is_emulated() && !Platform::Linux.is_emulated());
        for p in Platform::ALL {
            assert_eq!(Platform::parse(p.as_str()), Some(p));
        }
    }

    #[test]
    fn title_ids_are_cleaned() {
        assert_eq!(
            clean_title_id(Some(" gale01 ")).unwrap().as_deref(),
            Some("GALE01")
        );
        assert_eq!(clean_title_id(Some("")).unwrap(), None);
        assert!(clean_title_id(Some("../x")).is_err());
    }
}
