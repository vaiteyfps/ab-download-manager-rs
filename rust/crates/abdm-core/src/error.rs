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

    /// Servers that allow only a few connections per visitor answer the extra ones like this
    /// (or just drop them). The others can go on without it.
    pub(crate) fn may_be_connection_limit(&self) -> bool {
        match self {
            Error::HttpStatus(code) => matches!(code, 403 | 408 | 409 | 425 | 429 | 500..=599),
            e => e.is_transient(),
        }
    }

    /// A short name for the kind of failure, for the texts and suggestions the app shows.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Network(e) => network_code(e),
            Error::HttpStatus(401) => "http_401",
            Error::HttpStatus(403) => "http_403",
            Error::HttpStatus(404 | 410) => "http_404",
            Error::HttpStatus(407) => "http_407",
            Error::HttpStatus(429) => "http_429",
            Error::HttpStatus(503) => "http_503",
            Error::HttpStatus(400..=499) => "http_4xx",
            Error::HttpStatus(500..=599) => "http_5xx",
            Error::HttpStatus(_) => "http",
            Error::FileChanged | Error::SizeMismatch { .. } => "changed",
            Error::RangeMismatch | Error::ResumeNotSupported => "no_resume",
            Error::ChecksumMismatch { .. } => "checksum",
            Error::DiskFull { .. } => "no_space",
            Error::Io(e) => match e.kind() {
                std::io::ErrorKind::TimedOut => "timeout",
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::UnexpectedEof => "reset",
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => "no_space",
                _ => "write",
            },
            Error::Threat(_) => "threat",
            _ => "other",
        }
    }
}

fn network_code(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        return "timeout";
    }
    let mut source = std::error::Error::source(e);
    let mut text = String::new();
    while let Some(s) = source {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::TimedOut => return "timeout",
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::UnexpectedEof => {
                    return "reset"
                }
                _ => {}
            }
        }
        text.push_str(&s.to_string().to_ascii_lowercase());
        text.push('\n');
        source = s.source();
    }
    if text.contains("certificate") || text.contains("tls") || text.contains("handshake") {
        "ssl"
    } else if text.contains("dns") {
        "unknown_host"
    } else if e.is_connect() {
        "unreachable"
    } else if e.is_body() || e.is_decode() || e.is_request() {
        "reset"
    } else {
        "other"
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Storage(e.to_string())
    }
}
