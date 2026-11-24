//! Finding game and version folders that haven't been imported yet.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sqlx::SqlitePool;

use super::Game;
use crate::config::Config;
use crate::error::{Error, Result};

#[derive(Debug, Serialize)]
pub struct LibraryScan {
    pub id: String,
    pub path: String,
    /// Set when the library folder can't be read.
    pub error: Option<String>,
    pub unimported: Vec<String>,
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

        let (unimported, error) = match subdirs(library.path.clone()).await {
            Ok(folders) => (
                folders
                    .into_iter()
                    .filter(|folder| !imported.contains(folder))
                    .collect(),
                None,
            ),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };

        scans.push(LibraryScan {
            id: library.id.clone(),
            path: library.path.display().to_string(),
            error,
            unimported,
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
    let folders = subdirs(super::game_dir(config, game)?).await?;
    Ok(folders
        .into_iter()
        .filter(|folder| !imported.contains(folder))
        .collect())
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
