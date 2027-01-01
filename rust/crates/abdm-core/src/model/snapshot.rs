//! A download as the windows show it.

use super::{DownloadId, DownloadKind, DownloadStatus, QueueId};
use crate::error::FailureKind;
use crate::extract::ExtractResult;
use crate::media::MediaFormat;
use crate::scan::ScanResult;
use std::path::PathBuf;

/// What a running download is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Activity {
    /// Connecting and receiving data.
    #[default]
    Receiving,
    /// Video sites: joining video and audio, or converting.
    Converting,
    /// Checking the finished file for viruses.
    Scanning,
    /// Extracting the finished archive.
    Extracting,
}

/// Why a download failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// For explanations and suggestions.
    pub kind: FailureKind,
    /// The error itself, for the user.
    pub message: String,
}

/// One part of a file, as fractions (0 to 1) of the whole.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartProgress {
    /// Where it begins.
    pub from: f32,
    /// Where it ends.
    pub to: f32,
    /// How far it is.
    pub current: f32,
    /// A connection is working on it right now.
    pub busy: bool,
    /// Recent bytes per second from this connection, zero when idle.
    pub rate: u64,
}

/// The segments of a video stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentProgress {
    /// Segments that are on the disk.
    pub done: u32,
    /// All segments.
    pub total: u32,
}

/// Everything there is to show about a download, at one moment.
#[derive(Debug, Clone)]
pub struct DownloadSnapshot {
    /// Which download this is.
    pub id: DownloadId,
    /// The name of the file.
    pub name: String,
    /// Where the file goes.
    pub folder: PathBuf,
    /// The address of the file, stream or page.
    pub link: String,
    /// How it is fetched.
    pub kind: DownloadKind,
    /// Where it stands.
    pub status: DownloadStatus,
    /// What it is doing while it runs.
    pub activity: Activity,
    /// Why it failed, if it did.
    pub failure: Option<Failure>,
    /// Waiting for its turn in a running queue.
    pub queued: bool,
    /// Started by a queue (not by the user) the last time.
    pub by_queue: bool,
    /// The queue it belongs to.
    pub queue_id: QueueId,

    /// The size in bytes, when it is known.
    pub content_length: Option<u64>,
    /// Bytes received.
    pub downloaded: u64,
    /// Bytes per second, averaged over the last few seconds.
    pub speed: u64,
    /// Seconds left at this speed.
    pub eta_seconds: Option<u64>,
    /// The parts of the file.
    pub parts: Vec<PartProgress>,
    /// Video streams: the segments.
    pub segments: Option<SegmentProgress>,

    /// Whether the server can continue it, once that is known.
    pub resume_support: Option<bool>,
    /// Connections to use.
    pub connections: u32,
    /// Connections that are receiving right now.
    pub active_connections: u32,
    /// Bytes per second; 0 = no limit.
    pub speed_limit: u64,

    /// When it was put on the list (milliseconds since 1970, like all times here).
    pub date_added: i64,
    /// When it was last started (or added, if it never was).
    pub last_try: i64,
    /// When it finished.
    pub complete_time: Option<i64>,

    /// What the virus scan said.
    pub scan: Option<ScanResult>,
    /// It will be extracted when it is done.
    pub extract: bool,
    /// What came of extracting it.
    pub extracted: Option<ExtractResult>,
    /// Video sites: the chosen format.
    pub media_format: Option<MediaFormat>,
}

/// The speed limit for all downloads together that is in force right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeedLimitNow {
    /// Bytes per second; 0 = no limit.
    pub limit: u64,
    /// Set by a rule of the speed schedule (not the plain limit).
    pub scheduled: bool,
}
