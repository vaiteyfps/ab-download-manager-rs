//! How numbers, times and states read in the windows.

use abdm_core::{DownloadSnapshot, DownloadStatus};

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    match i {
        0 => format!("{n} B"),
        _ if v < 10.0 => format!("{v:.2} {}", UNITS[i]),
        _ if v < 100.0 => format!("{v:.1} {}", UNITS[i]),
        _ => format!("{v:.0} {}", UNITS[i]),
    }
}

pub fn speed(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        format!("{}/s", bytes(n))
    }
}

pub fn eta(s: u64) -> String {
    match s {
        0..60 => format!("{s} sec"),
        60..3600 => format!("{} min {} sec", s / 60, s % 60),
        _ if s / 3600 > 99 => "∞".into(),
        _ => format!("{} hr {} min", s / 3600, (s % 3600) / 60),
    }
}

/// Seconds as `m:ss` or `h:mm:ss` (video length).
pub fn duration(sec: f64) -> String {
    let s = sec.round().max(0.0) as u64;
    let (h, m, r) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{r:02}")
    } else {
        format!("{m}:{r:02}")
    }
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Civil date for days since 1970-01-01 (the inverse of `days_from_civil`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Minutes the local clock is ahead of UTC right now.
fn local_offset_minutes() -> i64 {
    let now = abdm_core::sys::local_now();
    let utc_min = abdm_core::now_millis().div_euclid(60_000);
    let local_min = now.day * 1440 + now.minute as i64;
    // Round to the quarter hour: the two clocks are read a moment apart.
    ((local_min - utc_min) as f64 / 15.0).round() as i64 * 15
}

/// A moment (milliseconds since 1970, UTC) as local "Dec 16, 2026 14:05".
pub fn date(ms: i64) -> String {
    let local_min = ms.div_euclid(60_000) + local_offset_minutes();
    let (y, m, d) = civil(local_min.div_euclid(1440));
    let min = local_min.rem_euclid(1440);
    format!("{} {d}, {y} {:02}:{:02}", MONTHS[(m - 1) as usize], min / 60, min % 60)
}

/// "5 minutes ago", "yesterday"...
pub fn ago(ms: i64) -> String {
    let secs = (abdm_core::now_millis() - ms).max(0) / 1000;
    match secs {
        0..60 => "just now".into(),
        60..3600 => plural(secs / 60, "minute"),
        3600..86_400 => plural(secs / 3600, "hour"),
        86_400..172_800 => "yesterday".into(),
        _ if secs < 30 * 86_400 => plural(secs / 86_400, "day"),
        _ => date(ms),
    }
}

fn plural(n: i64, unit: &str) -> String {
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// 0 paused / added, 1 downloading, 2 done, 3 failed, 4 busy (scan, extract, convert), 5 queued.
pub fn state_of(s: &DownloadSnapshot) -> i32 {
    match s.status {
        DownloadStatus::Downloading if s.scanning || s.extracting || s.processing => 4,
        DownloadStatus::Downloading => 1,
        DownloadStatus::Completed if s.extracting => 4,
        DownloadStatus::Completed => 2,
        DownloadStatus::Error => 3,
        _ if s.queued => 5,
        _ => 0,
    }
}

/// 0..1, or -1 when the size is unknown.
pub fn progress_of(s: &DownloadSnapshot) -> f32 {
    if s.status == DownloadStatus::Completed {
        return 1.0;
    }
    if let Some((done, total)) = s.segments.filter(|(_, t)| *t > 0) {
        return done as f32 / total as f32;
    }
    match s.content_length {
        Some(t) if t > 0 => (s.downloaded as f64 / t as f64).min(1.0) as f32,
        _ => -1.0,
    }
}

/// The Status column: "45.2%", "Complete", "Paused"...
pub fn status_text(s: &DownloadSnapshot) -> String {
    match s.status {
        DownloadStatus::Downloading if s.scanning => "Scanning for viruses…".into(),
        DownloadStatus::Downloading if s.extracting => "Extracting…".into(),
        DownloadStatus::Downloading if s.processing => "Converting…".into(),
        DownloadStatus::Completed if s.extracting => "Extracting…".into(),
        DownloadStatus::Downloading => match progress_of(s) {
            p if p >= 0.0 => format!("{:.1}%", p * 100.0),
            _ => "Downloading".into(),
        },
        DownloadStatus::Completed => "Complete".into(),
        DownloadStatus::Error if matches!(s.scan, Some(abdm_core::scan::ScanResult::Threat(_))) => "Threat found".into(),
        DownloadStatus::Error => "Error".into(),
        _ if s.queued => "Queued".into(),
        DownloadStatus::Added => "Waiting".into(),
        DownloadStatus::Paused => match progress_of(s) {
            p if p > 0.0 => format!("Paused {:.1}%", p * 100.0),
            _ => "Paused".into(),
        },
    }
}

/// The Size column.
pub fn size_text(s: &DownloadSnapshot) -> String {
    match (s.content_length, s.status) {
        (Some(t), _) => bytes(t),
        (None, DownloadStatus::Completed) => bytes(s.downloaded),
        (None, _) if s.downloaded > 0 => bytes(s.downloaded),
        _ => String::new(),
    }
}

/// The Description column (IDM shows the file's notes there): the error, the scan
/// result or what is being done.
pub fn description(s: &DownloadSnapshot) -> String {
    if let Some(e) = s.error.as_deref().filter(|_| s.status == DownloadStatus::Error) {
        return e.to_string();
    }
    match (&s.scan, &s.extracted) {
        (Some(abdm_core::scan::ScanResult::Threat(t)), _) => format!("Threat: {t}"),
        (_, Some(abdm_core::extract::ExtractResult::Extracted(_))) => "Extracted".into(),
        (_, Some(abdm_core::extract::ExtractResult::Failed(e))) => format!("Not extracted: {e}"),
        _ => match s.media_format {
            Some(f) => format!("Video, {}", quality_label(f)),
            None => match s.kind {
                abdm_core::DownloadKind::Hls => "Video stream (HLS)".into(),
                _ => host_of(&s.link),
            },
        },
    }
}

pub fn quality_label(f: abdm_core::media::MediaFormat) -> &'static str {
    use abdm_core::media::MediaFormat::*;
    match f {
        Best => "best quality",
        P2160 => "2160p",
        P1440 => "1440p",
        P1080 => "1080p",
        P720 => "720p",
        P480 => "480p",
        P360 => "360p",
        Audio => "audio (M4A)",
        Mp3 => "audio (MP3)",
    }
}

pub fn host_of(link: &str) -> String {
    url::Url::parse(link).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string())).unwrap_or_default()
}

/// "Yes" / "No" / "Unknown", as IDM shows Resume capability.
pub fn resume_text(r: Option<bool>) -> &'static str {
    match r {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    }
}

/// A long text (a link) with its middle left out, at most `max` characters.
pub fn middle(t: &str, max: usize) -> String {
    let n = t.chars().count();
    if n <= max {
        return t.to_string();
    }
    let end = (max - 1) / 3;
    let start = max - 1 - end;
    t.chars().take(start).chain(std::iter::once('…')).chain(t.chars().skip(n - end)).collect()
}

/// A plain number from a text field, or `None` when it is not one.
pub fn number(t: &str) -> Option<u64> {
    let t = t.trim();
    if t.is_empty() {
        Some(0)
    } else {
        t.parse().ok()
    }
}

/// "HH:MM" ⇄ minutes after midnight.
pub fn hhmm(min: u32) -> String {
    format!("{:02}:{:02}", (min / 60) % 24, min % 60)
}

pub fn parse_hhmm(t: &str) -> Option<u32> {
    let (h, m) = t.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

// ------------------------------------------------------------------ ABDM's way of writing them
// (the "Add download" and progress windows copy AB Download Manager, numbers included).

/// Up to two decimals, no trailing zeros: "465.35 MB", "1.1 GB", "512 B".
pub fn size(n: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1 << 30, "GB"), (1 << 20, "MB"), (1 << 10, "KB")];
    for (unit, name) in UNITS {
        if n >= unit {
            return format!("{} {name}", two_decimals(n as f64 / unit as f64));
        }
    }
    format!("{n} B")
}

/// "4.91 MB/s" ("0 B/s" when nothing is coming in).
pub fn rate(n: u64) -> String {
    format!("{}/s", size(n))
}

fn two_decimals(v: f64) -> String {
    let s = format!("{:.2}", (v * 100.0).round() / 100.0);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// "2 m 22 s left", "1 hr 5 m 3 s left" (at most three parts, like ABDM).
pub fn left(secs: u64) -> String {
    let days = secs / 86_400;
    let parts = [(days, "d"), ((secs % 86_400) / 3600, "hr"), ((secs % 3600) / 60, "m"), (secs % 60, "s")];
    let text: Vec<String> = parts.iter().filter(|(v, _)| *v > 0).take(3).map(|(v, u)| format!("{v} {u}")).collect();
    if text.is_empty() {
        "0 s left".into()
    } else {
        format!("{} left", text.join(" "))
    }
}

/// The file type icon of the "Add download" window: 0 other, 1 archive, 2 program,
/// 3 video, 4 music, 5 picture, 6 document.
pub fn file_kind(name: &str) -> i32 {
    const KINDS: [(i32, &str); 6] = [
        (1, "zip rar 7z tar gz tgz bz2 xz zst iso cab"),
        (2, "exe msi msix appx apk dmg pkg deb rpm appimage"),
        (3, "mp4 mkv avi mov wmv webm flv m4v mpg mpeg ts 3gp m3u8"),
        (4, "mp3 flac wav aac ogg opus m4a wma"),
        (5, "jpg jpeg png gif webp bmp svg tif tiff heic avif ico"),
        (6, "pdf doc docx xls xlsx ppt pptx odt ods odp txt rtf csv epub md"),
    ];
    let Some((_, ext)) = name.rsplit_once('.') else { return 0 };
    let ext = ext.to_ascii_lowercase();
    KINDS.iter().find(|(_, list)| list.split(' ').any(|e| e == ext)).map(|(k, _)| *k).unwrap_or(0)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.50 KB");
        assert_eq!(bytes(45 * 1024 * 1024), "45.0 MB");
        assert_eq!(bytes(300 * 1024 * 1024), "300 MB");
        assert_eq!(speed(0), "");
        assert_eq!(eta(59), "59 sec");
        assert_eq!(eta(125), "2 min 5 sec");
        assert_eq!(eta(3 * 3600 + 120), "3 hr 2 min");
        assert_eq!(duration(3725.4), "1:02:05");
        assert_eq!(duration(65.0), "1:05");
        assert_eq!(hhmm(9 * 60 + 5), "09:05");
        assert_eq!(parse_hhmm(" 23:59 "), Some(23 * 60 + 59));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(number(""), Some(0));
        assert_eq!(number("12a"), None);
        assert_eq!(middle("https://a.bc/é", 20), "https://a.bc/é");
        assert_eq!(middle("0123456789é123456789", 10), "012345…789");
    }

    #[test]
    fn abdm_numbers() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1024), "1 KB");
        assert_eq!(size(372_070), "363.35 KB");
        assert_eq!(size(487_955_005), "465.35 MB");
        assert_eq!(size(1_181_116_006), "1.1 GB");
        assert_eq!(rate(0), "0 B/s");
        assert_eq!(rate(5_148_508), "4.91 MB/s");
        assert_eq!(left(142), "2 m 22 s left");
        assert_eq!(left(0), "0 s left");
        assert_eq!(left(3600 + 5), "1 hr 5 s left");
        assert_eq!(left(90_061), "1 d 1 hr 1 m left");
        assert_eq!(file_kind("Firefox Installer.exe"), 2);
        assert_eq!(file_kind("a.MP4"), 3);
        assert_eq!(file_kind("noext"), 0);
    }
    #[test]
    fn calendar() {
        for (y, m, d) in [(1970, 1, 1), (2000, 2, 29), (2026, 12, 16), (1999, 12, 31)] {
            assert_eq!(civil(abdm_core::sys::days_from_civil(y, m, d)), (y, m, d));
        }
    }
}
