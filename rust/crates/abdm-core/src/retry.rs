//! Trying again after a passing error, and stopping when the user pauses.

use crate::error::FailureKind;
use crate::{Error, Result};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// While nothing answers at all (the router restarts, or the PC has just woken up), it is worth
/// trying again for this long...
const SILENCE: Duration = Duration::from_hours(1);
/// ...this often.
const SILENT_PAUSE: Duration = Duration::from_secs(30);

/// How long to wait after the `failures`-th failure in a row: 1 s, 2 s, 4 s ... up to 30 s.
fn backoff(failures: u32) -> Duration {
    Duration::from_millis((500u64 << failures.min(6)).min(30_000))
}

/// Do `work`, or stop with [`Error::Cancelled`] as soon as `stop` is cancelled.
pub(crate) async fn unless_stopped<T>(stop: &CancellationToken, work: impl Future<Output = T>) -> Result<T> {
    stop.run_until_cancelled(work).await.ok_or(Error::Cancelled)
}

/// Do `attempt` until it works, or until trying again has no use any more. `retries` is what the
/// settings allow.
pub(crate) async fn persistently<T, F>(stop: &CancellationToken, retries: u32, mut attempt: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut retries = Retries::new(retries);
    loop {
        let error = match unless_stopped(stop, attempt()).await? {
            Ok(done) => return Ok(done),
            Err(e) => e,
        };
        let Some(pause) = retries.pause_after(&error) else { return Err(error) };
        tracing::debug!(%error, "trying again after {pause:?}");
        unless_stopped(stop, tokio::time::sleep(pause)).await?;
    }
}

/// Decides whether something that failed is tried again, and when.
#[derive(Debug)]
pub(crate) struct Retries {
    most: u32,
    failures: u32,
    /// When this row of failures began.
    since: Option<Instant>,
}

impl Retries {
    /// `most`: how often it is tried again after passing errors. With 0, it never is.
    pub(crate) fn new(most: u32) -> Self {
        Self { most, failures: 0, since: None }
    }

    /// How many failures in a row there were.
    pub(crate) fn failures(&self) -> u32 {
        self.failures
    }

    /// It went on a little: a new row begins.
    pub(crate) fn reset(&mut self) {
        (self.failures, self.since) = (0, None);
    }

    /// How long to wait after this failure before the next try, or `None` to give up.
    pub(crate) fn pause_after(&mut self, error: &Error) -> Option<Duration> {
        self.failures += 1;
        let since = *self.since.get_or_insert_with(Instant::now);
        if self.most == 0 || !may_pass(error) {
            return None;
        }
        if self.failures <= self.most {
            return Some(backoff(self.failures));
        }
        (is_silence(error) && since.elapsed() < SILENCE).then_some(SILENT_PAUSE)
    }
}

/// Whether the same request could work later. A bad certificate does not get better by asking again.
fn may_pass(error: &Error) -> bool {
    error.is_transient() && error.kind() != FailureKind::Certificate
}

/// Nothing answered: there was no connection, or it broke before the answer began.
pub(crate) fn is_silence(error: &Error) -> bool {
    matches!(error, Error::Network(e) if e.is_connect() || e.is_request())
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

    /// How often it is tried again, and for how long, if every try fails like this.
    async fn tries(most: u32, error: &Error) -> (u32, Duration) {
        let (mut retries, start) = (Retries::new(most), Instant::now());
        while let Some(pause) = retries.pause_after(error) {
            tokio::time::advance(pause).await;
        }
        (retries.failures() - 1, start.elapsed())
    }

    #[tokio::test]
    async fn silence_is_met_with_patience() {
        let client = reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_millis(1)).build().unwrap();
        let silence = Error::Network(client.get("http://127.0.0.1:1/").send().await.unwrap_err());
        assert!(is_silence(&silence));
        tokio::time::pause();
        let (count, time) = tries(3, &silence).await;
        assert!((120..=123).contains(&count) && time.as_secs() / 60 == 60, "{count} tries in {time:?}");
        assert_eq!(tries(0, &silence).await.0, 0, "the user does not want it");
        assert_eq!(tries(3, &Error::HttpStatus(503)).await, (3, Duration::from_secs(7)));
        assert_eq!(tries(3, &Error::HttpStatus(404)).await.0, 0, "a clear answer");
    }

    #[tokio::test(start_paused = true)]
    async fn passing_errors_are_not_told() {
        let mut answers = [Err(Error::HttpStatus(503)), Err(Error::HttpStatus(429)), Ok(7)].into_iter();
        let stop = CancellationToken::new();
        assert_eq!(persistently(&stop, 2, || std::future::ready(answers.next().unwrap())).await.unwrap(), 7);
        let gone = persistently(&stop, 2, || std::future::ready(Err::<(), _>(Error::HttpStatus(410)))).await;
        assert!(matches!(gone, Err(Error::HttpStatus(410))));
    }
}
