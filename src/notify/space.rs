//! Warn when a local store's disk runs low on space. Each store is checked
//! every few minutes, and a notification goes out only when it *crosses*
//! the threshold (or is already below it at startup), not on every check.
//! It counts as recovered once free space is 10% above the threshold again,
//! so a disk hovering around it doesn't send a message each time.

use std::collections::HashMap;
use std::time::Duration;

use crate::state::AppState;

const CHECK_INTERVAL: Duration = Duration::from_secs(600);

/// Whether a store is low now, and whether that's news. `was_low` is
/// `None` before the first check.
pub fn crossed(was_low: Option<bool>, free: u64, threshold: u64) -> (bool, bool) {
    let recovered_at = threshold.saturating_add(threshold / 10);
    let low = match was_low {
        Some(true) => free < recovered_at,
        _ => free < threshold,
    };
    (low, low && was_low != Some(true))
}

/// The threshold in bytes: `notifications.low_space_mib`, but never below
/// `server.min_free_mib` (where writes start being refused).
pub fn threshold(state: &AppState) -> u64 {
    state
        .config
        .notifications
        .low_space_mib
        .max(state.config.server.min_free_mib)
        .saturating_mul(1024 * 1024)
}

pub fn start(state: AppState) {
    if !state.notify.is_enabled() || threshold(&state) == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut low: HashMap<String, bool> = HashMap::new();
        loop {
            check(&state, &mut low);
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

fn check(state: &AppState, low: &mut HashMap<String, bool>) {
    let threshold = threshold(state);
    for store in state.stores.all() {
        let Some(free) = store.free_space() else {
            continue;
        };
        let was_low = low.get(store.id()).copied();
        let (now_low, notify) = crossed(was_low, free, threshold);
        low.insert(store.id().to_string(), now_low);
        if notify {
            tracing::warn!(storage = %store.id(), free, "storage is low on space");
            state.notify.storage_low(store.id(), free);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::crossed;

    #[test]
    fn notifies_only_when_crossing() {
        let gib = 1 << 30;
        let threshold = 10 * gib;
        // Already low at startup: once.
        assert_eq!(crossed(None, gib, threshold), (true, true));
        assert_eq!(crossed(Some(true), gib, threshold), (true, false));
        // Fine at startup: nothing.
        assert_eq!(crossed(None, 20 * gib, threshold), (false, false));
        // Dropping below: once.
        assert_eq!(crossed(Some(false), 9 * gib, threshold), (true, true));
        assert_eq!(crossed(Some(true), 8 * gib, threshold), (true, false));
        // Just above the threshold isn't recovered yet...
        assert_eq!(
            crossed(Some(true), threshold + gib / 2, threshold),
            (true, false)
        );
        // ...10% above is, and the next drop notifies again.
        assert_eq!(crossed(Some(true), 12 * gib, threshold), (false, false));
        assert_eq!(crossed(Some(false), 9 * gib, threshold), (true, true));
    }
}
