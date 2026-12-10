//! Sampled deep checks for buckets: besides the listing, a small random
//! share of objects is downloaded and re-hashed each run, within a byte
//! budget, so silent damage in a bucket is found eventually without paying
//! egress for everything.

use rand::Rng;

use super::throttle::hash_reader;
use super::Run;
use crate::config::IntegrityConfig;
use crate::storage::SizedReader;

/// Which bucket objects to download this run.
pub(super) struct Sampler {
    /// Chance of picking each object, 0.0–1.0.
    chance: f64,
    /// Bytes still allowed this run.
    remaining: u64,
}

impl Sampler {
    pub(super) fn new(config: &IntegrityConfig) -> Self {
        let percent = if config.sample_percent.is_finite() {
            config.sample_percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        Self {
            chance: percent / 100.0,
            remaining: config.sample_max_mib.saturating_mul(1024 * 1024),
        }
    }

    /// Whether to download the next object.
    pub(super) fn pick(&mut self) -> bool {
        self.pick_with(rand::thread_rng().gen::<f64>())
    }

    /// `roll` is uniform in 0.0..1.0.
    fn pick_with(&self, roll: f64) -> bool {
        self.remaining > 0 && roll < self.chance
    }

    /// The budget can overshoot by the last object; the next one isn't
    /// picked once it's used up.
    fn spent(&mut self, bytes: u64) {
        self.remaining = self.remaining.saturating_sub(bytes);
    }
}

impl Run<'_> {
    /// Download a picked bucket object and return its SHA-256 (throttled,
    /// counted against the budget and in the report).
    pub(super) async fn sample_hash(
        &mut self,
        reader: &mut SizedReader,
    ) -> std::io::Result<String> {
        let before = self.throttle.bytes;
        let hash = hash_reader(reader, &mut self.throttle).await;
        self.sampler.spent(self.throttle.bytes - before);
        self.report.sampled += 1;
        hash
    }
}

/// Problem text for a sampled object whose bytes don't match.
pub(super) const DAMAGED_IN_BUCKET: &str =
    "damaged in the bucket (a sampled download doesn't match its SHA-256)";

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(sample_percent: f64, sample_max_mib: u64) -> Sampler {
        Sampler::new(&IntegrityConfig {
            sample_percent,
            sample_max_mib,
            ..IntegrityConfig::default()
        })
    }

    #[test]
    fn picks_about_the_configured_share() {
        let sampler = sampler(5.0, 100);
        assert!(sampler.pick_with(0.0));
        assert!(sampler.pick_with(0.049));
        assert!(!sampler.pick_with(0.05));
        assert!(!sampler.pick_with(0.99));
    }

    #[test]
    fn off_when_zero_or_nonsense() {
        for percent in [0.0, -3.0, f64::NAN, f64::INFINITY] {
            assert!(!sampler(percent, 100).pick_with(0.0), "{percent}");
        }
        assert!(!sampler(100.0, 0).pick_with(0.0), "no budget");
        // Over 100% just means everything.
        assert!(sampler(250.0, 100).pick_with(0.999));
    }

    #[test]
    fn stops_once_the_budget_is_used() {
        let mut sampler = sampler(100.0, 1);
        assert!(sampler.pick_with(0.5));
        sampler.spent(600 * 1024);
        assert!(sampler.pick_with(0.5), "still 424 KiB left");
        sampler.spent(600 * 1024);
        assert!(!sampler.pick_with(0.5));
        sampler.spent(1);
        assert_eq!(sampler.remaining, 0);
    }
}
