use std::sync::Arc;

use sqlx::SqlitePool;

use crate::config::Config;
use crate::library::worker::ManifestQueue;
use crate::rate_limit::RateLimits;

/// Everything handlers need, managed by Rocket as one piece of state.
pub struct AppState {
    pub pool: SqlitePool,
    pub config: Arc<Config>,
    pub limits: RateLimits,
    pub manifests: ManifestQueue,
}
