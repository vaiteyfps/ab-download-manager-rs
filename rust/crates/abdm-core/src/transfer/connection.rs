//! One connection, which gets one part of a file.

use super::Transfer;
use super::parts::Kept;
use crate::http::{self, ContentRange};
use crate::retry::unless_stopped;
use crate::sync::lock;
use crate::{Error, Result, files};
use reqwest::Response;
use reqwest::header::{self, HeaderValue};
use std::io::SeekFrom;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Data is written in pieces of about this size...
const WRITE_SIZE: usize = 256 * 1024;
/// ...or, on a slow connection, this often.
const WRITE_INTERVAL: Duration = Duration::from_millis(500);
/// Unless the space is reserved: look at the free disk space each time this much has arrived.
const SPACE_CHECK_INTERVAL: usize = 16 * 1024 * 1024;

struct Connection<'a> {
    transfer: &'a Transfer,
    part: usize,
    file: File,
    /// What arrived and is not on the disk yet.
    buffer: Vec<u8>,
    /// Where in the file the buffer belongs.
    position: u64,
    last_write: Instant,
    /// Bytes since the last look at the free disk space.
    since_space_check: usize,
}

/// Download what is missing of a part. What arrived is kept, however this ends.
pub(super) async fn download(transfer: &Transfer, part: usize, stop: &CancellationToken) -> Result<()> {
    let parts = &transfer.progress.parts;
    let Some((from, to)) = parts.begin(part, !transfer.resumable, Instant::now()) else {
        return Ok(());
    };
    let _connected = transfer.progress.connected();
    let response = unless_stopped(stop, http::send(&transfer.client, request(transfer, from, to))).await??;
    check(transfer, &response, from)?;
    // This connection owns the handle. Sequential writes already advance its cursor.
    let mut file = OpenOptions::new().write(true).open(&transfer.file).await?;
    if from != 0 {
        file.seek(SeekFrom::Start(from)).await?;
    }
    let mut connection = Connection {
        transfer,
        part,
        file,
        buffer: Vec::with_capacity(WRITE_SIZE),
        position: from,
        last_write: Instant::now(),
        since_space_check: SPACE_CHECK_INTERVAL,
    };
    let received = connection.receive(response, stop).await;
    connection.write().await?;
    received?;
    parts.end(part)
}

fn request(transfer: &Transfer, from: u64, to: Option<u64>) -> reqwest::RequestBuilder {
    if !transfer.resumable {
        return transfer.link.get(&transfer.client);
    }
    let request = lock(&transfer.address).get_range(&transfer.client, from, to);
    match &transfer.validator {
        // The server then sends the whole file if it is another version by now.
        Some(validator) => request.header(header::IF_RANGE, validator),
        None => request,
    }
}

/// Whether the server sends what it was asked for.
fn check(transfer: &Transfer, response: &Response, from: u64) -> Result<()> {
    let status = response.status();
    if !transfer.resumable {
        return if status.is_success() { Ok(()) } else { Err(Error::HttpStatus(status.as_u16())) };
    }
    match status.as_u16() {
        206 => {
            let answer = ContentRange::of(response.headers()).ok_or(Error::RangeMismatch)?;
            if answer.range.is_none_or(|(first, _)| first != from) {
                return Err(Error::RangeMismatch);
            }
            match (transfer.size, answer.total) {
                (Some(expected), Some(total)) if expected != total => Err(Error::FileChanged),
                _ => Ok(()),
            }
        }
        200 if transfer.validator.as_ref().is_some_and(|known| !is_version(response, known)) => Err(Error::FileChanged),
        // The same version, or nobody can tell: it does not send parts (any more).
        200 => Err(Error::ResumeNotSupported),
        other => Err(Error::HttpStatus(other)),
    }
}

/// Whether an answer has this mark or date.
fn is_version(response: &Response, known: &HeaderValue) -> bool {
    [header::ETAG, header::LAST_MODIFIED].iter().any(|name| response.headers().get(name) == Some(known))
}

impl Connection<'_> {
    /// Receive until the part is complete or the server has nothing more to send.
    async fn receive(&mut self, mut response: Response, stop: &CancellationToken) -> Result<()> {
        let parts = &self.transfer.progress.parts;
        while let Some(mut chunk) = unless_stopped(stop, response.chunk()).await?? {
            parts.heard(self.part, chunk.len(), Instant::now());
            let limits = &self.transfer.limits;
            if limits.own.rate() != 0 || limits.global.rate() != 0 {
                unless_stopped(stop, limits.acquire(chunk.len())).await?;
            }
            let Kept { bytes, last } = parts.keep(self.part, chunk.len());
            chunk.truncate(bytes);
            self.buffer.extend_from_slice(&chunk);
            if last {
                return Ok(());
            }
            if self.buffer.len() >= WRITE_SIZE || self.last_write.elapsed() >= WRITE_INTERVAL {
                self.write().await?;
            }
            self.check_space(bytes).await?;
        }
        Ok(())
    }

    /// Write what arrived to its place in the file.
    async fn write(&mut self) -> Result<()> {
        self.last_write = Instant::now();
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.file.write_all(&self.buffer).await?;
        self.file.flush().await?;
        self.position += self.buffer.len() as u64;
        self.buffer.clear();
        self.transfer.progress.parts.written(self.part, self.position);
        Ok(())
    }

    /// There was enough space when it started. But nobody knows how large a file without a size will
    /// get, and other programs write to the disk, too: look again now and then.
    async fn check_space(&mut self, arrived: usize) -> Result<()> {
        self.since_space_check += arrived;
        if self.transfer.reserved || self.since_space_check < SPACE_CHECK_INTERVAL {
            return Ok(());
        }
        self.since_space_check = 0;
        let folder = self.transfer.file.parent().map_or_default(PathBuf::from);
        let margin = self.transfer.min_free_space;
        files::blocking(move || Ok(files::ensure_space(&folder, 0, margin))).await?
    }
}
