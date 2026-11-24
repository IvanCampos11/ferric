use std::sync::{Arc, RwLock};

use sqlx::SqlitePool;

use crate::config::Config;
use crate::library::scan::ScanReport;
use crate::library::worker::ManifestQueue;
use crate::metadata::MetadataQueue;
use crate::rate_limit::RateLimits;

/// Everything handlers need, managed by Rocket as one piece of state.
/// Cheap to clone (everything is shared), so background tasks get a copy.
#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub config: Arc<Config>,
    pub limits: Arc<RateLimits>,
    pub manifests: ManifestQueue,
    pub metadata: MetadataQueue,
    /// Result of the most recent library scan.
    pub last_scan: Arc<RwLock<Option<ScanReport>>>,
    /// Scans never overlap (timer vs. "Scan now").
    pub scan_lock: Arc<tokio::sync::Mutex<()>>,
}
