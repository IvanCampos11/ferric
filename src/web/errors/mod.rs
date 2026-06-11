use rocket::http::Status;
use rocket::request::Request;
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use serde::Serialize;
use tracing::error;

use crate::core::error::AppError;

/// The JSON body sent to clients on every error response.
///
/// Shape is stable — clients can always expect these two fields.
///
/// ```json
/// { "error": "not_found", "message": "The requested resource was not found." }
/// ```
#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    /// Machine-readable error code.
    pub error: &'static str,
    /// Human-readable description safe to show callers.
    pub message: String,
}

/// HTTP-level error returned from route handlers.
///
/// Implements `Responder` so handlers can return `Result<Json<T>, ApiError>` directly.
/// Constructed via `From<AppError>`, which ensures internal details are not leaked.
#[derive(Debug)]
pub struct ApiError {
    pub status: Status,
    pub body: ApiErrorBody,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: Status, error: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: ApiErrorBody {
                error,
                message: message.into(),
            },
        }
    }
}

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        match err {
            AppError::NotFound => ApiError::new(
                Status::NotFound,
                "not_found",
                "The requested resource was not found.",
            ),

            AppError::Unauthorized => ApiError::new(
                Status::Unauthorized,
                "unauthorized",
                "Authentication is required.",
            ),

            AppError::BadRequest(msg) => ApiError::new(Status::BadRequest, "bad_request", msg),

            AppError::Database(db_err) => {
                error!(err = %db_err, "database error");
                ApiError::new(
                    Status::InternalServerError,
                    "internal_error",
                    "An internal error occurred.",
                )
            }

            AppError::Internal(msg) => {
                error!(err = %msg, "internal error");
                ApiError::new(
                    Status::InternalServerError,
                    "internal_error",
                    "An internal error occurred.",
                )
            }
        }
    }
}

impl<'r> Responder<'r, 'static> for ApiError {
    fn respond_to(self, request: &'r Request<'_>) -> response::Result<'static> {
        let status = self.status;
        Response::build_from(Json(self.body).respond_to(request)?)
            .status(status)
            .ok()
    }
}
