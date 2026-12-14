//! Optional description files that let scans import folders without clicks.
//!
//! `<Game>/<Version>/ferric.version.toml`:
//! ```toml
//! platform = "linux"            # windows | linux | macos, or a console:
//!                               # switch | gamecube | wii | nes | snes | n64 | gb | gbc
//!                               # | gba | nds | genesis | ps1 | ps2 | psp
//! # For consoles, `launch` is the ROM / disc image file the emulator opens.
//! launch = "bin/game.x86_64"    # relative to the version folder
//! setup = "redist/setup.sh"     # optional, run once after install
//! channel = "stable"            # optional: stable | beta
//! current = true                # optional: become the current version once indexed
//! ```
//!
//! `<Game>/ferric.game.toml` (all optional):
//! ```toml
//! title = "Celeste"
//! pcgamingwiki = "Celeste"      # exact PCGamingWiki page, for metadata
//! steam_app_id = 504230
//! title_id = "GALE01"           # consoles: title / game / disc ID, used to find saves
//! ```

use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::{Channel, Platform};

pub const VERSION_FILE: &str = "ferric.version.toml";
pub const GAME_FILE: &str = "ferric.game.toml";
const MAX_SPEC_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionSpec {
    pub platform: Platform,
    pub launch: String,
    pub setup: Option<String>,
    #[serde(default)]
    pub channel: Channel,
    #[serde(default = "default_true")]
    pub current: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameSpec {
    pub title: Option<String>,
    pub pcgamingwiki: Option<String>,
    pub steam_app_id: Option<u32>,
    pub title_id: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Read `<dir>/<file>` if it exists. Errors are human-readable strings
/// (shown on the admin page), e.g. a typo in the TOML.
async fn read_spec<T: DeserializeOwned>(dir: &Path, file: &str) -> Result<Option<T>, String> {
    let path = dir.join(file);
    let metadata = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if metadata.len() > MAX_SPEC_BYTES {
        return Err(format!("{}: file is too large", path.display()));
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|error| format!("{}: {error}", path.display()))?;
    toml::from_str(&text)
        .map(Some)
        .map_err(|error| format!("{}: {}", path.display(), error.message()))
}

pub async fn read_version_spec(dir: &Path) -> Result<Option<VersionSpec>, String> {
    read_spec(dir, VERSION_FILE).await
}

pub async fn read_game_spec(dir: &Path) -> Result<Option<GameSpec>, String> {
    read_spec(dir, GAME_FILE).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_version_spec_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_version_spec(dir.path()).await.unwrap().is_none());

        std::fs::write(
            dir.path().join(VERSION_FILE),
            "platform = \"windows\"\nlaunch = \"Game.exe\"\n",
        )
        .unwrap();
        let spec = read_version_spec(dir.path()).await.unwrap().unwrap();
        assert_eq!(spec.platform, Platform::Windows);
        assert_eq!(spec.channel, Channel::Stable);
        assert!(spec.current);
    }

    #[tokio::test]
    async fn reports_bad_specs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(VERSION_FILE),
            "platform = \"amiga\"\nlaunch = \"x\"",
        )
        .unwrap();
        let error = read_version_spec(dir.path()).await.unwrap_err();
        assert!(error.contains(VERSION_FILE), "{error}");

        std::fs::write(dir.path().join(GAME_FILE), "titel = \"typo\"").unwrap();
        assert!(read_game_spec(dir.path()).await.is_err());
    }
}
