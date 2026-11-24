use std::sync::OnceLock;

use argon2::password_hash::{rand_core::OsRng, PasswordHash, SaltString};
use argon2::{Argon2, PasswordHasher, PasswordVerifier};

use crate::error::{Error, Result};

pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 1024;

pub fn validate(password: &str) -> Result<()> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(Error::bad_request(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(Error::bad_request("password is too long"));
    }
    Ok(())
}

/// Argon2id hash. Runs on the blocking pool so it never stalls request handling.
pub async fn hash(password: String) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(|error| Error::Internal(format!("password hashing failed: {error}")))
    })
    .await
    .map_err(|error| Error::Internal(format!("hashing task failed: {error}")))?
}

pub async fn verify(password: String, stored_hash: String) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        let parsed = PasswordHash::new(&stored_hash)
            .map_err(|error| Error::Internal(format!("invalid stored password hash: {error}")))?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    })
    .await
    .map_err(|error| Error::Internal(format!("verify task failed: {error}")))?
}

/// Burn the same CPU time as a real check, so "no such user" and "wrong
/// password" take equally long and usernames can't be probed by timing.
pub async fn verify_dummy(password: String) {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let hash = DUMMY
        .get_or_init(|| {
            let salt = SaltString::generate(&mut OsRng);
            Argon2::default()
                .hash_password(b"ferric-dummy-password", &salt)
                .expect("hashing a constant cannot fail")
                .to_string()
        })
        .clone();
    let _ = verify(password, hash).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_then_verify() {
        let hash = hash("hunter22".into()).await.unwrap();
        assert!(verify("hunter22".into(), hash.clone()).await.unwrap());
        assert!(!verify("wrong-password".into(), hash).await.unwrap());
    }

    #[tokio::test]
    async fn corrupt_hash_is_an_error() {
        assert!(verify("x".into(), "not-a-hash".into()).await.is_err());
    }

    #[test]
    fn length_rules() {
        assert!(validate("short").is_err());
        assert!(validate("long-enough").is_ok());
    }
}
