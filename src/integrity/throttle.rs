//! Throttled reading and hashing.

use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::storage::SizedReader;

/// Reads at most `max_per_second` bytes per second, on average.
pub(super) struct Throttle {
    max_per_second: u64,
    started: Instant,
    pub(super) bytes: u64,
}

impl Throttle {
    pub(super) fn new(max_mib_per_second: u64) -> Self {
        Self {
            max_per_second: max_mib_per_second.saturating_mul(1024 * 1024),
            started: Instant::now(),
            bytes: 0,
        }
    }

    pub(super) async fn consumed(&mut self, bytes: u64) {
        self.bytes += bytes;
        if self.max_per_second == 0 {
            return;
        }
        let due = Duration::from_secs_f64(self.bytes as f64 / self.max_per_second as f64);
        if let Some(wait) = due.checked_sub(self.started.elapsed()) {
            tokio::time::sleep(wait).await;
        }
    }
}

/// SHA-256 of a stream, throttled.
pub(super) async fn hash_reader(
    reader: &mut SizedReader,
    throttle: &mut Throttle,
) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        throttle.consumed(read as u64).await;
    }
    Ok(hex::encode(hasher.finalize()))
}
