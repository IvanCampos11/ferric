//! Version manifests: indexing state, storage and the parsed-manifest cache.

use super::*;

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
        // Never serve a version from a store that lacks part of it (e.g. an
        // integrity check forgot a damaged blob while it was being copied).
        let missing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM version_blobs vb
             WHERE vb.version_id = ?
               AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.store = ? AND b.hash = vb.hash)",
        )
        .bind(version_id)
        .bind(store)
        .fetch_one(&mut *tx)
        .await?;
        if missing > 0 {
            tx.rollback().await?;
            return Err(Error::Conflict(format!(
                "{missing} chunk(s) or pack(s) of this version went missing from storage \
                 {store:?} while it was copied there; it will be copied again"
            )));
        }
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
