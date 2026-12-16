//! Importing games stored as loose files (see [`super::loose`]): listing
//! them for the admin page, importing one, and the scan's automatic import.

use std::collections::HashSet;
use std::path::PathBuf;

use serde::Serialize;
use sqlx::SqlitePool;

use super::loose::{self, Found};
use super::{Game, NewVersion, Platform, Version};
use crate::config::LibraryConfig as Library;
use crate::error::{Error, Result};
use crate::state::AppState;

/// A loose game file not imported yet, for the admin page.
#[derive(Debug, Clone, Serialize)]
pub struct Waiting {
    /// Its path inside the library (what the import form sends back).
    pub path: String,
    pub title: String,
    /// The console, if the folder name or extension tells.
    pub platform: Option<&'static str>,
    /// Companion files it lists that are missing.
    pub missing: Vec<String>,
    /// Deleted from Ferric earlier: automatic import skips it.
    pub ignored: bool,
}

/// One loose game found in a library: the folder it's in (relative to the
/// library) and what was found.
struct Located {
    loose_dir: String,
    found: Found,
}

impl Located {
    fn key(&self) -> String {
        loose::folder_key(&self.loose_dir, &self.found.file)
    }
}

async fn locate(library: &Library) -> Result<Vec<Located>> {
    let path = library.path.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<Vec<Located>> {
        let mut all = Vec::new();
        for (loose_dir, platform) in loose::game_folders(&path)? {
            let dir = if loose_dir.is_empty() {
                path.clone()
            } else {
                path.join(&loose_dir)
            };
            for found in loose::find(&dir, platform)? {
                all.push(Located {
                    loose_dir: loose_dir.clone(),
                    found,
                });
            }
        }
        Ok(all)
    })
    .await
    .map_err(|error| Error::Internal(format!("scan task failed: {error}")))?
    .map_err(Error::from)
}

async fn imported_folders(pool: &SqlitePool, library_id: &str) -> Result<HashSet<String>> {
    Ok(
        sqlx::query_scalar("SELECT folder FROM games WHERE library_id = ?")
            .bind(library_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

/// Loose game files of a library that aren't imported yet.
pub async fn waiting(pool: &SqlitePool, library: &Library) -> Result<Vec<Waiting>> {
    let imported = imported_folders(pool, &library.id).await?;
    let ignored = super::ignored_folders(pool, &library.id).await?;
    Ok(locate(library)
        .await?
        .into_iter()
        .filter(|located| !imported.contains(&located.key()))
        .map(|located| {
            let key = located.key();
            Waiting {
                ignored: ignored.contains(&(key.clone(), String::new())),
                path: key,
                title: located.found.title,
                platform: located.found.platform.map(Platform::as_str),
                missing: located.found.missing,
            }
        })
        .collect())
}

/// Import the loose game file at `path` (inside the library) as a game with
/// one version, which is queued for indexing. `platform` is required when
/// the folder name and extension don't tell. The caller queues the
/// metadata lookup once this returns.
pub async fn import(
    state: &AppState,
    library_id: &str,
    path: &str,
    platform: Option<Platform>,
    title: Option<&str>,
) -> Result<(Game, Version)> {
    let library = state
        .config
        .library(library_id)
        .ok_or_else(|| Error::bad_request("unknown library"))?;
    let located = locate(library)
        .await?
        .into_iter()
        .find(|located| located.key() == path)
        .ok_or_else(|| Error::bad_request("that file is not a game file in the library"))?;
    import_located(&state.pool, library, located, platform, title).await
}

async fn import_located(
    pool: &SqlitePool,
    library: &Library,
    located: Located,
    platform: Option<Platform>,
    title: Option<&str>,
) -> Result<(Game, Version)> {
    let found = &located.found;
    if !found.missing.is_empty() {
        return Err(Error::bad_request(format!(
            "files it refers to are missing: {}",
            found.missing.join(", ")
        )));
    }
    let platform = platform
        .or(found.platform)
        .ok_or_else(|| Error::bad_request("choose the console this game is for"))?;
    if !platform.is_emulated() {
        return Err(Error::bad_request("choose a console"));
    }
    let key = located.key();
    let title = title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(&found.title);
    let title_is_custom = title != found.title;

    let game =
        super::insert_game(pool, &library.id, &key, title, title_is_custom, None, None).await?;
    let result = async {
        sqlx::query("UPDATE games SET loose_dir = ? WHERE id = ?")
            .bind(&located.loose_dir)
            .bind(&game.id)
            .execute(pool)
            .await?;
        let game = super::get_game(pool, &game.id).await?;
        let launch = found.launch_command();
        let version = super::insert_version(
            pool,
            &game,
            NewVersion {
                name: &found.file,
                platform,
                channel: super::Channel::Stable,
                launch_command: &launch,
                setup_command: None,
                make_current: true,
                source_files: Some(&found.files),
            },
        )
        .await?;
        Ok::<_, Error>((game, version))
    }
    .await;
    if result.is_err() {
        // Don't leave a half-imported game behind.
        sqlx::query("DELETE FROM games WHERE id = ?")
            .bind(&game.id)
            .execute(pool)
            .await?;
    }
    result
}

/// What the scan did with one library's loose game files.
#[derive(Debug, Default)]
pub struct ScanOutcome {
    pub imported: Vec<String>,
    /// Files whose console isn't known: imported from the admin page.
    pub needs_platform: usize,
    pub still_copying: Vec<String>,
    pub errors: Vec<String>,
}

/// Import every loose game file of `library` whose console is known, has
/// all its companions and has stopped changing. Queues indexing and the
/// metadata lookup for each.
pub async fn scan_library(state: &AppState, library: &Library) -> Result<ScanOutcome> {
    let pool = &state.pool;
    let mut outcome = ScanOutcome::default();
    let imported = imported_folders(pool, &library.id).await?;
    let ignored = super::ignored_folders(pool, &library.id).await?;
    let located = match locate(library).await {
        Ok(located) => located,
        Err(error) => {
            outcome
                .errors
                .push(format!("library {}: {error}", library.id));
            return Ok(outcome);
        }
    };
    for located in located {
        let key = located.key();
        if imported.contains(&key) || ignored.contains(&(key.clone(), String::new())) {
            continue;
        }
        if located.found.platform.is_none() {
            outcome.needs_platform += 1;
            continue;
        }
        if !located.found.missing.is_empty() {
            outcome.errors.push(format!(
                "{key}: missing {}",
                located.found.missing.join(", ")
            ));
            continue;
        }
        let dir = library.path.join(&located.loose_dir);
        let paths: Vec<PathBuf> = located.found.files.iter().map(|f| dir.join(f)).collect();
        if !settled(&paths, state.config.scan.settle_seconds).await {
            outcome.still_copying.push(key);
            continue;
        }
        match import_located(pool, library, located, None, None).await {
            Ok((game, version)) => {
                state.manifests.enqueue(&version.id);
                state.metadata.request(pool, &game.id, false).await?;
                outcome.imported.push(game.title);
            }
            Err(error) => outcome.errors.push(format!("{key}: {error}")),
        }
    }
    Ok(outcome)
}

/// Whether none of `paths` changed in the last `seconds`.
async fn settled(paths: &[PathBuf], seconds: u64) -> bool {
    let paths = paths.to_vec();
    tokio::task::spawn_blocking(move || {
        let newest = paths
            .iter()
            .filter_map(|path| std::fs::symlink_metadata(path).ok()?.modified().ok())
            .max();
        newest.is_none_or(|newest| {
            std::time::SystemTime::now()
                .duration_since(newest)
                .unwrap_or_default()
                >= std::time::Duration::from_secs(seconds)
        })
    })
    .await
    .unwrap_or(false)
}
