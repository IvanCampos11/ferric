use argon2::password_hash::{
    rand_core::OsRng, Error as PasswordHashError, PasswordHash, SaltString,
};
use argon2::{Argon2, PasswordHasher as Argon2PasswordHasherTrait, PasswordVerifier};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};

use crate::core::error::AppError;
use crate::core::services::PasswordHasher;

/// Argon2id password hasher.
///
/// Each call to `hash_password` or `verify_password` runs on a blocking
/// thread pool via `tokio::task::spawn_blocking` so the async executor is
/// never stalled by CPU-intensive hashing work.
#[derive(Clone, Debug, Default)]
pub struct Argon2PasswordHasher;

impl Argon2PasswordHasher {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl PasswordHasher for Argon2PasswordHasher {
    async fn hash_password(&self, password: SecretString) -> Result<String, AppError> {
        tokio::task::spawn_blocking(move || {
            let argon2 = Argon2::default();
            let salt = SaltString::generate(&mut OsRng);
            argon2
                .hash_password(password.expose_secret().as_bytes(), &salt)
                .map(|hash| hash.to_string())
                .map_err(|error| AppError::Internal(format!("password hashing failed: {error}")))
        })
        .await
        .map_err(|error| AppError::Internal(format!("password hashing task panicked: {error}")))?
    }

    async fn verify_password(
        &self,
        password: SecretString,
        password_hash: &str,
    ) -> Result<bool, AppError> {
        let password_hash = password_hash.to_string();
        tokio::task::spawn_blocking(move || {
            let argon2 = Argon2::default();
            let parsed_hash = PasswordHash::new(&password_hash).map_err(|error| {
                AppError::Internal(format!("invalid stored password hash: {error}"))
            })?;

            match argon2.verify_password(password.expose_secret().as_bytes(), &parsed_hash) {
                Ok(()) => Ok(true),
                Err(PasswordHashError::Password) => Ok(false),
                Err(error) => Err(AppError::Internal(format!(
                    "password verification failed: {error}"
                ))),
            }
        })
        .await
        .map_err(|error| {
            AppError::Internal(format!("password verification task panicked: {error}"))
        })?
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::{Argon2PasswordHasher, PasswordHasher};

    #[rocket::async_test]
    async fn hash_and_verify_success_path() {
        let hasher = Argon2PasswordHasher::new();
        let password = SecretString::from("hunter2".to_string());

        let hash = hasher
            .hash_password(password)
            .await
            .expect("password hash should be generated");

        let verified = hasher
            .verify_password(SecretString::from("hunter2".to_string()), &hash)
            .await
            .expect("verification should succeed");

        assert!(verified);
    }

    #[rocket::async_test]
    async fn verify_returns_false_for_wrong_password() {
        let hasher = Argon2PasswordHasher::new();
        let hash = hasher
            .hash_password(SecretString::from("correct-password".to_string()))
            .await
            .expect("password hash should be generated");

        let verified = hasher
            .verify_password(SecretString::from("wrong-password".to_string()), &hash)
            .await
            .expect("verification should run");

        assert!(!verified);
    }

    #[rocket::async_test]
    async fn verify_returns_error_for_invalid_hash_format() {
        let hasher = Argon2PasswordHasher::new();
        let result = hasher
            .verify_password(
                SecretString::from("anything".to_string()),
                "not-a-valid-password-hash",
            )
            .await;

        assert!(result.is_err());
    }
}
