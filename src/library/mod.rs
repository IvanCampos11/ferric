//! Games and their versions, backed by folders in configured libraries.
//!
//! On-disk layout: `<library path>/<game folder>/<version folder>/...files`.
//! Games and versions are imported explicitly by an admin; Ferric never
//! writes to library folders.

pub mod manifest;
pub mod routes;
pub mod scan;
pub mod worker;

use std::collections::HashMap;
use std::path::PathBuf;

use rocket::FromFormField;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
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
}

impl Platform {
    pub const ALL: [Platform; 3] = [Platform::Windows, Platform::Linux, Platform::Macos];

    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
            Platform::Macos => "macos",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|platform| platform.as_str().eq_ignore_ascii_case(value.trim()))
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Game {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub library_id: String,
    pub folder: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub archived_at: Option<OffsetDateTime>,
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
    pub launch_command: String,
    pub setup_command: Option<String>,
    pub manifest_status: String,
    pub manifest_error: Option<String>,
    pub total_size: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl Version {
    pub fn is_ready(&self) -> bool {
        self.manifest_status == "ready"
    }
}

const GAME_COLUMNS: &str =
    "id, slug, title, description, library_id, folder, created_at, updated_at, archived_at";
const VERSION_COLUMNS: &str = "id, game_id, name, platform, launch_command, setup_command, \
     manifest_status, manifest_error, total_size, created_at";

// ---------------------------------------------------------------- paths

pub fn game_dir(config: &Config, game: &Game) -> Result<PathBuf> {
    let library = config.library(&game.library_id).ok_or_else(|| {
        Error::Conflict(format!(
            "library {:?} is no longer configured",
            game.library_id
        ))
    })?;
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

// ---------------------------------------------------------------- games

pub async fn list_games(pool: &SqlitePool, include_archived: bool) -> Result<Vec<GameListItem>> {
    let columns = GAME_COLUMNS
        .split(", ")
        .map(|column| format!("g.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(sqlx::query_as(&format!(
        "SELECT {columns},
            (SELECT GROUP_CONCAT(DISTINCT v.platform) FROM game_versions v
             WHERE v.game_id = g.id AND v.manifest_status = 'ready') AS platforms
         FROM games g
         WHERE ? OR g.archived_at IS NULL
         ORDER BY g.title COLLATE NOCASE"
    ))
    .bind(include_archived)
    .fetch_all(pool)
    .await?)
}

pub async fn get_game(pool: &SqlitePool, id: &str) -> Result<Game> {
    sqlx::query_as(&format!("SELECT {GAME_COLUMNS} FROM games WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn get_game_by_slug(pool: &SqlitePool, slug: &str) -> Result<Game> {
    sqlx::query_as(&format!("SELECT {GAME_COLUMNS} FROM games WHERE slug = ?"))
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

fn clean_description(description: Option<&str>) -> Result<Option<String>> {
    let description = description.map(str::trim).filter(|text| !text.is_empty());
    if description.is_some_and(|text| text.chars().count() > 20_000) {
        return Err(Error::bad_request("description is too long"));
    }
    Ok(description.map(str::to_string))
}

/// Import a game folder from a library.
pub async fn import_game(
    pool: &SqlitePool,
    config: &Config,
    library_id: &str,
    folder: &str,
    title: &str,
) -> Result<Game> {
    let library = config
        .library(library_id)
        .ok_or_else(|| Error::bad_request("unknown library"))?;
    if !is_safe_component(folder) || !scan::is_real_dir(&library.path.join(folder)).await {
        return Err(Error::bad_request(
            "that folder does not exist in the library",
        ));
    }
    let title = clean_title(if title.trim().is_empty() {
        folder
    } else {
        title
    })?;
    let base_slug = slugify(&title)
        .or_else(|| slugify(folder))
        .unwrap_or_else(|| "game".into());

    // Try the clean slug first, then one with a random suffix.
    for slug in [base_slug.clone(), format!("{base_slug}-{}", short_suffix())] {
        let timestamp = now();
        let result = sqlx::query_as::<_, Game>(&format!(
            "INSERT INTO games (id, slug, title, library_id, folder, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING {GAME_COLUMNS}"
        ))
        .bind(new_id("game"))
        .bind(&slug)
        .bind(&title)
        .bind(library_id)
        .bind(folder)
        .bind(timestamp)
        .bind(timestamp)
        .fetch_one(pool)
        .await;

        match result {
            Ok(game) => return Ok(game),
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

pub async fn update_game(
    pool: &SqlitePool,
    id: &str,
    title: &str,
    slug: &str,
    description: Option<&str>,
) -> Result<()> {
    let title = clean_title(title)?;
    let slug =
        slugify(slug).ok_or_else(|| Error::bad_request("slug must contain letters or digits"))?;
    let description = clean_description(description)?;

    let result = sqlx::query(
        "UPDATE games SET title = ?, slug = ?, description = ?, updated_at = ? WHERE id = ?",
    )
    .bind(title)
    .bind(slug)
    .bind(description)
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
    Ok(sqlx::query_as(&format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE game_id = ? ORDER BY created_at DESC, name DESC"
    ))
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}

pub async fn get_version(pool: &SqlitePool, id: &str) -> Result<Version> {
    sqlx::query_as(&format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE id = ?"
    ))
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
    let program = command.split_whitespace().next().unwrap_or_default();
    let absolute = program.starts_with(['/', '\\']) || program.chars().nth(1) == Some(':');
    let climbs = program.split(['/', '\\']).any(|part| part == "..");
    if absolute || climbs {
        return Err(Error::bad_request(
            "the program must be a path inside the version folder",
        ));
    }
    Ok(command.to_string())
}

pub struct NewVersion<'a> {
    pub name: &'a str,
    pub platform: Platform,
    pub launch_command: &'a str,
    pub setup_command: Option<&'a str>,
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
    let launch_command = validate_command(input.launch_command)?;
    let setup_command = input
        .setup_command
        .filter(|command| !command.trim().is_empty())
        .map(validate_command)
        .transpose()?;

    let result = sqlx::query_as::<_, Version>(&format!(
        "INSERT INTO game_versions (id, game_id, name, platform, launch_command, setup_command, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING {VERSION_COLUMNS}"
    ))
    .bind(new_id("ver"))
    .bind(&game.id)
    .bind(input.name)
    .bind(input.platform.as_str())
    .bind(launch_command)
    .bind(setup_command)
    .bind(now())
    .fetch_one(pool)
    .await;

    match result {
        Err(error) if is_unique_violation(&error) => {
            Err(Error::Conflict("that version is already imported".into()))
        }
        other => Ok(other?),
    }
}

pub async fn delete_version(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM game_versions WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn mark_manifest_pending(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET manifest_status = 'pending', manifest_error = NULL WHERE id = ?",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn store_manifest(
    pool: &SqlitePool,
    id: &str,
    manifest: &manifest::Manifest,
) -> Result<()> {
    let json = serde_json::to_string(manifest)
        .map_err(|error| Error::Internal(format!("manifest serialization failed: {error}")))?;
    sqlx::query(
        "UPDATE game_versions SET manifest_status = 'ready', manifest_error = NULL,
             manifest_json = ?, total_size = ? WHERE id = ?",
    )
    .bind(json)
    .bind(i64::try_from(manifest.total_size).unwrap_or(i64::MAX))
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn store_manifest_failure(pool: &SqlitePool, id: &str, message: &str) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET manifest_status = 'failed', manifest_error = ?,
             manifest_json = NULL, total_size = NULL WHERE id = ?",
    )
    .bind(message)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pending_version_ids(pool: &SqlitePool) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM game_versions WHERE manifest_status = 'pending'")
            .fetch_all(pool)
            .await?,
    )
}

/// Parsed manifest of a ready version.
pub async fn load_manifest(pool: &SqlitePool, version_id: &str) -> Result<manifest::Manifest> {
    let json: Option<String> = sqlx::query_scalar(
        "SELECT manifest_json FROM game_versions WHERE id = ? AND manifest_status = 'ready'",
    )
    .bind(version_id)
    .fetch_optional(pool)
    .await?
    .flatten();
    let json = json.ok_or(Error::NotFound)?;
    serde_json::from_str(&json)
        .map_err(|error| Error::Internal(format!("stored manifest is corrupt: {error}")))
}

// ------------------------------------------------------------ playtime

pub async fn record_play_session(
    pool: &SqlitePool,
    user_id: &str,
    client_id: Option<&str>,
    game_id: &str,
    started_at: OffsetDateTime,
    duration_seconds: i64,
) -> Result<()> {
    if !(0..=7 * 24 * 3600).contains(&duration_seconds) {
        return Err(Error::bad_request("duration_seconds is out of range"));
    }
    let result = sqlx::query(
        "INSERT INTO play_sessions (id, user_id, game_id, client_id, started_at, duration_seconds)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(new_id("play"))
    .bind(user_id)
    .bind(game_id)
    .bind(client_id)
    .bind(started_at.replace_nanosecond(0).unwrap_or(started_at))
    .bind(duration_seconds)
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

/// Total seconds played per game for one user.
pub async fn playtime_by_game(pool: &SqlitePool, user_id: &str) -> Result<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT game_id, SUM(duration_seconds) FROM play_sessions WHERE user_id = ? GROUP BY game_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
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
    }
}
