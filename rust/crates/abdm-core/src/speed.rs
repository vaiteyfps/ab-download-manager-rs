//! Speed limits, which all connections share, and measuring the speed.

use crate::sync::lock;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Even a very low limit lets this much through at once.
const MIN_BURST: f64 = 16.0 * 1024.0;
/// The longest wait before the rate is looked up again, so changes apply quickly.
const MAX_WAIT: f64 = 0.25;

/// Lets a number of bytes per second through, for all callers together (a "token bucket" that
/// holds at most a quarter of a second, so bursts stay small). A rate of 0 means no limit.
#[derive(Debug)]
pub struct SpeedLimiter {
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    filled: Instant,
}

impl SpeedLimiter {
    /// A limiter for `rate` bytes per second.
    pub fn new(rate: u64) -> Self {
        Self { rate: AtomicU64::new(rate), bucket: Mutex::new(Bucket { tokens: 0.0, filled: Instant::now() }) }
    }

    /// Change the rate; connections that are waiting notice within a quarter of a second.
    pub fn set_rate(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    /// Bytes per second; 0 = no limit.
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` may pass. Returns at once when there is no limit.
    pub async fn acquire(&self, bytes: u64) {
        let mut missing = bytes as f64;
        while let Some(wait) = self.take(&mut missing) {
            tokio::time::sleep(wait).await;
        }
    }

    /// Take what the bucket holds. Returns how long to wait for more, if any is missing.
    fn take(&self, missing: &mut f64) -> Option<Duration> {
        let rate = self.rate() as f64;
        if rate <= 0.0 {
            return None;
        }
        let capacity = (rate / 4.0).max(MIN_BURST);
        let mut bucket = lock(&self.bucket);
        let now = Instant::now();
        let gained = now.duration_since(bucket.filled).as_secs_f64() * rate;
        bucket.tokens = (bucket.tokens + gained).min(capacity);
        bucket.filled = now;
        let taken = missing.min(bucket.tokens.max(0.0));
        bucket.tokens -= taken;
        *missing -= taken;
        (*missing > 0.0).then(|| Duration::from_secs_f64((missing.min(capacity) / rate).min(MAX_WAIT)).max(Duration::from_millis(1)))
    }
}

/// Measures the speed of a download over the last few seconds.
#[derive(Debug, Default)]
pub(crate) struct SpeedMeter(VecDeque<(Instant, u64)>);

impl SpeedMeter {
    const WINDOW: Duration = Duration::from_secs(4);

    /// By now, `total` bytes have arrived.
    pub(crate) fn add(&mut self, now: Instant, total: u64) {
        if total == 0 && self.0.is_empty() {
            // How much was there before is not known yet; it must not count as just arrived.
            return;
        }
        self.0.push_back((now, total));
        while self.0.front().is_some_and(|(then, _)| now.duration_since(*then) > Self::WINDOW) {
            self.0.pop_front();
        }
    }

    /// Bytes per second.
    pub(crate) fn speed(&self) -> u64 {
        let (Some((start, before)), Some((end, after))) = (self.0.front(), self.0.back()) else {
            return 0;
        };
        let seconds = end.duration_since(*start).as_secs_f64();
        if seconds > 0.0 { (after.saturating_sub(*before) as f64 / seconds) as u64 } else { 0 }
    }
}

/// The two limits a download obeys.
#[derive(Debug, Clone)]
pub(crate) struct SpeedLimits {
    /// For all downloads together.
    pub(crate) global: Arc<SpeedLimiter>,
    /// For this download.
    pub(crate) own: Arc<SpeedLimiter>,
}

impl SpeedLimits {
    /// Wait until both limits let `bytes` pass.
    pub(crate) async fn acquire(&self, bytes: usize) {
        self.global.acquire(bytes as u64).await;
        self.own.acquire(bytes as u64).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_is_instant() {
        let limiter = SpeedLimiter::new(0);
        let start = Instant::now();
        limiter.acquire(1 << 30).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn speed_is_that_of_the_last_seconds() {
        let (start, mut meter) = (Instant::now(), SpeedMeter::default());
        assert_eq!(meter.speed(), 0);
        for second in 0..=10 {
            // Slow at first, 1000 bytes per second in the end.
            meter.add(start + Duration::from_secs(second), if second < 5 { second } else { (second - 5) * 1000 });
        }
        assert_eq!(meter.speed(), 1000);
        // It goes on with what was there before: that did not arrive in this second.
        let mut resumed = SpeedMeter::default();
        for (second, total) in [0, 0, 30_000_000, 30_000_500].into_iter().enumerate() {
            resumed.add(start + Duration::from_secs(second as u64), total);
        }
        assert_eq!(resumed.speed(), 500);
        // The file began again: no nonsense.
        meter.add(start + Duration::from_secs(11), 0);
        assert_eq!(meter.speed(), 0);
    }

    #[tokio::test]
    async fn limits_rate() {
        let limiter = SpeedLimiter::new(200_000);
        let start = Instant::now();
        for _ in 0..10 {
            limiter.acquire(20_000).await;
        }
        let secs = start.elapsed().as_secs_f64();
        // 200 KB at 200 KB/s is about a second (minus the first burst).
        assert!(secs > 0.6 && secs < 1.6, "took {secs}");
    }
}
