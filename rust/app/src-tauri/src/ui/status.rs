//! Where a download stands, in the words and numbers of the windows.

use super::generated::DownloadState;
use super::text;
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{Activity, DownloadKind, DownloadSnapshot, DownloadStatus, FailureKind};

/// What the windows tell apart.
pub(super) fn state(download: &DownloadSnapshot) -> DownloadState {
    match (download.status, download.activity) {
        (DownloadStatus::Downloading, Activity::Receiving) => DownloadState::Running,
        // An archive is extracted when its download is complete already.
        (DownloadStatus::Downloading, _) | (DownloadStatus::Completed, Activity::Extracting) => DownloadState::Busy,
        (DownloadStatus::Completed, _) => DownloadState::Done,
        (DownloadStatus::Error, _) => DownloadState::Failed,
        _ if download.queued => DownloadState::Queued,
        (DownloadStatus::Added, _) => DownloadState::Waiting,
        (DownloadStatus::Paused, _) => DownloadState::Paused,
    }
}

/// How much of it is there, from 0 to 1. `None` while nobody knows how much there will be.
pub(super) fn progress(download: &DownloadSnapshot) -> Option<f32> {
    if download.status == DownloadStatus::Completed {
        return Some(1.0);
    }
    if let Some(segments) = download.segments.filter(|segments| segments.total > 0) {
        return Some(segments.done as f32 / segments.total as f32);
    }
    let size = download.content_length.filter(|size| *size > 0)?;
    Some((download.downloaded as f64 / size as f64).min(1.0) as f32)
}

/// How much of it is there: "42.5%".
pub(super) fn percent(download: &DownloadSnapshot) -> Option<String> {
    // It is not complete before everything is there, so 100% is never said too early.
    progress(download).map(|progress| format!("{:.1}%", if progress < 1.0 { (progress * 100.0).min(99.9) } else { 100.0 }))
}

/// One or two words for where it stands.
pub(super) fn words(download: &DownloadSnapshot) -> &'static str {
    match state(download) {
        DownloadState::Running if download.downloaded == 0 && download.speed == 0 => "Connecting",
        DownloadState::Running => "Downloading",
        DownloadState::Busy => match download.activity {
            Activity::Receiving => "Downloading",
            Activity::Converting => "Converting",
            Activity::Scanning => "Scanning for viruses",
            Activity::Extracting => "Extracting",
        },
        DownloadState::Done => "Complete",
        DownloadState::Failed if is_threat(download) => "Threat found",
        DownloadState::Failed => "Failed",
        DownloadState::Queued => "In queue",
        DownloadState::Waiting => "Not started",
        DownloadState::Paused => "Paused",
    }
}

/// How much was received, and of how much: "1.2 GB of 4.5 GB".
pub(super) fn amount(download: &DownloadSnapshot) -> String {
    let received = download.downloaded;
    match (download.content_length, download.status) {
        (Some(size), DownloadStatus::Completed) => text::size(size),
        (Some(size), _) if received > 0 => format!("{} of {}", text::size(received.min(size)), text::size(size)),
        (Some(size), _) => text::size(size),
        (None, _) if received > 0 => text::size(received),
        (None, _) => String::new(),
    }
}

/// How large it is, or how much of it there is while nobody knows: "4.5 GB".
pub(super) fn whole(download: &DownloadSnapshot) -> String {
    download.content_length.map_or_else(|| amount(download), text::size)
}

/// Where it comes from, or what is special about it.
pub(super) fn origin(download: &DownloadSnapshot) -> String {
    match (download.media_format, download.kind) {
        (Some(format), _) => format!("{}, {}", text::host(&download.link), text::quality(format)),
        (None, DownloadKind::Hls) => format!("{}, video stream", text::host(&download.link)),
        (None, _) => text::host(&download.link),
    }
}

pub(super) fn is_threat(download: &DownloadSnapshot) -> bool {
    matches!(download.scan, Some(ScanResult::Threat(_)))
        || download.failure.as_ref().is_some_and(|failure| failure.kind == FailureKind::Threat)
}

pub(super) fn is_extracted(download: &DownloadSnapshot) -> bool {
    matches!(download.extracted, Some(ExtractResult::Extracted(_)))
}

/// Whether the user can start it, or go on with it.
pub(super) fn can_start(download: &DownloadSnapshot) -> bool {
    !download.queued && matches!(download.status, DownloadStatus::Added | DownloadStatus::Paused | DownloadStatus::Error)
}

/// Whether it runs, or waits for its turn, and can be paused.
pub(super) fn can_pause(download: &DownloadSnapshot) -> bool {
    download.queued || download.status == DownloadStatus::Downloading
}

/// Whether starting again from the beginning makes a difference.
pub(super) fn can_restart(download: &DownloadSnapshot) -> bool {
    download.status == DownloadStatus::Error || (download.status != DownloadStatus::Completed && download.downloaded > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;
    use abdm_core::SegmentProgress;

    #[test]
    fn states() {
        let at = |status| DownloadSnapshot { status, ..download() };
        let queued = DownloadSnapshot { queued: true, ..at(DownloadStatus::Paused) };
        let scanning = DownloadSnapshot { activity: Activity::Scanning, ..at(DownloadStatus::Downloading) };
        let extracting = DownloadSnapshot { activity: Activity::Extracting, ..at(DownloadStatus::Completed) };
        for (download, expected, words_for_it) in [
            (at(DownloadStatus::Added), DownloadState::Waiting, "Not started"),
            (at(DownloadStatus::Downloading), DownloadState::Running, "Connecting"),
            (at(DownloadStatus::Paused), DownloadState::Paused, "Paused"),
            (at(DownloadStatus::Error), DownloadState::Failed, "Failed"),
            (at(DownloadStatus::Completed), DownloadState::Done, "Complete"),
            (queued, DownloadState::Queued, "In queue"),
            (scanning, DownloadState::Busy, "Scanning for viruses"),
            (extracting, DownloadState::Busy, "Extracting"),
        ] {
            assert_eq!((state(&download), words(&download)), (expected, words_for_it));
        }
    }

    #[test]
    fn progress_is_known_from_the_size_or_the_segments() {
        let mut running = DownloadSnapshot { status: DownloadStatus::Downloading, downloaded: 250, ..download() };
        assert_eq!((progress(&running), percent(&running), amount(&running)), (None, None, "250 B".into()));
        running.content_length = Some(1000);
        assert_eq!((progress(&running), amount(&running)), (Some(0.25), "250 B of 1000 B".into()));
        assert_eq!(whole(&running), "1000 B");
        assert_eq!(whole(&DownloadSnapshot { content_length: None, ..running.clone() }), "250 B");
        running.downloaded = 1000;
        running.content_length = Some(1001);
        assert_eq!(percent(&running).as_deref(), Some("99.9%"));
        running.segments = Some(SegmentProgress { done: 1, total: 2 });
        assert_eq!(progress(&running), Some(0.5));
        running.status = DownloadStatus::Completed;
        assert_eq!((percent(&running).as_deref(), amount(&running).as_str()), (Some("100.0%"), "1001 B"));
    }
}
