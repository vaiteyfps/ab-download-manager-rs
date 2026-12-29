//! What went wrong with a download, explained like in the original app.

use super::renew;
use abdm_core::{DownloadSnapshot, DownloadStatus, FailureKind};

/// What the user can do about a failure here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WayOut {
    /// Nothing in this app.
    None,
    /// Go on where it stopped.
    Retry,
    /// Begin again: what is there cannot be used.
    Restart,
    /// Find the file at a new address, and go on there.
    Renew,
}

/// A failure in plain words.
#[derive(Debug)]
pub(super) struct Explanation {
    pub(super) title: &'static str,
    pub(super) what_happened: String,
    pub(super) what_to_do: &'static str,
    pub(super) way_out: WayOut,
}

/// Whether the download failed in a way that only starting over helps.
pub(super) fn needs_restart(download: &DownloadSnapshot) -> bool {
    download.status == DownloadStatus::Error && explain(download).way_out == WayOut::Restart
}

/// Explain why a download failed.
pub(super) fn explain(download: &DownloadSnapshot) -> Explanation {
    let message = download.failure.as_ref().map_or_default(|failure| failure.message.as_str());
    let kind = download.failure.as_ref().map_or(FailureKind::Other, |failure| failure.kind);
    let (title, what_happened, what_to_do, way_out) = texts(kind);
    // Streams and video sites find their addresses themselves.
    let way_out = if way_out == WayOut::Renew && !renew::is_possible(download) { WayOut::Retry } else { way_out };
    let what_happened = match kind {
        // The message names the threat.
        FailureKind::Threat if !message.is_empty() => message.to_owned(),
        _ if tells_more(kind) && !message.is_empty() => format!("{what_happened}\n\nMessage: {message}"),
        _ => what_happened.to_owned(),
    };
    Explanation { title, what_happened, what_to_do, way_out }
}

/// Whether the error itself says something that the explanation does not.
fn tells_more(kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::ClientError
            | FailureKind::ServerError
            | FailureKind::UnexpectedStatus
            | FailureKind::Checksum
            | FailureKind::DiskFull
            | FailureKind::Write
            | FailureKind::Unreachable
            | FailureKind::Other
    )
}

/// Title, what happened, what to do, and what the button does.
#[expect(clippy::too_many_lines, reason = "one entry for each kind of failure")]
fn texts(kind: FailureKind) -> (&'static str, &'static str, &'static str, WayOut) {
    match kind {
        FailureKind::Unauthorized => (
            "Authentication Required",
            "The server requires authentication before allowing the download. Your current session does not have valid credentials.",
            "Log in through your browser, and get a new address: click the download there again. It then goes on where it stopped.",
            WayOut::Renew,
        ),
        FailureKind::Forbidden => (
            "Access Denied",
            "The server is blocking access to this file. This may be due to missing permissions, region restrictions, or expired access.",
            "The link has probably expired. Get a new address: click the download on the website again. It then goes on where it stopped.",
            WayOut::Renew,
        ),
        FailureKind::NotFound => (
            "Not Found",
            "The requested file does not exist on the server. It may have been moved, renamed, or deleted.",
            "Look for the file on the website, and get its new address: click the download there again. It then goes on where it stopped.",
            WayOut::Renew,
        ),
        FailureKind::ProxyAuthentication => (
            "Proxy Authentication Required",
            "The proxy server requires authentication before it can forward your request.",
            "Check your proxy credentials in settings or disable the proxy if it is not required.",
            WayOut::Retry,
        ),
        FailureKind::TooManyRequests => (
            "Too Many Requests",
            "The server is limiting requests because too many downloads were started in a short period of time.",
            "Wait before retrying or reduce the number of parallel downloads and connections.",
            WayOut::Retry,
        ),
        FailureKind::ClientError => (
            "Request Failed",
            "The server rejected the download request due to a client-side issue such as an invalid request, missing permissions, or an incorrect URL.",
            "Check the download link, login status, or access permissions.",
            WayOut::Retry,
        ),
        FailureKind::ServiceUnavailable => (
            "Service Unavailable",
            "The server is temporarily unavailable due to maintenance or overload.",
            "Try again later or check the service status if available.",
            WayOut::Retry,
        ),
        FailureKind::ServerError => (
            "Server Error",
            "The server encountered an internal error while processing the download request. This is usually temporary and not caused by your device.",
            "Try again later.",
            WayOut::Retry,
        ),
        FailureKind::UnexpectedStatus => (
            "Download Failed",
            "The server responded with an unexpected HTTP status.",
            "Try again later or verify the download link. If you are using a proxy or VPN, try disabling it.",
            WayOut::Retry,
        ),
        FailureKind::FileChanged => (
            "File Changed",
            "The file on the server has changed since the download started. The partial download may no longer match the current file.",
            "Restart the download to ensure file integrity.",
            WayOut::Restart,
        ),
        FailureKind::Checksum => (
            "File Damaged",
            "The file that arrived is not the one the checksum belongs to.",
            "Restart the download. If it happens again, check that the checksum is the right one for this file.",
            WayOut::Restart,
        ),
        FailureKind::ResumeNotSupported => (
            "Resume No Longer Supported",
            "The server no longer supports resuming this download.",
            "Restart the download from the beginning.",
            WayOut::Restart,
        ),
        FailureKind::DiskFull => (
            "Not Enough Disk Space",
            "There is not enough free disk space to complete the download.",
            "Free up disk space and try again.",
            WayOut::Retry,
        ),
        FailureKind::Write => (
            "Write Error",
            "Cannot write to the download destination.",
            "Choose a different download folder or update folder permissions. Ensure the application has the correct permissions to write to this location.",
            WayOut::Retry,
        ),
        FailureKind::Timeout => (
            "Connection Timed Out",
            "The server took too long to respond and the connection was closed. This usually happens due to slow internet, high server load, or unstable network conditions.",
            "Check your internet connection and try again.",
            WayOut::Retry,
        ),
        FailureKind::UnknownHost => (
            "Server Not Found",
            "The server address could not be resolved. This usually means the domain name is incorrect, the server is down, or there is a DNS issue on your network.",
            "Ensure you are connected to the internet, verify the download URL, and try again. If the issue continues, try switching networks.",
            WayOut::Retry,
        ),
        FailureKind::Unreachable => (
            "Cannot Connect",
            "The server could not be reached, or it refused the connection.",
            "Check your internet connection and try again. If you are using a VPN or proxy, try disabling it.",
            WayOut::Retry,
        ),
        FailureKind::ConnectionReset => (
            "Connection Reset",
            "The connection was unexpectedly closed while downloading the file. This usually happens due to network instability, server interruption, or a firewall closing the connection.",
            "Check your internet connection and try again. If you are using a VPN or proxy, try disabling it. If the issue persists, it may be caused by the server.",
            WayOut::Retry,
        ),
        FailureKind::Certificate => (
            "Secure Connection Failed",
            "The secure connection could not be established because the server's certificate could not be verified. This may be caused by an incorrect system clock, a misconfigured server, or network interception.",
            "Check your system date and time.\nIf you are using a proxy, VPN, or antivirus with HTTPS inspection, try disabling it.\nIf the issue persists, the server may have an invalid or misconfigured certificate.",
            WayOut::Retry,
        ),
        FailureKind::WebPage => (
            "Web Page Instead of the File",
            "The server sent a web page instead of the file. The link has probably expired, or the website wants you to sign in first.",
            "Get a new address: click the download on the website again. It then goes on where it stopped.",
            WayOut::Renew,
        ),
        FailureKind::Threat => (
            "Threat Found",
            "Microsoft Defender found a threat in this file.",
            "Do not open the file. Delete this download together with its file, and only get it again from a source you trust.",
            WayOut::None,
        ),
        FailureKind::Other => (
            "Something Went Wrong",
            "An unexpected error occurred while downloading the file.",
            "Try restarting the download. If the issue continues, check your internet connection and the download link.",
            WayOut::Retry,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;
    use abdm_core::Failure;

    fn failed(kind: FailureKind, message: &str) -> DownloadSnapshot {
        DownloadSnapshot { status: DownloadStatus::Error, failure: Some(Failure { kind, message: message.into() }), ..download() }
    }

    #[test]
    fn only_some_failures_need_a_new_start() {
        for kind in [FailureKind::FileChanged, FailureKind::Checksum, FailureKind::ResumeNotSupported] {
            assert!(needs_restart(&failed(kind, "")), "{kind:?}");
        }
        for kind in [FailureKind::Timeout, FailureKind::NotFound, FailureKind::WebPage, FailureKind::Other] {
            assert!(!needs_restart(&failed(kind, "")), "{kind:?}");
        }
        assert!(!needs_restart(&download()));
    }

    #[test]
    fn the_error_itself_is_shown_where_it_says_more() {
        assert!(explain(&failed(FailureKind::Other, "boom")).what_happened.ends_with("Message: boom"));
        assert!(!explain(&failed(FailureKind::NotFound, "boom")).what_happened.contains("boom"));
        assert_eq!(explain(&failed(FailureKind::Threat, "Threat: EICAR")).what_happened, "Threat: EICAR");
        // Lists from older versions do not say why.
        let mut old = failed(FailureKind::Other, "");
        old.failure = None;
        assert_eq!(explain(&old).title, "Something Went Wrong");
    }
}
