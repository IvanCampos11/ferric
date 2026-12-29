use std::sync::{Arc, RwLock};

use sqlx::SqlitePool;

use crate::config::Config;
use crate::library::scan::ScanReport;
use crate::library::worker::ManifestQueue;
use crate::library::ManifestCache;
use crate::metadata::artwork_key::SteamGridDbKey;
use crate::metadata::MetadataQueue;
use crate::notify::Notifier;
use crate::rate_limit::RateLimits;
use crate::storage::Stores;

/// Everything handlers need, managed by Rocket as one piece of state.
/// Cheap to clone (everything is shared), so background tasks get a copy.
#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub config: Arc<Config>,
    /// Local folders and S3 buckets holding saves, artwork and backups.
    pub stores: Stores,
    pub limits: Arc<RateLimits>,
    pub manifests: ManifestQueue,
    /// Recently parsed manifests, for chunk and pack downloads.
    pub manifest_cache: ManifestCache,
    pub metadata: MetadataQueue,
    /// The SteamGridDB key in use (changeable on the admin page).
    pub steamgriddb_key: SteamGridDbKey,
    /// Result of the most recent library scan.
    pub last_scan: Arc<RwLock<Option<ScanReport>>>,
    /// Scans never overlap (timer vs. "Scan now").
    pub scan_lock: Arc<tokio::sync::Mutex<()>>,
    /// Integrity checks never overlap either.
    pub integrity_lock: Arc<tokio::sync::Mutex<()>>,
    /// Webhook notifications (does nothing when none is configured).
    pub notify: Notifier,
}
