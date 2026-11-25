//! Uploading game versions from an admin's desktop client.
//!
//! The client declares the files it will send. Their contents, concatenated
//! in that order, form one byte stream that is sent in fixed-size numbered
//! *parts*, each with its SHA-256. Parts can arrive in any order, in
//! parallel, and be retried; asking which parts the server has makes resuming
//! after a crash trivial. A version made of 60,000 small files is still only
//! `total size / part size` requests.
//!
//! Files are assembled in `<library>/.ferric-uploads/<id>/` (hidden, so scans
//! ignore it), then renamed into place, which is atomic on one filesystem.
//! After that the version is imported and indexed like any other: the server
//! builds its own manifest from what is on disk and trusts nothing the
//! client said about the contents.

pub mod api;

use std::collections::HashSet;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use time::{Duration, OffsetDateTime};

use crate::auth::User;
use crate::config::{Config, LibraryConfig};
use crate::error::{is_unique_violation, Error, Result};
use crate::library::{self, spec, Channel, NewVersion, Platform};
use crate::state::AppState;
use crate::util::{is_safe_component, new_id, now};

pub const DEFAULT_PART_SIZE: u64 = 16 * 1024 * 1024;
/// Hidden folder inside each library where uploads are assembled.
pub const STAGING_DIR: &str = ".ferric-uploads";
/// Uploads untouched for this long are deleted.
pub const EXPIRE_AFTER: Duration = Duration::days(7);
pub const MAX_FILES: usize = 1_000_000;
const MAX_PATH_BYTES: usize = 1024;
const MAX_NAME_CHARS: usize = 200;

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadFile {
    /// Relative, `/`-separated path inside the version folder.
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUpload {
    /// Add a version to this existing game...
    pub game_id: Option<String>,
    /// ...or create a new game.
    pub new_game: Option<NewGame>,
    pub version: NewUploadVersion,
    pub files: Vec<UploadFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewGame {
    /// Needed only when the server has more than one library.
    pub library_id: Option<String>,
    /// Folder name inside the library.
    pub folder: String,
    /// Defaults to the folder name; metadata lookups may refine it.
    pub title: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUploadVersion {
    /// Version folder name, e.g. "1.4.0.0-linux".
    pub name: String,
    pub platform: Platform,
    #[serde(default)]
    pub channel: Channel,
    pub launch: String,
    pub setup: Option<String>,
    /// Become the current version once indexed (default true).
    pub make_current: Option<bool>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Upload {
    pub id: String,
    pub user_id: String,
    pub library_id: String,
    pub game_id: Option<String>,
    pub game_folder: String,
    pub game_title: Option<String>,
    pub version_name: String,
    pub platform: String,
    pub channel: String,
    pub launch_command: String,
    pub setup_command: Option<String>,
    pub make_current: bool,
    pub total_size: i64,
    pub part_size: i64,
    pub file_count: i64,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

const UPLOAD_COLUMNS: &str = "id, user_id, library_id, game_id, game_folder, game_title, \
     version_name, platform, channel, launch_command, setup_command, make_current, \
     total_size, part_size, file_count, created_at, updated_at";

impl Upload {
    pub fn total_size(&self) -> u64 {
        self.total_size.max(0) as u64
    }

    pub fn part_size(&self) -> u64 {
        self.part_size.max(1) as u64
    }

    pub fn part_count(&self) -> u64 {
        self.total_size().div_ceil(self.part_size())
    }

    /// Byte range `(start, len)` of a part in the upload stream.
    pub fn part_range(&self, part: u64) -> Option<(u64, u64)> {
        if part >= self.part_count() {
            return None;
        }
        let start = part * self.part_size();
        Some((start, self.part_size().min(self.total_size() - start)))
    }

    pub fn expires_at(&self) -> OffsetDateTime {
        self.updated_at + EXPIRE_AFTER
    }
}

/// An upload with progress, for the admin page.
#[derive(Debug, Serialize, FromRow)]
pub struct UploadListItem {
    pub id: String,
    pub username: Option<String>,
    pub game_folder: String,
    pub game_title: Option<String>,
    pub existing_title: Option<String>,
    pub version_name: String,
    pub total_size: i64,
    pub part_size: i64,
    pub received_parts: i64,
    pub percent: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

// ------------------------------------------------------------- creating

fn staging_root(library: &LibraryConfig) -> PathBuf {
    library.path.join(STAGING_DIR)
}

fn staging_dir(config: &Config, upload: &Upload) -> Result<PathBuf> {
    let library = config.library(&upload.library_id).ok_or_else(|| {
        Error::Conflict(format!(
            "library {:?} is no longer configured",
            upload.library_id
        ))
    })?;
    Ok(staging_root(library).join(&upload.id))
}

/// A folder name we'll create: safe, visible (scans skip dot-folders) and
/// of reasonable length.
fn check_folder_name(name: &str, what: &str) -> Result<()> {
    if !is_safe_component(name)
        || name.starts_with('.')
        || name.trim() != name
        || name.chars().count() > MAX_NAME_CHARS
    {
        return Err(Error::bad_request(format!(
            "{what} must be a plain folder name (no slashes, not starting with '.', \
             at most {MAX_NAME_CHARS} characters)"
        )));
    }
    Ok(())
}

/// Validate the declared files; returns the total size.
fn check_files(files: &[UploadFile]) -> Result<u64> {
    if files.is_empty() {
        return Err(Error::bad_request("an upload needs at least one file"));
    }
    if files.len() > MAX_FILES {
        return Err(Error::bad_request(format!(
            "an upload can have at most {MAX_FILES} files"
        )));
    }
    let mut paths = HashSet::with_capacity(files.len());
    let mut total = 0u64;
    for file in files {
        let path = file.path.as_str();
        if path.len() > MAX_PATH_BYTES || !path.split('/').all(is_safe_component) {
            return Err(Error::bad_request(format!("invalid file path: {path:?}")));
        }
        if path == spec::VERSION_FILE {
            return Err(Error::bad_request(format!(
                "{} is written by the server; don't upload it",
                spec::VERSION_FILE
            )));
        }
        if !paths.insert(path) {
            return Err(Error::bad_request(format!("duplicate file path: {path:?}")));
        }
        total = total
            .checked_add(file.size)
            .ok_or_else(|| Error::bad_request("total size is too large"))?;
    }
    // A path can't be both a file and a folder ("a" and "a/b").
    for path in &paths {
        let mut prefix = *path;
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if paths.contains(parent) {
                return Err(Error::bad_request(format!(
                    "{parent:?} is listed as a file but also contains {path:?}"
                )));
            }
            prefix = parent;
        }
    }
    Ok(total)
}

/// Start an upload: validate everything, record it, and lay out empty
/// (sparse) files of the right sizes in the staging folder.
pub async fn create(
    state: &AppState,
    user: &User,
    client_id: &str,
    request: NewUpload,
) -> Result<Upload> {
    let (pool, config) = (&state.pool, &*state.config);
    let version = &request.version;
    check_folder_name(&version.name, "the version name")?;
    let launch_command = library::validate_command(&version.launch)?;
    let setup_command = match version.setup.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(setup) => Some(library::validate_command(setup)?),
    };
    let total_size = check_files(&request.files)?;

    let (library, game_id, folder, title) = match (&request.game_id, &request.new_game) {
        (Some(game_id), None) => {
            let game = library::get_game(pool, game_id).await?;
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM game_versions WHERE game_id = ? AND name = ?)",
            )
            .bind(&game.id)
            .bind(&version.name)
            .fetch_one(pool)
            .await?;
            if taken {
                return Err(Error::Conflict(format!(
                    "{} already has a version named {:?}",
                    game.title, version.name
                )));
            }
            let library = config.library(&game.library_id).ok_or_else(|| {
                Error::Conflict(format!(
                    "library {:?} is no longer configured",
                    game.library_id
                ))
            })?;
            (library, Some(game.id), game.folder, None)
        }
        (None, Some(new_game)) => {
            check_folder_name(&new_game.folder, "the game folder")?;
            let library = match new_game.library_id.as_deref() {
                Some(id) => config
                    .library(id)
                    .ok_or_else(|| Error::bad_request(format!("unknown library {id:?}")))?,
                None => match config.libraries.as_slice() {
                    [only] => only,
                    [] => return Err(Error::Conflict("no libraries are configured".into())),
                    _ => {
                        return Err(Error::bad_request(
                            "this server has several libraries; set new_game.library_id",
                        ))
                    }
                },
            };
            let imported: Option<String> =
                sqlx::query_scalar("SELECT id FROM games WHERE library_id = ? AND folder = ?")
                    .bind(&library.id)
                    .bind(&new_game.folder)
                    .fetch_optional(pool)
                    .await?;
            if let Some(id) = imported {
                return Err(Error::Conflict(format!(
                    "that folder is already imported as game {id}; upload with game_id instead"
                )));
            }
            let title = new_game
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_string);
            if title
                .as_ref()
                .is_some_and(|t| t.chars().count() > MAX_NAME_CHARS)
            {
                return Err(Error::bad_request("title must be 1-200 characters"));
            }
            (library, None, new_game.folder.clone(), title)
        }
        _ => {
            return Err(Error::bad_request(
                "set exactly one of game_id (existing game) or new_game",
            ))
        }
    };

    let target = library.path.join(&folder).join(&version.name);
    if tokio::fs::symlink_metadata(&target).await.is_ok() {
        return Err(Error::Conflict(format!(
            "{folder}/{} already exists in the library",
            version.name
        )));
    }

    let files_json = serde_json::to_string(&request.files)
        .map_err(|error| Error::Internal(error.to_string()))?;
    let timestamp = now();
    let upload = sqlx::query_as::<_, Upload>(&format!(
        "INSERT INTO uploads (id, user_id, client_id, library_id, game_id, game_folder,
             game_title, version_name, platform, channel, launch_command, setup_command,
             make_current, total_size, part_size, file_count, created_at, updated_at, files_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         RETURNING {UPLOAD_COLUMNS}"
    ))
    .bind(new_id("upl"))
    .bind(&user.id)
    .bind(client_id)
    .bind(&library.id)
    .bind(&game_id)
    .bind(&folder)
    .bind(&title)
    .bind(&version.name)
    .bind(version.platform.as_str())
    .bind(version.channel.as_str())
    .bind(&launch_command)
    .bind(&setup_command)
    .bind(version.make_current.unwrap_or(true))
    .bind(i64::try_from(total_size).map_err(|_| Error::bad_request("upload is too large"))?)
    .bind(config.upload_part_size as i64)
    .bind(request.files.len() as i64)
    .bind(timestamp)
    .bind(timestamp)
    .bind(files_json)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            Error::Conflict(format!(
                "an upload of {folder}/{} is already in progress; resume or cancel it",
                version.name
            ))
        } else {
            error.into()
        }
    })?;

    let dir = staging_dir(config, &upload)?;
    let files = request.files;
    let layout = tokio::task::spawn_blocking(move || lay_out(&dir, &files)).await;
    let failure = match layout {
        Ok(Ok(())) => return Ok(upload),
        Ok(Err(error)) => Error::Conflict(format!(
            "can't write to the library folder {}: {error}",
            library.path.display()
        )),
        Err(error) => Error::Internal(error.to_string()),
    };
    delete_upload(state, &upload).await?;
    Err(failure)
}

/// Create every file at its final size (sparse) with its execute bit.
fn lay_out(dir: &Path, files: &[UploadFile]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for file in files {
        let path = file_path(dir, &file.path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let handle = std::fs::File::create(&path)?;
        handle.set_len(file.size)?;
        #[cfg(unix)]
        if file.executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

fn file_path(dir: &Path, relative: &str) -> std::io::Result<PathBuf> {
    library::manifest::resolve(dir, relative)
        .ok_or_else(|| std::io::Error::other(format!("unsafe path {relative:?}")))
}

// -------------------------------------------------------------- reading

pub async fn get(pool: &SqlitePool, id: &str) -> Result<Upload> {
    sqlx::query_as(&format!(
        "SELECT {UPLOAD_COLUMNS} FROM uploads WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn received_parts(pool: &SqlitePool, id: &str) -> Result<Vec<u64>> {
    let parts: Vec<i64> =
        sqlx::query_scalar("SELECT part FROM upload_parts WHERE upload_id = ? ORDER BY part")
            .bind(id)
            .fetch_all(pool)
            .await?;
    Ok(parts.into_iter().map(|part| part as u64).collect())
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<UploadListItem>> {
    Ok(sqlx::query_as(
        "SELECT *, CASE WHEN total_size = 0 THEN 100
                        ELSE received_parts * 100 / ((total_size + part_size - 1) / part_size)
                   END AS percent
         FROM (SELECT u.id, us.username, u.game_folder, u.game_title, g.title AS existing_title,
                      u.version_name, u.total_size, u.part_size, u.updated_at, u.created_at,
                      (SELECT COUNT(*) FROM upload_parts p WHERE p.upload_id = u.id)
                          AS received_parts
               FROM uploads u
               LEFT JOIN users us ON us.id = u.user_id
               LEFT JOIN games g ON g.id = u.game_id)
         ORDER BY created_at",
    )
    .fetch_all(pool)
    .await?)
}

async fn files(pool: &SqlitePool, id: &str) -> Result<Vec<UploadFile>> {
    let json: String = sqlx::query_scalar("SELECT files_json FROM uploads WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    tokio::task::spawn_blocking(move || serde_json::from_str(&json))
        .await
        .map_err(|error| Error::Internal(error.to_string()))?
        .map_err(|error| Error::Internal(format!("stored upload file list is corrupt: {error}")))
}

// -------------------------------------------------------------- writing

/// Where the bytes `[start, start + len)` of the upload stream go:
/// `(file index, offset in file, offset in part, length)`.
fn segments(files: &[UploadFile], start: u64, len: u64) -> Vec<(usize, u64, u64, u64)> {
    let end = start + len;
    let mut segments = Vec::new();
    let mut file_start = 0u64;
    for (index, file) in files.iter().enumerate() {
        let file_end = file_start + file.size;
        if file_end > start && file_start < end && file.size > 0 {
            let from = start.max(file_start);
            let to = end.min(file_end);
            segments.push((index, from - file_start, from - start, to - from));
        }
        if file_end >= end {
            break;
        }
        file_start = file_end;
    }
    segments
}

/// Verify and store one part. Nothing touches the disk unless the bytes
/// match the hash the client sent.
pub async fn write_part(
    state: &AppState,
    upload: &Upload,
    part: u64,
    bytes: Vec<u8>,
    sha256: &str,
) -> Result<()> {
    let (start, len) = upload.part_range(part).ok_or(Error::NotFound)?;
    if bytes.len() as u64 != len {
        return Err(Error::bad_request(format!(
            "part {part} must be exactly {len} bytes, got {}",
            bytes.len()
        )));
    }
    let (actual, bytes) =
        tokio::task::spawn_blocking(move || (hex::encode(Sha256::digest(&bytes)), bytes))
            .await
            .map_err(|error| Error::Internal(error.to_string()))?;
    if !actual.eq_ignore_ascii_case(sha256.trim()) {
        return Err(Error::bad_request(format!(
            "part {part} doesn't match its SHA-256; send it again"
        )));
    }

    let files = files(&state.pool, &upload.id).await?;
    let dir = staging_dir(&state.config, upload)?;
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        for (index, file_offset, part_offset, length) in segments(&files, start, len) {
            let path = file_path(&dir, &files[index].path)?;
            let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
            file.seek(SeekFrom::Start(file_offset))?;
            let from = part_offset as usize;
            file.write_all(&bytes[from..from + length as usize])?;
            // Durable before it's recorded as received.
            file.sync_data()?;
        }
        Ok(())
    })
    .await
    .map_err(|error| Error::Internal(error.to_string()))?
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            Error::Conflict("this upload was finished or cancelled".into())
        }
        _ => error.into(),
    })?;

    sqlx::query("INSERT OR IGNORE INTO upload_parts (upload_id, part) VALUES (?, ?)")
        .bind(&upload.id)
        .bind(part as i64)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE uploads SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(&upload.id)
        .execute(&state.pool)
        .await?;
    Ok(())
}

// ------------------------------------------------------------ finishing

/// `ferric.version.toml`, written next to the uploaded files so the folder
/// describes itself (a rescan after a database loss re-imports it).
#[derive(Serialize)]
struct VersionFile<'a> {
    platform: &'a str,
    launch: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<&'a str>,
    channel: &'a str,
    current: bool,
}

#[derive(Serialize)]
struct GameFile<'a> {
    title: &'a str,
}

pub struct Finished {
    pub game_id: String,
    pub version_id: String,
}

/// Move a complete upload into the library and import it.
pub async fn finish(state: &AppState, upload: &Upload) -> Result<Finished> {
    let (pool, config) = (&state.pool, &*state.config);
    // Keep the scheduled scan from importing the folder under our feet.
    let _scan = state.scan_lock.lock().await;

    let received: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM upload_parts WHERE upload_id = ?")
        .bind(&upload.id)
        .fetch_one(pool)
        .await?;
    let missing = upload.part_count().saturating_sub(received as u64);
    if missing > 0 {
        return Err(Error::Conflict(format!(
            "{missing} of {} parts haven't been uploaded yet",
            upload.part_count()
        )));
    }

    let library = config.library(&upload.library_id).ok_or_else(|| {
        Error::Conflict(format!(
            "library {:?} is no longer configured",
            upload.library_id
        ))
    })?;
    let staging = staging_dir(config, upload)?;
    let game_dir = library.path.join(&upload.game_folder);
    let target = game_dir.join(&upload.version_name);

    match tokio::fs::symlink_metadata(&game_dir).await {
        Ok(metadata) if !metadata.is_dir() => {
            return Err(Error::Conflict(format!(
                "{} exists in the library but isn't a folder",
                upload.game_folder
            )))
        }
        Ok(_) => {}
        Err(_) => tokio::fs::create_dir(&game_dir).await?,
    }
    if tokio::fs::symlink_metadata(&target).await.is_ok() {
        return Err(Error::Conflict(format!(
            "{}/{} already exists in the library",
            upload.game_folder, upload.version_name
        )));
    }

    let version_file = toml::to_string(&VersionFile {
        platform: &upload.platform,
        launch: &upload.launch_command,
        setup: upload.setup_command.as_deref(),
        channel: &upload.channel,
        current: upload.make_current,
    })
    .map_err(|error| Error::Internal(error.to_string()))?;
    tokio::fs::write(staging.join(spec::VERSION_FILE), version_file).await?;
    if upload.game_id.is_none() {
        let game_file = game_dir.join(spec::GAME_FILE);
        if let (Some(title), false) = (
            upload.game_title.as_deref(),
            tokio::fs::try_exists(&game_file).await?,
        ) {
            let text = toml::to_string(&GameFile { title })
                .map_err(|error| Error::Internal(error.to_string()))?;
            tokio::fs::write(game_file, text).await?;
        }
    }

    tokio::fs::rename(&staging, &target)
        .await
        .map_err(|error| {
            Error::Conflict(format!(
                "couldn't move the upload into {}: {error}",
                target.display()
            ))
        })?;
    // The files are in the library now; the upload record is done with.
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(&upload.id)
        .execute(pool)
        .await?;

    let game = match &upload.game_id {
        Some(id) => library::get_game(pool, id).await?,
        None => {
            let game = library::import_game(
                pool,
                config,
                &upload.library_id,
                &upload.game_folder,
                upload.game_title.as_deref(),
            )
            .await?;
            state.metadata.request(pool, &game.id, false).await?;
            game
        }
    };
    let platform = Platform::parse(&upload.platform)
        .ok_or_else(|| Error::Internal("invalid platform stored for upload".into()))?;
    let channel = Channel::ALL
        .into_iter()
        .find(|channel| channel.as_str() == upload.channel)
        .unwrap_or_default();
    let version = library::import_version(
        pool,
        config,
        &game,
        NewVersion {
            name: &upload.version_name,
            platform,
            channel,
            launch_command: &upload.launch_command,
            setup_command: upload.setup_command.as_deref(),
            make_current: upload.make_current,
        },
    )
    .await?;
    state.manifests.enqueue(&version.id);
    Ok(Finished {
        game_id: game.id,
        version_id: version.id,
    })
}

// ---------------------------------------------------------- cleaning up

/// Forget an upload and delete its staging folder.
pub async fn delete_upload(state: &AppState, upload: &Upload) -> Result<()> {
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(&upload.id)
        .execute(&state.pool)
        .await?;
    if let Ok(dir) = staging_dir(&state.config, upload) {
        remove_dir(&dir).await?;
    }
    Ok(())
}

async fn remove_dir(dir: &Path) -> Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Delete uploads idle for longer than [`EXPIRE_AFTER`], and staging
/// folders that no upload owns (left over from a crash or a deleted game).
pub async fn expire(pool: &SqlitePool, config: &Config) -> Result<()> {
    let cutoff = now() - EXPIRE_AFTER;
    let expired: Vec<Upload> = sqlx::query_as(&format!(
        "DELETE FROM uploads WHERE updated_at < ? RETURNING {UPLOAD_COLUMNS}"
    ))
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    for upload in &expired {
        tracing::info!(upload = %upload.id, folder = %upload.game_folder, "expired idle upload");
    }

    let live: HashSet<String> = sqlx::query_scalar("SELECT id FROM uploads")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    for library in &config.libraries {
        let root = staging_root(library);
        let Ok(mut entries) = tokio::fs::read_dir(&root).await else {
            continue;
        };
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !live.contains(&name) {
                remove_dir(&entry.path()).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> UploadFile {
        UploadFile {
            path: path.into(),
            size,
            executable: false,
        }
    }

    #[test]
    fn segments_span_files() {
        let files = [file("a", 3), file("empty", 0), file("b", 5), file("c", 2)];
        // Stream: aaa bbbbb cc (10 bytes)
        assert_eq!(segments(&files, 0, 4), vec![(0, 0, 0, 3), (2, 0, 3, 1)]);
        assert_eq!(segments(&files, 4, 4), vec![(2, 1, 0, 4)]);
        assert_eq!(segments(&files, 8, 2), vec![(3, 0, 0, 2)]);
        assert_eq!(
            segments(&files, 0, 10),
            vec![(0, 0, 0, 3), (2, 0, 3, 5), (3, 0, 8, 2)]
        );
    }

    #[test]
    fn rejects_bad_file_lists() {
        assert!(check_files(&[]).is_err());
        for bad in ["../x", "/abs", "a//b", "a/./b", ""] {
            assert!(check_files(&[file(bad, 1)]).is_err(), "{bad}");
        }
        assert!(check_files(&[file("a", 1), file("a", 2)]).is_err());
        assert!(check_files(&[file("a", 1), file("a/b", 2)]).is_err());
        assert!(check_files(&[file(spec::VERSION_FILE, 1)]).is_err());
        assert!(check_files(&[file("a", u64::MAX), file("b", 1)]).is_err());
        assert_eq!(
            check_files(&[file("bin/game", 4), file("data/x", 6)]).unwrap(),
            10
        );
    }

    #[test]
    fn folder_names() {
        assert!(check_folder_name("Celeste 1.4", "x").is_ok());
        for bad in [".hidden", "a/b", "..", "", " padded "] {
            assert!(check_folder_name(bad, "x").is_err(), "{bad:?}");
        }
    }
}
