//! What the window says about a link.

use crate::ui::text;
use abdm_core::media::MediaInfo;
use abdm_core::{DownloadStatus, DuplicateInfo, sys};

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// Warns that a link was added before. `earlier` begins with the newest of these downloads.
pub(super) fn already_there(earlier: &[DuplicateInfo]) -> Option<String> {
    let newest = earlier.first()?;
    let when = match newest.complete_time {
        Some(finished) => format!("finished {}", ago(finished, sys::now_millis())),
        None => format!("added {}", ago(newest.date_added, sys::now_millis())),
    };
    let file = match (newest.status, newest.file_exists) {
        (DownloadStatus::Completed, true) => ", the file is still there",
        (DownloadStatus::Completed, false) => ", the file was moved or deleted",
        _ => "",
    };
    let more = match earlier.len() {
        1 => String::new(),
        count => format!(" (+{} more)", count - 1),
    };
    Some(format!("Already in your list as \"{}\", {when}{file}{more}", newest.name))
}

/// How long ago something was: "5 minutes ago". Both times are in milliseconds since 1970.
fn ago(then: i64, now: i64) -> String {
    let count = |number: i64, unit: &str| format!("{} ago", text::count(number as usize, unit));
    match (now - then).max(0) / 1000 {
        0..MINUTE => "just now".into(),
        seconds @ MINUTE..HOUR => count(seconds / MINUTE, "minute"),
        seconds @ HOUR..DAY => count(seconds / HOUR, "hour"),
        seconds if seconds < 2 * DAY => "yesterday".into(),
        seconds if seconds < 30 * DAY => count(seconds / DAY, "day"),
        _ => text::date(then),
    }
}

/// Where a video is from, how long it is and so on.
pub(super) fn about_video(video: &MediaInfo) -> String {
    let playlist = video.playlist.then(|| {
        let count = video.playlist_count.map_or_else(|| "several".into(), |count| count.to_string());
        format!("playlist of {count} videos: the first one is downloaded")
    });
    let site = Some(video.site.clone()).filter(|site| !site.is_empty());
    let facts: Vec<String> = [site, video.uploader.clone(), video.duration.map(text::duration), playlist].into_iter().flatten().collect();
    if facts.is_empty() { String::new() } else { format!("Video: {}", facts.join(", ")) }
}

/// How far fetching a program is.
pub(super) fn fetching(program: &str, received: u64, size: Option<u64>) -> String {
    match size.filter(|size| *size > 0) {
        Some(size) => format!("Downloading {program}… {}% of {}", received * 100 / size, text::size(size)),
        None => format!("Downloading {program}… {}", text::size(received)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_told_from_now() {
        let now = 1_800_000_000_000;
        for (seconds, expected) in [
            (-5, "just now"),
            (59, "just now"),
            (60, "1 minute ago"),
            (3599, "59 minutes ago"),
            (12 * HOUR, "12 hours ago"),
            (DAY + HOUR, "yesterday"),
            (3 * DAY, "3 days ago"),
        ] {
            assert_eq!(ago(now - seconds * 1000, now), expected);
        }
        let long_ago = now - 40 * DAY * 1000;
        assert_eq!(ago(long_ago, now), text::date(long_ago));
    }

    #[test]
    fn earlier_downloads_are_named() {
        assert_eq!(already_there(&[]), None);
        let mut earlier = DuplicateInfo {
            id: 1,
            name: "a.zip".into(),
            status: DownloadStatus::Paused,
            date_added: sys::now_millis(),
            complete_time: None,
            file_exists: false,
        };
        let says = |earlier: &[DuplicateInfo]| already_there(earlier).unwrap();
        assert_eq!(says(std::slice::from_ref(&earlier)), "Already in your list as \"a.zip\", added just now");
        earlier.status = DownloadStatus::Completed;
        earlier.complete_time = Some(sys::now_millis());
        assert_eq!(
            says(&[earlier.clone(), earlier.clone(), earlier.clone()]),
            "Already in your list as \"a.zip\", finished just now, the file was moved or deleted (+2 more)"
        );
        earlier.file_exists = true;
        assert!(says(&[earlier]).ends_with("finished just now, the file is still there"));
    }

    #[test]
    fn videos_are_described() {
        assert_eq!(about_video(&MediaInfo::default()), "");
        let video = MediaInfo {
            site: "Youtube".into(),
            uploader: Some("Somebody".into()),
            duration: Some(3725.0),
            playlist: true,
            playlist_count: Some(12),
            ..MediaInfo::default()
        };
        assert_eq!(about_video(&video), "Video: Youtube, Somebody, 1:02:05, playlist of 12 videos: the first one is downloaded");
    }

    #[test]
    fn fetching_programs() {
        assert_eq!(fetching("yt-dlp", 512 * 1024, Some(1024 * 1024)), "Downloading yt-dlp… 50% of 1 MB");
        assert_eq!(fetching("FFmpeg", 1024, None), "Downloading FFmpeg… 1 KB");
        assert_eq!(fetching("FFmpeg", 1024, Some(0)), "Downloading FFmpeg… 1 KB");
    }
}
