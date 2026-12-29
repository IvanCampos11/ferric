//! Encrypting secrets kept in the database (S3 secret keys and the
//! SteamGridDB API key added on the admin pages).
//!
//! The key lives in `<data_dir>/secret.key`, created on first use and
//! readable only by Ferric. It's deliberately not part of the scheduled
//! database backups, so a backup that leaks (they're often kept in a
//! bucket) doesn't leak credentials with it. `ferric backup <folder>` does
//! include it, since that export is meant to restore everything.

use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};

use crate::error::{Error, Result};

pub const KEY_FILE: &str = "secret.key";
const NONCE_LEN: usize = 24;

#[derive(Clone)]
pub struct SecretKey(Key);

impl SecretKey {
    /// Load the key from the data directory, creating it if needed.
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        if let Some(key) = Self::load(data_dir)? {
            return Ok(key);
        }
        std::fs::create_dir_all(data_dir)?;
        let key = XChaCha20Poly1305::generate_key(&mut OsRng);
        write_private(&key_path(data_dir), key.as_slice())?;
        Ok(Self(key))
    }

    /// Load the key without creating one; `None` if there is no key file.
    pub fn load(data_dir: &Path) -> Result<Option<Self>> {
        let path = key_path(data_dir);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
                    Error::Internal(format!("{} is not a valid key file", path.display()))
                })?;
                Ok(Some(Self(Key::from(bytes))))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Encrypt to hex text (random nonce, then ciphertext and tag).
    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let cipher = XChaCha20Poly1305::new(&self.0);
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|_| Error::Internal("encryption failed".into()))?;
        let mut out = nonce.to_vec();
        out.extend(ciphertext);
        Ok(hex::encode(out))
    }

    /// `None` if it wasn't encrypted with this key (e.g. a database restored
    /// without its `secret.key`).
    pub fn decrypt(&self, encrypted: &str) -> Option<String> {
        let bytes = hex::decode(encrypted).ok()?;
        if bytes.len() <= NONCE_LEN {
            return None;
        }
        let (nonce, ciphertext) = bytes.split_at(NONCE_LEN);
        let plaintext = XChaCha20Poly1305::new(&self.0)
            .decrypt(XNonce::from_slice(nonce), ciphertext)
            .ok()?;
        String::from_utf8(plaintext).ok()
    }
}

pub fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(KEY_FILE)
}

/// Write a file only its owner can read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let key = SecretKey::load_or_create(dir.path()).unwrap();
        let sealed = key.encrypt("very-secret").unwrap();
        assert!(!sealed.contains("very-secret"));
        assert_eq!(key.decrypt(&sealed).as_deref(), Some("very-secret"));
        // The same key is loaded again from the file.
        let again = SecretKey::load_or_create(dir.path()).unwrap();
        assert_eq!(again.decrypt(&sealed).as_deref(), Some("very-secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(key_path(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let other = tempfile::tempdir().unwrap();
        let other = SecretKey::load_or_create(other.path()).unwrap();
        assert_eq!(other.decrypt(&sealed), None);
        assert_eq!(key.decrypt("zz"), None);
    }
}
