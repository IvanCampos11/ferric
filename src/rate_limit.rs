//! Tiny fixed-window rate limiter for login, pairing and problem reports.
//! In-memory on purpose: Ferric is a single process.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rocket::request::{FromRequest, Outcome, Request};

use crate::error::{Error, Result};

pub struct RateLimiter {
    max_hits: u32,
    window: Duration,
    hits: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    pub fn new(max_hits: u32, window: Duration) -> Self {
        Self {
            max_hits,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Record a hit for `key`; error once the window's budget is used up.
    pub fn check(&self, key: &str) -> Result<()> {
        let now = Instant::now();
        let mut hits = self
            .hits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if hits.len() > 10_000 {
            hits.retain(|_, (start, _)| now.duration_since(*start) < self.window);
        }

        let entry = hits.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        entry.1 += 1;

        if entry.1 > self.max_hits {
            Err(Error::TooManyRequests)
        } else {
            Ok(())
        }
    }
}

pub struct RateLimits {
    /// Password logins and invite redemption.
    pub login: RateLimiter,
    /// Entering a device pairing code in the browser.
    pub pairing: RateLimiter,
    /// Clients starting a pairing request.
    pub client_start: RateLimiter,
    /// Problem reports, per client.
    pub reports: RateLimiter,
}

impl Default for RateLimits {
    fn default() -> Self {
        let five_minutes = Duration::from_secs(5 * 60);
        Self {
            login: RateLimiter::new(10, five_minutes),
            pairing: RateLimiter::new(10, five_minutes),
            client_start: RateLimiter::new(20, five_minutes),
            reports: RateLimiter::new(crate::reports::REPORTS_PER_HOUR, Duration::from_secs(3600)),
        }
    }
}

/// The caller's IP as Rocket sees it (honours `server.ip_header` if set).
pub struct ClientIp(pub String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ClientIp {
    type Error = std::convert::Infallible;

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        let ip = request
            .client_ip()
            .map(|ip: IpAddr| ip.to_string())
            .unwrap_or_else(|| "unknown".into());
        Outcome::Success(ClientIp(ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_budget_and_keys_are_independent() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        assert!(limiter.check("a").is_ok());
        assert!(limiter.check("a").is_ok());
        assert!(limiter.check("a").is_err());
        assert!(limiter.check("b").is_ok());
    }

    #[test]
    fn window_resets() {
        let limiter = RateLimiter::new(1, Duration::from_millis(1));
        assert!(limiter.check("a").is_ok());
        std::thread::sleep(Duration::from_millis(5));
        assert!(limiter.check("a").is_ok());
    }
}
