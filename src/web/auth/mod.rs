use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex};

use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};
use time::OffsetDateTime;

use crate::core::users::{User, UserRepository};
use crate::integrations::auth::AuthTokenManager;
use crate::web::errors::{ApiError, ApiErrorBody};

#[derive(Clone)]
pub struct AuthState {
    user_repository: Arc<dyn UserRepository>,
    token_manager: AuthTokenManager,
    /// Maps jti -> expires_at (unix timestamp). Entries are lazily pruned on
    /// each revocation so the set stays bounded to currently-valid tokens.
    revoked_token_ids: Arc<Mutex<HashMap<String, i64>>>,
}

impl AuthState {
    pub fn new(user_repository: Arc<dyn UserRepository>, token_manager: AuthTokenManager) -> Self {
        Self {
            user_repository,
            token_manager,
            revoked_token_ids: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn issue_access_token(
        &self,
        user_id: &str,
    ) -> Result<String, crate::core::error::AppError> {
        self.token_manager.issue_for_user(user_id)
    }

    pub fn access_token_ttl_seconds(&self) -> i64 {
        self.token_manager.token_ttl_seconds()
    }

    /// Revoke a token by its jti. Also prunes entries for tokens that have
    /// already expired naturally, keeping memory usage bounded.
    pub fn revoke_token_id(&self, token_id: &str, expires_at: i64) {
        match self.revoked_token_ids.lock() {
            Ok(mut revoked) => {
                let now = OffsetDateTime::now_utc().unix_timestamp();
                revoked.retain(|_, exp| *exp > now);
                revoked.insert(token_id.to_string(), expires_at);
            }
            Err(_) => {
                tracing::error!("revoked_token_ids mutex is poisoned; logout may not take effect");
            }
        }
    }

    fn is_token_revoked(&self, token_id: &str) -> bool {
        match self.revoked_token_ids.lock() {
            Ok(revoked) => revoked.contains_key(token_id),
            Err(_) => {
                tracing::error!(
                    "revoked_token_ids mutex is poisoned; treating token as non-revoked"
                );
                false
            }
        }
    }

    async fn resolve_user_from_bearer_token(
        &self,
        token: &str,
    ) -> Result<(User, String, i64), crate::core::error::AppError> {
        let claims = self.token_manager.validate(token)?;

        if self.is_token_revoked(&claims.jti) {
            return Err(crate::core::error::AppError::Unauthorized);
        }

        let Some(user) = self.user_repository.find_by_id(&claims.sub).await? else {
            return Err(crate::core::error::AppError::Unauthorized);
        };

        if user.is_disabled() {
            return Err(crate::core::error::AppError::Unauthorized);
        }

        Ok((user, claims.jti, claims.exp))
    }
}

#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub user: User,
    token_id: String,
    expires_at: i64,
}

impl CurrentUser {
    pub fn token_id(&self) -> &str {
        &self.token_id
    }

    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

impl Deref for CurrentUser {
    type Target = User;

    fn deref(&self) -> &Self::Target {
        &self.user
    }
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for CurrentUser {
    type Error = ApiError;

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        let Some(auth_state) = request.rocket().state::<AuthState>() else {
            return Outcome::Error((
                Status::InternalServerError,
                ApiError {
                    status: Status::InternalServerError,
                    body: ApiErrorBody {
                        error: "internal_error",
                        message: "An internal error occurred.".to_string(),
                    },
                },
            ));
        };

        let Some(header_value) = request.headers().get_one("Authorization") else {
            return Outcome::Error((Status::Unauthorized, unauthorized_error()));
        };

        let Some(token) = header_value.strip_prefix("Bearer ") else {
            return Outcome::Error((Status::Unauthorized, unauthorized_error()));
        };

        match auth_state.resolve_user_from_bearer_token(token).await {
            Ok((user, token_id, expires_at)) => Outcome::Success(CurrentUser {
                user,
                token_id,
                expires_at,
            }),
            Err(crate::core::error::AppError::Unauthorized) => {
                Outcome::Error((Status::Unauthorized, unauthorized_error()))
            }
            Err(error) => Outcome::Error((Status::InternalServerError, error.into())),
        }
    }
}

fn unauthorized_error() -> ApiError {
    ApiError {
        status: Status::Unauthorized,
        body: ApiErrorBody {
            error: "unauthorized",
            message: "Authentication is required.".to_string(),
        },
    }
}
