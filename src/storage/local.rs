//! A store backed by a folder on disk.
//!
//! Writes go to a hidden temporary file that is flushed to disk and then
//! renamed into place, and the folder itself is flushed too, so an object
//! either exists completely or not at all, even after a power cut.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use time::OffsetDateTime;

use super::{Backend, ObjectInfo, SizedReader};

#[derive(Clone)]
pub struct LocalStore {
    root: PathBuf,
}

/// Temporary files are named `.<name>.<random>.tmp` next to their target.
const TEMP_SUFFIX: &str = ".tmp";

impl LocalStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn path(&self, key: &str) -> PathBuf {
        // Keys are validated by `check_key`: plain components only.
        key.split('/')
            .fold(self.root.clone(), |path, part| path.join(part))
    }
}

#[async_trait]
impl Backend for LocalStore {
    fn describe(&self) -> String {
        format!("folder {}", self.root.display())
    }

    fn local_root(&self) -> Option<&Path> {
        Some(&self.root)
    }

    async fn put_file(&self, key: &str, source: &Path) -> io::Result<()> {
        let target = self.path(key);
        let source = source.to_path_buf();
        blocking(move || {
            let temp = prepare(&target)?;
            // Same filesystem: a rename. Otherwise copy.
            if std::fs::rename(&source, &temp).is_err() {
                std::fs::copy(&source, &temp)?;
            }
            commit(&temp, &target)
        })
        .await
    }

    async fn put_bytes(&self, key: &str, bytes: Bytes) -> io::Result<()> {
        let target = self.path(key);
        blocking(move || {
            let temp = prepare(&target)?;
            let mut file = std::fs::File::create(&temp)?;
            file.write_all(&bytes)?;
            drop(file);
            commit(&temp, &target)
        })
        .await
    }

    async fn get(&self, key: &str) -> io::Result<Option<SizedReader>> {
        let file = match tokio::fs::File::open(self.path(key)).await {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Ok(None);
        }
        let length = metadata.len();
        use tokio::io::AsyncReadExt;
        Ok(Some(SizedReader::new(file.take(length), length)))
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> io::Result<Option<SizedReader>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut file = match tokio::fs::File::open(self.path(key)).await {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Ok(None);
        }
        if metadata.len() < end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("the object has {} bytes, not {end}", metadata.len()),
            ));
        }
        file.seek(io::SeekFrom::Start(start)).await?;
        let length = end - start;
        Ok(Some(SizedReader::new(file.take(length), length)))
    }

    async fn exists(&self, key: &str) -> io::Result<bool> {
        match tokio::fs::metadata(self.path(key)).await {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn delete(&self, key: &str) -> io::Result<()> {
        match tokio::fs::remove_file(self.path(key)).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn list(&self, prefix: &str) -> io::Result<Vec<ObjectInfo>> {
        let root = self.root.clone();
        let prefix = prefix.to_string();
        blocking(move || {
            // Walk the folder the prefix points into ("saves/" → root/saves).
            let (dir_part, _) = prefix.rsplit_once('/').unwrap_or(("", ""));
            let start = dir_part
                .split('/')
                .filter(|part| !part.is_empty())
                .fold(root.clone(), |path, part| path.join(part));
            if !start.is_dir() {
                return Ok(Vec::new());
            }
            let mut objects = Vec::new();
            for entry in walkdir::WalkDir::new(&start).follow_links(false) {
                let entry = entry.map_err(io::Error::other)?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(relative) = entry.path().strip_prefix(&root) else {
                    continue;
                };
                let parts: Option<Vec<&str>> = relative
                    .components()
                    .map(|c| c.as_os_str().to_str())
                    .collect();
                let Some(parts) = parts else {
                    continue; // not UTF-8: not ours
                };
                if parts.iter().any(|part| part.starts_with('.')) {
                    continue; // temporary or foreign hidden files
                }
                let key = parts.join("/");
                if !key.starts_with(&prefix) {
                    continue;
                }
                let metadata = entry.metadata().map_err(io::Error::other)?;
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .and_then(|since| {
                        OffsetDateTime::from_unix_timestamp(since.as_secs() as i64).ok()
                    })
                    .unwrap_or(OffsetDateTime::UNIX_EPOCH);
                objects.push(ObjectInfo {
                    key,
                    size: metadata.len(),
                    modified,
                });
            }
            Ok(objects)
        })
        .await
    }

    async fn remove_stale_temp_files(&self, age: Duration) -> io::Result<()> {
        let root = self.root.clone();
        blocking(move || {
            if !root.is_dir() {
                return Ok(());
            }
            let cutoff = SystemTime::now() - age;
            for entry in walkdir::WalkDir::new(&root).follow_links(false) {
                let Ok(entry) = entry else { continue };
                let name = entry.file_name().to_string_lossy();
                let is_temp = entry.file_type().is_file()
                    && name.starts_with('.')
                    && name.ends_with(TEMP_SUFFIX);
                let old = entry
                    .metadata()
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .is_some_and(|modified| modified < cutoff);
                if is_temp && old {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            Ok(())
        })
        .await
    }
}

/// Create the target's folder and pick a temporary name next to it.
fn prepare(target: &Path) -> io::Result<PathBuf> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("object has no parent folder"))?;
    create_dirs_durably(parent)?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("object has no file name"))?;
    Ok(parent.join(format!(
        ".{name}.{}{TEMP_SUFFIX}",
        crate::util::short_suffix()
    )))
}

/// `create_dir_all`, but every folder it creates is flushed into its parent:
/// otherwise a power cut could lose a new folder (e.g. `blobs/ab`) together
/// with the objects already committed inside it.
fn create_dirs_durably(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        create_dirs_durably(parent)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        // Created meanwhile by another write.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => return Ok(()),
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    if let Some(parent) = dir.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Flush the temporary file, move it into place and flush the folder, so
/// the object survives a crash or power cut once this returns.
fn commit(temp: &Path, target: &Path) -> io::Result<()> {
    let result = (|| {
        std::fs::File::open(temp)?.sync_all()?;
        std::fs::rename(temp, target)?;
        #[cfg(unix)]
        if let Some(parent) = target.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| io::Error::other(format!("storage task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn round_trips_and_lists() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path().to_path_buf());
        store
            .put_bytes("saves/a.zip", Bytes::from_static(b"one"))
            .await
            .unwrap();
        let source = dir.path().join("upload.tmp-source");
        std::fs::write(&source, b"two!").unwrap();
        store.put_file("saves/b.zip", &source).await.unwrap();
        store
            .put_bytes("assets/c.png", Bytes::from_static(b"img"))
            .await
            .unwrap();

        let mut reader = store.get("saves/b.zip").await.unwrap().unwrap();
        assert_eq!(reader.len(), 4);
        let mut text = String::new();
        reader.read_to_string(&mut text).await.unwrap();
        assert_eq!(text, "two!");
        assert!(store.get("saves/missing.zip").await.unwrap().is_none());

        // A leftover temp file is invisible to listings.
        std::fs::write(dir.path().join("saves/.x.zip.abc.tmp"), b"half").unwrap();
        let mut keys: Vec<String> = store
            .list("saves/")
            .await
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect();
        keys.sort();
        assert_eq!(keys, vec!["saves/a.zip", "saves/b.zip"]);

        // Nested folders are created as needed.
        store
            .put_bytes("blobs/ab/cd/e", Bytes::from_static(b"deep"))
            .await
            .unwrap();
        assert!(dir.path().join("blobs/ab/cd/e").is_file());

        store.delete("saves/a.zip").await.unwrap();
        store.delete("saves/a.zip").await.unwrap(); // idempotent
        assert!(!store.exists("saves/a.zip").await.unwrap());
        assert!(store.list("nothing/").await.unwrap().is_empty());
    }
}
