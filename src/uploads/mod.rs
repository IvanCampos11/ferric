//! Uploading game versions from an admin's desktop client.
//!
//! The client describes the version as a manifest: the same format clients
//! download, built the same way the server indexes folders
//! (`library::manifest::generate`). The server answers with the chunks and
//! packs its target store doesn't have yet (from any version of any game),
//! so uploading a patched game only sends what changed. Every blob is
//! checked against its SHA-256, and every file inside a pack against its
//! own, before it's stored. Finishing records the version, ready to
//! download at once: nothing is re-read or re-hashed.
//!
//! Uploads go to the library's store: its `storage`, or for a library
//! without one, a hidden store inside the library folder.

pub mod api;

use sqlx::AssertSqlSafe;
use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use time::{Duration, OffsetDateTime};
use tokio::sync::Semaphore;

use crate::auth::User;
use crate::config::Config;
use crate::error::{is_unique_violation, Error, Result};
use crate::library::content::{self, blob_key, is_hash};
use crate::library::manifest::{Layout, Manifest, FORMAT_VERSION};
use crate::library::{self, Channel, NewVersion, Platform};
use crate::state::AppState;
use crate::util::{is_safe_component, new_id, now};

/// Uploads untouched for this long are deleted.
pub const EXPIRE_AFTER: Duration = Duration::days(7);
pub const MAX_FILES: usize = 1_000_000;
const MAX_PATH_BYTES: usize = 1024;
const MAX_NAME_CHARS: usize = 200;
/// Blobs being checked and stored at once (each is up to a chunk, 64 MiB).
static BLOB_SLOTS: Semaphore = Semaphore::const_new(4);

// ------------------------------------------------------------------ types

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUpload {
    /// Add a version to this existing game...
    pub game_id: Option<String>,
    /// ...or create a new game.
    pub new_game: Option<NewGame>,
    pub version: NewUploadVersion,
    pub manifest: Manifest,
    /// Console title ID / game ID for the game (emulator save locations).
    #[serde(default)]
    pub title_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewGame {
    /// Needed only when the server has more than one library.
    pub library_id: Option<String>,
    /// The game's name inside the library (like a folder name).
    pub folder: String,
    /// Defaults to `folder`; metadata lookups may refine it.
    pub title: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUploadVersion {
    /// Version name, e.g. "1.4.0.0-linux".
    pub name: String,
    pub platform: Platform,
    #[serde(default)]
    pub channel: Channel,
    pub launch: String,
    pub setup: Option<String>,
    /// Become the current version once finished (default true).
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
    pub title_id: Option<String>,
    pub version_name: String,
    pub platform: String,
    pub channel: String,
    pub launch_command: String,
    pub setup_command: Option<String>,
    pub make_current: bool,
    pub store: String,
    pub total_size: i64,
    pub file_count: i64,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

const UPLOAD_COLUMNS: &str =
    "id, user_id, library_id, game_id, game_folder, game_title, title_id, \
     version_name, platform, channel, launch_command, setup_command, make_current, store, \
     total_size, file_count, created_at, updated_at";

impl Upload {
    pub fn expires_at(&self) -> OffsetDateTime {
        self.updated_at + EXPIRE_AFTER
    }
}

/// A blob the upload still needs.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct MissingBlob {
    pub hash: String,
    pub size: i64,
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
    /// Bytes the store still needs (often far less than the total).
    pub missing_bytes: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

// ------------------------------------------------------------- checking

/// A name we'll show and use like a folder name: safe, visible (scans skip
/// dot-folders) and of reasonable length.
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

/// Check that a manifest describes files consistently, so every byte a
/// client downloads can be verified. Returns it with `format` and
/// `total_size` filled in.
pub fn check_manifest(mut manifest: Manifest, layout: Layout) -> Result<Manifest> {
    let bad = |message: String| Err(Error::bad_request(format!("invalid manifest: {message}")));
    if manifest.chunk_size != layout.chunk_size {
        return bad(format!(
            "chunk_size must be {} (see /uploads/targets)",
            layout.chunk_size
        ));
    }
    let files = &manifest.files;
    if files.is_empty() {
        return bad("an upload needs at least one file".into());
    }
    if files.len() > MAX_FILES {
        return bad(format!("at most {MAX_FILES} files"));
    }

    let mut paths = HashSet::with_capacity(files.len());
    let mut total = 0u64;
    for file in files {
        let path = file.path.as_str();
        if path.len() > MAX_PATH_BYTES || !path.split('/').all(is_safe_component) {
            return bad(format!("invalid file path {path:?}"));
        }
        if !paths.insert(path) {
            return bad(format!("duplicate file path {path:?}"));
        }
        total = match total.checked_add(file.size) {
            Some(total) => total,
            None => return bad("total size is too large".into()),
        };
        match &file.pack {
            Some(packed) => {
                if file.size == 0 || !file.chunks.is_empty() {
                    return bad(format!(
                        "{path}: packed files are non-empty and have no chunks"
                    ));
                }
                if packed.index >= manifest.packs.len() || !is_hash(&packed.sha256) {
                    return bad(format!("{path}: invalid pack reference"));
                }
            }
            None => {
                let expected = file.size.div_ceil(manifest.chunk_size);
                if file.chunks.len() as u64 != expected {
                    return bad(format!("{path}: needs {expected} chunk hash(es)"));
                }
                if let Some(hash) = file.chunks.iter().find(|hash| !is_hash(hash)) {
                    return bad(format!("{path}: invalid chunk hash {hash:?}"));
                }
            }
        }
    }
    // A path can't be both a file and a folder ("a" and "a/b").
    for path in &paths {
        let mut prefix = *path;
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if paths.contains(parent) {
                return bad(format!("{parent:?} is a file but also contains {path:?}"));
            }
            prefix = parent;
        }
    }

    let mut in_pack = vec![false; files.len()];
    for (index, pack) in manifest.packs.iter().enumerate() {
        if !is_hash(&pack.sha256) || pack.files.is_empty() {
            return bad(format!("pack {index}: invalid"));
        }
        if pack.size > layout.pack_size.max(1) {
            return bad(format!(
                "pack {index}: packs can be at most {} bytes",
                layout.pack_size
            ));
        }
        let mut offset = 0u64;
        for &member in &pack.files {
            let Some(file) = files.get(member) else {
                return bad(format!("pack {index}: lists a missing file"));
            };
            let placed = file
                .pack
                .as_ref()
                .is_some_and(|packed| packed.index == index && packed.offset == offset);
            if !placed || std::mem::replace(&mut in_pack[member], true) {
                return bad(format!(
                    "pack {index}: {} isn't laid out consistently",
                    file.path
                ));
            }
            offset += file.size;
        }
        if offset != pack.size {
            return bad(format!("pack {index}: size doesn't match its files"));
        }
    }
    if let Some((file, _)) = files
        .iter()
        .zip(&in_pack)
        .find(|(file, &listed)| file.pack.is_some() && !listed)
    {
        return bad(format!("{} isn't listed in its pack", file.path));
    }

    manifest.format = FORMAT_VERSION;
    manifest.total_size = total;
    Ok(manifest)
}

// ------------------------------------------------------------- creating

/// Start an upload: validate everything and record which blobs it needs.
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
    let manifest = check_manifest(request.manifest, config.manifest_layout)?;
    let title_id = library::clean_title_id(request.title_id.as_deref())?;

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
    // A folder of that name would clash with the upload on the next scan.
    if tokio::fs::symlink_metadata(library.path.join(&folder).join(&version.name))
        .await
        .is_ok()
    {
        return Err(Error::Conflict(format!(
            "{folder}/{} already exists in the library folder",
            version.name
        )));
    }
    let store = state.stores.library(&library.id)?;
    // Enough room for what isn't stored yet?
    let blobs = manifest.blobs();
    let hashes: Vec<&str> = blobs.iter().map(|(hash, _)| *hash).collect();
    let present = content::present(pool, store.id(), &hashes).await?;
    let needed: u64 = blobs
        .iter()
        .filter(|(hash, _)| !present.contains(*hash))
        .map(|(_, size)| size)
        .sum();
    store.ensure_room(needed, config.server.min_free_mib)?;

    let manifest_json =
        serde_json::to_string(&manifest).map_err(|error| Error::Internal(error.to_string()))?;
    let timestamp = now();
    let mut tx = pool.begin().await?;
    let upload = sqlx::query_as::<_, Upload>(AssertSqlSafe(format!(
        "INSERT INTO uploads (id, user_id, client_id, library_id, game_id, game_folder,
             game_title, title_id, version_name, platform, channel, launch_command, setup_command,
             make_current, store, total_size, file_count, created_at, updated_at, manifest_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         RETURNING {UPLOAD_COLUMNS}"
    )))
    .bind(new_id("upl"))
    .bind(&user.id)
    .bind(client_id)
    .bind(&library.id)
    .bind(&game_id)
    .bind(&folder)
    .bind(&title)
    .bind(&title_id)
    .bind(&version.name)
    .bind(version.platform.as_str())
    .bind(version.channel.as_str())
    .bind(&launch_command)
    .bind(&setup_command)
    .bind(version.make_current.unwrap_or(true))
    .bind(store.id())
    .bind(
        i64::try_from(manifest.total_size)
            .map_err(|_| Error::bad_request("upload is too large"))?,
    )
    .bind(manifest.files.len() as i64)
    .bind(timestamp)
    .bind(timestamp)
    .bind(manifest_json)
    .fetch_one(&mut *tx)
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
    for (hash, size) in manifest.blobs() {
        sqlx::query("INSERT INTO upload_blobs (upload_id, hash, size) VALUES (?, ?, ?)")
            .bind(&upload.id)
            .bind(hash)
            .bind(size as i64)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(upload)
}

// -------------------------------------------------------------- reading

pub async fn get(pool: &SqlitePool, id: &str) -> Result<Upload> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {UPLOAD_COLUMNS} FROM uploads WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Blobs the upload needs that its store doesn't have yet.
pub async fn missing(pool: &SqlitePool, upload: &Upload) -> Result<Vec<MissingBlob>> {
    Ok(sqlx::query_as(
        "SELECT ub.hash, ub.size FROM upload_blobs ub
         WHERE ub.upload_id = ?
           AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.store = ? AND b.hash = ub.hash)
         ORDER BY ub.hash",
    )
    .bind(&upload.id)
    .bind(&upload.store)
    .fetch_all(pool)
    .await?)
}

pub async fn blob_count(pool: &SqlitePool, upload: &Upload) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM upload_blobs WHERE upload_id = ?")
            .bind(&upload.id)
            .fetch_one(pool)
            .await?,
    )
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<UploadListItem>> {
    Ok(sqlx::query_as(
        "SELECT u.id, us.username, u.game_folder, u.game_title, g.title AS existing_title,
                u.version_name, u.total_size, u.updated_at,
                (SELECT COALESCE(SUM(ub.size), 0) FROM upload_blobs ub
                 WHERE ub.upload_id = u.id
                   AND NOT EXISTS (SELECT 1 FROM blobs b
                                   WHERE b.store = u.store AND b.hash = ub.hash))
                    AS missing_bytes
         FROM uploads u
         LEFT JOIN users us ON us.id = u.user_id
         LEFT JOIN games g ON g.id = u.game_id
         ORDER BY u.created_at",
    )
    .fetch_all(pool)
    .await?)
}

async fn manifest(pool: &SqlitePool, id: &str) -> Result<Manifest> {
    let json: String = sqlx::query_scalar("SELECT manifest_json FROM uploads WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    tokio::task::spawn_blocking(move || serde_json::from_str(&json))
        .await
        .map_err(|error| Error::Internal(error.to_string()))?
        .map_err(|error| Error::Internal(format!("stored upload manifest is corrupt: {error}")))
}

/// Declared size of a blob this upload needs (`None` if it doesn't).
pub async fn blob_size(pool: &SqlitePool, upload: &Upload, hash: &str) -> Result<Option<u64>> {
    let size: Option<i64> =
        sqlx::query_scalar("SELECT size FROM upload_blobs WHERE upload_id = ? AND hash = ?")
            .bind(&upload.id)
            .bind(hash)
            .fetch_optional(pool)
            .await?;
    Ok(size.map(|size| size.max(0) as u64))
}

// -------------------------------------------------------------- writing

/// Check and store one blob of `size` bytes received into `temp` (which is
/// consumed). Sending a blob the store already has is fine.
pub async fn put_blob(
    state: &AppState,
    upload: &Upload,
    hash: &str,
    size: u64,
    temp: &Path,
) -> Result<()> {
    let result = put_blob_inner(state, upload, hash, size, temp).await;
    let _ = tokio::fs::remove_file(temp).await;
    result
}

async fn put_blob_inner(
    state: &AppState,
    upload: &Upload,
    hash: &str,
    size: u64,
    temp: &Path,
) -> Result<()> {
    let _slot = BLOB_SLOTS
        .acquire()
        .await
        .map_err(|error| Error::Internal(error.to_string()))?;
    let bytes = tokio::fs::read(temp).await?;
    if bytes.len() as u64 != size {
        return Err(Error::bad_request(format!(
            "this blob must be {size} bytes"
        )));
    }
    let (actual, bytes) =
        tokio::task::spawn_blocking(move || (hex::encode(Sha256::digest(&bytes)), bytes))
            .await
            .map_err(|error| Error::Internal(error.to_string()))?;
    if actual != hash {
        return Err(Error::bad_request(
            "the bytes don't match the blob's SHA-256; send it again",
        ));
    }
    // Packs also carry a hash per file: check those too.
    let manifest = manifest(&state.pool, &upload.id).await?;
    if let Some(pack) = manifest.packs.iter().find(|pack| pack.sha256 == hash) {
        content::verify_pack(&manifest, pack, &bytes)
            .map_err(|problem| Error::bad_request(format!("invalid pack: {problem}")))?;
    }
    drop(bytes);

    let store = state.stores.get(&upload.store)?;
    store.ensure_room(size, state.config.server.min_free_mib)?;
    let writing = content::writing_blob().await;
    store.put_file(&blob_key(hash), temp).await?;
    content::record_blob(&state.pool, store.id(), hash, size).await?;
    drop(writing);
    sqlx::query("UPDATE uploads SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(&upload.id)
        .execute(&state.pool)
        .await?;
    Ok(())
}

// ------------------------------------------------------------ finishing

pub struct Finished {
    pub game_id: String,
    pub version_id: String,
}

/// Record the uploaded version once its store has every blob.
pub async fn finish(state: &AppState, upload: &Upload) -> Result<Finished> {
    let pool = &state.pool;
    let missing = missing(pool, upload).await?;
    if !missing.is_empty() {
        return Err(Error::Conflict(format!(
            "{} chunk(s) or pack(s) haven't been uploaded yet",
            missing.len()
        )));
    }
    let manifest = manifest(pool, &upload.id).await?;

    let game = match &upload.game_id {
        Some(id) => library::get_game(pool, id).await?,
        None => {
            let title = upload.game_title.as_deref().unwrap_or(&upload.game_folder);
            let game = library::insert_game(
                pool,
                &upload.library_id,
                &upload.game_folder,
                title,
                upload.game_title.is_some(),
                None,
                None,
            )
            .await?;
            game
        }
    };
    let new_game = upload.game_id.is_none();
    if let Some(title_id) = upload.title_id.as_deref() {
        library::set_title_id(pool, &game.id, Some(title_id)).await?;
    }
    let platform = Platform::parse(&upload.platform)
        .ok_or_else(|| Error::Internal("invalid platform stored for upload".into()))?;
    let channel = Channel::ALL
        .into_iter()
        .find(|channel| channel.as_str() == upload.channel)
        .unwrap_or_default();
    let version = library::insert_version(
        pool,
        &game,
        NewVersion {
            name: &upload.version_name,
            platform,
            channel,
            launch_command: &upload.launch_command,
            setup_command: upload.setup_command.as_deref(),
            make_current: upload.make_current,
            source_files: None,
        },
    )
    .await?;
    library::store_manifest_with_content(pool, &version.id, &manifest, Some(&upload.store)).await?;
    // After the version exists, so the lookup knows the platform (consoles
    // use other sources) and the ROM's file name.
    if new_game {
        state.metadata.request(pool, &game.id, false).await?;
        state.notify.game_added(&game.title);
    }
    state
        .notify
        .version_ready(&game.title, &upload.version_name);
    // Only now: until the version references its blobs, the upload keeps
    // them from being cleaned up.
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(&upload.id)
        .execute(pool)
        .await?;
    tracing::info!(
        game = %game.title,
        version = %upload.version_name,
        storage = %upload.store,
        "upload finished"
    );
    Ok(Finished {
        game_id: game.id,
        version_id: version.id,
    })
}

// ---------------------------------------------------------- cleaning up

/// Forget an upload. Blobs it stored that nothing else uses are cleaned up
/// later.
pub async fn delete_upload(pool: &SqlitePool, upload: &Upload) -> Result<()> {
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(&upload.id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Delete uploads idle for longer than [`EXPIRE_AFTER`], and staging folders
/// left by the old upload protocol.
pub async fn expire(pool: &SqlitePool, config: &Config) -> Result<()> {
    let expired: Vec<(String, String)> =
        sqlx::query_as("DELETE FROM uploads WHERE updated_at < ? RETURNING id, game_folder")
            .bind(now() - EXPIRE_AFTER)
            .fetch_all(pool)
            .await?;
    for (id, folder) in &expired {
        tracing::info!(upload = %id, %folder, "expired idle upload");
    }
    for library in &config.libraries {
        let legacy = library.path.join(".ferric-uploads");
        if tokio::fs::symlink_metadata(&legacy)
            .await
            .is_ok_and(|meta| meta.is_dir())
        {
            if let Err(error) = tokio::fs::remove_dir_all(&legacy).await {
                tracing::warn!(path = %legacy.display(), %error, "couldn't remove old upload staging folder");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::manifest;

    fn layout() -> Layout {
        Layout {
            chunk_size: 4,
            pack_threshold: 4,
            pack_size: 8,
        }
    }

    fn sample() -> Manifest {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin/game"), b"0123456789").unwrap();
        std::fs::write(dir.path().join("a.txt"), b"aa").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"bbb").unwrap();
        std::fs::write(dir.path().join("empty"), b"").unwrap();
        manifest::generate(dir.path(), layout()).unwrap()
    }

    #[test]
    fn accepts_what_the_indexer_produces() {
        let manifest = check_manifest(sample(), layout()).unwrap();
        assert_eq!(manifest.total_size, 15);
        assert!(!manifest.packs.is_empty());
    }

    #[test]
    fn rejects_inconsistent_manifests() {
        let broken: Vec<fn(&mut Manifest)> = vec![
            |m| m.chunk_size = 8,
            |m| m.files.clear(),
            |m| m.files[0].path = "../escape".into(),
            |m| m.files[1].path = m.files[0].path.clone(),
            |m| {
                let file = m
                    .files
                    .iter_mut()
                    .find(|f| f.pack.is_none() && f.size > 4)
                    .unwrap();
                file.chunks.pop();
            },
            |m| {
                let file = m.files.iter_mut().find(|f| !f.chunks.is_empty()).unwrap();
                file.chunks[0] = "not-a-hash".into();
            },
            |m| m.packs[0].size += 1,
            |m| m.packs[0].files.clear(),
            |m| {
                let file = m.files.iter_mut().find(|f| f.pack.is_some()).unwrap();
                file.pack.as_mut().unwrap().offset += 1;
            },
            |m| m.packs[0].size = 1 << 30,
        ];
        for (index, breaker) in broken.into_iter().enumerate() {
            let mut manifest = sample();
            breaker(&mut manifest);
            assert!(check_manifest(manifest, layout()).is_err(), "case {index}");
        }
    }
}
