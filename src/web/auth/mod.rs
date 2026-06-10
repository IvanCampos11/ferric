use std::collections::HashSet;
use std::ops::Deref;
use std::sync::{Arc, Mutex};

use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};

use crate::core::users::{User, UserRepository};
use crate::integrations::auth::AuthTokenManager;
use crate::web::errors::{ApiError, ApiErrorBody};

#[derive(Clone)]
pub struct AuthState {
	user_repository: Arc<dyn UserRepository>,
	token_manager: AuthTokenManager,
	revoked_token_ids: Arc<Mutex<HashSet<String>>>,
}

impl AuthState {
	pub fn new(user_repository: Arc<dyn UserRepository>, token_manager: AuthTokenManager) -> Self {
		Self {
			user_repository,
			token_manager,
			revoked_token_ids: Arc::new(Mutex::new(HashSet::new())),
		}
	}

	pub fn issue_access_token(&self, user_id: &str) -> Result<String, crate::core::error::AppError> {
		self.token_manager.issue_for_user(user_id)
	}

	pub fn access_token_ttl_seconds(&self) -> i64 {
		self.token_manager.token_ttl_seconds()
	}

	pub fn revoke_token_id(&self, token_id: &str) {
		if let Ok(mut revoked_token_ids) = self.revoked_token_ids.lock() {
			revoked_token_ids.insert(token_id.to_string());
		}
	}

	fn is_token_revoked(&self, token_id: &str) -> bool {
		match self.revoked_token_ids.lock() {
			Ok(revoked_token_ids) => revoked_token_ids.contains(token_id),
			Err(_) => false,
		}
	}

	async fn resolve_user_from_bearer_token(
		&self,
		token: &str,
	) -> Result<(User, String), crate::core::error::AppError> {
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

		Ok((user, claims.jti))
	}
}

#[derive(Clone, Debug)]
pub struct CurrentUser {
	pub user: User,
	token_id: String,
}

impl CurrentUser {
	pub fn token_id(&self) -> &str {
		&self.token_id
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
			Ok((user, token_id)) => Outcome::Success(CurrentUser { user, token_id }),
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