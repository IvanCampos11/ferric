use std::ops::Deref;
use std::sync::Arc;

use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};

use crate::core::users::{User, UserRepository};
use crate::integrations::auth::AuthTokenManager;
use crate::web::errors::{ApiError, ApiErrorBody};

#[derive(Clone)]
pub struct AuthState {
	user_repository: Arc<dyn UserRepository>,
	token_manager: AuthTokenManager,
}

impl AuthState {
	pub fn new(user_repository: Arc<dyn UserRepository>, token_manager: AuthTokenManager) -> Self {
		Self {
			user_repository,
			token_manager,
		}
	}

	pub fn issue_access_token(&self, user_id: &str) -> Result<String, crate::core::error::AppError> {
		self.token_manager.issue_for_user(user_id)
	}

	pub fn access_token_ttl_seconds(&self) -> i64 {
		self.token_manager.token_ttl_seconds()
	}

	async fn resolve_user_from_bearer_token(
		&self,
		token: &str,
	) -> Result<User, crate::core::error::AppError> {
		let claims = self.token_manager.validate(token)?;
		let Some(user) = self.user_repository.find_by_id(&claims.sub).await? else {
			return Err(crate::core::error::AppError::Unauthorized);
		};

		if user.is_disabled() {
			return Err(crate::core::error::AppError::Unauthorized);
		}

		Ok(user)
	}
}

#[derive(Clone, Debug)]
pub struct CurrentUser(pub User);

impl Deref for CurrentUser {
	type Target = User;

	fn deref(&self) -> &Self::Target {
		&self.0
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
			Ok(user) => Outcome::Success(CurrentUser(user)),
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