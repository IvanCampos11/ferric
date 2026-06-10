use argon2::password_hash::{rand_core::OsRng, Error as PasswordHashError, PasswordHash, SaltString};
use argon2::{Argon2, PasswordHasher as Argon2PasswordHasherTrait, PasswordVerifier};
use secrecy::{ExposeSecret, SecretString};

use crate::core::error::AppError;

pub trait PasswordHasher: Send + Sync {
	fn hash_password(&self, password: SecretString) -> Result<String, AppError>;

	fn verify_password(&self, password: SecretString, password_hash: &str) -> Result<bool, AppError>;
}

#[derive(Clone, Debug, Default)]
pub struct Argon2PasswordHasher {
	argon2: Argon2<'static>,
}

impl Argon2PasswordHasher {
	pub fn new() -> Self {
		Self::default()
	}
}

impl PasswordHasher for Argon2PasswordHasher {
	fn hash_password(&self, password: SecretString) -> Result<String, AppError> {
		let salt = SaltString::generate(&mut OsRng);
		let hash = self
			.argon2
			.hash_password(password.expose_secret().as_bytes(), &salt)
			.map_err(|error| AppError::Internal(format!("password hashing failed: {error}")))?
			.to_string();

		Ok(hash)
	}

	fn verify_password(&self, password: SecretString, password_hash: &str) -> Result<bool, AppError> {
		let parsed_hash = PasswordHash::new(password_hash)
			.map_err(|error| AppError::Internal(format!("invalid stored password hash: {error}")))?;

		match self
			.argon2
			.verify_password(password.expose_secret().as_bytes(), &parsed_hash)
		{
			Ok(()) => Ok(true),
			Err(PasswordHashError::Password) => Ok(false),
			Err(error) => Err(AppError::Internal(format!(
				"password verification failed: {error}"
			))),
		}
	}
}

#[cfg(test)]
mod tests {
	use secrecy::SecretString;

	use super::{Argon2PasswordHasher, PasswordHasher};

	#[test]
	fn hash_and_verify_success_path() {
		let hasher = Argon2PasswordHasher::new();
		let password = SecretString::from("hunter2".to_string());

		let hash = hasher
			.hash_password(password)
			.expect("password hash should be generated");

		let verified = hasher
			.verify_password(SecretString::from("hunter2".to_string()), &hash)
			.expect("verification should succeed");

		assert!(verified);
	}

	#[test]
	fn verify_returns_false_for_wrong_password() {
		let hasher = Argon2PasswordHasher::new();
		let hash = hasher
			.hash_password(SecretString::from("correct-password".to_string()))
			.expect("password hash should be generated");

		let verified = hasher
			.verify_password(SecretString::from("wrong-password".to_string()), &hash)
			.expect("verification should run");

		assert!(!verified);
	}

	#[test]
	fn verify_returns_error_for_invalid_hash_format() {
		let hasher = Argon2PasswordHasher::new();
		let result = hasher.verify_password(
			SecretString::from("anything".to_string()),
			"not-a-valid-password-hash",
		);

		assert!(result.is_err());
	}
}
