//! A download to test the windows' code with.

use abdm_core::{Activity, DownloadKind, DownloadSnapshot, DownloadStatus};

/// A file that was added and never started.
pub(crate) fn download() -> DownloadSnapshot {
    DownloadSnapshot {
        id: 1,
        name: "setup.exe".into(),
        folder: r"C:\Downloads".into(),
        link: "https://example.com/setup.exe".into(),
        kind: DownloadKind::Http,
        status: DownloadStatus::Added,
        activity: Activity::Receiving,
        failure: None,
        queued: false,
        by_queue: false,
        queue_id: 0,
        content_length: None,
        downloaded: 0,
        speed: 0,
        eta_seconds: None,
        parts: Vec::new(),
        segments: None,
        resume_support: None,
        connections: 8,
        active_connections: 0,
        speed_limit: 0,
        date_added: 1,
        last_try: 1,
        complete_time: None,
        scan: None,
        extract: false,
        extracted: None,
        media_format: None,
    }
}
