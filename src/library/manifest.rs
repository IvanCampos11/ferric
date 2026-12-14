//! Version manifests: every file in a version folder, with SHA-256 hashes
//! clients use to download, resume, verify and update installs.
//!
//! Large files are split into fixed-size chunks, downloaded one request per
//! chunk. Small files are concatenated into *packs* so a version with tens of
//! thousands of tiny files needs a few hundred requests instead of one each.
//!
//! Pack boundaries are partly decided by a hash of each file's path, not only
//! by size. Adding or removing one small file then reshapes only the pack it
//! belongs to, so updates stay small.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

/// 1: chunked files only. 2: adds packs (format 1 manifests still load).
pub const FORMAT_VERSION: u32 = 2;
pub const DEFAULT_CHUNK_SIZE: u64 = 64 * 1024 * 1024;
pub const DEFAULT_PACK_THRESHOLD: u64 = 1024 * 1024;
pub const DEFAULT_PACK_SIZE: u64 = 16 * 1024 * 1024;
/// A pack ends after a file whose path hash starts with a zero byte (1 in
/// 256 files), or when it would grow past the size limit.
const PACK_BOUNDARY_BYTE: u8 = 0;

/// How files are split up. Not configurable from `ferric.toml`: changing it
/// changes every hash, which forces full re-downloads. Tests shrink it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub chunk_size: u64,
    /// Non-empty files smaller than this go into packs. 0 disables packing.
    pub pack_threshold: u64,
    /// Largest pack, in bytes (the server holds one in memory per request).
    pub pack_size: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            pack_threshold: DEFAULT_PACK_THRESHOLD,
            pack_size: DEFAULT_PACK_SIZE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub chunk_size: u64,
    pub total_size: u64,
    pub files: Vec<ManifestFile>,
    #[serde(default)]
    pub packs: Vec<Pack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    /// Path relative to the version folder, always `/`-separated.
    pub path: String,
    pub size: u64,
    /// Unix execute bit (always false for files hashed on Windows hosts).
    pub executable: bool,
    /// SHA-256 (hex) of each chunk, in order. Empty for empty and packed files.
    #[serde(default)]
    pub chunks: Vec<String>,
    /// Where this file's bytes live, if it was packed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedFile {
    /// Index into the manifest's `packs`.
    pub index: usize,
    /// Byte offset of this file inside the pack.
    pub offset: u64,
    /// SHA-256 (hex) of the whole file.
    pub sha256: String,
}

/// Several small files, concatenated in the order of `files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pack {
    pub size: u64,
    pub sha256: String,
    /// Indexes into the manifest's `files`, in byte order.
    pub files: Vec<usize>,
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

    /// SHA-256 of the whole file, when the manifest records it: packed files,
    /// and chunked files that fit in one chunk.
    pub fn file_hash(&self) -> Option<&str> {
        match (&self.pack, self.chunks.as_slice()) {
            (Some(packed), _) => Some(&packed.sha256),
            (None, [only]) => Some(only),
            _ => None,
        }
    }
}

impl Manifest {
    /// Every distinct blob (chunk or pack) the version is made of, with its
    /// size: what a store must hold to serve it.
    pub fn blobs(&self) -> Vec<(&str, u64)> {
        let mut seen = std::collections::HashSet::new();
        let mut blobs = Vec::new();
        for file in &self.files {
            for (index, hash) in file.chunks.iter().enumerate() {
                if seen.insert(hash.as_str()) {
                    let size = file
                        .chunk_range(self.chunk_size, index)
                        .map_or(0, |(_, len)| len);
                    blobs.push((hash.as_str(), size));
                }
            }
        }
        for pack in &self.packs {
            if seen.insert(pack.sha256.as_str()) {
                blobs.push((pack.sha256.as_str(), pack.size));
            }
        }
        blobs
    }
}

/// Walk `root` and hash everything. Blocking: run it on the blocking pool.
/// Symlinks are skipped so a manifest can never reference files outside the
/// version folder.
pub fn generate(root: &Path, layout: Layout) -> io::Result<Manifest> {
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "version folder is missing or not a directory",
        ));
    }

    let mut entries = Vec::new();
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
        entries.push((entry.into_path(), relative));
    }
    hash_files(entries, layout)
}

/// Like [`generate`], but only for the listed files (paths relative to
/// `root`), e.g. one ROM and its companions in a folder of many. Every
/// listed file must exist and be a regular file.
pub fn generate_files(root: &Path, names: &[String], layout: Layout) -> io::Result<Manifest> {
    let mut names: Vec<&String> = names.iter().collect();
    names.sort();
    names.dedup();
    let mut entries = Vec::new();
    for name in names {
        let path = resolve(root, name)
            .ok_or_else(|| io::Error::other(format!("{name}: not a plain file name")))?;
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => entries.push((path, name.clone())),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{name} is missing or not a regular file"),
                ))
            }
        }
    }
    hash_files(entries, layout)
}

/// Hash `(path on disk, manifest path)` pairs, in order, into a manifest.
fn hash_files(entries: Vec<(PathBuf, String)>, layout: Layout) -> io::Result<Manifest> {
    let mut files = Vec::new();
    let mut packer = Packer::new(layout.pack_size);
    let mut total_size = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];

    for (path, relative) in entries {
        let metadata = std::fs::symlink_metadata(&path)?;
        let size = metadata.len();
        let (chunks, pack) = if size > 0 && size < layout.pack_threshold {
            let bytes = std::fs::read(&path)?;
            if bytes.len() as u64 != size {
                return Err(io::Error::other(format!(
                    "{relative} changed while it was being indexed"
                )));
            }
            (Vec::new(), Some(packer.add(files.len(), &relative, &bytes)))
        } else {
            let (chunks, hashed) = hash_chunks(&path, layout.chunk_size, &mut buffer)?;
            if hashed != size {
                return Err(io::Error::other(format!(
                    "{relative} changed while it was being indexed"
                )));
            }
            (chunks, None)
        };
        total_size += size;

        files.push(ManifestFile {
            path: relative,
            size,
            executable: is_executable(&metadata),
            chunks,
            pack,
        });
    }

    Ok(Manifest {
        format: FORMAT_VERSION,
        chunk_size: layout.chunk_size,
        total_size,
        files,
        packs: packer.finish(),
    })
}

/// Groups small files into packs while the manifest is generated.
struct Packer {
    max_size: u64,
    done: Vec<Pack>,
    open: Option<(Sha256, Pack)>,
}

impl Packer {
    fn new(max_size: u64) -> Self {
        Self {
            max_size,
            done: Vec::new(),
            open: None,
        }
    }

    fn add(&mut self, file_index: usize, path: &str, bytes: &[u8]) -> PackedFile {
        let len = bytes.len() as u64;
        if self
            .open
            .as_ref()
            .is_some_and(|(_, pack)| pack.size + len > self.max_size)
        {
            self.close();
        }
        let index = self.done.len();
        let (hasher, pack) = self.open.get_or_insert_with(|| {
            (
                Sha256::new(),
                Pack {
                    size: 0,
                    sha256: String::new(),
                    files: Vec::new(),
                },
            )
        });
        let packed = PackedFile {
            index,
            offset: pack.size,
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        hasher.update(bytes);
        pack.size += len;
        pack.files.push(file_index);

        if Sha256::digest(path.as_bytes())[0] == PACK_BOUNDARY_BYTE {
            self.close();
        }
        packed
    }

    fn close(&mut self) {
        if let Some((hasher, mut pack)) = self.open.take() {
            pack.sha256 = hex::encode(hasher.finalize());
            self.done.push(pack);
        }
    }

    fn finish(mut self) -> Vec<Pack> {
        self.close();
        self.done
    }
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

/// SHA-256 of each chunk, and how many bytes were read in total.
fn hash_chunks(path: &Path, chunk_size: u64, buffer: &mut [u8]) -> io::Result<(Vec<String>, u64)> {
    let mut file = File::open(path)?;
    let mut chunks = Vec::new();
    let mut total = 0u64;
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
        total += in_chunk;
        chunks.push(hex::encode(hasher.finalize()));
        if in_chunk < chunk_size {
            break;
        }
    }
    Ok((chunks, total))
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
    /// Total bytes of the chunks listed in `files` plus the packs in `packs`.
    pub download_bytes: u64,
    /// Chunked or empty files in the target manifest that are new or have
    /// changed chunks.
    pub files: Vec<DeltaFile>,
    /// Packs (indexes into the target manifest's `packs`) holding at least
    /// one new or changed file.
    pub packs: Vec<usize>,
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

/// Compare two manifests. Unchanged chunks at the same position of the same
/// path can be kept, as can packed files whose hash didn't change; everything
/// else is listed.
pub fn delta(from: &Manifest, to: &Manifest) -> Delta {
    let old: std::collections::HashMap<&str, &ManifestFile> = from
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let same_chunking = from.chunk_size == to.chunk_size;

    let mut files = Vec::new();
    let mut packs = std::collections::BTreeSet::new();
    let mut download_bytes = 0;
    for (index, file) in to.files.iter().enumerate() {
        let previous = old.get(file.path.as_str()).copied();

        if let Some(packed) = &file.pack {
            let unchanged = previous.is_some_and(|p| {
                p.size == file.size && p.file_hash() == Some(packed.sha256.as_str())
            });
            if !unchanged {
                packs.insert(packed.index);
            }
            continue;
        }

        let chunks: Vec<usize> = file
            .chunks
            .iter()
            .enumerate()
            .filter(|(i, hash)| {
                let Some(previous) = previous else {
                    return true;
                };
                let same_chunk =
                    same_chunking && previous.chunks.get(*i).map(String::as_str) == Some(hash);
                // A one-chunk file is its own hash, whatever the old layout.
                let same_file = file.chunks.len() == 1
                    && previous.size == file.size
                    && previous.file_hash() == Some(hash);
                !(same_chunk || same_file)
            })
            .map(|(i, _)| i)
            .collect();
        if chunks.is_empty() && previous.is_some() {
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
    download_bytes += packs
        .iter()
        .filter_map(|&i| to.packs.get(i))
        .map(|pack| pack.size)
        .sum::<u64>();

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
        packs: packs.into_iter().collect(),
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

    /// Chunks only, no packing.
    fn chunked(chunk_size: u64) -> Layout {
        Layout {
            chunk_size,
            pack_threshold: 0,
            pack_size: 0,
        }
    }

    fn packed(pack_threshold: u64, pack_size: u64) -> Layout {
        Layout {
            chunk_size: 4,
            pack_threshold,
            pack_size,
        }
    }

    /// Rebuild every packed file from its pack bytes, checking all hashes.
    fn check_packs(dir: &Path, manifest: &Manifest) {
        for (index, pack) in manifest.packs.iter().enumerate() {
            let mut bytes = Vec::new();
            for &member in &pack.files {
                let file = &manifest.files[member];
                let packed = file.pack.as_ref().unwrap();
                assert_eq!(packed.index, index);
                assert_eq!(packed.offset, bytes.len() as u64);
                let content = std::fs::read(dir.join(&file.path)).unwrap();
                assert_eq!(packed.sha256, sha(&content));
                bytes.extend(content);
            }
            assert_eq!(pack.size, bytes.len() as u64);
            assert_eq!(pack.sha256, sha(&bytes));
        }
    }

    #[test]
    fn chunks_files_and_records_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin/game"), b"0123456789").unwrap();
        std::fs::write(dir.path().join("empty.txt"), b"").unwrap();

        let manifest = generate(dir.path(), chunked(4)).unwrap();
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
    fn generate_files_takes_only_the_listed_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Sky Pilot.cue"), b"cue").unwrap();
        std::fs::write(dir.path().join("Sky Pilot.bin"), b"0123456789").unwrap();
        std::fs::write(dir.path().join("Other Game.sfc"), b"other").unwrap();

        let names = vec!["Sky Pilot.cue".to_string(), "Sky Pilot.bin".to_string()];
        let manifest = generate_files(dir.path(), &names, chunked(4)).unwrap();
        let paths: Vec<_> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["Sky Pilot.bin", "Sky Pilot.cue"]);
        assert_eq!(manifest.total_size, 13);

        let missing = vec!["Gone.sfc".to_string()];
        assert!(generate_files(dir.path(), &missing, chunked(4)).is_err());
        let climbing = vec!["../x".to_string()];
        assert!(generate_files(dir.path(), &climbing, chunked(4)).is_err());
    }

    #[test]
    fn exact_multiple_of_chunk_size() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), b"abcdefgh").unwrap();
        let manifest = generate(dir.path(), chunked(4)).unwrap();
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

        let manifest = generate(dir.path(), Layout::default()).unwrap();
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

        let from = generate(from_dir.path(), chunked(4)).unwrap();
        let to = generate(to_dir.path(), chunked(4)).unwrap();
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
        let from = generate(dir.path(), chunked(4)).unwrap();
        let to = generate(dir.path(), chunked(8)).unwrap();
        let delta = delta(&from, &to);
        assert_eq!(delta.files[0].chunks, vec![0]);
        assert_eq!(delta.download_bytes, 8);
    }

    #[test]
    fn packs_small_files_and_chunks_large_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("big.bin"), b"0123456789").unwrap();
        std::fs::write(dir.path().join("data/a.txt"), b"aa").unwrap();
        std::fs::write(dir.path().join("data/b.txt"), b"bbb").unwrap();
        std::fs::write(dir.path().join("data/c.txt"), b"cccc").unwrap();
        std::fs::write(dir.path().join("empty"), b"").unwrap();

        // Under 5 bytes is packed; packs hold at most 5 bytes.
        let manifest = generate(dir.path(), packed(5, 5)).unwrap();
        assert_eq!(manifest.format, FORMAT_VERSION);
        assert_eq!(manifest.total_size, 19);
        check_packs(dir.path(), &manifest);

        let by_path = |path: &str| manifest.files.iter().find(|f| f.path == path).unwrap();
        assert_eq!(by_path("big.bin").chunks.len(), 3);
        assert!(by_path("big.bin").pack.is_none());
        assert!(by_path("empty").pack.is_none() && by_path("empty").chunks.is_empty());
        for path in ["data/a.txt", "data/b.txt", "data/c.txt"] {
            assert!(by_path(path).chunks.is_empty());
            assert!(by_path(path).pack.is_some(), "{path}");
        }
        // 2 + 3 fit together, 4 doesn't fit after them.
        assert!(manifest.packs.len() >= 2);
        assert!(manifest.packs.iter().all(|pack| pack.size <= 5));
    }

    #[test]
    fn pack_boundaries_are_stable_when_files_are_added() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            std::fs::write(dir.path().join(format!("f{i:04}")), format!("file {i}")).unwrap();
        }
        let layout = packed(1024, 1 << 20);
        let before = generate(dir.path(), layout).unwrap();
        check_packs(dir.path(), &before);
        assert!(before.packs.len() > 2, "boundaries should split 2000 files");

        std::fs::write(dir.path().join("f1000x"), b"new file").unwrap();
        let after = generate(dir.path(), layout).unwrap();
        check_packs(dir.path(), &after);

        // Only the pack the new file landed in changes.
        let delta = delta(&before, &after);
        assert_eq!(delta.packs.len(), 1, "{:?}", delta.packs);
        assert!(delta.files.is_empty());
        let index = delta.packs[0];
        assert!(after.packs[index]
            .files
            .iter()
            .any(|&i| after.files[i].path == "f1000x"));
    }

    #[test]
    fn delta_across_packed_and_chunked_layouts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("small"), b"abc").unwrap();
        std::fs::write(dir.path().join("two"), b"abcdefgh").unwrap();
        let chunked_manifest = generate(dir.path(), chunked(4)).unwrap();
        let packed_manifest = generate(dir.path(), packed(1024, 1024)).unwrap();

        // One-chunk files match packed files by hash, in both directions.
        let up = delta(&chunked_manifest, &packed_manifest);
        let two_pack = packed_manifest.files[1].pack.as_ref().unwrap().index;
        // "two" had 2 chunks, so it has no whole-file hash to compare.
        assert_eq!(up.packs, vec![two_pack]);
        assert!(up.files.is_empty());
        assert_eq!(up.download_bytes, packed_manifest.packs[two_pack].size);
        let down = delta(&packed_manifest, &chunked_manifest);
        assert_eq!(
            down.files,
            vec![DeltaFile {
                index: 1,
                path: "two".into(),
                chunks: vec![0, 1]
            }]
        );
    }

    #[test]
    fn format_1_manifests_still_load() {
        let json = r#"{"format":1,"chunk_size":4,"total_size":2,
            "files":[{"path":"a","size":2,"executable":false,"chunks":["x"]}]}"#;
        let manifest: Manifest = serde_json::from_str(json).unwrap();
        assert!(manifest.packs.is_empty());
        assert!(manifest.files[0].pack.is_none());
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
