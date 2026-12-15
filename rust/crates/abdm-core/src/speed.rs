//! Token-bucket speed limiting shared between connections.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Limits throughput to `rate` bytes/second across every caller. A rate of 0 means unlimited.
/// The bucket holds at most a quarter second of tokens so bursts stay small.
#[derive(Debug)]
pub struct SpeedLimiter {
    rate: AtomicU64,
    state: Mutex<Bucket>,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

impl SpeedLimiter {
    pub fn new(rate: u64) -> Self {
        Self { rate: AtomicU64::new(rate), state: Mutex::new(Bucket { tokens: 0.0, last: Instant::now() }) }
    }

    pub fn set_rate(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` may pass. Returns immediately when unlimited.
    pub async fn acquire(&self, bytes: u64) {
        let mut remaining = bytes as f64;
        loop {
            let rate = self.rate();
            if rate == 0 {
                return;
            }
            let wait = {
                let mut b = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let now = Instant::now();
                let capacity = (rate as f64 / 4.0).max(16.0 * 1024.0);
                b.tokens = (b.tokens + now.duration_since(b.last).as_secs_f64() * rate as f64).min(capacity);
                b.last = now;
                let take = remaining.min(b.tokens.max(0.0));
                b.tokens -= take;
                remaining -= take;
                if remaining <= 0.0 {
                    return;
                }
                // Wait for the rest, but at most 250 ms so rate changes apply quickly.
                Duration::from_secs_f64((remaining.min(capacity) / rate as f64).min(0.25))
            };
            tokio::time::sleep(wait.max(Duration::from_millis(1))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_is_instant() {
        let l = SpeedLimiter::new(0);
        let t = Instant::now();
        l.acquire(1 << 30).await;
        assert!(t.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn limits_rate() {
        let l = SpeedLimiter::new(200_000);
        let t = Instant::now();
        for _ in 0..10 {
            l.acquire(20_000).await;
        }
        let secs = t.elapsed().as_secs_f64();
        // 200 KB at 200 KB/s ~= 1s (minus the initial burst allowance).
        assert!(secs > 0.6 && secs < 1.6, "took {secs}");
    }
}
