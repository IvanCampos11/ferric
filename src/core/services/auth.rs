use std::sync::Arc;

use async_trait::async_trait;
use secrecy::SecretString;

use crate::core::error::AppError;
use crate::core::users::{User, UserRepository};

#[async_trait]
pub trait PasswordHasher: Send + Sync {
    async fn hash_password(&self, password: SecretString) -> Result<String, AppError>;

    async fn verify_password(
        &self,
        password: SecretString,
        password_hash: &str,
    ) -> Result<bool, AppError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedUser {
    pub user: User,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticateUserOutcome {
    Authenticated(AuthenticatedUser),
    InvalidCredentials,
    DisabledAccount,
}

#[derive(Clone)]
pub struct AuthService {
    user_repository: Arc<dyn UserRepository>,
    password_hasher: Arc<dyn PasswordHasher>,
}

impl AuthService {
    pub fn new(
        user_repository: Arc<dyn UserRepository>,
        password_hasher: Arc<dyn PasswordHasher>,
    ) -> Self {
        Self {
            user_repository,
            password_hasher,
        }
    }

    pub async fn authenticate_user(
        &self,
        username: &str,
        password: SecretString,
    ) -> Result<AuthenticateUserOutcome, AppError> {
        let Some(user) = self.user_repository.find_by_username(username).await? else {
            return Ok(AuthenticateUserOutcome::InvalidCredentials);
        };

        let is_valid_password = self
            .password_hasher
            .verify_password(password, &user.password_hash)
            .await?;

        if !is_valid_password {
            return Ok(AuthenticateUserOutcome::InvalidCredentials);
        }

        if user.is_disabled() {
            return Ok(AuthenticateUserOutcome::DisabledAccount);
        }

        Ok(AuthenticateUserOutcome::Authenticated(AuthenticatedUser {
            user,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use secrecy::{ExposeSecret, SecretString};
    use time::OffsetDateTime;

    use super::{AuthService, AuthenticateUserOutcome, PasswordHasher};
    use crate::core::error::AppError;
    use crate::core::users::{NewUser, User, UserRepository};

    struct FakeUserRepository {
        user: Option<User>,
    }

    #[async_trait]
    impl UserRepository for FakeUserRepository {
        async fn create(&self, _new_user: NewUser) -> Result<User, AppError> {
            Err(AppError::Internal(
                "not used in auth service tests".to_string(),
            ))
        }

        async fn find_by_id(&self, _user_id: &str) -> Result<Option<User>, AppError> {
            Ok(self.user.clone())
        }

        async fn find_by_username(&self, _username: &str) -> Result<Option<User>, AppError> {
            Ok(self.user.clone())
        }
    }

    struct FakePasswordHasher {
        expected_password: String,
        should_verify: bool,
    }

    #[async_trait]
    impl PasswordHasher for FakePasswordHasher {
        async fn hash_password(&self, _password: SecretString) -> Result<String, AppError> {
            Ok("unused-test-hash".to_string())
        }

        async fn verify_password(
            &self,
            password: SecretString,
            _password_hash: &str,
        ) -> Result<bool, AppError> {
            Ok(self.should_verify && password.expose_secret() == &self.expected_password)
        }
    }

    fn build_user(disabled_at: Option<OffsetDateTime>) -> User {
        User {
            id: "user_1".to_string(),
            username: "alice".to_string(),
            display_name: "Alice".to_string(),
            password_hash: "stored-hash".to_string(),
            created_at: OffsetDateTime::now_utc(),
            disabled_at,
        }
    }

    #[rocket::async_test]
    async fn returns_authenticated_user_for_valid_credentials() {
        let service = AuthService::new(
            Arc::new(FakeUserRepository {
                user: Some(build_user(None)),
            }),
            Arc::new(FakePasswordHasher {
                expected_password: "correct-password".to_string(),
                should_verify: true,
            }),
        );

        let outcome = service
            .authenticate_user("alice", SecretString::from("correct-password".to_string()))
            .await
            .expect("authentication should succeed");

        match outcome {
            AuthenticateUserOutcome::Authenticated(authenticated_user) => {
                assert_eq!(authenticated_user.user.username, "alice");
            }
            _ => panic!("expected authenticated outcome"),
        }
    }

    #[rocket::async_test]
    async fn returns_invalid_credentials_when_user_is_missing() {
        let service = AuthService::new(
            Arc::new(FakeUserRepository { user: None }),
            Arc::new(FakePasswordHasher {
                expected_password: "correct-password".to_string(),
                should_verify: true,
            }),
        );

        let outcome = service
            .authenticate_user(
                "missing",
                SecretString::from("correct-password".to_string()),
            )
            .await
            .expect("authentication should return an outcome");

        assert_eq!(outcome, AuthenticateUserOutcome::InvalidCredentials);
    }

    #[rocket::async_test]
    async fn returns_invalid_credentials_for_wrong_password() {
        let service = AuthService::new(
            Arc::new(FakeUserRepository {
                user: Some(build_user(None)),
            }),
            Arc::new(FakePasswordHasher {
                expected_password: "correct-password".to_string(),
                should_verify: true,
            }),
        );

        let outcome = service
            .authenticate_user("alice", SecretString::from("wrong-password".to_string()))
            .await
            .expect("authentication should return an outcome");

        assert_eq!(outcome, AuthenticateUserOutcome::InvalidCredentials);
    }

    #[rocket::async_test]
    async fn returns_disabled_account_for_matching_disabled_user() {
        let service = AuthService::new(
            Arc::new(FakeUserRepository {
                user: Some(build_user(Some(OffsetDateTime::now_utc()))),
            }),
            Arc::new(FakePasswordHasher {
                expected_password: "correct-password".to_string(),
                should_verify: true,
            }),
        );

        let outcome = service
            .authenticate_user("alice", SecretString::from("correct-password".to_string()))
            .await
            .expect("authentication should return an outcome");

        assert_eq!(outcome, AuthenticateUserOutcome::DisabledAccount);
    }
}
