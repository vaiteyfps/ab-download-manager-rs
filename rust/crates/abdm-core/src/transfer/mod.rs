//! The transfer of one file over several connections, into its temp file.
//!
//! Each connection gets a part of the file and writes it to its place. When there are no parts
//! left, a connection shares what the busiest other one still has to do, so that
//! all of them stay busy until the end. At the very end, one that is free takes over the whole
//! rest of a part whose connection is too slow for it.

mod connection;
mod parts;

pub(crate) use parts::{PartTable, cover, initial_parts};

use crate::http::{self, RequestSpec};
use crate::progress::Progress;
use crate::retry::{Retries, is_silence, unless_stopped};
use crate::speed::SpeedLimits;
use crate::sync::lock;
use crate::{Error, Result};
use parts::Work;
use reqwest::Client;
use reqwest::header::HeaderValue;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

/// How many times in a row a connection fails before it leaves the work to the others.
const LEAVE_AFTER: u32 = 3;
/// How long to wait when the server turned the last connection away, too.
const REFUSED_PAUSE: Duration = Duration::from_secs(1);
/// How often a free connection looks whether another one is too slow.
const LOOK_AGAIN: Duration = Duration::from_millis(250);
/// After an answer that was shorter than asked for, the rest is asked for at once if this much came.
const WORTH_ASKING: u64 = 64 * 1024;

/// Everything there is to know for the transfer of one file. Its parts are in `progress`.
#[derive(Debug)]
pub(crate) struct Transfer {
    pub(crate) client: Client,
    /// The link, as it was given.
    pub(crate) link: RequestSpec,
    /// Where the link leads to. All connections go there: one link can lead to many mirrors, and
    /// each of them marks its copy of the file in its own way.
    pub(crate) address: Mutex<RequestSpec>,
    /// The temp file, which exists already.
    pub(crate) file: PathBuf,
    /// The size of the file, when it is certain. A server without ranges can make the file anew for
    /// each request, so there the answer itself says where it ends.
    pub(crate) size: Option<u64>,
    /// The server can send any part of the file.
    pub(crate) resumable: bool,
    /// The whole space for it is taken already, so it cannot run out.
    pub(crate) reserved: bool,
    /// Goes along with every request, so that all connections get the same version.
    pub(crate) validator: Option<HeaderValue>,
    pub(crate) connections: u32,
    /// Split parts for connections that have nothing left to do, into pieces of this size or
    /// more.
    pub(crate) split: Option<u64>,
    pub(crate) max_retries: u32,
    pub(crate) min_free_space: u64,
    pub(crate) limits: SpeedLimits,
    pub(crate) cancel: CancellationToken,
    pub(crate) progress: Arc<Progress>,
}

/// A connection that gave up because the server would not serve it. Many servers allow only a
/// few connections per visitor: the others finish the file, its part included.
#[derive(Debug)]
struct Refused {
    error: Error,
    /// No connection received anything during all of its attempts: the server is not busy with
    /// the others, it does not answer at all.
    stalled: bool,
}

impl Transfer {
    /// Download everything that is missing. Fails with [`Error::Cancelled`] when paused.
    pub(crate) async fn run(self: &Arc<Self>) -> Result<()> {
        loop {
            let before = self.progress.downloaded();
            let refused = self.connect_all().await?;
            if self.progress.parts.all_done() {
                return Ok(());
            }
            match refused {
                // The server did send something before it turned the last connection away, too:
                // give it a moment and try again. Every such round needs progress.
                Some(refused) if !refused.stalled && self.progress.downloaded() > before => {
                    unless_stopped(&self.cancel, tokio::time::sleep(REFUSED_PAUSE)).await?;
                }
                Some(refused) => return Err(refused.error),
                None => return Err(Error::Storage("transfer ended with incomplete parts".into())),
            }
        }
    }

    /// Let all connections work until there is nothing left to do for any of them. The first
    /// one that fails for good stops the others.
    async fn connect_all(self: &Arc<Self>) -> Result<Option<Refused>> {
        let count = if self.resumable { self.connections.max(1) } else { 1 };
        let stop = self.cancel.child_token();
        let mut connections = JoinSet::new();
        let mut received = self.progress.parts.received();
        let size = self.size.unwrap_or(0);
        let mut target = if self.split.is_some() && size.saturating_sub(received) >= 4 * 1024 * 1024 { count.min(2) } else { count };
        let mut sampled = Instant::now();
        let mut previous = 0.0;
        for _ in 0..target {
            let (transfer, stop) = (Arc::clone(self), stop.clone());
            connections.spawn(async move { transfer.work(&stop).await });
        }
        let (mut failure, mut refused) = (None, None);
        while !connections.is_empty() {
            // Only probe while every previous worker is still useful. A refusal
            // or an idle worker ending permanently stops expansion for this round.
            let result = tokio::select! {
                biased;
                result = connections.join_next() => result,
                () = tokio::time::sleep(PROBE), if target < count && connections.len() == target as usize && !stop.is_cancelled() => {
                    let total = self.progress.parts.received();
                    let rate = total.saturating_sub(received) as f64 / sampled.elapsed().as_secs_f64();
                    let limits = &self.limits;
                    let next = if should_expand(previous, rate, size.saturating_sub(total), limits.global.rate(), limits.own.rate()) {
                        (target * 2).min(count)
                    } else { target };
                    for _ in target..next {
                        let (transfer, stop) = (Arc::clone(self), stop.clone());
                        connections.spawn(async move { transfer.work(&stop).await });
                    }
                    (sampled, received, previous) = (Instant::now(), total, rate);
                    target = if target == next { count } else { next };
                    continue;
                }
            };
            let Some(result) = result else { break };
            match result.unwrap_or_else(|e| Err(Error::Storage(format!("a connection crashed: {e}")))) {
                Ok(None) | Err(Error::Cancelled) => {}
                Ok(Some(r)) => {
                    tracing::debug!("one connection fewer ({} left): {}", connections.len(), r.error);
                    refused = Some(r);
                }
                Err(e) => {
                    stop.cancel();
                    failure.get_or_insert(e);
                }
            }
        }
        match failure {
            Some(e) => Err(e),
            None if self.cancel.is_cancelled() => Err(Error::Cancelled),
            None => Ok(refused),
        }
    }

    /// One connection: get part after part. `Some`: the server turned it away.
    async fn work(&self, stop: &CancellationToken) -> Result<Option<Refused>> {
        let parts = &self.progress.parts;
        let split = self.split.filter(|_| self.resumable);
        let mut pace = 0.0;
        loop {
            let cut = stop.child_token();
            let part = match parts.assign(split, pace, &cut, Instant::now()) {
                Work::Part(part) => part,
                Work::Later => {
                    unless_stopped(stop, tokio::time::sleep(LOOK_AGAIN)).await?;
                    continue;
                }
                Work::Nothing => return Ok(None),
            };
            let result = self.get(part, &cut).await;
            // If it is not complete, another connection takes it over.
            pace = parts.release(part);
            match result {
                // Another one has done so already, because this one was too slow.
                Err(Error::Cancelled) if !stop.is_cancelled() => {}
                Ok(None) => {}
                refused_or_failed => return refused_or_failed,
            }
        }
    }

    /// Get one part, and try again after passing errors. `stop` is also cancelled when another
    /// connection takes the part over.
    async fn get(&self, part: usize, stop: &CancellationToken) -> Result<Option<Refused>> {
        let parts = &self.progress.parts;
        let mut retries = Retries::new(self.max_retries);
        // What all connections together had received at the last failure.
        let mut total_before = None;
        loop {
            let position = parts.position(part);
            let error = match connection::download(self, part, stop).await {
                Ok(()) => return Ok(None),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => e,
            };
            parts.rest(part);
            let gained = parts.position(part).saturating_sub(position);
            // Only failures without any progress count. Without ranges, what arrived is lost, and
            // every failure counts.
            if self.resumable && gained > 0 {
                retries.reset();
                total_before = None;
                if gained >= WORTH_ASKING && is_short_answer(&error) {
                    continue;
                }
            }
            let pause = retries.pause_after(&error);
            if self.ask_link_again(&error, stop).await? && retries.failures() == 1 {
                continue;
            }
            let total = self.progress.downloaded();
            let others_work = total_before.replace(total).is_some_and(|before| total > before);
            let too_many = self.resumable && error.may_be_connection_limit();
            if too_many && (pause.is_none() || (others_work && retries.failures() >= LEAVE_AFTER)) {
                let stalled = error.is_transient() && !others_work;
                return Ok(Some(Refused { error, stalled }));
            }
            let Some(pause) = pause else { return Err(error) };
            tracing::debug!(part, %error, "trying again after {pause:?}");
            unless_stopped(stop, tokio::time::sleep(pause)).await?;
        }
    }

    /// The address a link leads to is often valid for a while only, or its server goes away. If it
    /// does not work any more, find out where the link leads to now. Returns whether that is
    /// somewhere else.
    async fn ask_link_again(&self, error: &Error, stop: &CancellationToken) -> Result<bool> {
        let old = lock(&self.address).url.clone();
        let is_gone = matches!(error, Error::HttpStatus(400 | 401 | 403 | 404 | 410)) || is_silence(error);
        if old == self.link.url || !is_gone {
            return Ok(false);
        }
        let Ok(info) = unless_stopped(stop, http::probe(&self.client, &self.link, false)).await? else { return Ok(false) };
        match Url::parse(&info.final_url) {
            Ok(new) if new != old => {
                *lock(&self.address) = self.link.for_url(&new);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// The server sent less than it was asked for, and said so, which it may do.
fn is_short_answer(error: &Error) -> bool {
    matches!(error, Error::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof)
}

const PROBE: Duration = Duration::from_millis(400);

/// A new wave is useful only with substantial work left, spare bandwidth
/// and a measurable gain from the last wave. Never cancel a productive range.
fn should_expand(previous: f64, rate: f64, remaining: u64, global: u64, own: u64) -> bool {
    rate > previous * 1.10 && remaining as f64 > rate * 0.75 && [global, own].iter().all(|&limit| limit == 0 || rate < limit as f64 * 0.9)
}

#[cfg(test)]
mod tests {
    use super::should_expand;

    #[test]
    fn stop_probing_when_saturated_near_the_end_or_rate_limited() {
        assert!(should_expand(100.0, 160.0, 1000, 0, 0));
        assert!(!should_expand(100.0, 105.0, 1000, 0, 0));
        assert!(!should_expand(0.0, 0.0, 1000, 0, 0));
        assert!(!should_expand(0.0, 100.0, 70, 0, 0));
        assert!(!should_expand(0.0, 95.0, 1000, 100, 0));
        assert!(!should_expand(0.0, 95.0, 1000, 0, 100));
    }
}
