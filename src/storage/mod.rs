//! Where Ferric keeps its files: local folders or S3-compatible buckets
//! (AWS, Backblaze B2, Cloudflare R2, MinIO, Garage, Wasabi, …).
//!
//! Stores are declared in `ferric.toml` as `[[storage]]` entries and picked
//! per kind of data (`[saves] storage = "…"`, `[artwork]`, `[backup]`). The
//! built-in store `local` is the data directory itself, so an install with
//! no `[[storage]]` entries keeps everything on disk exactly as before.
//!
//! Every store holds plain keys like `saves/<id>.zip` or `assets/<sha>.png`.
//! Records remember which store holds each object, so changing the config
//! never strands old data; `ferric storage migrate` moves it across.

mod body;
mod local;
mod s3;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use time::OffsetDateTime;

pub use body::SizedReader;

use crate::config::{Config, StorageConfig, StorageKind};
use crate::error::{Error, Result};

/// Id of the built-in store rooted at `data_dir`.
pub const LOCAL: &str = "local";
/// Libraries without `storage` keep uploaded games in a hidden store inside
/// their folder, named `library-<library id>`.
pub const LIBRARY_STORE_PREFIX: &str = "library-";
/// Folder (inside a library) of that hidden store.
pub const LIBRARY_STORE_DIR: &str = ".ferric-store";

/// One object, as returned by [`Store::list`].
#[derive(Debug, Clone)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
    pub modified: OffsetDateTime,
}

/// A configured place to keep objects.
#[derive(Clone)]
pub struct Store {
    id: String,
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    Local(local::LocalStore),
    S3(s3::S3Store),
}

impl Store {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn is_local(&self) -> bool {
        matches!(self.backend, Backend::Local(_))
    }

    /// Human-readable location for logs and the admin page (no secrets).
    pub fn describe(&self) -> String {
        match &self.backend {
            Backend::Local(store) => store.describe(),
            Backend::S3(store) => store.describe(),
        }
    }

    /// Store the file at `source` under `key`, replacing any existing
    /// object. `source` may be moved rather than copied; callers must not
    /// use it afterwards. The object is durable once this returns.
    pub async fn put_file(&self, key: &str, source: &Path) -> Result<()> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.put_file(key, source).await,
            Backend::S3(store) => store.put_file(key, source).await,
        }
        .map_err(|error| self.error("write", key, error))
    }

    pub async fn put_bytes(&self, key: &str, bytes: Bytes) -> Result<()> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.put_bytes(key, bytes).await,
            Backend::S3(store) => store.put_bytes(key, bytes).await,
        }
        .map_err(|error| self.error("write", key, error))
    }

    /// Open an object for reading; `None` if it doesn't exist.
    pub async fn get(&self, key: &str) -> Result<Option<SizedReader>> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.get(key).await,
            Backend::S3(store) => store.get(key).await,
        }
        .map_err(|error| self.error("read", key, error))
    }

    pub async fn exists(&self, key: &str) -> Result<bool> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.exists(key).await,
            Backend::S3(store) => store.exists(key).await,
        }
        .map_err(|error| self.error("check", key, error))
    }

    /// Delete an object. Deleting something that doesn't exist is fine.
    pub async fn delete(&self, key: &str) -> Result<()> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.delete(key).await,
            Backend::S3(store) => store.delete(key).await,
        }
        .map_err(|error| self.error("delete", key, error))
    }

    /// Every object whose key starts with `prefix` (e.g. `"saves/"`).
    pub async fn list(&self, prefix: &str) -> Result<Vec<ObjectInfo>> {
        match &self.backend {
            Backend::Local(store) => store.list(prefix).await,
            Backend::S3(store) => store.list(prefix).await,
        }
        .map_err(|error| self.error("list", prefix, error))
    }

    /// Remove half-written temporary files older than `age` left by a crash.
    /// (S3 uploads are atomic; abandoned multipart uploads are best cleaned
    /// up with a bucket lifecycle rule.)
    pub async fn remove_stale_temp_files(&self, age: std::time::Duration) -> Result<()> {
        match &self.backend {
            Backend::Local(store) => store
                .remove_stale_temp_files(age)
                .await
                .map_err(|error| self.error("clean", "", error)),
            Backend::S3(_) => Ok(()),
        }
    }

    /// A short-lived link players can download `key` from directly, if this
    /// store hands those out (S3 with `redirect_downloads`).
    pub async fn download_url(
        &self,
        key: &str,
        valid_for: std::time::Duration,
    ) -> Result<Option<String>> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(_) => Ok(None),
            Backend::S3(store) => store
                .download_url(key, valid_for)
                .await
                .map_err(|error| self.error("sign a link for", key, error)),
        }
    }

    /// Cheap read-only check that the store is reachable and the
    /// credentials work.
    pub async fn ping(&self) -> Result<()> {
        self.exists("ferric-ping").await.map(|_| ())
    }

    fn error(&self, action: &str, key: &str, error: std::io::Error) -> Error {
        Error::Storage(format!(
            "storage {:?} ({}): could not {action} {key}: {error}",
            self.id,
            self.describe()
        ))
    }
}

/// All configured stores, plus which one each kind of data is written to.
#[derive(Clone)]
pub struct Stores {
    stores: Arc<HashMap<String, Store>>,
    /// Library id → id of the store holding that library's game files.
    libraries: Arc<HashMap<String, String>>,
    saves: String,
    artwork: String,
    backups: String,
}

impl Stores {
    pub fn from_config(config: &Config) -> Result<Self> {
        let mut stores = HashMap::new();
        stores.insert(
            LOCAL.to_string(),
            Store {
                id: LOCAL.to_string(),
                backend: Backend::Local(local::LocalStore::new(config.data_dir.clone())),
            },
        );
        for entry in &config.storage {
            stores.insert(entry.id.clone(), build(entry)?);
        }
        let mut libraries = HashMap::new();
        for library in &config.libraries {
            let id = match &library.storage {
                Some(id) => id.clone(),
                None => {
                    let id = format!("{LIBRARY_STORE_PREFIX}{}", library.id);
                    stores.insert(
                        id.clone(),
                        Store {
                            id: id.clone(),
                            backend: Backend::Local(local::LocalStore::new(
                                library.path.join(LIBRARY_STORE_DIR),
                            )),
                        },
                    );
                    id
                }
            };
            libraries.insert(library.id.clone(), id);
        }
        Ok(Self {
            stores: Arc::new(stores),
            libraries: Arc::new(libraries),
            saves: config.saves.storage.clone(),
            artwork: config.artwork.storage.clone(),
            backups: config.backup.storage.clone(),
        })
    }

    /// A store by id. Records naming a store that is no longer configured
    /// get a clear error instead of a silent "not found".
    pub fn get(&self, id: &str) -> Result<&Store> {
        self.stores.get(id).ok_or_else(|| {
            Error::Storage(format!(
                "storage {id:?} holds some of Ferric's data but is no longer configured; \
                 add its [[storage]] entry back (and run `ferric storage migrate` to move \
                 the data elsewhere)"
            ))
        })
    }

    pub fn all(&self) -> impl Iterator<Item = &Store> {
        let mut stores: Vec<&Store> = self.stores.values().collect();
        stores.sort_by(|a, b| a.id.cmp(&b.id));
        stores.into_iter()
    }

    /// Where new cloud save snapshots are written.
    pub fn saves(&self) -> &Store {
        &self.stores[&self.saves]
    }

    /// Where new artwork is written.
    pub fn artwork(&self) -> &Store {
        &self.stores[&self.artwork]
    }

    /// Where scheduled database backups are written.
    pub fn backups(&self) -> &Store {
        &self.stores[&self.backups]
    }

    /// The store holding a library's game files (its `storage`, or the
    /// hidden store inside its folder).
    pub fn library(&self, library_id: &str) -> Result<&Store> {
        let id = self.libraries.get(library_id).ok_or_else(|| {
            Error::Conflict(format!("library {library_id:?} is no longer configured"))
        })?;
        self.get(id)
    }

    /// The artwork store first, then every other store: artwork written
    /// before a config change is still found until it's migrated.
    pub fn artwork_search_order(&self) -> Vec<&Store> {
        let mut order = vec![self.artwork()];
        order.extend(self.all().filter(|store| store.id != self.artwork));
        order
    }
}

fn build(entry: &StorageConfig) -> Result<Store> {
    let backend = match entry.kind {
        StorageKind::Local => {
            let path = entry
                .path
                .clone()
                .ok_or_else(|| Error::Internal(format!("storage {:?} needs a path", entry.id)))?;
            Backend::Local(local::LocalStore::new(path))
        }
        StorageKind::S3 => Backend::S3(s3::S3Store::new(entry)?),
    };
    Ok(Store {
        id: entry.id.clone(),
        backend,
    })
}

/// Keys are generated by Ferric, but check them anyway: plain `/`-separated
/// components, nothing that could climb out of a local store's folder.
fn check_key(key: &str) -> Result<()> {
    let valid = !key.is_empty()
        && key.len() <= 512
        && key.split('/').all(|part| {
            crate::util::is_safe_component(part)
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        });
    if valid {
        Ok(())
    } else {
        Err(Error::Internal(format!("invalid storage key {key:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_plain_paths() {
        assert!(check_key("saves/save_abc.zip").is_ok());
        assert!(check_key("assets/ab12.png").is_ok());
        for bad in [
            "",
            "../x",
            "a//b",
            "/abs",
            ".hidden/x",
            "a/./b",
            "a b",
            "a\\b",
        ] {
            assert!(check_key(bad).is_err(), "{bad:?}");
        }
    }
}
