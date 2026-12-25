//! One connection, which gets one part of a file.

use super::Transfer;
use super::parts::Kept;
use crate::http::{self, ContentRange};
use crate::retry::unless_stopped;
use crate::{Error, Result, files};
use reqwest::{Response, header};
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
/// For files of unknown size: look at the free disk space each time this much has arrived.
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
    let Some((from, to)) = parts.begin(part, !transfer.resumable) else {
        return Ok(());
    };
    let _connected = transfer.progress.connected();
    let response = unless_stopped(stop, http::send(&transfer.client, request(transfer, from, to))).await??;
    check(transfer, &response, from)?;
    let file = OpenOptions::new().write(true).open(&transfer.file).await?;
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
        return transfer.request.get(&transfer.client);
    }
    let request = transfer.request.get_range(&transfer.client, from, to);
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
        200 if transfer.validator.is_some() => Err(Error::FileChanged),
        200 => Err(Error::ResumeNotSupported),
        other => Err(Error::HttpStatus(other)),
    }
}

impl Connection<'_> {
    /// Receive until the part is complete or the server has nothing more to send.
    async fn receive(&mut self, mut response: Response, stop: &CancellationToken) -> Result<()> {
        while let Some(mut chunk) = unless_stopped(stop, response.chunk()).await?? {
            unless_stopped(stop, self.transfer.limits.acquire(chunk.len())).await?;
            let Kept { bytes, last } = self.transfer.progress.parts.keep(self.part, chunk.len());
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
        self.file.seek(SeekFrom::Start(self.position)).await?;
        self.file.write_all(&self.buffer).await?;
        self.file.flush().await?;
        self.position += self.buffer.len() as u64;
        self.buffer.clear();
        self.transfer.progress.parts.written(self.part, self.position);
        Ok(())
    }

    /// The space for a file of known size was checked before it started. Of the others nobody
    /// knows how large they will get, so look again now and then.
    async fn check_space(&mut self, arrived: usize) -> Result<()> {
        self.since_space_check += arrived;
        if self.transfer.size.is_some() || self.since_space_check < SPACE_CHECK_INTERVAL {
            return Ok(());
        }
        self.since_space_check = 0;
        let folder = self.transfer.file.parent().map_or_default(PathBuf::from);
        let margin = self.transfer.min_free_space;
        files::blocking(move || Ok(files::ensure_space(&folder, 0, margin))).await?
    }
}
