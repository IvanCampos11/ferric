//! Where a version's bytes come from, and keeping stores tidy.
//!
//! A version is served either from its folder in the library (as indexed)
//! or from a store, where each chunk and pack of its manifest is one
//! content-addressed object, `blobs/<first 2 hex>/<sha256>`. Identical
//! chunks are stored once per store, across versions and games.
//!
//! * Folder versions in a library with `storage` are copied into that store
//!   in the background ([`ingest`]), then served from it.
//! * Uploads from the desktop client go straight into the library's store.
//! * Blobs no version or unfinished upload needs are removed after a grace
//!   period ([`collect_garbage`]).

use sqlx::AssertSqlSafe;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::manifest::{self, Manifest, ManifestFile, Pack};
use super::{Game, Version};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::storage::{SizedReader, Store, Stores};
use crate::util::now;

/// How long a signed download link stays valid (a download that started
/// in time may finish later).
const LINK_LIFETIME: Duration = Duration::from_secs(3600);
/// Packs from folders in memory at once (each held while it's sent).
fn pack_slots() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(16)))
}

/// A reader that holds a semaphore permit until it's dropped.
struct WithPermit<R> {
    inner: R,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for WithPermit<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

/// Unreferenced blobs younger than this are kept: they may belong to an
/// upload or copy that is just being recorded.
const GARBAGE_GRACE: time::Duration = time::Duration::days(1);

pub fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Key of a blob inside a store.
pub fn blob_key(hash: &str) -> String {
    format!("blobs/{}/{hash}", &hash[..2.min(hash.len())])
}

/// What to send a client for one chunk or pack.
pub enum Served {
    /// The bytes, streamed through this server.
    Body(SizedReader),
    /// A signed link straight to the bucket.
    Redirect(String),
}

/// One chunk of a file of a version.
pub async fn serve_chunk(
    config: &Config,
    stores: &Stores,
    game: &Game,
    version: &Version,
    file: &ManifestFile,
    chunk_size: u64,
    chunk: usize,
) -> Result<Served> {
    let (offset, length) = file.chunk_range(chunk_size, chunk).ok_or(Error::NotFound)?;
    if let Some(store) = &version.content_store {
        return serve_blob(stores, store, &file.chunks[chunk]).await;
    }
    let path = file_path(config, game, version, file)?;
    let expected_size = file.size;
    let reader =
        tokio::task::spawn_blocking(move || read_range(&path, expected_size, offset, length))
            .await
            .map_err(|error| Error::Internal(error.to_string()))??;
    Ok(Served::Body(reader))
}

/// One pack of a version.
pub async fn serve_pack(
    config: &Config,
    stores: &Stores,
    game: &Game,
    version: &Version,
    manifest: &Manifest,
    pack: &Pack,
) -> Result<Served> {
    if let Some(store) = &version.content_store {
        return serve_blob(stores, store, &pack.sha256).await;
    }
    let members = pack_members(config, game, version, manifest, pack)?;
    let size = pack.size;
    // A pack (up to 16 MiB) is held in memory until it's sent: cap how many
    // at once. The permit goes with the body and is released when it's done.
    let permit = pack_slots()
        .clone()
        .acquire_owned()
        .await
        .map_err(|error| Error::Internal(error.to_string()))?;
    let bytes = tokio::task::spawn_blocking(move || read_folder_pack(&members, size))
        .await
        .map_err(|error| Error::Internal(error.to_string()))??;
    let length = bytes.len() as u64;
    Ok(Served::Body(SizedReader::new(
        WithPermit {
            inner: std::io::Cursor::new(bytes),
            _permit: permit,
        },
        length,
    )))
}

async fn serve_blob(stores: &Stores, store_id: &str, hash: &str) -> Result<Served> {
    if !is_hash(hash) {
        return Err(Error::Internal("manifest contains an invalid hash".into()));
    }
    let store = stores.get(store_id)?;
    let key = blob_key(hash);
    if let Some(url) = store.download_url(&key, LINK_LIFETIME).await? {
        return Ok(Served::Redirect(url));
    }
    match store.get(&key).await? {
        Some(reader) => Ok(Served::Body(reader)),
        None => {
            tracing::error!(storage = %store_id, %hash, "blob is recorded but missing from its store");
            Err(Error::Internal(format!(
                "{key} is missing from storage {store_id:?}"
            )))
        }
    }
}

fn file_path(
    config: &Config,
    game: &Game,
    version: &Version,
    file: &ManifestFile,
) -> Result<PathBuf> {
    let root = super::version_root(config, game, version)?;
    manifest::resolve(&root, &file.path)
        .ok_or_else(|| Error::Internal("manifest contains an unsafe path".into()))
}

fn pack_members(
    config: &Config,
    game: &Game,
    version: &Version,
    manifest: &Manifest,
    pack: &Pack,
) -> Result<Vec<(PathBuf, u64)>> {
    pack.files
        .iter()
        .map(|&index| {
            let file = manifest
                .files
                .get(index)
                .ok_or_else(|| Error::Internal("pack lists a missing file".into()))?;
            Ok((file_path(config, game, version, file)?, file.size))
        })
        .collect()
}

fn stale() -> Error {
    Error::Conflict("files changed on the server since this version was indexed".into())
}

/// Size of a regular file (not following symlinks), or "stale".
fn file_size(path: &Path) -> Result<u64> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| stale())?;
    if !metadata.is_file() {
        return Err(stale());
    }
    Ok(metadata.len())
}

/// `length` bytes at `offset` of a file whose size must still be
/// `expected_size` (as indexed).
fn read_range(path: &Path, expected_size: u64, offset: u64, length: u64) -> Result<SizedReader> {
    if file_size(path)? != expected_size {
        return Err(stale());
    }
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let file = tokio::fs::File::from_std(file);
    use tokio::io::AsyncReadExt;
    Ok(SizedReader::new(file.take(length), length))
}

/// Concatenate a pack's files, refusing symlinks and files whose size
/// changed since the manifest was built.
fn read_folder_pack(members: &[(PathBuf, u64)], size: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    for (path, expected) in members {
        if file_size(path)? != *expected {
            return Err(stale());
        }
        let start = bytes.len();
        std::fs::File::open(path)?
            .take(*expected)
            .read_to_end(&mut bytes)?;
        if (bytes.len() - start) as u64 != *expected {
            return Err(stale());
        }
    }
    Ok(bytes)
}

/// Check a pack's bytes against the manifest: its own hash, and the hash of
/// every file inside it.
pub fn verify_pack(
    manifest: &Manifest,
    pack: &Pack,
    bytes: &[u8],
) -> std::result::Result<(), String> {
    if bytes.len() as u64 != pack.size {
        return Err(format!("pack must be {} bytes", pack.size));
    }
    if hex::encode(Sha256::digest(bytes)) != pack.sha256 {
        return Err("pack doesn't match its SHA-256".into());
    }
    for &index in &pack.files {
        let file = &manifest.files[index];
        let packed = file.pack.as_ref().ok_or("pack lists an unpacked file")?;
        let start = packed.offset as usize;
        let end = start + file.size as usize;
        let content = bytes.get(start..end).ok_or("pack is too short")?;
        if hex::encode(Sha256::digest(content)) != packed.sha256 {
            return Err(format!(
                "{} inside the pack doesn't match its SHA-256",
                file.path
            ));
        }
    }
    Ok(())
}

/// Record that `store` holds a blob (after it was written).
pub async fn record_blob(pool: &SqlitePool, store: &str, hash: &str, size: u64) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO blobs (store, hash, size, created_at) VALUES (?, ?, ?, ?)")
        .bind(store)
        .bind(hash)
        .bind(size as i64)
        .bind(now())
        .execute(pool)
        .await?;
    Ok(())
}

/// Which of `hashes` the store already holds.
pub async fn present(pool: &SqlitePool, store: &str, hashes: &[&str]) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    // In batches, to stay under SQLite's limit on bound parameters.
    for batch in hashes.chunks(500) {
        let placeholders = vec!["?"; batch.len()].join(", ");
        let sql = format!("SELECT hash FROM blobs WHERE store = ? AND hash IN ({placeholders})");
        let mut query = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql)).bind(store);
        for hash in batch {
            query = query.bind(*hash);
        }
        found.extend(query.fetch_all(pool).await?);
    }
    Ok(found)
}

/// Copy a version that is served from its folder into its library's store,
/// then serve it from there. Blobs the store already has are skipped, and
/// every copied byte is checked against the manifest first.
pub async fn ingest(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    version_id: &str,
) -> Result<()> {
    let version = super::get_version(pool, version_id).await?;
    if version.content_store.is_some() || !version.is_ready() {
        return Ok(());
    }
    let game = super::get_game(pool, &version.game_id).await?;
    let store = stores.library(&game.library_id)?.clone();
    let (build, manifest) = super::load_manifest_with_build(pool, version_id).await?;

    // Until the version is switched over, nothing in the database says it
    // needs the blobs the store already has: keep the cleanup off them.
    let _pin = pin_blobs(
        store.id(),
        manifest
            .blobs()
            .iter()
            .map(|(hash, _)| hash.to_string())
            .collect(),
    )
    .await;
    let result = copy_into(pool, config, &store, &game, &version, &manifest).await;
    match result {
        Ok(copied) => {
            if super::set_content_store(pool, version_id, &build, store.id(), &manifest).await? {
                tracing::info!(
                    game = %game.title,
                    version = %version.name,
                    storage = %store.id(),
                    copied,
                    "version copied into storage"
                );
            }
            Ok(())
        }
        Err(error) => {
            let message = error.to_string();
            super::set_content_error(pool, version_id, &message).await?;
            tracing::warn!(game = %game.title, version = %version.name, %message, "copying into storage failed");
            Ok(())
        }
    }
}

/// Returns how many blobs were written.
async fn copy_into(
    pool: &SqlitePool,
    config: &Config,
    store: &Store,
    game: &Game,
    version: &Version,
    manifest: &Manifest,
) -> Result<usize> {
    let blobs = manifest.blobs();
    let hashes: Vec<&str> = blobs.iter().map(|(hash, _)| *hash).collect();
    // The caller has pinned these, so the ones we skip stay.
    let mut have = present(pool, store.id(), &hashes).await?;
    let needed: u64 = blobs
        .iter()
        .filter(|(hash, _)| !have.contains(*hash))
        .map(|(_, size)| size)
        .sum();
    store.ensure_room(needed, config.server.min_free_mib)?;
    let mut copied = 0;

    for file in &manifest.files {
        for (index, hash) in file.chunks.iter().enumerate() {
            if have.contains(hash) {
                continue;
            }
            let (offset, length) = file
                .chunk_range(manifest.chunk_size, index)
                .ok_or_else(stale)?;
            let path = file_path(config, game, version, file)?;
            let size = file.size;
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                if file_size(&path)? != size {
                    return Err(stale());
                }
                let mut file = std::fs::File::open(&path)?;
                file.seek(SeekFrom::Start(offset))?;
                let mut bytes = Vec::with_capacity(length as usize);
                file.take(length).read_to_end(&mut bytes)?;
                Ok(bytes)
            })
            .await
            .map_err(|error| Error::Internal(error.to_string()))??;
            if hex::encode(Sha256::digest(&bytes)) != *hash {
                return Err(stale());
            }
            let _writing = writing_blob().await;
            store.put_bytes(&blob_key(hash), Bytes::from(bytes)).await?;
            record_blob(pool, store.id(), hash, length).await?;
            have.insert(hash.clone());
            copied += 1;
        }
    }

    for pack in &manifest.packs {
        if have.contains(&pack.sha256) {
            continue;
        }
        let members = pack_members(config, game, version, manifest, pack)?;
        let size = pack.size;
        let bytes = tokio::task::spawn_blocking(move || read_folder_pack(&members, size))
            .await
            .map_err(|error| Error::Internal(error.to_string()))??;
        if hex::encode(Sha256::digest(&bytes)) != pack.sha256 {
            return Err(stale());
        }
        let _writing = writing_blob().await;
        store
            .put_bytes(&blob_key(&pack.sha256), Bytes::from(bytes))
            .await?;
        record_blob(pool, store.id(), &pack.sha256, pack.size).await?;
        have.insert(pack.sha256.clone());
        copied += 1;
    }
    Ok(copied)
}

/// Versions served from their folders in libraries that have a `storage`:
/// they still need copying (e.g. after `storage` was added to a library).
pub async fn versions_to_ingest(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for library in config
        .libraries
        .iter()
        .filter(|library| stores.library_storage(&library.id).is_some())
    {
        ids.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT v.id FROM game_versions v JOIN games g ON g.id = v.game_id
                 WHERE g.library_id = ? AND v.manifest_status = 'ready'
                   AND v.content_store IS NULL AND v.content_error IS NULL",
            )
            .bind(&library.id)
            .fetch_all(pool)
            .await?,
        );
    }
    Ok(ids)
}

/// A blob is unused in a store when no version served from that store
/// and no unfinished upload into it needs it.
const UNUSED: &str = "NOT EXISTS (
               SELECT 1 FROM version_blobs vb JOIN game_versions v ON v.id = vb.version_id
               WHERE vb.hash = b.hash AND v.content_store = b.store)
           AND NOT EXISTS (
               SELECT 1 FROM upload_blobs ub JOIN uploads u ON u.id = ub.upload_id
               WHERE ub.hash = b.hash AND u.store = b.store)";

/// Remove blobs that no version served from that store and no unfinished
/// upload into it needs, once they're over a day old. Returns how many.
pub async fn collect_garbage(pool: &SqlitePool, stores: &Stores) -> Result<usize> {
    let garbage: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT b.store, b.hash FROM blobs b WHERE b.created_at < ? AND {UNUSED}"
    )))
    .bind(now() - GARBAGE_GRACE)
    .fetch_all(pool)
    .await?;

    let mut removed = 0;
    for (store_id, hash) in garbage {
        let store = match stores.get(&store_id) {
            Ok(store) => store,
            Err(error) => {
                tracing::warn!(%error, "can't clean up blobs");
                continue;
            }
        };
        if remove_if_unused(pool, &store, &hash).await? {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed unused game data from storage");
    }
    Ok(removed)
}

/// Remove one blob from a store if nothing needs it *now*: the list of
/// garbage may be minutes old, and a new version, upload or copy may have
/// started using the blob since. True if it was removed.
pub async fn remove_if_unused(pool: &SqlitePool, store: &Store, hash: &str) -> Result<bool> {
    // No blob is written or pinned while this runs (see `gate`).
    let _gate = gate().write().await;
    if is_pinned(store.id(), hash) {
        return Ok(false);
    }
    // Forget it first, in the same statement as the check: an object
    // without a record is harmless, a record without its object is not.
    let forgotten = sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM blobs AS b WHERE b.store = ? AND b.hash = ? AND {UNUSED}"
    )))
    .bind(store.id())
    .bind(hash)
    .execute(pool)
    .await?
    .rows_affected();
    if forgotten == 0 {
        return Ok(false);
    }
    store.delete(&blob_key(hash)).await?;
    Ok(true)
}

/// Writing a blob (object, then record) and removing one (record, then
/// object) must not interleave: a blob written again just as the cleanup
/// removes it would end up recorded but gone. Writers share the gate; the
/// cleanup takes it alone, one blob at a time.
fn gate() -> &'static tokio::sync::RwLock<()> {
    static GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());
    &GATE
}

/// Hold while writing a blob and recording it.
pub async fn writing_blob() -> tokio::sync::RwLockReadGuard<'static, ()> {
    gate().read().await
}

type Pins = std::collections::HashMap<u64, (String, std::sync::Arc<HashSet<String>>)>;

fn pins() -> &'static std::sync::Mutex<Pins> {
    static PINS: std::sync::OnceLock<std::sync::Mutex<Pins>> = std::sync::OnceLock::new();
    PINS.get_or_init(Default::default)
}

fn is_pinned(store: &str, hash: &str) -> bool {
    pins()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .any(|(pinned_store, hashes)| pinned_store == store && hashes.contains(hash))
}

/// Blobs a copy into a store relies on while it runs. The copy skips blobs
/// the store already has, so the cleanup must leave those alone until the
/// version that needs them is recorded. Unpinned when dropped.
pub struct BlobPin {
    id: u64,
}

impl Drop for BlobPin {
    fn drop(&mut self) {
        pins()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
    }
}

/// Pin `hashes` in `store` (see [`BlobPin`]). Pin before checking which
/// blobs the store has.
pub async fn pin_blobs(store: &str, hashes: HashSet<String>) -> BlobPin {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Not while the cleanup is between its check and the delete.
    let _gate = gate().read().await;
    pins()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(id, (store.to_string(), std::sync::Arc::new(hashes)));
    BlobPin { id }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_keys_fan_out() {
        let hash = "ab".repeat(32);
        assert_eq!(blob_key(&hash), format!("blobs/ab/{hash}"));
        assert!(is_hash(&hash));
        assert!(!is_hash("AB"));
        assert!(!is_hash(&"g".repeat(64)));
    }
}
