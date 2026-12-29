//! `[metadata]` settings.

use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    /// Fetch descriptions, artwork and save locations from PCGamingWiki and
    /// the Steam store when games are imported. This sends game titles to
    /// those services (and to SteamGridDB when it has a key); turn it off for
    /// a fully offline server.
    pub enabled: bool,
    /// SteamGridDB API key. When set, covers and banners come from SteamGridDB
    /// first. `FERRIC_STEAMGRIDDB_API_KEY` overrides it.
    pub steamgriddb_api_key: Option<String>,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            steamgriddb_api_key: None,
        }
    }
}

/// Keeps the key out of logs that print the configuration.
impl std::fmt::Debug for MetadataConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetadataConfig")
            .field("enabled", &self.enabled)
            .field(
                "steamgriddb_api_key",
                &self.steamgriddb_api_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl MetadataConfig {
    /// Apply `FERRIC_STEAMGRIDDB_API_KEY` (passed in, so tests needn't touch
    /// the process environment). An empty variable leaves the file's value, so
    /// container files can pass it through unset.
    pub fn apply_env(&mut self, key: Option<String>) {
        if let Some(key) = key.filter(|key| !key.trim().is_empty()) {
            self.steamgriddb_api_key = Some(key);
        }
    }

    /// The SteamGridDB key, if one is set.
    pub fn steamgriddb_key(&self) -> Option<&str> {
        self.steamgriddb_api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_optional_and_never_printed() {
        let mut config = MetadataConfig::default();
        assert_eq!(config.steamgriddb_key(), None);
        config.steamgriddb_api_key = Some("  ".into());
        assert_eq!(config.steamgriddb_key(), None);

        config.apply_env(Some(" secret-key \n".into()));
        assert_eq!(config.steamgriddb_key(), Some("secret-key"));
        config.apply_env(Some(String::new()));
        config.apply_env(None);
        assert_eq!(config.steamgriddb_key(), Some("secret-key"));
        assert!(!format!("{config:?}").contains("secret-key"));
    }
}
