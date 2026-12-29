//! Storage choices made on the admin page: S3 stores kept in the database,
//! and which store each kind of data goes to. Both override ferric.toml.

use sqlx::AssertSqlSafe;
use std::collections::HashMap;

use sqlx::{FromRow, SqlitePool};

use crate::config::{StorageConfig, StorageKind};
use crate::error::{Error, Result};
use crate::secrets::SecretKey;
use crate::util::now;

pub const SAVES: &str = "saves.storage";
pub const ARTWORK: &str = "artwork.storage";
pub const BACKUP: &str = "backup.storage";

pub fn library_key(library_id: &str) -> String {
    format!("library.{library_id}.storage")
}

/// An S3 store added on the admin page.
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct Backend {
    pub id: String,
    pub bucket: String,
    pub region: Option<String>,
    pub endpoint: Option<String>,
    pub prefix: Option<String>,
    pub access_key_id: Option<String>,
    #[serde(skip)]
    pub secret_encrypted: Option<String>,
    pub virtual_hosted_style: bool,
    pub allow_http: bool,
    pub redirect_downloads: bool,
}

const COLUMNS: &str = "id, bucket, region, endpoint, prefix, access_key_id, secret_encrypted, \
     virtual_hosted_style, allow_http, redirect_downloads";

impl Backend {
    /// The store's settings with the secret decrypted, or why it can't be.
    pub fn to_config(&self, key: Option<&SecretKey>) -> std::result::Result<StorageConfig, String> {
        let secret_access_key = match &self.secret_encrypted {
            Some(sealed) => Some(key.and_then(|key| key.decrypt(sealed)).ok_or(
                "its secret key can't be decrypted (was the database restored without \
                 secret.key?); enter it again on the Storage page",
            )?),
            None => None,
        };
        Ok(StorageConfig {
            id: self.id.clone(),
            kind: StorageKind::S3,
            path: None,
            bucket: Some(self.bucket.clone()),
            region: self.region.clone(),
            endpoint: self.endpoint.clone(),
            access_key_id: self.access_key_id.clone(),
            secret_access_key,
            prefix: self.prefix.clone(),
            virtual_hosted_style: self.virtual_hosted_style,
            allow_http: self.allow_http,
            redirect_downloads: self.redirect_downloads,
        })
    }

    pub fn describe(&self) -> String {
        let place = match &self.prefix {
            Some(prefix) => format!("s3://{}/{prefix}", self.bucket),
            None => format!("s3://{}", self.bucket),
        };
        match &self.endpoint {
            Some(endpoint) => format!("{place} at {endpoint}"),
            None => place,
        }
    }
}

pub async fn list_backends(pool: &SqlitePool) -> Result<Vec<Backend>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM storage_backends ORDER BY id"
    )))
    .fetch_all(pool)
    .await?)
}

pub async fn get_backend(pool: &SqlitePool, id: &str) -> Result<Backend> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM storage_backends WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Insert or replace an admin-defined S3 store. `secret_encrypted: None`
/// keeps the current secret when updating.
pub async fn save_backend(pool: &SqlitePool, backend: &Backend) -> Result<()> {
    let timestamp = now();
    sqlx::query(
        "INSERT INTO storage_backends (id, bucket, region, endpoint, prefix, access_key_id,
             secret_encrypted, virtual_hosted_style, allow_http, redirect_downloads,
             created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (id) DO UPDATE SET
             bucket = excluded.bucket, region = excluded.region,
             endpoint = excluded.endpoint, prefix = excluded.prefix,
             access_key_id = excluded.access_key_id,
             secret_encrypted = COALESCE(excluded.secret_encrypted, secret_encrypted),
             virtual_hosted_style = excluded.virtual_hosted_style,
             allow_http = excluded.allow_http,
             redirect_downloads = excluded.redirect_downloads,
             updated_at = excluded.updated_at",
    )
    .bind(&backend.id)
    .bind(&backend.bucket)
    .bind(&backend.region)
    .bind(&backend.endpoint)
    .bind(&backend.prefix)
    .bind(&backend.access_key_id)
    .bind(&backend.secret_encrypted)
    .bind(backend.virtual_hosted_style)
    .bind(backend.allow_http)
    .bind(backend.redirect_downloads)
    .bind(timestamp)
    .bind(timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_backend(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM storage_backends WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn all(pool: &SqlitePool) -> Result<HashMap<String, String>> {
    Ok(
        sqlx::query_as::<_, (String, String)>("SELECT key, value FROM settings")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

pub async fn set(pool: &SqlitePool, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

/// What still uses a store, in words (empty: safe to remove).
pub async fn uses(pool: &SqlitePool, stores: &super::Stores, id: &str) -> Result<Vec<String>> {
    let mut uses = Vec::new();
    let assignments = stores.assignments();
    for (what, chosen) in [
        ("cloud saves", &assignments.saves),
        ("artwork", &assignments.artwork),
        ("backups", &assignments.backups),
    ] {
        if chosen == id {
            uses.push(format!("it's where {what} go"));
        }
    }
    for (library, choice) in &assignments.libraries {
        if choice.as_deref() == Some(id) {
            uses.push(format!("library {library} keeps its games there"));
        }
    }
    let blobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM blobs WHERE store = ?")
        .bind(id)
        .fetch_one(pool)
        .await?;
    if blobs > 0 {
        uses.push(format!("it holds {blobs} piece(s) of game data"));
    }
    let snapshots: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM save_snapshots WHERE storage = ?")
            .bind(id)
            .fetch_one(pool)
            .await?;
    if snapshots > 0 {
        uses.push(format!("it holds {snapshots} cloud save(s)"));
    }
    let versions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM game_versions WHERE content_store = ?")
            .bind(id)
            .fetch_one(pool)
            .await?;
    if versions > 0 {
        uses.push(format!("{versions} version(s) are served from it"));
    }
    let uploads: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM uploads WHERE store = ?")
        .bind(id)
        .fetch_one(pool)
        .await?;
    if uploads > 0 {
        uses.push(format!("{uploads} upload(s) in progress go there"));
    }
    Ok(uses)
}

/// Before saving new settings for a store that already holds data: make
/// sure the new location (bucket, prefix, endpoint) has a sample of what's
/// recorded there. Pointing a store elsewhere by mistake would make every
/// record in it dangle, and an integrity check would then hide the versions
/// and saves that need it.
pub async fn check_same_data(pool: &SqlitePool, store: &super::Store) -> Result<()> {
    let blobs: Vec<String> = sqlx::query_scalar(
        "SELECT hash FROM blobs WHERE store = ? ORDER BY created_at DESC LIMIT 3",
    )
    .bind(store.id())
    .fetch_all(pool)
    .await?;
    let snapshots: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM save_snapshots WHERE storage = ? ORDER BY seq DESC LIMIT 3",
    )
    .bind(store.id())
    .fetch_all(pool)
    .await?;
    let keys = blobs
        .iter()
        .map(|hash| crate::library::content::blob_key(hash))
        .chain(snapshots.iter().map(|id| crate::saves::snapshot_key(id)));
    for key in keys {
        if !store.exists(&key).await? {
            return Err(Error::bad_request(format!(
                "storage {:?} already holds data, but {key} isn't at the new location, so \
                 nothing was saved. To move to another bucket, copy everything over first \
                 (or add the new bucket as a separate storage and move the data there)",
                store.id()
            )));
        }
    }
    Ok(())
}
