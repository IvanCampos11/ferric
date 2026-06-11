use std::fmt;

/// Internal application error. Never expose this directly in HTTP responses.
/// Route handlers should convert to `web::errors::ApiError` at the boundary.
#[derive(Debug)]
pub enum AppError {
    /// A database operation failed.
    Database(sqlx::Error),
    /// The requested resource does not exist.
    NotFound,
    /// The caller is not authenticated.
    Unauthorized,
    /// The caller provided invalid or malformed input.
    BadRequest(String),
    /// An unexpected internal failure occurred.
    Internal(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Database(err) => write!(f, "database error: {err}"),
            AppError::NotFound => write!(f, "resource not found"),
            AppError::Unauthorized => write!(f, "unauthorized"),
            AppError::BadRequest(msg) => write!(f, "bad request: {msg}"),
            AppError::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AppError::Database(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        AppError::Database(err)
    }
}
