//! Trying again after a passing error, and stopping when the user pauses.

use crate::{Error, Result};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long to wait after the `failures`-th failure in a row: 1 s, 2 s, 4 s ... up to 30 s.
pub(crate) fn backoff(failures: u32) -> Duration {
    Duration::from_millis((500u64 << failures.min(6)).min(30_000))
}

/// Do `work`, or stop with [`Error::Cancelled`] as soon as `stop` is cancelled.
pub(crate) async fn unless_stopped<T>(stop: &CancellationToken, work: impl Future<Output = T>) -> Result<T> {
    stop.run_until_cancelled(work).await.ok_or(Error::Cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_grow_up_to_half_a_minute() {
        let seconds: Vec<u64> = (1..=8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[tokio::test]
    async fn stopping_wins() {
        let stop = CancellationToken::new();
        assert_eq!(unless_stopped(&stop, async { 5 }).await.unwrap(), 5);
        stop.cancel();
        assert!(matches!(unless_stopped(&stop, std::future::pending::<()>()).await, Err(Error::Cancelled)));
    }
}
