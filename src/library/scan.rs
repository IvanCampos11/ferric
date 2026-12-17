//! Finding game and version folders that haven't been imported yet.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sqlx::SqlitePool;

use time::OffsetDateTime;

use super::{spec, Game, NewVersion};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct LibraryScan {
    pub id: String,
    pub path: String,
    /// Set when the library folder can't be read.
    pub error: Option<String>,
    pub unimported: Vec<String>,
    /// Unimported folders that were deleted from Ferric (auto-import skips them).
    pub ignored: Vec<String>,
    /// Game files lying loose in the library (ROMs, disc images) not imported.
    pub loose: Vec<super::loose_import::Waiting>,
}

/// True only for a real directory (symlinks are not followed, so nothing
/// can point Ferric outside the library).
pub async fn is_real_dir(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .is_ok_and(|meta| meta.is_dir())
}

/// Sorted names of the visible, real sub-directories of `path`.
pub fn list_subdirs(path: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        // DirEntry::file_type does not follow symlinks.
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            tracing::warn!(path = %entry.path().display(), "skipping non-UTF-8 folder name");
            continue;
        };
        if !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort_by_key(|name| name.to_lowercase());
    Ok(names)
}

/// Sub-folders of a library named after a console and holding loose game
/// files: they aren't game folders.
async fn console_folders(library: PathBuf) -> HashSet<String> {
    tokio::task::spawn_blocking(move || {
        list_subdirs(&library)
            .unwrap_or_default()
            .into_iter()
            .filter(|name| super::loose::is_console_folder(&library, name))
            .collect()
    })
    .await
    .unwrap_or_default()
}

async fn subdirs(path: PathBuf) -> Result<Vec<String>> {
    tokio::task::spawn_blocking(move || list_subdirs(&path))
        .await
        .map_err(|error| Error::Internal(format!("scan task failed: {error}")))?
        .map_err(Error::from)
}

pub async fn scan_libraries(pool: &SqlitePool, config: &Config) -> Result<Vec<LibraryScan>> {
    let mut scans = Vec::new();
    for library in &config.libraries {
        let imported: HashSet<String> =
            sqlx::query_scalar("SELECT folder FROM games WHERE library_id = ?")
                .bind(&library.id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();

        let consoles = console_folders(library.path.clone()).await;
        let (unimported, error) = match subdirs(library.path.clone()).await {
            Ok(folders) => (
                folders
                    .into_iter()
                    .filter(|folder| !imported.contains(folder) && !consoles.contains(folder))
                    .collect(),
                None,
            ),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let loose = if error.is_none() {
            super::loose_import::waiting(pool, library).await?
        } else {
            Vec::new()
        };

        let ignored_set = super::ignored_folders(pool, &library.id).await?;
        let ignored = unimported
            .iter()
            .filter(|folder| ignored_set.contains(&((*folder).clone(), String::new())))
            .cloned()
            .collect();
        scans.push(LibraryScan {
            id: library.id.clone(),
            path: library.path.display().to_string(),
            error,
            unimported,
            ignored,
            loose,
        });
    }
    Ok(scans)
}

/// Version folders of `game` not yet imported.
pub async fn unimported_versions(
    pool: &SqlitePool,
    config: &Config,
    game: &Game,
) -> Result<Vec<String>> {
    let imported: HashSet<String> =
        sqlx::query_scalar("SELECT name FROM game_versions WHERE game_id = ?")
            .bind(&game.id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    if game.loose_dir.is_some() {
        return Ok(Vec::new()); // a single file, not a folder of versions
    }
    let dir = super::game_dir(config, game)?;
    // Uploaded games live only in a store and have no folder.
    if tokio::fs::symlink_metadata(&dir).await.is_err() {
        return Ok(Vec::new());
    }
    let folders = subdirs(dir).await?;
    Ok(folders
        .into_iter()
        .filter(|folder| !imported.contains(folder))
        .collect())
}

/// Outcome of a scan, shown on the admin page.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    #[serde(with = "time::serde::rfc3339")]
    pub finished_at: OffsetDateTime,
    pub imported_games: Vec<String>,
    pub imported_versions: Vec<String>,
    /// Folders without a description file, and game files whose console
    /// isn't known, waiting for a manual import.
    pub needs_attention: usize,
    /// Version folders still changing (being copied in); imported later.
    #[serde(default)]
    pub still_copying: Vec<String>,
    pub errors: Vec<String>,
}

impl ScanReport {
    pub fn summary(&self) -> String {
        let mut parts = vec![format!(
            "Imported {} game(s) and {} version(s).",
            self.imported_games.len(),
            self.imported_versions.len()
        )];
        if !self.still_copying.is_empty() {
            parts.push(format!(
                "{} folder(s) are still being copied and will be imported once they stop changing.",
                self.still_copying.len()
            ));
        }
        if self.needs_attention > 0 {
            parts.push(format!(
                "{} folder(s) or file(s) need a manual import.",
                self.needs_attention
            ));
        }
        if !self.errors.is_empty() {
            parts.push(format!("{} problem(s) found.", self.errors.len()));
        }
        parts.join(" ")
    }

    fn error(&mut self, message: String) {
        if self.errors.len() < 50 {
            self.errors.push(message);
        }
    }
}

/// How long nothing inside `dir` has changed (by modification time), or
/// `None` if that can't be told.
async fn quiet_for(dir: &Path) -> Option<std::time::Duration> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let newest = walkdir::WalkDir::new(&dir)
            .follow_links(false)
            .into_iter()
            .filter_map(|entry| entry.ok()?.metadata().ok()?.modified().ok())
            .max()?;
        Some(
            std::time::SystemTime::now()
                .duration_since(newest)
                .unwrap_or_default(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Whether any version folder under `dir` has a valid `ferric.version.toml`.
/// Invalid ones are returned as errors.
async fn has_version_spec(dir: &Path) -> (bool, Vec<String>) {
    let mut errors = Vec::new();
    let Ok(versions) = subdirs(dir.to_path_buf()).await else {
        return (false, errors);
    };
    let mut found = false;
    for version in versions {
        match spec::read_version_spec(&dir.join(version)).await {
            Ok(Some(_)) => found = true,
            Ok(None) => {}
            Err(error) => errors.push(error),
        }
    }
    (found, errors)
}

/// Import every folder that describes itself (`ferric.game.toml` /
/// `ferric.version.toml`), queue indexing and metadata, and count the rest.
pub async fn run(state: &AppState) -> Result<ScanReport> {
    let _guard = state.scan_lock.lock().await;
    let (pool, config) = (&state.pool, &*state.config);
    let mut report = ScanReport {
        finished_at: crate::util::now(),
        imported_games: Vec::new(),
        imported_versions: Vec::new(),
        needs_attention: 0,
        still_copying: Vec::new(),
        errors: Vec::new(),
    };

    let mut ignored = std::collections::HashMap::new();
    for library in &config.libraries {
        ignored.insert(
            library.id.clone(),
            super::ignored_folders(pool, &library.id).await?,
        );
    }
    let is_ignored = |library_id: &str, folder: &str, version: &str| {
        ignored
            .get(library_id)
            .is_some_and(|set| set.contains(&(folder.to_string(), version.to_string())))
    };

    // New game folders.
    for library in &config.libraries {
        let imported: HashSet<String> =
            sqlx::query_scalar("SELECT folder FROM games WHERE library_id = ?")
                .bind(&library.id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();
        let folders = match subdirs(library.path.clone()).await {
            Ok(folders) => folders,
            Err(error) => {
                report.error(format!("library {}: {error}", library.id));
                continue;
            }
        };
        let consoles = console_folders(library.path.clone()).await;
        for folder in folders.into_iter().filter(|f| {
            !imported.contains(f) && !consoles.contains(f) && !is_ignored(&library.id, f, "")
        }) {
            let dir = library.path.join(&folder);
            let has_game_spec = match spec::read_game_spec(&dir).await {
                Ok(game_spec) => game_spec.is_some(),
                Err(error) => {
                    report.error(error);
                    continue;
                }
            };
            let (has_valid_version, version_errors) = has_version_spec(&dir).await;
            if !has_game_spec && !has_valid_version {
                if version_errors.is_empty() {
                    report.needs_attention += 1;
                } else {
                    version_errors
                        .into_iter()
                        .for_each(|error| report.error(error));
                }
                continue;
            }
            match super::import_game(pool, config, &library.id, &folder, None).await {
                Ok(game) => {
                    state.metadata.request(pool, &game.id, false).await?;
                    state.notify.game_added(&game.title);
                    report.imported_games.push(game.title);
                }
                Err(error) => report.error(format!("{folder}: {error}")),
            }
        }
    }

    // Game files lying loose (ROMs, disc images): one game each.
    for library in &config.libraries {
        let outcome = super::loose_import::scan_library(state, library).await?;
        for title in &outcome.imported {
            state.notify.game_added(title);
        }
        report.imported_games.extend(outcome.imported);
        report.needs_attention += outcome.needs_platform;
        report.still_copying.extend(outcome.still_copying);
        outcome
            .errors
            .into_iter()
            .for_each(|error| report.error(error));
    }

    // New version folders of imported games (including ones just imported).
    for item in super::list_games(pool, false).await? {
        let game = item.game;
        let folders = match unimported_versions(pool, config, &game).await {
            Ok(folders) => folders,
            Err(error) => {
                report.error(format!("{}: {error}", game.title));
                continue;
            }
        };
        for name in folders {
            if is_ignored(&game.library_id, &game.folder, &name) {
                continue; // deleted by an admin; only a manual import brings it back
            }
            let dir = super::version_dir(config, &game, &name)?;
            let version_spec = match spec::read_version_spec(&dir).await {
                Ok(Some(version_spec)) => version_spec,
                Ok(None) => {
                    report.needs_attention += 1;
                    continue;
                }
                Err(error) => {
                    report.error(error);
                    continue;
                }
            };
            // Still being copied in? Wait for it to settle.
            if let Some(age) = quiet_for(&dir).await {
                if age < std::time::Duration::from_secs(config.scan.settle_seconds) {
                    report
                        .still_copying
                        .push(format!("{} / {name}", game.title));
                    continue;
                }
            }
            let input = NewVersion {
                name: &name,
                platform: version_spec.platform,
                channel: version_spec.channel,
                launch_command: &version_spec.launch,
                setup_command: version_spec.setup.as_deref(),
                make_current: version_spec.current,
                source_files: None,
            };
            match super::import_version(pool, config, &game, input).await {
                Ok(version) => {
                    state.manifests.enqueue(&version.id);
                    report
                        .imported_versions
                        .push(format!("{} / {name}", game.title));
                }
                Err(error) => report.error(format!("{} / {name}: {error}", game.title)),
            }
        }
    }

    report.finished_at = crate::util::now();
    if !report.imported_games.is_empty() || !report.imported_versions.is_empty() {
        tracing::info!("library scan: {}", report.summary());
    }
    *state
        .last_scan
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(report.clone());
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_visible_real_dirs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Beta")).unwrap();
        std::fs::create_dir(dir.path().join("alpha")).unwrap();
        std::fs::create_dir(dir.path().join(".hidden")).unwrap();
        std::fs::write(dir.path().join("file.txt"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", dir.path().join("link")).unwrap();

        assert_eq!(list_subdirs(dir.path()).unwrap(), vec!["alpha", "Beta"]);
    }
}
