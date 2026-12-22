//! The multi-connection transfer of one download into its temp file.
//!
//! Each connection ("worker") claims a part, downloads its byte range and writes it at the
//! right offset. When a worker runs out of unclaimed parts and dynamic part creation is on,
//! it splits the largest remaining range of another worker in half and takes the tail, so
//! every connection stays busy until the end.
//!
//! Invariants, all maintained under the `slots` lock:
//! * `from <= current <= fetched <= to + 1` for every slot;
//! * bytes `from..current` are on disk, `current..fetched` are in the worker's buffer;
//! * a split never cuts below `fetched`, so no buffered byte is ever lost or written twice.

use crate::http::{parse_content_range, RequestSpec};
use crate::model::Part;
use crate::speed::SpeedLimiter;
use crate::split::split_point;
use crate::{Error, Result};
use futures_util::StreamExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const WRITE_BUFFER: usize = 256 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_millis(500);
const SPACE_CHECK_EVERY: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
struct Slot {
    part: Part,
    fetched: u64,
    assigned: bool,
    /// A part of unknown length whose response had an empty body (an empty file).
    ended_empty: bool,
}

impl Slot {
    fn done(&self) -> bool {
        self.ended_empty || self.part.is_complete()
    }
}

#[derive(Debug, Default)]
pub(crate) struct JobShared {
    slots: Mutex<Vec<Slot>>,
    pub active_connections: AtomicU32,
    pub hls: crate::hls::HlsProgress,
    /// The finished file is being virus-scanned.
    pub scanning: std::sync::atomic::AtomicBool,
    pub media: crate::media::MediaProgress,
    /// The finished archive is being extracted.
    pub extracting: std::sync::atomic::AtomicBool,
}

impl JobShared {
    fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn set_parts(&self, parts: Vec<Part>) {
        *self.lock() = parts.into_iter().map(|p| Slot { fetched: p.current, part: p, assigned: false, ended_empty: false }).collect();
    }
    pub fn parts(&self) -> Vec<Part> {
        let mut v: Vec<Part> = self.lock().iter().map(|s| s.part).collect();
        v.sort_by_key(|p| p.from);
        v
    }
    /// The parts (by position) and whether a connection is working on each right now.
    pub fn parts_busy(&self) -> Vec<(Part, bool)> {
        let mut v: Vec<(Part, bool)> = self.lock().iter().map(|s| (s.part, s.assigned && !s.done())).collect();
        v.sort_by_key(|(p, _)| p.from);
        v
    }
    pub fn downloaded(&self) -> u64 {
        self.lock().iter().map(|s| s.part.downloaded()).sum::<u64>()
            + self.hls.bytes.load(Ordering::Relaxed)
            + self.media.bytes.load(Ordering::Relaxed)
    }
}

pub(crate) struct TransferContext {
    pub client: reqwest::Client,
    pub spec: RequestSpec,
    pub temp_path: PathBuf,
    pub global_limiter: Arc<SpeedLimiter>,
    pub item_limiter: Arc<SpeedLimiter>,
    pub cancel: CancellationToken,
    pub connections: u32,
    pub min_part_size: u64,
    pub max_retries: u32,
    pub dynamic_parts: bool,
    pub resumable: bool,
    /// `If-Range` value (strong ETag or Last-Modified) so every connection gets the same version.
    pub validator: Option<String>,
    /// File size reported by the probe; every ranged response must agree.
    pub expected_total: Option<u64>,
    /// For downloads of unknown size: stop before free disk space drops below this.
    pub min_free_space: Option<u64>,
}

/// A connection that gave up because the server would not serve it. Many servers allow only
/// a few connections per visitor: the others finish the file, this one's part included.
struct Refused {
    error: Error,
    /// No connection received anything during all of its attempts: the server is not busy
    /// with the others, it is not answering at all.
    stalled: bool,
}

/// Download every incomplete part. Returns `Err(Cancelled)` when paused.
pub(crate) async fn transfer(ctx: Arc<TransferContext>, shared: Arc<JobShared>) -> Result<()> {
    let workers = if ctx.resumable { ctx.connections.max(1) } else { 1 };
    let stop_all = ctx.cancel.child_token();
    loop {
        let before = shared.downloaded();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..workers {
            let (ctx, shared, stop) = (ctx.clone(), shared.clone(), stop_all.clone());
            set.spawn(async move { worker(&ctx, &shared, &stop).await });
        }
        let mut first_error: Option<Error> = None;
        let mut refused: Option<Refused> = None;
        while let Some(res) = set.join_next().await {
            match res.unwrap_or_else(|e| Err(Error::Storage(format!("worker crashed: {e}")))) {
                Ok(None) | Err(Error::Cancelled) => {}
                Ok(Some(r)) => {
                    tracing::debug!("one connection fewer ({} left): {}", set.len(), r.error);
                    refused = Some(r);
                }
                Err(e) if first_error.is_none() => {
                    first_error = Some(e);
                    stop_all.cancel();
                }
                Err(_) => {}
            }
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        if ctx.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if shared.lock().iter().all(Slot::done) {
            return Ok(());
        }
        match refused {
            // The last connection was turned away too, but the server did send data before
            // that: give it a moment and connect again. (Every such round needs progress.)
            Some(r) if !r.stalled && shared.downloaded() > before => {
                tokio::select! {
                    _ = stop_all.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
            Some(r) => return Err(r.error),
            None => return Err(Error::Storage("transfer ended with incomplete parts".into())),
        }
    }
}

async fn worker(ctx: &TransferContext, shared: &JobShared, stop: &CancellationToken) -> Result<Option<Refused>> {
    loop {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Some(idx) = claim(ctx, shared) else {
            return Ok(None);
        };
        let res = download_with_retries(ctx, shared, stop, idx).await;
        // Free the part again: if it is not finished, another connection takes it over.
        shared.lock()[idx].assigned = false;
        if let Some(refused) = res? {
            return Ok(Some(refused));
        }
    }
}

/// Claim an unassigned incomplete part, or split the largest active one.
fn claim(ctx: &TransferContext, shared: &JobShared) -> Option<usize> {
    let mut slots = shared.lock();
    if let Some(i) = slots.iter().position(|s| !s.assigned && !s.done()) {
        slots[i].assigned = true;
        return Some(i);
    }
    if !(ctx.dynamic_parts && ctx.resumable) {
        return None;
    }
    let (victim, at) = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let to = s.part.to?;
            split_point(s.fetched, to, ctx.min_part_size).map(|at| (i, at, to + 1 - s.fetched))
        })
        .max_by_key(|&(_, _, remaining)| remaining)
        .map(|(i, at, _)| (i, at))?;
    let old_to = slots[victim].part.to;
    slots[victim].part.to = Some(at - 1);
    slots.push(Slot { part: Part { from: at, to: old_to, current: at }, fetched: at, assigned: true, ended_empty: false });
    Some(slots.len() - 1)
}

/// Download one part, trying again after passing errors. `Ok(Some)`: this connection was
/// turned away and should leave the work to the others.
async fn download_with_retries(ctx: &TransferContext, shared: &JobShared, stop: &CancellationToken, idx: usize) -> Result<Option<Refused>> {
    /// Failures in a row before a connection makes way for the ones that do get data.
    const LEAVE_AFTER: u32 = 3;
    let mut failures = 0u32;
    // What all connections together had received when this row of failures began.
    let mut total_before = 0u64;
    loop {
        let before = shared.lock()[idx].part.current;
        let error = match download_part(ctx, shared, stop, idx).await {
            Ok(()) => return Ok(None),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => e,
        };
        // Progress since the last failure resets the budget: only stalls count.
        if shared.lock()[idx].part.current > before {
            failures = 0;
        }
        if failures == 0 {
            total_before = shared.downloaded();
        }
        failures += 1;
        let others_work = shared.downloaded() > total_before;
        let limit = ctx.resumable && error.may_be_connection_limit();
        if !error.is_transient() {
            return if limit { Ok(Some(Refused { error, stalled: false })) } else { Err(error) };
        }
        if limit && ((others_work && failures >= LEAVE_AFTER) || failures > ctx.max_retries) {
            return Ok(Some(Refused { error, stalled: !others_work }));
        }
        if failures > ctx.max_retries {
            return Err(error);
        }
        let backoff = Duration::from_millis((500u64 << failures.min(6)).min(30_000));
        tracing::debug!(part = idx, attempt = failures, error = %error, "retrying part after {backoff:?}");
        tokio::select! {
            _ = stop.cancelled() => return Err(Error::Cancelled),
            _ = tokio::time::sleep(backoff) => {}
        }
    }
}

struct ActiveGuard<'a>(&'a AtomicU32);
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn download_part(ctx: &TransferContext, shared: &JobShared, stop: &CancellationToken, idx: usize) -> Result<()> {
    let (start, to) = {
        let mut slots = shared.lock();
        let s = &mut slots[idx];
        if !ctx.resumable && s.part.current != s.part.from {
            // The server cannot continue a partial transfer: start this part over.
            s.part.current = s.part.from;
        }
        s.fetched = s.part.current;
        if s.done() {
            return Ok(());
        }
        (s.part.current, s.part.to)
    };

    shared.active_connections.fetch_add(1, Ordering::Relaxed);
    let _active = ActiveGuard(&shared.active_connections);

    let request = if ctx.resumable {
        ctx.spec.get_if_range(&ctx.client, (start, to), ctx.validator.as_deref())
    } else {
        ctx.spec.get(&ctx.client, None)
    };
    let resp = tokio::select! {
        _ = stop.cancelled() => return Err(Error::Cancelled),
        r = request.send() => r?,
    };
    let status = resp.status().as_u16();
    if ctx.resumable {
        match status {
            206 => {
                let cr = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .ok_or(Error::RangeMismatch)?;
                if cr.range.map(|r| r.0) != Some(start) {
                    return Err(Error::RangeMismatch);
                }
                if let (Some(expected), Some(total)) = (ctx.expected_total, cr.total) {
                    if expected != total {
                        return Err(Error::FileChanged);
                    }
                }
            }
            // With If-Range, a full 200 response means the file changed on the server.
            200 if ctx.validator.is_some() => return Err(Error::FileChanged),
            200 => return Err(Error::ResumeNotSupported),
            s => return Err(Error::HttpStatus(s)),
        }
    } else if !(200..300).contains(&status) {
        return Err(Error::HttpStatus(status));
    }

    let mut file = tokio::fs::OpenOptions::new().write(true).open(&ctx.temp_path).await?;
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BUFFER);
    let mut write_pos = start;
    let mut last_flush = Instant::now();
    // Check right away, then every SPACE_CHECK_EVERY bytes.
    let mut since_space_check = SPACE_CHECK_EVERY;

    loop {
        let next = tokio::select! {
            biased;
            _ = stop.cancelled() => {
                flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;
                return Err(Error::Cancelled);
            }
            n = stream.next() => n,
        };
        let chunk = match next {
            None => break,
            Some(Err(e)) => {
                flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;
                return Err(e.into());
            }
            Some(Ok(c)) => c,
        };
        tokio::select! {
            _ = stop.cancelled() => {
                flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;
                return Err(Error::Cancelled);
            }
            _ = async {
                ctx.global_limiter.acquire(chunk.len() as u64).await;
                ctx.item_limiter.acquire(chunk.len() as u64).await;
            } => {}
        }
        // Reserve bytes under the lock; the part may have been shortened by a split.
        let (take, reached_end) = {
            let mut slots = shared.lock();
            let s = &mut slots[idx];
            let avail = s.part.to.map_or(u64::MAX, |to| (to + 1).saturating_sub(s.fetched));
            let take = (chunk.len() as u64).min(avail);
            s.fetched += take;
            (take as usize, s.part.to.is_some_and(|to| s.fetched > to))
        };
        buf.extend_from_slice(&chunk[..take]);
        if reached_end || buf.len() >= WRITE_BUFFER || last_flush.elapsed() >= FLUSH_INTERVAL {
            flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;
            last_flush = Instant::now();
        }
        if let Some(margin) = ctx.min_free_space {
            since_space_check += take as u64;
            if since_space_check >= SPACE_CHECK_EVERY {
                since_space_check = 0;
                let dir = ctx.temp_path.parent().unwrap_or(std::path::Path::new("."));
                if let Some(available) = crate::sys::free_space(dir) {
                    if available < margin {
                        flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;
                        return Err(Error::DiskFull { needed: margin, available });
                    }
                }
            }
        }
        if reached_end {
            return Ok(());
        }
    }
    flush(&mut file, shared, idx, &mut write_pos, &mut buf).await?;

    let mut slots = shared.lock();
    let s = &mut slots[idx];
    match s.part.to {
        // The connection closed before the range was complete: retry from `current`.
        Some(to) if s.part.current <= to => Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into())),
        Some(_) => Ok(()),
        None => {
            // Unknown length: the end of the stream is the end of the file.
            if s.part.current > s.part.from {
                s.part.to = Some(s.part.current - 1);
            } else {
                s.ended_empty = true;
            }
            Ok(())
        }
    }
}

async fn flush(file: &mut tokio::fs::File, shared: &JobShared, idx: usize, pos: &mut u64, buf: &mut Vec<u8>) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    file.seek(std::io::SeekFrom::Start(*pos)).await?;
    file.write_all(buf).await?;
    file.flush().await?;
    *pos += buf.len() as u64;
    buf.clear();
    shared.lock()[idx].part.current = *pos;
    Ok(())
}
