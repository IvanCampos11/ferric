//! Version manifests: every file in a version folder, split into fixed-size
//! chunks with a SHA-256 per chunk. Clients download chunk by chunk, verify
//! each hash, and can resume or repair an install by comparing hashes.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

pub const FORMAT_VERSION: u32 = 1;
pub const DEFAULT_CHUNK_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub chunk_size: u64,
    pub total_size: u64,
    pub files: Vec<ManifestFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    /// Path relative to the version folder, always `/`-separated.
    pub path: String,
    pub size: u64,
    /// Unix execute bit (always false for files hashed on Windows hosts).
    pub executable: bool,
    /// SHA-256 (hex) of each chunk, in order. Empty for empty files.
    pub chunks: Vec<String>,
}

impl ManifestFile {
    /// Byte offset and length of chunk `index`, if it exists.
    pub fn chunk_range(&self, chunk_size: u64, index: usize) -> Option<(u64, u64)> {
        if index >= self.chunks.len() {
            return None;
        }
        let offset = index as u64 * chunk_size;
        Some((offset, chunk_size.min(self.size - offset)))
    }
}

/// Walk `root` and hash everything. Blocking: run it on the blocking pool.
/// Symlinks are skipped so a manifest can never reference files outside the
/// version folder.
pub fn generate(root: &Path, chunk_size: u64) -> io::Result<Manifest> {
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "version folder is missing or not a directory",
        ));
    }

    let mut files = Vec::new();
    let mut total_size = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];

    for entry in WalkDir::new(root)
        .follow_links(false)
        .sort_by_file_name()
        .min_depth(1)
    {
        let entry = entry.map_err(io::Error::other)?;
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            tracing::warn!(path = %entry.path().display(), "skipping symlink in version folder");
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        // The version description is for the server, not the install.
        if entry.depth() == 1 && entry.file_name() == super::spec::VERSION_FILE {
            continue;
        }

        let relative = relative_path(root, entry.path())?;
        let metadata = entry.metadata().map_err(io::Error::other)?;
        let chunks = hash_chunks(entry.path(), chunk_size, &mut buffer)?;
        total_size += metadata.len();

        files.push(ManifestFile {
            path: relative,
            size: metadata.len(),
            executable: is_executable(&metadata),
            chunks,
        });
    }

    Ok(Manifest {
        format: FORMAT_VERSION,
        chunk_size,
        total_size,
        files,
    })
}

fn relative_path(root: &Path, path: &Path) -> io::Result<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| io::Error::other("walked outside the version folder"))?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("file name is not valid UTF-8: {}", path.display()),
                )
            })?),
            _ => return Err(io::Error::other("unexpected path component")),
        }
    }
    Ok(parts.join("/"))
}

fn hash_chunks(path: &Path, chunk_size: u64, buffer: &mut [u8]) -> io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let mut chunks = Vec::new();
    loop {
        let mut hasher = Sha256::new();
        let mut in_chunk = 0u64;
        while in_chunk < chunk_size {
            let want = buffer.len().min((chunk_size - in_chunk) as usize);
            let read = file.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            in_chunk += read as u64;
        }
        if in_chunk == 0 {
            break;
        }
        chunks.push(hex::encode(hasher.finalize()));
        if in_chunk < chunk_size {
            break;
        }
    }
    Ok(chunks)
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// What a client must download to go from one version to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delta {
    pub chunk_size: u64,
    /// Total bytes of the chunks listed in `files`.
    pub download_bytes: u64,
    /// Files in the target manifest that are new or have changed chunks.
    pub files: Vec<DeltaFile>,
    /// Paths present in the old version but not the new one.
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeltaFile {
    /// Index into the target manifest's `files` (use it for chunk URLs).
    pub index: usize,
    pub path: String,
    /// Chunk indexes to download. Empty for a new empty file.
    pub chunks: Vec<usize>,
}

/// Compare two manifests chunk by chunk. Unchanged chunks at the same
/// position of the same path can be kept; everything else is listed.
pub fn delta(from: &Manifest, to: &Manifest) -> Delta {
    let old: std::collections::HashMap<&str, &ManifestFile> = from
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let comparable = from.chunk_size == to.chunk_size;

    let mut files = Vec::new();
    let mut download_bytes = 0;
    for (index, file) in to.files.iter().enumerate() {
        let previous = old.get(file.path.as_str()).filter(|_| comparable);
        let chunks: Vec<usize> = file
            .chunks
            .iter()
            .enumerate()
            .filter(|(i, hash)| previous.and_then(|p| p.chunks.get(*i)) != Some(*hash))
            .map(|(i, _)| i)
            .collect();
        if chunks.is_empty() && old.contains_key(file.path.as_str()) {
            continue; // identical (or truncated: the manifest's size says so)
        }
        download_bytes += chunks
            .iter()
            .filter_map(|&i| file.chunk_range(to.chunk_size, i))
            .map(|(_, len)| len)
            .sum::<u64>();
        files.push(DeltaFile {
            index,
            path: file.path.clone(),
            chunks,
        });
    }

    let new_paths: std::collections::HashSet<&str> =
        to.files.iter().map(|file| file.path.as_str()).collect();
    let removed = from
        .files
        .iter()
        .filter(|file| !new_paths.contains(file.path.as_str()))
        .map(|file| file.path.clone())
        .collect();

    Delta {
        chunk_size: to.chunk_size,
        download_bytes,
        files,
        removed,
    }
}

/// Map a manifest path back onto disk, refusing anything but plain
/// components. Defence in depth: manifest paths are produced by us.
pub fn resolve(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        if !crate::util::is_safe_component(part) {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn chunks_files_and_records_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin/game"), b"0123456789").unwrap();
        std::fs::write(dir.path().join("empty.txt"), b"").unwrap();

        let manifest = generate(dir.path(), 4).unwrap();
        assert_eq!(manifest.total_size, 10);
        assert_eq!(manifest.files.len(), 2);

        let game = &manifest.files[0];
        assert_eq!(game.path, "bin/game");
        assert_eq!(game.chunks, vec![sha(b"0123"), sha(b"4567"), sha(b"89")]);
        assert_eq!(game.chunk_range(4, 2), Some((8, 2)));
        assert_eq!(game.chunk_range(4, 3), None);

        let empty = &manifest.files[1];
        assert_eq!(empty.path, "empty.txt");
        assert!(empty.chunks.is_empty());
    }

    #[test]
    fn exact_multiple_of_chunk_size() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), b"abcdefgh").unwrap();
        let manifest = generate(dir.path(), 4).unwrap();
        assert_eq!(manifest.files[0].chunks, vec![sha(b"abcd"), sha(b"efgh")]);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_and_tracks_exec_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("run.sh");
        std::fs::write(&exe, b"#!/bin/sh").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("passwd")).unwrap();

        let manifest = generate(dir.path(), DEFAULT_CHUNK_SIZE).unwrap();
        assert_eq!(manifest.files.len(), 1);
        assert!(manifest.files[0].executable);
    }

    #[test]
    fn delta_lists_only_changed_chunks() {
        let from_dir = tempfile::tempdir().unwrap();
        std::fs::write(from_dir.path().join("game"), b"aaaabbbbcccc").unwrap();
        std::fs::write(from_dir.path().join("old.txt"), b"x").unwrap();
        std::fs::write(from_dir.path().join("same"), b"1234").unwrap();
        let to_dir = tempfile::tempdir().unwrap();
        std::fs::write(to_dir.path().join("game"), b"aaaaBBBBccccdd").unwrap();
        std::fs::write(to_dir.path().join("new.txt"), b"").unwrap();
        std::fs::write(to_dir.path().join("same"), b"1234").unwrap();
        std::fs::write(to_dir.path().join(super::super::spec::VERSION_FILE), b"x").unwrap();

        let from = generate(from_dir.path(), 4).unwrap();
        let to = generate(to_dir.path(), 4).unwrap();
        assert!(to
            .files
            .iter()
            .all(|f| f.path != super::super::spec::VERSION_FILE));

        let delta = delta(&from, &to);
        assert_eq!(
            delta.files,
            vec![
                DeltaFile {
                    index: 0,
                    path: "game".into(),
                    chunks: vec![1, 3]
                },
                DeltaFile {
                    index: 1,
                    path: "new.txt".into(),
                    chunks: vec![]
                },
            ]
        );
        assert_eq!(delta.download_bytes, 6);
        assert_eq!(delta.removed, vec!["old.txt".to_string()]);
    }

    #[test]
    fn delta_with_different_chunk_sizes_downloads_everything() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), b"abcdefgh").unwrap();
        let from = generate(dir.path(), 4).unwrap();
        let to = generate(dir.path(), 8).unwrap();
        let delta = delta(&from, &to);
        assert_eq!(delta.files[0].chunks, vec![0]);
        assert_eq!(delta.download_bytes, 8);
    }

    #[test]
    fn resolve_rejects_traversal() {
        let root = Path::new("/lib/game/v1");
        assert_eq!(resolve(root, "bin/x"), Some(root.join("bin/x")));
        assert_eq!(resolve(root, "../x"), None);
        assert_eq!(resolve(root, "/etc/passwd"), None);
        assert_eq!(resolve(root, "a//b"), None);
    }
}
