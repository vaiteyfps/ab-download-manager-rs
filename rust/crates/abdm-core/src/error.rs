use thiserror::Error;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid link: {0}")]
    InvalidLink(String),
    #[error("invalid header {0:?}")]
    InvalidHeader(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("download {0} not found")]
    NotFound(u64),
    #[error("queue {0} not found")]
    QueueNotFound(u64),
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("server responded with HTTP {0}")]
    HttpStatus(u16),
    #[error("server sent a different byte range than requested")]
    RangeMismatch,
    #[error("the file on the server has changed since the download started")]
    FileChanged,
    #[error("server no longer supports resuming this download")]
    ResumeNotSupported,
    #[error("downloaded size {got} does not match expected size {expected}")]
    SizeMismatch { expected: u64, got: u64 },
    #[error("checksum mismatch (expected {expected}, got {got})")]
    ChecksumMismatch { expected: String, got: String },
    #[error("unsupported checksum format {0:?} (use sha256:<hex> or sha512:<hex>)")]
    BadChecksum(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("not enough free disk space ({needed} bytes needed, {available} available)")]
    DiskFull { needed: u64, available: u64 },
    #[error("invalid proxy: {0}")]
    InvalidProxy(String),
    #[error("{0}")]
    Hls(String),
    #[error("update: {0}")]
    Update(String),
    /// A virus scanner flagged the finished file (full message).
    #[error("{0}")]
    Threat(String),
    #[error("{0}")]
    Torrent(String),
    /// Video sites (yt-dlp / FFmpeg).
    #[error("{0}")]
    Media(String),
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    /// Whether retrying the same request later could succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Network(e) => !e.is_builder() && !e.is_redirect(),
            Error::HttpStatus(code) => matches!(code, 408 | 425 | 429 | 500..=599),
            Error::Io(e) => matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::Interrupted
            ),
            _ => false,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Storage(e.to_string())
    }
}
