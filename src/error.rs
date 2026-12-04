//! One error type for the whole app.
//!
//! It renders as JSON for `/api/...` requests and as the `error` HTML template
//! everywhere else. Internal details are logged, never sent to the caller.

use rocket::http::{ContentType, Status};
use rocket::request::Request;
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
    #[error("authentication required")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("too many requests, try again later")]
    TooManyRequests,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A store (local folder or S3 bucket) failed. Details are logged.
    #[error("{0}")]
    Storage(String),
    /// Not enough disk space, or over a quota. The message is shown.
    #[error("{0}")]
    InsufficientStorage(String),
    #[error("{0}")]
    Internal(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub fn status(&self) -> Status {
        match self {
            Error::NotFound => Status::NotFound,
            Error::Unauthorized => Status::Unauthorized,
            Error::Forbidden => Status::Forbidden,
            Error::BadRequest(_) => Status::BadRequest,
            Error::Conflict(_) => Status::Conflict,
            Error::TooManyRequests => Status::TooManyRequests,
            // Usually temporary (bucket unreachable): clients should retry.
            Error::Storage(_) => Status::ServiceUnavailable,
            Error::InsufficientStorage(_) => Status::InsufficientStorage,
            Error::Database(_) | Error::Io(_) | Error::Internal(_) => Status::InternalServerError,
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Error::NotFound => "not_found",
            Error::Unauthorized => "unauthorized",
            Error::Forbidden => "forbidden",
            Error::BadRequest(_) => "bad_request",
            Error::Conflict(_) => "conflict",
            Error::TooManyRequests => "too_many_requests",
            Error::Storage(_) => "storage_unavailable",
            Error::InsufficientStorage(_) => "insufficient_storage",
            Error::Database(_) | Error::Io(_) | Error::Internal(_) => "internal_error",
        }
    }

    /// Message that is safe to show to the caller.
    fn public_message(&self) -> String {
        if let Error::InsufficientStorage(message) = self {
            message.clone()
        } else if matches!(self, Error::Storage(_)) {
            "Storage is unavailable right now. Try again later.".into()
        } else if self.status().code >= 500 {
            "An internal error occurred.".into()
        } else {
            self.to_string()
        }
    }
}

/// True if the error is a UNIQUE constraint violation.
pub fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db_error| db_error.is_unique_violation())
}

#[derive(Serialize)]
struct ApiErrorBody {
    error: &'static str,
    message: String,
}

impl<'r> Responder<'r, 'static> for Error {
    fn respond_to(self, request: &'r Request<'_>) -> response::Result<'static> {
        let status = self.status();
        if status.code >= 500 {
            // Path only: query strings can carry tokens (e.g. invite links).
            tracing::error!(error = %self, path = %request.uri().path(), "request failed");
        }

        let message = self.public_message();
        if request.uri().path().starts_with("/api/") {
            let body = Json(ApiErrorBody {
                error: self.code(),
                message,
            });
            return Response::build_from(body.respond_to(request)?)
                .status(status)
                .ok();
        }

        let page = Template::render(
            "error",
            context! { title: status.reason_lossy(), status: status.code, message },
        );
        match page.respond_to(request) {
            Ok(response) => Response::build_from(response).status(status).ok(),
            // Templates unavailable: fall back to plain text.
            Err(_) => Response::build()
                .status(status)
                .header(ContentType::Plain)
                .sized_body(None, std::io::Cursor::new(status.reason_lossy()))
                .ok(),
        }
    }
}
