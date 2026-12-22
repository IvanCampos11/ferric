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
pub mod settings;
mod verify;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use time::OffsetDateTime;

pub use body::SizedReader;
pub use verify::verify_copy;

use crate::config::{Config, StorageConfig, StorageKind};
use crate::error::{Error, Result};
use sqlx::SqlitePool;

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

/// Where a store was defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The data directory, or a library's hidden store.
    BuiltIn,
    /// A `[[storage]]` entry in ferric.toml.
    Config,
    /// Added on the admin page.
    Admin,
}

/// A configured place to keep objects.
#[derive(Clone)]
pub struct Store {
    id: String,
    origin: Origin,
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    Local(local::LocalStore),
    S3(s3::S3Store),
    /// Configured, but can't be used (e.g. its secret can't be decrypted).
    Broken {
        location: String,
        problem: String,
    },
}

impl Store {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn origin(&self) -> Origin {
        self.origin
    }

    pub fn is_local(&self) -> bool {
        matches!(self.backend, Backend::Local(_))
    }

    /// Refuse to write `needed` bytes into a local store if that would leave
    /// the disk nearly full. Buckets aren't checked.
    pub fn ensure_room(&self, needed: u64, min_free_mib: u64) -> Result<()> {
        match &self.backend {
            Backend::Local(store) => crate::util::ensure_free(store.root(), needed, min_free_mib),
            _ => Ok(()),
        }
    }

    /// Free disk space under a local store (`None` for buckets).
    pub fn free_space(&self) -> Option<u64> {
        match &self.backend {
            Backend::Local(store) => crate::util::free_space(store.root()),
            _ => None,
        }
    }

    /// Why the store can't be used at all, if that's the case.
    pub fn problem(&self) -> Option<&str> {
        match &self.backend {
            Backend::Broken { problem, .. } => Some(problem),
            _ => None,
        }
    }

    /// Human-readable location for logs and the admin page (no secrets).
    pub fn describe(&self) -> String {
        match &self.backend {
            Backend::Local(store) => store.describe(),
            Backend::S3(store) => store.describe(),
            Backend::Broken { location, .. } => location.clone(),
        }
    }

    fn broken(&self) -> Option<Error> {
        match &self.backend {
            Backend::Broken { problem, .. } => Some(Error::Storage(format!(
                "storage {:?} can't be used: {problem}",
                self.id
            ))),
            _ => None,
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
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("write", key, error))
    }

    pub async fn put_bytes(&self, key: &str, bytes: Bytes) -> Result<()> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.put_bytes(key, bytes).await,
            Backend::S3(store) => store.put_bytes(key, bytes).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("write", key, error))
    }

    /// Open an object for reading; `None` if it doesn't exist.
    pub async fn get(&self, key: &str) -> Result<Option<SizedReader>> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.get(key).await,
            Backend::S3(store) => store.get(key).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("read", key, error))
    }

    /// Open bytes `start..end` of an object; `None` if it doesn't exist.
    /// Fails if the object is shorter than `end`.
    pub async fn get_range(&self, key: &str, start: u64, end: u64) -> Result<Option<SizedReader>> {
        check_key(key)?;
        if start >= end {
            return Err(Error::Internal(format!(
                "empty range {start}..{end} of {key}"
            )));
        }
        match &self.backend {
            Backend::Local(store) => store.get_range(key, start, end).await,
            Backend::S3(store) => store.get_range(key, start, end).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("read", key, error))
    }

    pub async fn exists(&self, key: &str) -> Result<bool> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.exists(key).await,
            Backend::S3(store) => store.exists(key).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("check", key, error))
    }

    /// Delete an object. Deleting something that doesn't exist is fine.
    pub async fn delete(&self, key: &str) -> Result<()> {
        check_key(key)?;
        match &self.backend {
            Backend::Local(store) => store.delete(key).await,
            Backend::S3(store) => store.delete(key).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
        }
        .map_err(|error| self.error("delete", key, error))
    }

    /// Every object whose key starts with `prefix` (e.g. `"saves/"`).
    pub async fn list(&self, prefix: &str) -> Result<Vec<ObjectInfo>> {
        match &self.backend {
            Backend::Local(store) => store.list(prefix).await,
            Backend::S3(store) => store.list(prefix).await,
            Backend::Broken { .. } => return Err(self.broken().expect("broken")),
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
            Backend::S3(_) | Backend::Broken { .. } => Ok(()),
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
            Backend::Broken { .. } => Err(self.broken().expect("broken")),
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

/// All configured stores, plus which one each kind of data goes to.
///
/// Rebuilt with [`Stores::reload`] when stores or choices change on the
/// admin page; work already in progress keeps the stores it started with.
#[derive(Clone)]
pub struct Stores {
    current: Arc<RwLock<Arc<Registry>>>,
}

struct Registry {
    stores: HashMap<String, Store>,
    /// Library id → store holding its game files.
    libraries: HashMap<String, String>,
    /// Library id → its chosen storage (`None`: served from folders).
    library_choice: HashMap<String, Option<String>>,
    saves: String,
    artwork: String,
    backups: String,
}

/// Which store each kind of data goes to.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Assignments {
    pub saves: String,
    pub artwork: String,
    pub backups: String,
    /// `(library id, chosen storage)`; `None` = served from its folders.
    pub libraries: Vec<(String, Option<String>)>,
}

impl Stores {
    /// Build from ferric.toml plus the stores and choices saved on the
    /// admin page.
    pub async fn load(pool: &SqlitePool, config: &Config) -> Result<Self> {
        let registry = build_registry(pool, config).await?;
        Ok(Self {
            current: Arc::new(RwLock::new(Arc::new(registry))),
        })
    }

    /// Pick up changes made on the admin page.
    pub async fn reload(&self, pool: &SqlitePool, config: &Config) -> Result<()> {
        let registry = build_registry(pool, config).await?;
        *self
            .current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(registry);
        Ok(())
    }

    fn registry(&self) -> Arc<Registry> {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// A store by id. Records naming a store that is no longer configured
    /// get a clear error instead of a silent "not found".
    pub fn get(&self, id: &str) -> Result<Store> {
        self.registry().stores.get(id).cloned().ok_or_else(|| {
            Error::Storage(format!(
                "storage {id:?} holds some of Ferric's data but is no longer configured; \
                 add it back (and run `ferric storage migrate` to move the data elsewhere)"
            ))
        })
    }

    pub fn all(&self) -> Vec<Store> {
        let mut stores: Vec<Store> = self.registry().stores.values().cloned().collect();
        stores.sort_by(|a, b| a.id.cmp(&b.id));
        stores
    }

    /// Where new cloud save snapshots are written.
    pub fn saves(&self) -> Store {
        let registry = self.registry();
        registry.stores[&registry.saves].clone()
    }

    /// Where new artwork is written.
    pub fn artwork(&self) -> Store {
        let registry = self.registry();
        registry.stores[&registry.artwork].clone()
    }

    /// Where scheduled database backups are written.
    pub fn backups(&self) -> Store {
        let registry = self.registry();
        registry.stores[&registry.backups].clone()
    }

    /// The store holding a library's game files (its storage, or the
    /// hidden store inside its folder).
    pub fn library(&self, library_id: &str) -> Result<Store> {
        let registry = self.registry();
        let id = registry.libraries.get(library_id).ok_or_else(|| {
            Error::Conflict(format!("library {library_id:?} is no longer configured"))
        })?;
        registry
            .stores
            .get(id)
            .cloned()
            .ok_or_else(|| Error::Internal(format!("storage {id:?} is missing")))
    }

    /// The storage chosen for a library's game files; `None` means they're
    /// served from its folders.
    pub fn library_storage(&self, library_id: &str) -> Option<String> {
        self.registry()
            .library_choice
            .get(library_id)
            .cloned()
            .flatten()
    }

    pub fn assignments(&self) -> Assignments {
        let registry = self.registry();
        let mut libraries: Vec<(String, Option<String>)> = registry
            .library_choice
            .iter()
            .map(|(library, choice)| (library.clone(), choice.clone()))
            .collect();
        libraries.sort();
        Assignments {
            saves: registry.saves.clone(),
            artwork: registry.artwork.clone(),
            backups: registry.backups.clone(),
            libraries,
        }
    }

    /// The artwork store first, then every other store: artwork written
    /// before a change of store is still found until it's migrated.
    pub fn artwork_search_order(&self) -> Vec<Store> {
        let artwork = self.artwork();
        let mut order = vec![artwork.clone()];
        order.extend(
            self.all()
                .into_iter()
                .filter(|store| store.id != artwork.id),
        );
        order
    }
}

async fn build_registry(pool: &SqlitePool, config: &Config) -> Result<Registry> {
    let mut stores = HashMap::new();
    stores.insert(
        LOCAL.to_string(),
        Store {
            id: LOCAL.to_string(),
            origin: Origin::BuiltIn,
            backend: Backend::Local(local::LocalStore::new(config.data_dir.clone())),
        },
    );
    for entry in &config.storage {
        stores.insert(entry.id.clone(), build(entry, Origin::Config)?);
    }
    let backends = settings::list_backends(pool).await?;
    if !backends.is_empty() {
        let key = crate::secrets::SecretKey::load_or_create(&config.data_dir)?;
        for backend in backends {
            if stores.contains_key(&backend.id) {
                tracing::warn!(id = %backend.id, "a storage added on the admin page has the same id as one in ferric.toml; using ferric.toml's");
                continue;
            }
            let store = match backend.to_config(&key) {
                Ok(entry) => match build(&entry, Origin::Admin) {
                    Ok(store) => store,
                    Err(error) => broken(&backend, error.to_string()),
                },
                Err(problem) => broken(&backend, problem),
            };
            stores.insert(backend.id.clone(), store);
        }
    }

    let chosen = settings::all(pool).await?;
    let pick = |setting: &str, default: &str| -> Result<String> {
        let id = chosen.get(setting).map(String::as_str).unwrap_or(default);
        if stores.contains_key(id) {
            Ok(id.to_string())
        } else {
            Err(Error::Internal(format!(
                "{setting} = {id:?}, but there is no storage with that id \
                 (add a [[storage]] entry or choose another on the admin page)"
            )))
        }
    };
    let saves = pick(settings::SAVES, &config.saves.storage)?;
    let artwork = pick(settings::ARTWORK, &config.artwork.storage)?;
    let backups = pick(settings::BACKUP, &config.backup.storage)?;

    let mut libraries = HashMap::new();
    let mut library_choice = HashMap::new();
    for library in &config.libraries {
        let choice = match chosen.get(&settings::library_key(&library.id)) {
            Some(value) if value.is_empty() => None,
            Some(value) => Some(value.clone()),
            None => library.storage.clone(),
        };
        let id = match &choice {
            Some(id) if stores.contains_key(id) => id.clone(),
            Some(id) => {
                return Err(Error::Internal(format!(
                    "library {:?} uses storage {id:?}, but there is no storage with that id",
                    library.id
                )))
            }
            None => {
                let id = format!("{LIBRARY_STORE_PREFIX}{}", library.id);
                stores.insert(
                    id.clone(),
                    Store {
                        id: id.clone(),
                        origin: Origin::BuiltIn,
                        backend: Backend::Local(local::LocalStore::new(
                            library.path.join(LIBRARY_STORE_DIR),
                        )),
                    },
                );
                id
            }
        };
        libraries.insert(library.id.clone(), id);
        library_choice.insert(library.id.clone(), choice);
    }
    Ok(Registry {
        stores,
        libraries,
        library_choice,
        saves,
        artwork,
        backups,
    })
}

fn broken(backend: &settings::Backend, problem: String) -> Store {
    tracing::error!(storage = %backend.id, %problem, "storage can't be used");
    Store {
        id: backend.id.clone(),
        origin: Origin::Admin,
        backend: Backend::Broken {
            location: backend.describe(),
            problem,
        },
    }
}

/// Build a store from a config entry (for checking one before saving it).
pub fn build(entry: &StorageConfig, origin: Origin) -> Result<Store> {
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
        origin,
        backend,
    })
}

/// Write, read back and delete a small object: proves a store works.
pub async fn check(store: &Store) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let key = format!("ferric-check/{}.txt", crate::util::new_id("check"));
    let payload = format!("ferric storage check {key}");
    store.put_bytes(&key, Bytes::from(payload.clone())).await?;
    let mut read_back = String::new();
    let Some(mut reader) = store.get(&key).await? else {
        return Err(Error::Storage(
            "wrote a test object but couldn't find it again".into(),
        ));
    };
    reader.read_to_string(&mut read_back).await?;
    store.delete(&key).await?;
    if read_back != payload {
        return Err(Error::Storage(
            "read back different bytes than were written".into(),
        ));
    }
    Ok(())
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
