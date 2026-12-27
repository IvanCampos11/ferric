//! Recurring background work, all started from one place.
//!
//! * library scans every `scan.interval_minutes` (auto-import)
//! * hourly cleanup: expired sessions and pairing requests, idle uploads,
//!   orphaned save snapshots and stale temporary files, old problem reports,
//!   games and users that have been in the trash long enough
//! * daily removal of game data (chunks and packs) nothing uses any more
//! * database backups every `backup.interval_hours`
//! * integrity checks every `integrity.interval_hours`
//! * a reachability check of every store at startup
//! * free space checks of local stores, when webhook notifications are on
//!
//! The manifest and metadata workers are queues, started by their modules.

use std::time::Duration;

use crate::state::AppState;
use crate::util::now;

/// First cleanup shortly after startup, then hourly.
const CLEANUP_DELAY: Duration = Duration::from_secs(60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);
/// Removing unused game data lists and deletes objects (which costs API
/// calls on S3), so it runs daily rather than hourly.
const GARBAGE_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// How often to check whether a backup is due.
const BACKUP_CHECK_INTERVAL: Duration = Duration::from_secs(600);

pub fn start(state: &AppState) {
    check_stores(state.clone());
    if state.config.scan.auto_import && state.config.scan.interval_minutes > 0 {
        start_scans(state.clone());
    }
    start_cleanup(state.clone());
    start_garbage_collection(state.clone());
    if state.config.backup.interval_hours > 0 {
        start_backups(state.clone());
    }
    if state.config.integrity.interval_hours > 0 {
        start_integrity_checks(state.clone());
    }
    crate::notify::space::start(state.clone());
}

fn start_integrity_checks(state: AppState) {
    let interval = time::Duration::hours(state.config.integrity.interval_hours as i64);
    tokio::spawn(async move {
        // Not right at startup: let scans and the manifest queue settle.
        tokio::time::sleep(CLEANUP_DELAY * 10).await;
        loop {
            let due = match crate::integrity::last_finished(&state.pool).await {
                Ok(Some(last)) => last + interval <= now(),
                Ok(None) => true,
                Err(error) => {
                    tracing::warn!(%error, "couldn't check when integrity was last checked");
                    false
                }
            };
            if due {
                if let Err(error) = crate::integrity::run(&state).await {
                    tracing::error!(%error, "integrity check failed");
                }
            }
            tokio::time::sleep(CLEANUP_INTERVAL).await;
        }
    });
}

fn check_stores(state: AppState) {
    tokio::spawn(async move {
        for store in state.stores.all() {
            match store.ping().await {
                Ok(()) => {
                    tracing::info!(storage = %store.id(), at = %store.describe(), "storage ready")
                }
                Err(error) => tracing::error!(%error, "storage is not reachable"),
            }
        }
    });
}

fn start_scans(state: AppState) {
    let interval = Duration::from_secs(state.config.scan.interval_minutes * 60);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            if let Err(error) = crate::library::scan::run(&state).await {
                tracing::warn!(%error, "scheduled library scan failed");
            }
            tokio::time::sleep(interval).await;
        }
    });
}

fn start_cleanup(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(CLEANUP_DELAY).await;
        loop {
            cleanup(&state).await;
            tokio::time::sleep(CLEANUP_INTERVAL).await;
        }
    });
}

/// One round of cleanup. Each step is independent: one failing doesn't
/// stop the others.
pub async fn cleanup(state: &AppState) {
    if let Err(error) = crate::auth::prune_expired(&state.pool).await {
        tracing::warn!(%error, "pruning expired sessions failed");
    }
    if let Err(error) = crate::uploads::expire(&state.pool, &state.config).await {
        tracing::warn!(%error, "cleaning up stale uploads failed");
    }
    if let Err(error) = crate::saves::chunked::expire(&state.pool, &state.config).await {
        tracing::warn!(%error, "cleaning up stale save uploads failed");
    }
    if let Err(error) = crate::saves::sweep(&state.pool, &state.config, &state.stores).await {
        tracing::warn!(%error, "cleaning up save snapshots failed");
    }
    if let Err(error) = crate::reports::prune(&state.pool, state.config.reports.keep_days).await {
        tracing::warn!(%error, "pruning old problem reports failed");
    }
    if let Err(error) = crate::library::cleanup::prune_all(&state.pool, &state.config).await {
        tracing::warn!(%error, "removing old versions failed");
    }
    let keep_days = state.config.trash.keep_days;
    if let Err(error) =
        crate::library::trash::purge_due(&state.pool, &state.config, &state.stores, keep_days).await
    {
        tracing::warn!(%error, "emptying the trash of games failed");
    }
    if let Err(error) = crate::auth::trash::purge_due(&state.pool, keep_days).await {
        tracing::warn!(%error, "emptying the trash of users failed");
    }
}

fn start_garbage_collection(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(CLEANUP_DELAY * 5).await;
        loop {
            if let Err(error) =
                crate::library::content::collect_garbage(&state.pool, &state.stores).await
            {
                tracing::warn!(%error, "removing unused game data failed");
            }
            tokio::time::sleep(GARBAGE_INTERVAL).await;
        }
    });
}

fn start_backups(state: AppState) {
    let interval = time::Duration::hours(state.config.backup.interval_hours as i64);
    tokio::spawn(async move {
        loop {
            let due = match crate::backup::latest(&state.stores).await {
                Ok(Some(latest)) => latest + interval <= now(),
                Ok(None) => true,
                Err(error) => {
                    tracing::warn!(%error, "couldn't check for recent backups");
                    false
                }
            };
            if due {
                if let Err(error) =
                    crate::backup::run(&state.pool, &state.config, &state.stores).await
                {
                    tracing::error!(%error, "scheduled database backup failed");
                    state.notify.backup_failed();
                }
            }
            tokio::time::sleep(BACKUP_CHECK_INTERVAL).await;
        }
    });
}
