//! The transfer of one file over several connections, into its temp file.
//!
//! Each connection gets a part of the file and writes it to its place. When there are no parts
//! left, a connection takes over half of what the busiest other one still has to do, so that
//! all of them stay busy until the end.

mod connection;
mod parts;

pub(crate) use parts::{PartTable, cover, initial_parts};

use crate::http::RequestSpec;
use crate::progress::Progress;
use crate::retry::{backoff, unless_stopped};
use crate::speed::SpeedLimits;
use crate::{Error, Result};
use reqwest::Client;
use reqwest::header::HeaderValue;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// How many times in a row a connection fails before it leaves the work to the others.
const LEAVE_AFTER: u32 = 3;
/// How long to wait when the server turned the last connection away, too.
const REFUSED_PAUSE: Duration = Duration::from_secs(1);

/// Everything there is to know for the transfer of one file. Its parts are in `progress`.
#[derive(Debug)]
pub(crate) struct Transfer {
    pub(crate) client: Client,
    pub(crate) request: RequestSpec,
    /// The temp file, which exists already.
    pub(crate) file: PathBuf,
    /// The size of the file, when the server told.
    pub(crate) size: Option<u64>,
    /// The server can send any part of the file.
    pub(crate) resumable: bool,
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
        for _ in 0..count {
            let (transfer, stop) = (Arc::clone(self), stop.clone());
            connections.spawn(async move { transfer.work(&stop).await });
        }
        let (mut failure, mut refused) = (None, None);
        while let Some(result) = connections.join_next().await {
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
        while let Some(part) = parts.assign(self.split.filter(|_| self.resumable)) {
            let result = self.get(part, stop).await;
            // If it is not complete, another connection takes it over.
            parts.release(part);
            if let Some(refused) = result? {
                return Ok(Some(refused));
            }
        }
        Ok(None)
    }

    /// Get one part, and try again after passing errors.
    async fn get(&self, part: usize, stop: &CancellationToken) -> Result<Option<Refused>> {
        let mut failures = 0;
        // What all connections together had received when this row of failures began.
        let mut total_before = 0;
        loop {
            let position = self.progress.parts.position(part);
            let error = match connection::download(self, part, stop).await {
                Ok(()) => return Ok(None),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => e,
            };
            // Only failures without any progress count.
            if self.progress.parts.position(part) > position {
                failures = 0;
            }
            if failures == 0 {
                total_before = self.progress.downloaded();
            }
            failures += 1;
            let others_work = self.progress.downloaded() > total_before;
            let too_many = self.resumable && error.may_be_connection_limit();
            let give_up = !error.is_transient() || failures > self.max_retries;
            if too_many && (give_up || (others_work && failures >= LEAVE_AFTER)) {
                let stalled = error.is_transient() && !others_work;
                return Ok(Some(Refused { error, stalled }));
            }
            if give_up {
                return Err(error);
            }
            let wait = backoff(failures);
            tracing::debug!(part, failures, %error, "trying again after {wait:?}");
            unless_stopped(stop, tokio::time::sleep(wait)).await?;
        }
    }
}
