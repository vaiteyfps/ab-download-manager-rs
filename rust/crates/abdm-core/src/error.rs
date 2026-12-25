//! What can go wrong with a download, and how each failure is reported.

use serde::{Deserialize, Serialize};
use std::io;

/// A result whose error is the engine's [`Error`], unless another one is named.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong. The texts are shown to the user.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Not an absolute `http` or `https` address.
    #[error("invalid link: {0}")]
    InvalidLink(String),
    /// A request header with characters that are not allowed.
    #[error("invalid header {0:?}")]
    InvalidHeader(String),
    /// A value the caller passed is not allowed.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// No download has this id.
    #[error("download {0} not found")]
    NotFound(u64),
    /// No queue has this id.
    #[error("queue {0} not found")]
    QueueNotFound(u64),
    /// The request failed: no connection, a time-out, a bad certificate...
    #[error("network error: {0}")]
    Network(#[source] reqwest::Error),
    /// The server sent the request on to somewhere it must not go.
    #[error("{0}")]
    Redirect(&'static str),
    /// The server answered with a status that is not a success.
    #[error("server responded with HTTP {0}")]
    HttpStatus(u16),
    /// The server ignored the byte range it was asked for.
    #[error("server sent a different byte range than requested")]
    RangeMismatch,
    /// Size or version changed: what is on the disk no longer fits.
    #[error("the file on the server has changed since the download started")]
    FileChanged,
    /// The server used to continue partial downloads, and stopped doing so.
    #[error("server no longer supports resuming this download")]
    ResumeNotSupported,
    /// Fewer or more bytes arrived than announced.
    #[error("downloaded size {got} does not match expected size {expected}")]
    SizeMismatch {
        /// Bytes the server announced.
        expected: u64,
        /// Bytes that arrived.
        got: u64,
    },
    /// The finished file is not the one the user's checksum belongs to.
    #[error("checksum mismatch (expected {expected}, got {got})")]
    ChecksumMismatch {
        /// The checksum the user gave.
        expected: String,
        /// The checksum of the file.
        got: String,
    },
    /// A checksum that cannot be read.
    #[error("unsupported checksum format {0:?} (use sha256:<hex> or sha512:<hex>)")]
    BadChecksum(String),
    /// Reading or writing failed.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The app's own data could not be saved or read.
    #[error("storage error: {0}")]
    Storage(String),
    /// The disk is (almost) full.
    #[error("not enough free disk space ({needed} bytes needed, {available} available)")]
    DiskFull {
        /// Bytes that must be free.
        needed: u64,
        /// Bytes that are free.
        available: u64,
    },
    /// The link leads to a web page (to sign in, or because it has expired) and not to the file.
    #[error("a web page arrived instead of the file")]
    WebPage,
    /// The proxy in the settings cannot be used.
    #[error("invalid proxy: {0}")]
    InvalidProxy(String),
    /// A video stream (HLS) that cannot be downloaded.
    #[error("{0}")]
    Hls(String),
    /// Checking for or fetching a new version of the app.
    #[error("update: {0}")]
    Update(String),
    /// The virus scanner found something in the finished file (the full message).
    #[error("{0}")]
    Threat(String),
    /// Video sites (yt-dlp and FFmpeg).
    #[error("{0}")]
    Media(String),
    /// The download was paused.
    #[error("cancelled")]
    Cancelled,
}

impl From<reqwest::Error> for Error {
    /// Without the address: it may contain a token, and the text is shown, saved, and sent as a
    /// notification.
    fn from(e: reqwest::Error) -> Self {
        Self::Network(e.without_url())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

/// The kind of a failure, for the explanations and suggestions the app shows. It is saved
/// with the download, so these names must not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// HTTP 401: sign in first.
    #[serde(rename = "http_401")]
    Unauthorized,
    /// HTTP 403.
    #[serde(rename = "http_403")]
    Forbidden,
    /// HTTP 404 or 410.
    #[serde(rename = "http_404")]
    NotFound,
    /// HTTP 407: the proxy wants a sign-in.
    #[serde(rename = "http_407")]
    ProxyAuthentication,
    /// HTTP 429.
    #[serde(rename = "http_429")]
    TooManyRequests,
    /// Any other HTTP 4xx.
    #[serde(rename = "http_4xx")]
    ClientError,
    /// HTTP 503.
    #[serde(rename = "http_503")]
    ServiceUnavailable,
    /// Any other HTTP 5xx.
    #[serde(rename = "http_5xx")]
    ServerError,
    /// An HTTP status that is none of the above.
    #[serde(rename = "http")]
    UnexpectedStatus,
    /// The file on the server is another one now.
    #[serde(rename = "changed")]
    FileChanged,
    /// The file does not fit its checksum.
    Checksum,
    /// The download cannot be continued, only started over.
    #[serde(rename = "no_resume")]
    ResumeNotSupported,
    /// The disk is (almost) full.
    #[serde(rename = "no_space")]
    DiskFull,
    /// The file could not be written.
    Write,
    /// The server took too long.
    Timeout,
    /// The server's name could not be looked up.
    UnknownHost,
    /// No connection to the server.
    Unreachable,
    /// The connection broke off.
    #[serde(rename = "reset")]
    ConnectionReset,
    /// The server's certificate is not valid.
    #[serde(rename = "ssl")]
    Certificate,
    /// A web page arrived instead of the file.
    WebPage,
    /// The virus scanner found something.
    Threat,
    /// Everything else.
    #[serde(other)]
    Other,
}

impl Error {
    /// Whether the same request could succeed later.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network(e) => !e.is_builder() && !e.is_redirect(),
            Self::HttpStatus(status) => matches!(status, 408 | 425 | 429 | 500..=599),
            Self::Io(e) => matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::Interrupted
            ),
            _ => false,
        }
    }

    /// Servers that allow only a few connections per visitor answer the extra ones like this
    /// (or just drop them). The others can go on without it.
    pub(crate) fn may_be_connection_limit(&self) -> bool {
        match self {
            Self::HttpStatus(status) => matches!(status, 403 | 408 | 409 | 425 | 429 | 500..=599),
            other => other.is_transient(),
        }
    }

    /// The kind of this failure.
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Network(e) => network_failure(e),
            Self::HttpStatus(status) => match status {
                401 => FailureKind::Unauthorized,
                403 => FailureKind::Forbidden,
                404 | 410 => FailureKind::NotFound,
                407 => FailureKind::ProxyAuthentication,
                429 => FailureKind::TooManyRequests,
                503 => FailureKind::ServiceUnavailable,
                400..=499 => FailureKind::ClientError,
                500..=599 => FailureKind::ServerError,
                _ => FailureKind::UnexpectedStatus,
            },
            Self::FileChanged | Self::SizeMismatch { .. } => FailureKind::FileChanged,
            Self::RangeMismatch | Self::ResumeNotSupported => FailureKind::ResumeNotSupported,
            Self::ChecksumMismatch { .. } => FailureKind::Checksum,
            Self::DiskFull { .. } => FailureKind::DiskFull,
            Self::Io(e) => io_failure(e).unwrap_or(FailureKind::Write),
            Self::WebPage => FailureKind::WebPage,
            Self::Threat(_) => FailureKind::Threat,
            _ => FailureKind::Other,
        }
    }
}

fn io_failure(e: &io::Error) -> Option<FailureKind> {
    match e.kind() {
        io::ErrorKind::TimedOut => Some(FailureKind::Timeout),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::UnexpectedEof => {
            Some(FailureKind::ConnectionReset)
        }
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Some(FailureKind::DiskFull),
        _ => None,
    }
}

fn network_failure(e: &reqwest::Error) -> FailureKind {
    if e.is_timeout() {
        return FailureKind::Timeout;
    }
    // The cause is further down: an i/o error, or (as text only) a certificate or a name
    // look-up.
    let mut text = String::new();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        if let Some(kind) = cause.downcast_ref::<io::Error>().and_then(io_failure) {
            return kind;
        }
        text.push_str(&cause.to_string().to_ascii_lowercase());
        text.push('\n');
        source = cause.source();
    }
    if ["certificate", "tls", "handshake"].iter().any(|word| text.contains(word)) {
        FailureKind::Certificate
    } else if text.contains("dns") {
        FailureKind::UnknownHost
    } else if e.is_connect() {
        FailureKind::Unreachable
    } else if e.is_body() || e.is_decode() || e.is_request() {
        FailureKind::ConnectionReset
    } else {
        FailureKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_kinds_are_saved_under_stable_names() {
        for (error, name) in [
            (Error::HttpStatus(401), "http_401"),
            (Error::HttpStatus(410), "http_404"),
            (Error::HttpStatus(418), "http_4xx"),
            (Error::HttpStatus(502), "http_5xx"),
            (Error::HttpStatus(304), "http"),
            (Error::FileChanged, "changed"),
            (Error::RangeMismatch, "no_resume"),
            (Error::DiskFull { needed: 2, available: 1 }, "no_space"),
            (Error::Io(io::ErrorKind::PermissionDenied.into()), "write"),
            (Error::Io(io::ErrorKind::TimedOut.into()), "timeout"),
            (Error::Io(io::ErrorKind::UnexpectedEof.into()), "reset"),
            (Error::WebPage, "web_page"),
            (Error::Threat(String::new()), "threat"),
            (Error::Hls(String::new()), "other"),
        ] {
            let saved = serde_json::to_string(&error.kind()).unwrap();
            assert_eq!(saved, format!("{name:?}"));
            assert_eq!(serde_json::from_str::<FailureKind>(&saved).unwrap(), error.kind());
        }
        for name in ["ssl", "unknown_host", "unreachable", "checksum"] {
            assert_ne!(serde_json::from_str::<FailureKind>(&format!("{name:?}")).unwrap(), FailureKind::Other, "{name}");
        }
        // From a newer version of the app.
        assert_eq!(serde_json::from_str::<FailureKind>("\"something new\"").unwrap(), FailureKind::Other);
    }
}
