//! Configuration: one TOML file plus a few `FERRIC_*` environment overrides.
//!
//! Lookup order for the file: `--config <path>`, then `$FERRIC_CONFIG`, then
//! `./ferric.toml` if it exists. With no file at all, defaults are used.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config file {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("invalid value for {name}: {value}")]
    Env { name: &'static str, value: String },
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where the database (and anything else Ferric owns) lives.
    pub data_dir: PathBuf,
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub scan: ScanConfig,
    pub metadata: MetadataConfig,
    pub saves: SavesConfig,
    /// Deleted games and users wait in the trash before they are removed.
    pub trash: TrashConfig,
    pub artwork: ArtworkConfig,
    pub backup: BackupConfig,
    pub integrity: IntegrityConfig,
    pub notifications: crate::notify::NotificationsConfig,
    /// Problem reports from desktop clients (see `reports`).
    pub reports: crate::reports::ReportsConfig,
    /// Extra places to keep data: local folders or S3-compatible buckets.
    /// The built-in store `local` (the data directory) always exists.
    pub storage: Vec<StorageConfig>,
    /// Game library folders. Layout: `<path>/<game folder>/<version folder>/...`
    #[serde(rename = "library")]
    pub libraries: Vec<LibraryConfig>,
    /// How manifests split files into chunks and packs. Not settable from the
    /// file: changing it would invalidate every client's partial downloads.
    /// Tests shrink it.
    #[serde(skip)]
    pub manifest_layout: crate::library::manifest::Layout,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// Externally visible base URL, used for links shown to users and clients.
    /// If it starts with `https://`, session cookies are marked `Secure`.
    pub public_url: String,
    /// Header holding the real client IP when running behind a reverse proxy
    /// (e.g. `X-Real-IP`). Leave unset when exposed directly, otherwise
    /// clients can spoof their IP and dodge rate limits.
    pub ip_header: Option<String>,
    pub templates_dir: PathBuf,
    pub static_dir: PathBuf,
    /// Refuse uploads, cloud saves and copies into local folders that would
    /// leave less than this much free disk space, in MiB. Keeps a full disk
    /// from taking the database down with it.
    pub min_free_mib: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub session_ttl_days: i64,
    pub invite_ttl_days: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanConfig {
    /// Minutes between automatic library scans. 0 disables them (the admin
    /// page's "Scan now" button still works).
    pub interval_minutes: u64,
    /// Import folders that carry a `ferric.version.toml` / `ferric.game.toml`
    /// automatically during scheduled scans.
    pub auto_import: bool,
    /// A version folder is only auto-imported once nothing in it has changed
    /// for this many seconds, so a game that's still being copied in isn't
    /// indexed half-way.
    pub settle_seconds: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    /// Fetch descriptions, artwork and save locations from PCGamingWiki and
    /// the Steam store when games are imported. This sends game titles to
    /// those services; turn it off for a fully offline server.
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavesConfig {
    /// Let desktop clients back up and sync save games to this server.
    pub enabled: bool,
    /// Largest save snapshot (one zip) a client may upload, in MiB.
    pub max_snapshot_mib: u64,
    /// Snapshots kept per player and game; older ones are deleted.
    pub keep: u32,
    /// Store new snapshots here (a `[[storage]]` id, or `local`).
    pub storage: String,
    /// Most cloud save data one player may keep, in MiB (0 = no limit).
    pub quota_mib: u64,
}

impl Default for SavesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_snapshot_mib: 256,
            keep: 10,
            storage: crate::storage::LOCAL.into(),
            quota_mib: 2048,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrashConfig {
    /// Days a deleted game or user stays in the trash (Admin → Trash) before
    /// the cleanup removes it for good. 0 removes it at the next cleanup.
    pub keep_days: u32,
}

impl Default for TrashConfig {
    fn default() -> Self {
        Self { keep_days: 30 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArtworkConfig {
    /// Store cover art and banners here (a `[[storage]]` id, or `local`).
    pub storage: String,
}

impl Default for ArtworkConfig {
    fn default() -> Self {
        Self {
            storage: crate::storage::LOCAL.into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupConfig {
    /// Hours between automatic database backups. 0 turns them off.
    pub interval_hours: u64,
    /// Automatic backups kept; older ones are deleted.
    pub keep: u32,
    /// Store backups here (a `[[storage]]` id, or `local`). Pick a store on
    /// another machine (e.g. a bucket) so a dead disk doesn't take both.
    pub storage: String,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            interval_hours: 24,
            keep: 7,
            storage: crate::storage::LOCAL.into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IntegrityConfig {
    /// Hours between integrity checks (re-hashing stored game files, cloud
    /// saves and artwork). 0 turns the schedule off; "Check now" still works.
    pub interval_hours: u64,
    /// Read speed limit while checking, in MiB/s, so it doesn't hog the disk.
    pub max_mib_per_second: u64,
    /// Share of bucket objects (game data, saves, artwork) downloaded and
    /// re-hashed each check, in percent. 0 = only check they exist.
    pub sample_percent: f64,
    /// Most MiB downloaded from buckets for that sample per check.
    pub sample_max_mib: u64,
}

impl Default for IntegrityConfig {
    fn default() -> Self {
        Self {
            interval_hours: 168,
            max_mib_per_second: 50,
            sample_percent: 1.0,
            sample_max_mib: 512,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageKind {
    Local,
    S3,
}

/// One `[[storage]]` entry.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Name other settings refer to. Don't rename it while it holds data.
    pub id: String,
    pub kind: StorageKind,
    /// `local`: the folder to use.
    pub path: Option<PathBuf>,
    /// `s3`: bucket name.
    pub bucket: Option<String>,
    /// `s3`: region (default `us-east-1`; many providers ignore it).
    pub region: Option<String>,
    /// `s3`: endpoint URL for providers other than AWS, e.g.
    /// `https://s3.us-west-004.backblazeb2.com`.
    pub endpoint: Option<String>,
    /// `s3`: credentials. Prefer the environment variables
    /// `FERRIC_STORAGE_<ID>_ACCESS_KEY_ID` / `..._SECRET_ACCESS_KEY`.
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    /// `s3`: keep Ferric's objects under this folder of the bucket.
    pub prefix: Option<String>,
    /// `s3`: `bucket.endpoint/key` URLs instead of `endpoint/bucket/key`.
    #[serde(default)]
    pub virtual_hosted_style: bool,
    /// `s3`: allow a plain `http://` endpoint (e.g. MinIO on your LAN).
    #[serde(default)]
    pub allow_http: bool,
    /// `s3`: send players straight to the bucket (short-lived signed links)
    /// for game downloads, so the bytes don't pass through this server.
    /// Turn off if players can't reach the endpoint (e.g. a LAN-only MinIO).
    #[serde(default = "default_true")]
    pub redirect_downloads: bool,
}

fn default_true() -> bool {
    true
}

impl std::fmt::Debug for StorageConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageConfig")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("path", &self.path)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("prefix", &self.prefix)
            .field("redirect_downloads", &self.redirect_downloads)
            .field(
                "credentials",
                &self.secret_access_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl SavesConfig {
    pub fn max_snapshot_bytes(&self) -> u64 {
        self.max_snapshot_mib.saturating_mul(1024 * 1024)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryConfig {
    /// Stable identifier stored in the database. Don't change it once games
    /// have been imported from this library.
    pub id: String,
    /// Folder of game folders. With `storage` set it is only where new
    /// games are imported from (and can be empty).
    pub path: PathBuf,
    /// Keep this library's game files in a store (a `[[storage]]` id):
    /// imported folders are copied in, uploads go straight there, and
    /// players download from it. Without it, games are served from their
    /// folders and uploads are kept in a hidden folder inside `path`.
    pub storage: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("data"),
            server: ServerConfig::default(),
            auth: AuthConfig::default(),
            scan: ScanConfig::default(),
            metadata: MetadataConfig::default(),
            saves: SavesConfig::default(),
            trash: TrashConfig::default(),
            artwork: ArtworkConfig::default(),
            backup: BackupConfig::default(),
            integrity: IntegrityConfig::default(),
            notifications: Default::default(),
            reports: Default::default(),
            storage: Vec::new(),
            libraries: Vec::new(),
            manifest_layout: crate::library::manifest::Layout::default(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8080,
            public_url: "http://localhost:8080".into(),
            ip_header: None,
            templates_dir: PathBuf::from("templates"),
            static_dir: PathBuf::from("static"),
            min_free_mib: 1024,
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_ttl_days: 30,
            invite_ttl_days: 7,
        }
    }
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            interval_minutes: 15,
            auto_import: true,
            settle_seconds: 120,
        }
    }
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Config {
    pub fn load(explicit_path: Option<&Path>) -> Result<Self, ConfigError> {
        let path = explicit_path
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("FERRIC_CONFIG").map(PathBuf::from))
            .or_else(|| {
                let default = PathBuf::from("ferric.toml");
                default.exists().then_some(default)
            });

        let mut config = match path {
            Some(path) => {
                let text = std::fs::read_to_string(&path).map_err(|source| ConfigError::Read {
                    path: path.clone(),
                    source,
                })?;
                Self::from_toml(&text).map_err(|source| ConfigError::Parse { path, source })?
            }
            None => Self::default(),
        };

        config.apply_env()?;
        config.validate()?;
        Ok(config)
    }

    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    fn apply_env(&mut self) -> Result<(), ConfigError> {
        if let Ok(value) = std::env::var("FERRIC_DATA_DIR") {
            self.data_dir = value.into();
        }
        if let Ok(value) = std::env::var("FERRIC_HOST") {
            self.server.host = value;
        }
        if let Ok(value) = std::env::var("FERRIC_PORT") {
            self.server.port = value.parse().map_err(|_| ConfigError::Env {
                name: "FERRIC_PORT",
                value,
            })?;
        }
        if let Ok(value) = std::env::var("FERRIC_PUBLIC_URL") {
            self.server.public_url = value;
        }
        self.notifications
            .apply_env(std::env::var("FERRIC_WEBHOOK_URL").ok());
        // Keep bucket credentials out of the config file if you like:
        // FERRIC_STORAGE_<ID>_ACCESS_KEY_ID / FERRIC_STORAGE_<ID>_SECRET_ACCESS_KEY
        for storage in &mut self.storage {
            let name = storage.id.to_ascii_uppercase().replace('-', "_");
            if let Ok(value) = std::env::var(format!("FERRIC_STORAGE_{name}_ACCESS_KEY_ID")) {
                storage.access_key_id = Some(value);
            }
            if let Ok(value) = std::env::var(format!("FERRIC_STORAGE_{name}_SECRET_ACCESS_KEY")) {
                storage.secret_access_key = Some(value);
            }
        }
        Ok(())
    }

    pub fn validate(&mut self) -> Result<(), ConfigError> {
        self.server.public_url = self.server.public_url.trim_end_matches('/').to_string();
        self.notifications.validate()?;
        self.reports.validate()?;
        if !self.server.public_url.starts_with("http://")
            && !self.server.public_url.starts_with("https://")
        {
            return Err(ConfigError::Invalid(
                "server.public_url must start with http:// or https://".into(),
            ));
        }
        if self.auth.session_ttl_days < 1 || self.auth.invite_ttl_days < 1 {
            return Err(ConfigError::Invalid(
                "auth ttl values must be at least 1 day".into(),
            ));
        }

        if self.saves.keep < 1 || self.saves.max_snapshot_mib < 1 {
            return Err(ConfigError::Invalid(
                "saves.keep and saves.max_snapshot_mib must be at least 1".into(),
            ));
        }

        self.validate_storage()?;

        let mut seen = HashSet::new();
        for library in &self.libraries {
            let valid_id = !library.id.is_empty()
                && library
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !valid_id {
                return Err(ConfigError::Invalid(format!(
                    "library id {:?} must be non-empty and contain only letters, digits, '-' or '_'",
                    library.id
                )));
            }
            if !seen.insert(library.id.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "library id {:?} is used more than once",
                    library.id
                )));
            }
        }
        Ok(())
    }

    fn validate_storage(&self) -> Result<(), ConfigError> {
        let mut ids = HashSet::from([crate::storage::LOCAL]);
        for storage in &self.storage {
            let valid_id = !storage.id.is_empty()
                && storage
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !valid_id {
                return Err(ConfigError::Invalid(format!(
                    "storage id {:?} must be non-empty and contain only letters, digits, '-' or '_'",
                    storage.id
                )));
            }
            if !ids.insert(storage.id.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "storage id {:?} is used more than once (\"local\" is built in)",
                    storage.id
                )));
            }
            if storage.id.starts_with(crate::storage::LIBRARY_STORE_PREFIX) {
                return Err(ConfigError::Invalid(format!(
                    "storage id {:?}: ids starting with {:?} are reserved",
                    storage.id,
                    crate::storage::LIBRARY_STORE_PREFIX
                )));
            }
            let problem = match storage.kind {
                StorageKind::Local if storage.path.is_none() => {
                    Some("a local storage needs `path`")
                }
                StorageKind::S3 if storage.bucket.is_none() => Some("an s3 storage needs `bucket`"),
                StorageKind::S3
                    if storage
                        .endpoint
                        .as_deref()
                        .is_some_and(|endpoint| endpoint.starts_with("http://"))
                        && !storage.allow_http =>
                {
                    Some("the endpoint is plain http://; set allow_http = true if that's intended")
                }
                _ => None,
            };
            if let Some(problem) = problem {
                return Err(ConfigError::Invalid(format!(
                    "storage {:?}: {problem}",
                    storage.id
                )));
            }
        }
        // Which stores saves, artwork, backups and libraries use is checked
        // when the stores are built: they can also be added on the admin page.
        if self.backup.keep < 1 {
            return Err(ConfigError::Invalid(
                "backup.keep must be at least 1".into(),
            ));
        }
        Ok(())
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("ferric.db")
    }

    /// Scratch space for files on their way into a store.
    pub fn temp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn secure_cookies(&self) -> bool {
        self.server.public_url.starts_with("https://")
    }

    pub fn library(&self, id: &str) -> Option<&LibraryConfig> {
        self.libraries.iter().find(|library| library.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        let mut config = Config::from_toml("").unwrap();
        config.validate().unwrap();
        assert_eq!(config.server.port, 8080);
        assert!(config.libraries.is_empty());
        assert!(!config.secure_cookies());
    }

    #[test]
    fn parses_libraries_and_trims_public_url() {
        let mut config = Config::from_toml(
            r#"
            [server]
            public_url = "https://games.example.com/"

            [[library]]
            id = "main"
            path = "/srv/games"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.server.public_url, "https://games.example.com");
        assert!(config.secure_cookies());
        assert_eq!(
            config.library("main").unwrap().path,
            Path::new("/srv/games")
        );
    }

    #[test]
    fn rejects_duplicate_library_ids() {
        let mut config = Config::from_toml(
            r#"
            [[library]]
            id = "a"
            path = "/x"
            [[library]]
            id = "a"
            path = "/y"
            "#,
        )
        .unwrap();
        assert!(config.validate().is_err());
    }

    #[test]
    fn storage_entries_are_validated() {
        let mut config = Config::from_toml(
            r#"
            [saves]
            storage = "b2"
            [backup]
            storage = "nas"

            [[storage]]
            id = "b2"
            kind = "s3"
            bucket = "games"
            endpoint = "https://s3.us-west-004.backblazeb2.com"
            secret_access_key = "very-secret"

            [[storage]]
            id = "nas"
            kind = "local"
            path = "/mnt/nas/ferric"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.artwork.storage, "local");
        // Secrets never show up in debug output (e.g. logs).
        assert!(!format!("{config:?}").contains("very-secret"));

        for bad in [
            "[[storage]]\nid = \"local\"\nkind = \"local\"\npath = \"/x\"",
            "[[storage]]\nid = \"x\"\nkind = \"local\"",
            "[[storage]]\nid = \"x\"\nkind = \"s3\"",
            "[[storage]]\nid = \"x\"\nkind = \"s3\"\nbucket = \"b\"\nendpoint = \"http://minio:9000\"",
            "[[storage]]\nid = \"bad id\"\nkind = \"local\"\npath = \"/x\"",
        ] {
            let mut config = Config::from_toml(bad).unwrap();
            assert!(config.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::from_toml("[server]\nprot = 1").is_err());
    }
}
