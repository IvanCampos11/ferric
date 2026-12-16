//! Games and their versions, backed by folders in configured libraries.
//!
//! On-disk layout: `<library path>/<game folder>/<version folder>/...files`.
//! Games and versions are imported by an admin or by a scan (see `spec`).
//! Ferric writes to library folders only when an admin uploads a version
//! from the desktop client or deletes a game together with its files.

pub mod cleanup;
pub mod content;
pub mod loose;
pub mod loose_import;
pub mod manifest;
pub mod routes;
pub mod scan;
pub mod spec;
pub mod worker;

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
     created_at, updated_at, archived_at, keep_versions, loose_dir";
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

// ---------------------------------------------------------------- games

pub async fn list_games(pool: &SqlitePool, include_archived: bool) -> Result<Vec<GameListItem>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {},
            (SELECT GROUP_CONCAT(DISTINCT v.platform) FROM game_versions v
             WHERE v.game_id = g.id AND v.manifest_status = 'ready' AND v.damaged = 0) AS platforms
         FROM games g
         WHERE ? OR g.archived_at IS NULL
         ORDER BY g.title COLLATE NOCASE",
        prefixed(GAME_COLUMNS, "g")
    )))
    .bind(include_archived)
    .fetch_all(pool)
    .await?)
}

pub async fn get_game(pool: &SqlitePool, id: &str) -> Result<Game> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {GAME_COLUMNS} FROM games WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn get_game_by_slug(pool: &SqlitePool, slug: &str) -> Result<Game> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {GAME_COLUMNS} FROM games WHERE slug = ?"
    )))
    .bind(slug)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

fn clean_title(title: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(Error::bad_request("title must be 1-200 characters"));
    }
    Ok(title.to_string())
}

/// Trim, drop if empty, enforce a length limit.
fn clean_text(value: Option<&str>, max_chars: usize, what: &str) -> Result<Option<String>> {
    let value = value.map(str::trim).filter(|text| !text.is_empty());
    if value.is_some_and(|text| text.chars().count() > max_chars) {
        return Err(Error::bad_request(format!("{what} is too long")));
    }
    Ok(value.map(str::to_string))
}

/// Import a game folder from a library. `title` falls back to the folder's
/// `ferric.game.toml`, then to the folder name. Hints from that file
/// (PCGamingWiki page, Steam app id) are stored for metadata lookups.
pub async fn import_game(
    pool: &SqlitePool,
    config: &Config,
    library_id: &str,
    folder: &str,
    title: Option<&str>,
) -> Result<Game> {
    let library = config
        .library(library_id)
        .ok_or_else(|| Error::bad_request("unknown library"))?;
    let dir = library.path.join(folder);
    if !is_safe_component(folder) || !scan::is_real_dir(&dir).await {
        return Err(Error::bad_request(
            "that folder does not exist in the library",
        ));
    }
    let game_spec = spec::read_game_spec(&dir)
        .await
        .map_err(Error::BadRequest)?
        .unwrap_or_default();

    let title = clean_title(
        title
            .filter(|title| !title.trim().is_empty())
            .or(game_spec.title.as_deref())
            .unwrap_or(folder),
    )?;
    let title_is_custom = game_spec.title.is_some() || title != folder;
    let pcgamingwiki_page = clean_text(game_spec.pcgamingwiki.as_deref(), 200, "pcgamingwiki")?;
    let title_id = clean_title_id(game_spec.title_id.as_deref())?;
    let game = insert_game(
        pool,
        library_id,
        folder,
        &title,
        title_is_custom,
        pcgamingwiki_page,
        game_spec.steam_app_id.map(i64::from),
    )
    .await?;
    if title_id.is_none() {
        return Ok(game);
    }
    set_title_id(pool, &game.id, title_id.as_deref()).await?;
    get_game(pool, &game.id).await
}

/// Record a game (no folder checks: uploaded games have no folder).
pub async fn insert_game(
    pool: &SqlitePool,
    library_id: &str,
    folder: &str,
    title: &str,
    title_is_custom: bool,
    pcgamingwiki_page: Option<String>,
    steam_app_id: Option<i64>,
) -> Result<Game> {
    let title = clean_title(title)?;
    let base_slug = slugify(&title)
        .or_else(|| slugify(folder))
        .unwrap_or_else(|| "game".into());

    // Try the clean slug first, then one with a random suffix.
    for slug in [base_slug.clone(), format!("{base_slug}-{}", short_suffix())] {
        let timestamp = now();
        let result = sqlx::query_as::<_, Game>(AssertSqlSafe(format!(
            "INSERT INTO games (id, slug, title, title_is_custom, library_id, folder,
                                pcgamingwiki_page, steam_app_id, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING {GAME_COLUMNS}"
        )))
        .bind(new_id("game"))
        .bind(&slug)
        .bind(&title)
        .bind(title_is_custom)
        .bind(library_id)
        .bind(folder)
        .bind(&pcgamingwiki_page)
        .bind(steam_app_id)
        .bind(timestamp)
        .bind(timestamp)
        .fetch_one(pool)
        .await;

        match result {
            Ok(game) => {
                unignore_folder(pool, library_id, folder, "").await?;
                return Ok(game);
            }
            Err(error) if is_unique_violation(&error) => {
                if error.to_string().contains("games.folder") {
                    return Err(Error::Conflict("that folder is already imported".into()));
                }
                continue; // slug taken
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::Conflict(
        "could not find a free slug for this game".into(),
    ))
}

/// Editable game details (admin form).
#[derive(Debug, Default)]
pub struct GameDetails<'a> {
    pub title: &'a str,
    pub slug: &'a str,
    pub description: Option<&'a str>,
    pub developers: Option<&'a str>,
    pub publishers: Option<&'a str>,
    pub genres: Option<&'a str>,
    pub release_date: Option<&'a str>,
}

pub async fn update_game(pool: &SqlitePool, id: &str, details: &GameDetails<'_>) -> Result<()> {
    let title = clean_title(details.title)?;
    let slug = slugify(details.slug)
        .ok_or_else(|| Error::bad_request("slug must contain letters or digits"))?;

    let result = sqlx::query(
        "UPDATE games SET title_is_custom = (title_is_custom OR title <> ?), title = ?,
             slug = ?, description = ?, developers = ?, publishers = ?, genres = ?,
             release_date = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&title)
    .bind(&title)
    .bind(slug)
    .bind(clean_text(details.description, 20_000, "description")?)
    .bind(clean_text(details.developers, 500, "developers")?)
    .bind(clean_text(details.publishers, 500, "publishers")?)
    .bind(clean_text(details.genres, 500, "genres")?)
    .bind(clean_text(details.release_date, 100, "release date")?)
    .bind(now())
    .bind(id)
    .execute(pool)
    .await;

    match result {
        Ok(done) if done.rows_affected() == 0 => Err(Error::NotFound),
        Ok(_) => Ok(()),
        Err(error) if is_unique_violation(&error) => Err(Error::Conflict(
            "another game already uses that slug".into(),
        )),
        Err(error) => Err(error.into()),
    }
}

/// Store the hints used to look a game up on PCGamingWiki / Steam.
pub async fn set_metadata_hints(
    pool: &SqlitePool,
    id: &str,
    pcgamingwiki_page: Option<&str>,
    wikipedia_page: Option<&str>,
    steam_app_id: Option<i64>,
) -> Result<()> {
    if steam_app_id.is_some_and(|app_id| app_id <= 0) {
        return Err(Error::bad_request("Steam app ID must be a positive number"));
    }
    sqlx::query(
        "UPDATE games SET pcgamingwiki_page = ?, wikipedia_page = ?, steam_app_id = ? WHERE id = ?",
    )
    .bind(clean_text(pcgamingwiki_page, 200, "PCGamingWiki page")?)
    .bind(clean_text(wikipedia_page, 200, "Wikipedia page")?)
    .bind(steam_app_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Set (or clear, with `None` / blank) a game's console ID.
pub async fn set_title_id(pool: &SqlitePool, id: &str, title_id: Option<&str>) -> Result<()> {
    let title_id = clean_title_id(title_id)?;
    sqlx::query("UPDATE games SET title_id = ? WHERE id = ?")
        .bind(title_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Console IDs are short codes: letters, digits and dashes (`0100F2C0115B6000`,
/// `GALE01`, `ULUS-10041`). Stored upper-case.
pub fn clean_title_id(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if value.len() > 32 || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(Error::bad_request(
            "Title ID may only contain letters, digits and dashes (at most 32)",
        ));
    }
    Ok(Some(value.to_ascii_uppercase()))
}

pub async fn set_metadata_status(
    pool: &SqlitePool,
    id: &str,
    status: &str,
    error: Option<&str>,
) -> Result<()> {
    let fetched_at = matches!(status, "done" | "not_found").then(now);
    sqlx::query(
        "UPDATE games SET metadata_status = ?, metadata_error = ?,
             metadata_fetched_at = COALESCE(?, metadata_fetched_at)
         WHERE id = ?",
    )
    .bind(status)
    .bind(error)
    .bind(fetched_at)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Point a game's cover/banner at an asset (or clear it), deleting the old
/// file if nothing else uses it.
pub async fn set_game_image(
    pool: &SqlitePool,
    stores: &crate::storage::Stores,
    id: &str,
    kind: ImageKind,
    asset: Option<&str>,
) -> Result<()> {
    let column = kind.column();
    let previous: Option<Option<String>> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT {column} FROM games WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(previous) = previous else {
        return Err(Error::NotFound);
    };
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE games SET {column} = ?, updated_at = ? WHERE id = ?"
    )))
    .bind(asset)
    .bind(now())
    .bind(id)
    .execute(pool)
    .await?;
    if let Some(previous) = previous.filter(|name| Some(name.as_str()) != asset) {
        crate::assets::remove_if_unused(pool, stores, &previous).await?;
    }
    Ok(())
}

pub async fn set_game_archived(pool: &SqlitePool, id: &str, archived: bool) -> Result<()> {
    let done = sqlx::query("UPDATE games SET archived_at = ?, updated_at = ? WHERE id = ?")
        .bind(archived.then(now))
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

// ------------------------------------------------------------- versions

pub async fn list_versions(pool: &SqlitePool, game_id: &str) -> Result<Vec<Version>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE game_id = ?
         ORDER BY created_at DESC, name DESC"
    )))
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}

pub async fn get_version(pool: &SqlitePool, id: &str) -> Result<Version> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Commands are run by the client relative to the install folder, so they
/// must not be absolute or climb out with `..`.
pub fn validate_command(command: &str) -> Result<String> {
    let command = command.trim();
    if command.is_empty() || command.len() > 1024 {
        return Err(Error::bad_request("commands must be 1-1024 characters"));
    }
    if command.contains(['\n', '\r', '\0']) {
        return Err(Error::bad_request("commands must be a single line"));
    }
    let program = program_path(command);
    let absolute = program.starts_with(['/', '\\']) || program.chars().nth(1) == Some(':');
    let climbs = program.split(['/', '\\']).any(|part| part == "..");
    if absolute || climbs {
        return Err(Error::bad_request(
            "the program must be a path inside the version folder",
        ));
    }
    Ok(command.to_string())
}

/// The program part of a command: the first word, or the text between
/// double quotes when it starts with one (paths with spaces).
pub fn program_path(command: &str) -> &str {
    let command = command.trim_start();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or_default();
    }
    command.split_whitespace().next().unwrap_or_default()
}

fn clean_setup(setup: Option<&str>) -> Result<Option<String>> {
    setup
        .filter(|command| !command.trim().is_empty())
        .map(validate_command)
        .transpose()
}

pub struct NewVersion<'a> {
    pub name: &'a str,
    pub platform: Platform,
    pub channel: Channel,
    pub launch_command: &'a str,
    pub setup_command: Option<&'a str>,
    /// Become the current version for its platform/channel once indexed.
    pub make_current: bool,
    /// For a loose-file game: the files making up the version.
    pub source_files: Option<&'a [String]>,
}

/// Register a version folder. Its manifest is built in the background.
pub async fn import_version(
    pool: &SqlitePool,
    config: &Config,
    game: &Game,
    input: NewVersion<'_>,
) -> Result<Version> {
    if !is_safe_component(input.name)
        || !scan::is_real_dir(&version_dir(config, game, input.name)?).await
    {
        return Err(Error::bad_request("that version folder does not exist"));
    }
    insert_version(pool, game, input).await
}

/// Record a version (no folder checks: uploaded versions have no folder).
pub async fn insert_version(
    pool: &SqlitePool,
    game: &Game,
    input: NewVersion<'_>,
) -> Result<Version> {
    if !is_safe_component(input.name) {
        return Err(Error::bad_request("invalid version name"));
    }
    let launch_command = validate_command(input.launch_command)?;
    let setup_command = clean_setup(input.setup_command)?;
    let source_files = input
        .source_files
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| Error::Internal(error.to_string()))?;

    let result = sqlx::query_as::<_, Version>(AssertSqlSafe(format!(
        "INSERT INTO game_versions (id, game_id, name, platform, channel, promote_when_ready,
                                    launch_command, setup_command, created_at, source_files)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING {VERSION_COLUMNS}"
    )))
    .bind(new_id("ver"))
    .bind(&game.id)
    .bind(input.name)
    .bind(input.platform.as_str())
    .bind(input.channel.as_str())
    .bind(input.make_current)
    .bind(launch_command)
    .bind(setup_command)
    .bind(now())
    .bind(source_files)
    .fetch_one(pool)
    .await;

    match result {
        Err(error) if is_unique_violation(&error) => {
            Err(Error::Conflict("that version is already imported".into()))
        }
        Err(error) => Err(error.into()),
        Ok(version) => {
            unignore_folder(pool, &game.library_id, &game.folder, input.name).await?;
            Ok(version)
        }
    }
}

/// Edit launch/setup commands and channel. Moving a version to another
/// channel drops its "current" status there.
pub async fn update_version(
    pool: &SqlitePool,
    id: &str,
    channel: Channel,
    launch_command: &str,
    setup_command: Option<&str>,
) -> Result<()> {
    let version = get_version(pool, id).await?;
    let launch_command = validate_command(launch_command)?;
    let setup_command = clean_setup(setup_command)?;
    let channel_changed = version.channel != channel.as_str();

    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE game_versions SET channel = ?, launch_command = ?, setup_command = ?,
             is_current = CASE WHEN ? THEN 0 ELSE is_current END
         WHERE id = ?",
    )
    .bind(channel.as_str())
    .bind(launch_command)
    .bind(setup_command)
    .bind(channel_changed)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if channel_changed {
        ensure_current(
            &mut tx,
            &version.game_id,
            &version.platform,
            &version.channel,
        )
        .await?;
        ensure_current(
            &mut tx,
            &version.game_id,
            &version.platform,
            channel.as_str(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Remove a game, its versions and its play history from Ferric. With
/// `delete_files`, its folder is deleted from the library too; otherwise the
/// folder stays and auto-import skips it until someone imports it by hand.
pub async fn delete_game(
    pool: &SqlitePool,
    config: &Config,
    stores: &crate::storage::Stores,
    id: &str,
    delete_files: bool,
) -> Result<()> {
    let game = get_game(pool, id).await?;
    let dir = game_dir(config, &game);
    let loose_files = match game.loose_dir {
        Some(_) => Some(loose::game_files(pool, &game.id).await?),
        None => None,
    };

    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM games WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    // Version-level entries are moot once the whole folder is ignored.
    sqlx::query("DELETE FROM ignored_folders WHERE library_id = ? AND folder = ?")
        .bind(&game.library_id)
        .bind(&game.folder)
        .execute(&mut *tx)
        .await?;
    // Ignored even when deleting files, until that has fully succeeded.
    ignore_folder(&mut tx, &game.library_id, &game.folder, "").await?;
    tx.commit().await?;

    for image in [&game.cover_image, &game.banner_image]
        .into_iter()
        .flatten()
    {
        crate::assets::remove_if_unused(pool, stores, image).await?;
    }

    if delete_files {
        let dir = dir?;
        if let Some(files) = loose_files {
            // Only the game's own files: the folder holds other games too.
            loose::remove_files(&dir, &files).await.map_err(|error| {
                Error::Conflict(format!(
                    "the game was removed from Ferric, but its files could not be \
                     deleted ({error}). It won't be re-imported automatically."
                ))
            })?;
        } else if scan::is_real_dir(&dir).await {
            tokio::fs::remove_dir_all(&dir).await.map_err(|error| {
                Error::Conflict(format!(
                    "the game was removed from Ferric, but its folder could not be \
                     deleted ({error}). It won't be re-imported automatically."
                ))
            })?;
        }
        unignore_folder(pool, &game.library_id, &game.folder, "").await?;
    }
    Ok(())
}

/// Folders deleted from Ferric but kept on disk, for one library:
/// `(game folder, version folder)`, where the version is "" for a whole game.
pub async fn ignored_folders(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<HashSet<(String, String)>> {
    Ok(
        sqlx::query_as("SELECT folder, version FROM ignored_folders WHERE library_id = ?")
            .bind(library_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

async fn ignore_folder(
    conn: &mut SqliteConnection,
    library_id: &str,
    folder: &str,
    version: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO ignored_folders (library_id, folder, version, created_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(library_id)
    .bind(folder)
    .bind(version)
    .bind(now())
    .execute(conn)
    .await?;
    Ok(())
}

async fn unignore_folder(
    pool: &SqlitePool,
    library_id: &str,
    folder: &str,
    version: &str,
) -> Result<()> {
    sqlx::query("DELETE FROM ignored_folders WHERE library_id = ? AND folder = ? AND version = ?")
        .bind(library_id)
        .bind(folder)
        .bind(version)
        .execute(pool)
        .await?;
    Ok(())
}

/// Remove a version from Ferric. Its folder stays on disk and is skipped by
/// auto-import until someone imports it by hand.
pub async fn delete_version(pool: &SqlitePool, id: &str) -> Result<()> {
    let version = get_version(pool, id).await?;
    let game = get_game(pool, &version.game_id).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM game_versions WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    ignore_folder(&mut tx, &game.library_id, &game.folder, &version.name).await?;
    ensure_current(
        &mut tx,
        &version.game_id,
        &version.platform,
        &version.channel,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Make a ready version the one clients install/update to for its
/// platform and channel.
pub async fn set_current_version(pool: &SqlitePool, id: &str) -> Result<()> {
    let version = get_version(pool, id).await?;
    if !version.is_ready() {
        return Err(Error::bad_request(
            "only indexed (ready) versions can be made current",
        ));
    }
    let mut tx = pool.begin().await?;
    make_current(&mut tx, &version).await?;
    tx.commit().await?;
    Ok(())
}

async fn make_current(conn: &mut SqliteConnection, version: &Version) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET is_current = 0
         WHERE game_id = ? AND platform = ? AND channel = ? AND is_current = 1",
    )
    .bind(&version.game_id)
    .bind(&version.platform)
    .bind(&version.channel)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE game_versions SET is_current = 1, promote_when_ready = 0 WHERE id = ?")
        .bind(&version.id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// If no version is current for this game/platform/channel, promote the
/// newest ready one (if any).
async fn ensure_current(
    conn: &mut SqliteConnection,
    game_id: &str,
    platform: &str,
    channel: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET is_current = 1 WHERE id = (
             SELECT id FROM game_versions
             WHERE game_id = ?1 AND platform = ?2 AND channel = ?3 AND manifest_status = 'ready'
             ORDER BY created_at DESC, name DESC LIMIT 1)
         AND NOT EXISTS (
             SELECT 1 FROM game_versions
             WHERE game_id = ?1 AND platform = ?2 AND channel = ?3 AND is_current = 1)",
    )
    .bind(game_id)
    .bind(platform)
    .bind(channel)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Ask for a version to be indexed again. A ready version stays ready (and
/// downloadable) until the new manifest replaces the old one. Each request
/// bumps the generation, so a build that was already running when this was
/// called is thrown away instead of overwriting this one.
pub async fn request_reindex(pool: &SqlitePool, id: &str) -> Result<()> {
    let done = sqlx::query(
        "UPDATE game_versions SET
             index_generation = index_generation + 1,
             reindexing = (manifest_status = 'ready'),
             manifest_status = CASE WHEN manifest_status = 'ready' THEN 'ready' ELSE 'pending' END,
             manifest_error = NULL
         WHERE id = ?",
    )
    .bind(id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Save a manifest built from the version's folder for index `generation`
/// and, in the same transaction, promote the version if it asked to be (or
/// if its platform/channel has no current version). Returns false (and
/// stores nothing) if a newer re-index was requested meanwhile. The folder
/// is the source of the files until they're copied into a store again.
pub async fn store_indexed_manifest(
    pool: &SqlitePool,
    id: &str,
    manifest: &manifest::Manifest,
    generation: i64,
) -> Result<bool> {
    store_manifest_inner(pool, id, manifest, None, Some(generation)).await
}

/// For a version whose files are all in `content_store` already (an
/// upload): it's ready to download at once.
pub async fn store_manifest_with_content(
    pool: &SqlitePool,
    id: &str,
    manifest: &manifest::Manifest,
    content_store: Option<&str>,
) -> Result<()> {
    store_manifest_inner(pool, id, manifest, content_store, None)
        .await
        .map(|_| ())
}

async fn store_manifest_inner(
    pool: &SqlitePool,
    id: &str,
    manifest: &manifest::Manifest,
    content_store: Option<&str>,
    generation: Option<i64>,
) -> Result<bool> {
    let json = serde_json::to_string(manifest)
        .map_err(|error| Error::Internal(format!("manifest serialization failed: {error}")))?;
    let version = get_version(pool, id).await?;

    let mut tx = pool.begin().await?;
    let stored = sqlx::query(
        "UPDATE game_versions SET manifest_status = 'ready', manifest_error = NULL,
             total_size = ?, content_store = ?, content_error = NULL, reindexing = 0,
             damaged = 0
         WHERE id = ? AND (? IS NULL OR index_generation = ?)",
    )
    .bind(i64::try_from(manifest.total_size).unwrap_or(i64::MAX))
    .bind(content_store)
    .bind(id)
    .bind(generation)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    if stored.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query(
        "INSERT OR REPLACE INTO version_manifests (version_id, build, json) VALUES (?, ?, ?)",
    )
    .bind(id)
    .bind(uuid::Uuid::new_v4().simple().to_string())
    .bind(json)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM version_blobs WHERE version_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if content_store.is_some() {
        insert_version_blobs(&mut tx, id, manifest).await?;
    }
    if version.promote_when_ready {
        make_current(&mut tx, &version).await?;
    } else {
        ensure_current(
            &mut tx,
            &version.game_id,
            &version.platform,
            &version.channel,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

async fn insert_version_blobs(
    conn: &mut SqliteConnection,
    version_id: &str,
    manifest: &manifest::Manifest,
) -> Result<()> {
    for (hash, _) in manifest.blobs() {
        sqlx::query("INSERT OR IGNORE INTO version_blobs (version_id, hash) VALUES (?, ?)")
            .bind(version_id)
            .bind(hash)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Switch a version over to its copy in `store`, but only if its manifest is
/// still the one that was copied (`build`): a re-index in the meantime wins.
pub async fn set_content_store(
    pool: &SqlitePool,
    version_id: &str,
    build: &str,
    store: &str,
    manifest: &manifest::Manifest,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let switched = sqlx::query(
        "UPDATE game_versions SET content_store = ?, content_error = NULL
         WHERE id = ? AND manifest_status = 'ready'
           AND EXISTS (SELECT 1 FROM version_manifests WHERE version_id = ? AND build = ?)",
    )
    .bind(store)
    .bind(version_id)
    .bind(version_id)
    .bind(build)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if switched {
        sqlx::query("DELETE FROM version_blobs WHERE version_id = ?")
            .bind(version_id)
            .execute(&mut *tx)
            .await?;
        insert_version_blobs(&mut tx, version_id, manifest).await?;
    }
    tx.commit().await?;
    Ok(switched)
}

pub async fn set_content_error(pool: &SqlitePool, version_id: &str, error: &str) -> Result<()> {
    sqlx::query("UPDATE game_versions SET content_error = ? WHERE id = ?")
        .bind(error)
        .bind(version_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The stored manifest of a ready version and its build id, bypassing the
/// cache (for background jobs).
pub async fn load_manifest_with_build(
    pool: &SqlitePool,
    version_id: &str,
) -> Result<(String, manifest::Manifest)> {
    let (build, json): (String, String) = sqlx::query_as(
        "SELECT m.build, m.json FROM version_manifests m JOIN game_versions v ON v.id = m.version_id
         WHERE m.version_id = ? AND v.manifest_status = 'ready'",
    )
    .bind(version_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    let manifest = tokio::task::spawn_blocking(move || serde_json::from_str(&json))
        .await
        .map_err(|error| Error::Internal(error.to_string()))?
        .map_err(|error| Error::Internal(format!("stored manifest is corrupt: {error}")))?;
    Ok((build, manifest))
}

/// Record that indexing `generation` failed (ignored if a newer re-index
/// was requested meanwhile).
pub async fn store_manifest_failure(
    pool: &SqlitePool,
    id: &str,
    message: &str,
    generation: i64,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let done = sqlx::query(
        "UPDATE game_versions SET manifest_status = 'failed', manifest_error = ?,
             total_size = NULL, reindexing = 0 WHERE id = ? AND index_generation = ?",
    )
    .bind(message)
    .bind(id)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(());
    }
    sqlx::query("DELETE FROM version_manifests WHERE version_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn pending_version_ids(pool: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM game_versions WHERE manifest_status = 'pending' OR reindexing = 1",
    )
    .fetch_all(pool)
    .await?)
}

/// Recently used parsed manifests. A version with tens of thousands of files
/// has a manifest of ~10 MB that takes ~60 ms to load and parse, and clients
/// make one request per chunk or pack, so re-parsing each time dominated.
/// Entries are keyed by `version_manifests.build`, which changes on every
/// re-index.
#[derive(Clone, Default)]
pub struct ManifestCache(Arc<Mutex<VecDeque<CachedManifest>>>);

/// `(build id, parsed manifest)`, most recently used first.
type CachedManifest = (String, Arc<manifest::Manifest>);

const MANIFEST_CACHE_ENTRIES: usize = 4;

impl ManifestCache {
    fn get(&self, build: &str) -> Option<Arc<manifest::Manifest>> {
        let mut entries = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let position = entries.iter().position(|(key, _)| key == build)?;
        let entry = entries.remove(position)?;
        let manifest = entry.1.clone();
        entries.push_front(entry);
        Some(manifest)
    }

    fn put(&self, build: String, manifest: Arc<manifest::Manifest>) {
        let mut entries = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        entries.retain(|(key, _)| *key != build);
        entries.push_front((build, manifest));
        entries.truncate(MANIFEST_CACHE_ENTRIES);
    }
}

/// Parsed manifest of a ready version.
pub async fn load_manifest(
    pool: &SqlitePool,
    cache: &ManifestCache,
    version_id: &str,
) -> Result<Arc<manifest::Manifest>> {
    const READY: &str = "FROM version_manifests m JOIN game_versions v ON v.id = m.version_id
         WHERE m.version_id = ? AND v.manifest_status = 'ready'";
    let build: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT m.build {READY}")))
        .bind(version_id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(manifest) = cache.get(&build) {
        return Ok(manifest);
    }

    // Read the build id again with the JSON, so the pair is consistent even
    // if the version was re-indexed in between.
    let (build, json): (String, String) =
        sqlx::query_as(AssertSqlSafe(format!("SELECT m.build, m.json {READY}")))
            .bind(version_id)
            .fetch_optional(pool)
            .await?
            .ok_or(Error::NotFound)?;
    let manifest = tokio::task::spawn_blocking(move || serde_json::from_str(&json))
        .await
        .map_err(|error| Error::Internal(error.to_string()))?
        .map(Arc::new)
        .map_err(|error| Error::Internal(format!("stored manifest is corrupt: {error}")))?;
    cache.put(build, Arc::clone(&manifest));
    Ok(manifest)
}

// ------------------------------------------------------------ playtime

/// How far a client's clock may run ahead of the server's.
const CLOCK_SKEW: time::Duration = time::Duration::minutes(5);
/// Offline clients can report sessions this old.
const MAX_SESSION_AGE: time::Duration = time::Duration::days(366);
const MAX_SESSION_SECONDS: i64 = 7 * 24 * 3600;

pub struct PlaySession<'a> {
    pub game_id: &'a str,
    pub started_at: OffsetDateTime,
    pub duration_seconds: i64,
    /// Random id chosen by the client; repeated reports with the same id
    /// are only counted once.
    pub client_session_id: Option<&'a str>,
}

pub async fn record_play_session(
    pool: &SqlitePool,
    user_id: &str,
    client_id: Option<&str>,
    session: PlaySession<'_>,
) -> Result<()> {
    if !(0..=MAX_SESSION_SECONDS).contains(&session.duration_seconds) {
        return Err(Error::bad_request(
            "duration_seconds must be between 0 and 7 days",
        ));
    }
    let now = now();
    let ended_at = session.started_at + time::Duration::seconds(session.duration_seconds);
    if ended_at > now + CLOCK_SKEW {
        return Err(Error::bad_request(
            "this session ends in the future; check the device's clock",
        ));
    }
    if session.started_at < now - MAX_SESSION_AGE {
        return Err(Error::bad_request(
            "sessions older than a year can't be reported",
        ));
    }
    if let Some(id) = session.client_session_id {
        let valid = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid {
            return Err(Error::bad_request(
                "session_id must be 1-64 letters, digits, '-' or '_'",
            ));
        }
    }

    let result = sqlx::query(
        "INSERT INTO play_sessions
             (id, user_id, game_id, client_id, started_at, duration_seconds, client_session_id)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(new_id("play"))
    .bind(user_id)
    .bind(session.game_id)
    .bind(client_id)
    .bind(
        session
            .started_at
            .replace_nanosecond(0)
            .unwrap_or(session.started_at),
    )
    .bind(session.duration_seconds)
    .bind(session.client_session_id)
    .execute(pool)
    .await;
    match result {
        Err(sqlx::Error::Database(db)) if db.is_foreign_key_violation() => Err(Error::NotFound),
        other => {
            other?;
            Ok(())
        }
    }
}

/// One user's playtime for one game.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Playtime {
    pub total_seconds: i64,
    pub sessions: i64,
    /// When the most recent session ended.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_played_at: Option<OffsetDateTime>,
}

/// Playtime per game for one user.
pub async fn playtime_by_game(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<HashMap<String, Playtime>> {
    let rows: Vec<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT game_id, SUM(duration_seconds), COUNT(*),
                MAX(unixepoch(started_at) + duration_seconds)
         FROM play_sessions WHERE user_id = ? GROUP BY game_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(game_id, total_seconds, sessions, last)| {
            let last_played_at = last.and_then(|ts| OffsetDateTime::from_unix_timestamp(ts).ok());
            (
                game_id,
                Playtime {
                    total_seconds,
                    sessions,
                    last_played_at,
                },
            )
        })
        .collect())
}

/// Everyone's playtime for a game, for the admin page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GamePlayStats {
    pub total_seconds: i64,
    pub players: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_played_at: Option<OffsetDateTime>,
}

pub async fn play_stats_by_game(pool: &SqlitePool) -> Result<HashMap<String, GamePlayStats>> {
    let rows: Vec<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT game_id, SUM(duration_seconds), COUNT(DISTINCT user_id),
                MAX(unixepoch(started_at) + duration_seconds)
         FROM play_sessions GROUP BY game_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(game_id, total_seconds, players, last)| {
            let last_played_at = last.and_then(|ts| OffsetDateTime::from_unix_timestamp(ts).ok());
            (
                game_id,
                GamePlayStats {
                    total_seconds,
                    players,
                    last_played_at,
                },
            )
        })
        .collect())
}

/// Per-user totals for one game, most played first, for the admin page.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct PlayerStats {
    pub username: String,
    pub display_name: String,
    pub total_seconds: i64,
    pub sessions: i64,
}

pub async fn players_of_game(pool: &SqlitePool, game_id: &str) -> Result<Vec<PlayerStats>> {
    Ok(sqlx::query_as(
        "SELECT u.username, u.display_name, SUM(p.duration_seconds) AS total_seconds,
                COUNT(*) AS sessions
         FROM play_sessions p JOIN users u ON u.id = p.user_id
         WHERE p.game_id = ?
         GROUP BY p.user_id ORDER BY total_seconds DESC",
    )
    .bind(game_id)
    .fetch_all(pool)
    .await?)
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
