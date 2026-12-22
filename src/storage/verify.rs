//! Checking a copy before trusting it.

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use super::Store;
use crate::error::{Error, Result};

/// Read `key` back from `store` and check its SHA-256. Used after copying
/// an object to another store and before deleting the original: a write
/// that "succeeded" but stored something else (or nothing) must not cost
/// the only good copy.
pub async fn verify_copy(store: &Store, key: &str, sha256: &str) -> Result<()> {
    let Some(mut reader) = store.get(key).await? else {
        return Err(Error::Storage(format!(
            "{key} was copied to storage {:?} but isn't there; the original was kept",
            store.id()
        )));
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(sha256) {
        return Err(Error::Storage(format!(
            "{key} reads back differently from storage {:?} than it was written; \
             the original was kept",
            store.id()
        )));
    }
    Ok(())
}
