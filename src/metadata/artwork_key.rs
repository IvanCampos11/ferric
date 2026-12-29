//! The SteamGridDB API key in use. One saved on the admin page wins over the
//! configured one (`ferric.toml` or `FERRIC_STEAMGRIDDB_API_KEY`). It's kept
//! in the `settings` table, encrypted with `secret.key`, and changes apply
//! without a restart. The key is never printed or sent back to the browser.

use std::path::Path;
use std::sync::{Arc, RwLock};

use serde::Serialize;
use sqlx::SqlitePool;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::secrets::SecretKey;
use crate::storage::settings;

/// The `settings` row holding the encrypted key.
pub const SETTING: &str = "metadata.steamgriddb_api_key";
const MAX_LEN: usize = 200;

/// Where the key in use comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    Admin,
    Config,
    Missing,
}

#[derive(Clone)]
enum Saved {
    Nothing,
    Key(String),
    /// A row that `secret.key` can't decrypt (e.g. a restored database).
    Unreadable,
}

/// Shared handle: clones see changes made through any of them.
#[derive(Clone)]
pub struct SteamGridDbKey {
    configured: Option<String>,
    saved: Arc<RwLock<Saved>>,
}

impl SteamGridDbKey {
    /// A handle with nothing saved, only the configured key (if any).
    pub fn configured(key: Option<&str>) -> Self {
        Self {
            configured: key.map(str::to_string),
            saved: Arc::new(RwLock::new(Saved::Nothing)),
        }
    }

    pub async fn load(pool: &SqlitePool, config: &Config) -> Result<Self> {
        let key = Self::configured(config.metadata.steamgriddb_key());
        let sealed: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(SETTING)
            .fetch_optional(pool)
            .await?;
        if let Some(sealed) = sealed {
            // Artwork is optional: a bad key file mustn't stop the server.
            let opened = SecretKey::load_or_create(&config.data_dir)
                .ok()
                .and_then(|secret| secret.decrypt(&sealed));
            match opened {
                Some(opened) => key.replace(Saved::Key(opened)),
                None => {
                    tracing::warn!(
                        "the saved SteamGridDB key can't be decrypted (was the database \
                         restored without secret.key?); enter it again under Admin, Artwork"
                    );
                    key.replace(Saved::Unreadable);
                }
            }
        }
        Ok(key)
    }

    /// The key to use now.
    pub fn get(&self) -> Option<String> {
        match self.saved() {
            Saved::Key(key) => Some(key),
            Saved::Nothing | Saved::Unreadable => self.configured.clone(),
        }
    }

    pub fn source(&self) -> KeySource {
        match self.saved() {
            Saved::Key(_) => KeySource::Admin,
            _ if self.configured.is_some() => KeySource::Config,
            _ => KeySource::Missing,
        }
    }

    /// Whether there is something on the admin side to remove.
    pub fn is_saved(&self) -> bool {
        !matches!(self.saved(), Saved::Nothing)
    }

    pub fn is_unreadable(&self) -> bool {
        matches!(self.saved(), Saved::Unreadable)
    }

    /// Encrypt and store a key entered on the admin page, and start using it.
    pub async fn save(&self, pool: &SqlitePool, data_dir: &Path, entered: &str) -> Result<()> {
        let key = entered.trim();
        if key.is_empty() {
            return Err(Error::bad_request("enter the API key"));
        }
        // It goes into an HTTP header. The message mustn't repeat the input.
        if key.len() > MAX_LEN || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Error::bad_request(
                "that doesn't look like an API key; nothing was saved",
            ));
        }
        let sealed = SecretKey::load_or_create(data_dir)?.encrypt(key)?;
        settings::set(pool, SETTING, &sealed).await?;
        self.replace(Saved::Key(key.to_string()));
        Ok(())
    }

    /// Forget the saved key; the configured one (if any) applies again.
    pub async fn remove(&self, pool: &SqlitePool) -> Result<()> {
        sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(SETTING)
            .execute(pool)
            .await?;
        self.replace(Saved::Nothing);
        Ok(())
    }

    fn saved(&self) -> Saved {
        self.saved
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn replace(&self, saved: Saved) {
        *self
            .saved
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = saved;
    }
}
