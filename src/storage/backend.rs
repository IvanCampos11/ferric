//! What a place to keep objects has to do. A new kind of store is one file
//! that implements [`Backend`] plus one arm in `build` (in `mod.rs`).

use std::io;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;

use super::{ObjectInfo, SizedReader};

/// One kind of store (a folder, a bucket, …). Keys are already checked by
/// [`super::Store`], which also adds the store's name to any error.
#[async_trait]
pub(super) trait Backend: Send + Sync {
    /// Human-readable location for logs and the admin page (no secrets).
    fn describe(&self) -> String;

    /// The folder this store writes into, if it is on local disk.
    fn local_root(&self) -> Option<&Path> {
        None
    }

    /// Why the store can't be used at all, if that's the case.
    fn problem(&self) -> Option<&str> {
        None
    }

    /// Store the file at `source` under `key`, replacing any existing
    /// object. `source` may be moved rather than copied.
    async fn put_file(&self, key: &str, source: &Path) -> io::Result<()>;

    async fn put_bytes(&self, key: &str, bytes: Bytes) -> io::Result<()>;

    /// Open an object for reading; `None` if it doesn't exist.
    async fn get(&self, key: &str) -> io::Result<Option<SizedReader>>;

    /// Open bytes `start..end` of an object (`start < end`); `None` if it
    /// doesn't exist. Fails if the object is shorter than `end`.
    async fn get_range(&self, key: &str, start: u64, end: u64) -> io::Result<Option<SizedReader>>;

    async fn exists(&self, key: &str) -> io::Result<bool>;

    /// Delete an object. Deleting something that doesn't exist is fine.
    async fn delete(&self, key: &str) -> io::Result<()>;

    /// Every object whose key starts with `prefix`.
    async fn list(&self, prefix: &str) -> io::Result<Vec<ObjectInfo>>;

    /// Remove half-written temporary files older than `age` left by a
    /// crash. Stores whose writes are atomic have nothing to do.
    async fn remove_stale_temp_files(&self, _age: Duration) -> io::Result<()> {
        Ok(())
    }

    /// A short-lived link players can download `key` from directly, for
    /// stores that hand those out.
    async fn download_url(&self, _key: &str, _valid_for: Duration) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// Configured, but can't be used (e.g. its secret can't be decrypted).
/// [`super::Store`] reports the problem before any call gets here.
pub(super) struct BrokenStore {
    pub location: String,
    pub problem: String,
}

impl BrokenStore {
    fn error(&self) -> io::Error {
        io::Error::other(self.problem.clone())
    }
}

#[async_trait]
impl Backend for BrokenStore {
    fn describe(&self) -> String {
        self.location.clone()
    }

    fn problem(&self) -> Option<&str> {
        Some(&self.problem)
    }

    async fn put_file(&self, _key: &str, _source: &Path) -> io::Result<()> {
        Err(self.error())
    }

    async fn put_bytes(&self, _key: &str, _bytes: Bytes) -> io::Result<()> {
        Err(self.error())
    }

    async fn get(&self, _key: &str) -> io::Result<Option<SizedReader>> {
        Err(self.error())
    }

    async fn get_range(
        &self,
        _key: &str,
        _start: u64,
        _end: u64,
    ) -> io::Result<Option<SizedReader>> {
        Err(self.error())
    }

    async fn exists(&self, _key: &str) -> io::Result<bool> {
        Err(self.error())
    }

    async fn delete(&self, _key: &str) -> io::Result<()> {
        Err(self.error())
    }

    async fn list(&self, _prefix: &str) -> io::Result<Vec<ObjectInfo>> {
        Err(self.error())
    }
}
