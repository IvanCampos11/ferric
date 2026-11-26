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
    /// Game library folders. Layout: `<path>/<game folder>/<version folder>/...`
    #[serde(rename = "library")]
    pub libraries: Vec<LibraryConfig>,
    /// How manifests split files into chunks and packs. Not settable from the
    /// file: changing it would invalidate every client's partial downloads.
    /// Tests shrink it.
    #[serde(skip)]
    pub manifest_layout: crate::library::manifest::Layout,
    /// Size of upload parts sent by desktop clients. Tests shrink it.
    #[serde(skip)]
    pub upload_part_size: u64,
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
}

impl Default for SavesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_snapshot_mib: 256,
            keep: 10,
        }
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
    pub path: PathBuf,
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
            libraries: Vec::new(),
            manifest_layout: crate::library::manifest::Layout::default(),
            upload_part_size: crate::uploads::DEFAULT_PART_SIZE,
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
        Ok(())
    }

    pub fn validate(&mut self) -> Result<(), ConfigError> {
        self.server.public_url = self.server.public_url.trim_end_matches('/').to_string();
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

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("ferric.db")
    }

    /// Where cover art and other images are stored.
    pub fn assets_dir(&self) -> PathBuf {
        self.data_dir.join("assets")
    }

    pub fn saves_dir(&self) -> PathBuf {
        self.data_dir.join("saves")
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
    fn rejects_unknown_keys() {
        assert!(Config::from_toml("[server]\nprot = 1").is_err());
    }
}
