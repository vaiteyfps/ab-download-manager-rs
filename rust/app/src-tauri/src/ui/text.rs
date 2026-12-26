//! How numbers, times and links read in the windows.

use abdm_core::media::MediaFormat;
use abdm_core::sys::{self, LocalDateTime};
use url::Url;

const KB: u64 = 1024;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const MONTH_NAMES: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MINUTES_PER_DAY: u32 = 24 * 60;

/// A number of bytes, like the original app writes them: "465.35 MB", "1.1 GB", "512 B".
pub(crate) fn size(bytes: u64) -> String {
    let (number, unit) = size_parts(bytes);
    let number = format!("{number:.2}");
    let number = if number.contains('.') { number.trim_end_matches('0').trim_end_matches('.') } else { &number };
    format!("{number} {unit}")
}

/// A speed: "4.91 MB/s".
pub(crate) fn rate(bytes_per_second: u64) -> String {
    format!("{}/s", size(bytes_per_second))
}

/// A number of bytes in the unit that suits it.
fn size_parts(bytes: u64) -> (f64, &'static str) {
    let (unit, name) = match bytes {
        0..KB => (1, "B"),
        KB..=0xF_FFFF => (KB, "KB"),
        0x10_0000..=0x3FFF_FFFF => (KB * KB, "MB"),
        _ => (KB * KB * KB, "GB"),
    };
    (bytes as f64 / unit as f64, name)
}

/// The time a download still needs: "2 m 22 s left".
pub(super) fn left(seconds: u64) -> String {
    let parts = [(seconds / 86_400, "d"), (seconds / 3600 % 24, "hr"), (seconds / 60 % 60, "m"), (seconds % 60, "s")];
    let parts: Vec<String> =
        parts.iter().filter(|(number, _)| *number > 0).take(3).map(|(number, unit)| format!("{number} {unit}")).collect();
    if parts.is_empty() { "0 s left".into() } else { format!("{} left", parts.join(" ")) }
}

/// The length of a video: "1:02:05".
pub(super) fn duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

/// A moment (milliseconds since 1970) on the user's calendar: "Today, 14:05", "Dec 16, 2026".
pub(super) fn date(millis: i64) -> String {
    date_seen_from(sys::local_date_time(millis), sys::local_date_time(sys::now_millis()))
}

fn date_seen_from(then: LocalDateTime, now: LocalDateTime) -> String {
    let LocalDateTime { year, month, day, hour, minute } = then;
    let month_name = MONTHS.get(month as usize - 1).copied().unwrap_or_default();
    let days_ago = sys::days_from_civil(now.year, now.month, now.day) - sys::days_from_civil(year, month, day);
    match days_ago {
        0 => format!("Today, {hour:02}:{minute:02}"),
        1 => format!("Yesterday, {hour:02}:{minute:02}"),
        _ if year == now.year => format!("{month_name} {day}, {hour:02}:{minute:02}"),
        _ => format!("{month_name} {day}, {year}"),
    }
}

/// The heading that a moment belongs under in a list by day, and what is left to say about it there:
/// "Yesterday" and "14:05", or "November" and "Nov 3, 14:05".
pub(super) fn heading(millis: i64) -> (String, String) {
    heading_seen_from(sys::local_date_time(millis), sys::local_date_time(sys::now_millis()))
}

fn heading_seen_from(then: LocalDateTime, now: LocalDateTime) -> (String, String) {
    let LocalDateTime { year, month, day, hour, minute } = then;
    let that_day = sys::days_from_civil(year, month, day);
    let days_ago = sys::days_from_civil(now.year, now.month, now.day) - that_day;
    // The first of January 1970 was a Thursday.
    let weekday = WEEKDAYS.get((that_day + 3).rem_euclid(7) as usize).copied().unwrap_or_default();
    let month = MONTH_NAMES.get(month as usize - 1).copied().unwrap_or_default();
    let time = format!("{hour:02}:{minute:02}");
    match days_ago {
        // The clock of the PC may have been wrong.
        ..=0 => ("Today".into(), time),
        1 => ("Yesterday".into(), time),
        2..=6 => (weekday.into(), time),
        _ if year == now.year => (month.into(), date_seen_from(then, now)),
        _ => (format!("{month} {year}"), date_seen_from(then, now)),
    }
}

/// "1 download", "3 downloads".
pub(super) fn count(number: usize, one: &str) -> String {
    if number == 1 { format!("1 {one}") } else { format!("{number} {one}s") }
}

/// The site a link leads to, without "www.".
pub(super) fn host(link: &str) -> String {
    let url = Url::parse(link).ok();
    url.as_ref().and_then(Url::host_str).map_or_default(|host| host.trim_start_matches("www.").to_owned())
}

/// A long text without its middle, at most `max` characters long. What matters of a link or a
/// path is at its two ends.
pub(super) fn middle(text: &str, max: usize) -> String {
    let length = text.chars().count();
    if length <= max {
        return text.to_owned();
    }
    let end = max.saturating_sub(1) / 3;
    let start = max.saturating_sub(1 + end);
    text.chars().take(start).chain(['…']).chain(text.chars().skip(length - end)).collect()
}

/// A video format, for the user.
pub(super) fn quality(format: MediaFormat) -> &'static str {
    match format {
        MediaFormat::Best => "Best quality",
        MediaFormat::P2160 => "2160p (4K)",
        MediaFormat::P1440 => "1440p",
        MediaFormat::P1080 => "1080p",
        MediaFormat::P720 => "720p",
        MediaFormat::P480 => "480p",
        MediaFormat::P360 => "360p",
        MediaFormat::Audio => "Audio (M4A)",
        MediaFormat::Mp3 => "Audio (MP3)",
    }
}

// ---------------------------------------------------------------- what the user types

/// A whole number. Nothing at all is 0.
pub(super) fn parse_number(text: &str) -> Option<u64> {
    match text.trim() {
        "" => Some(0),
        text => text.parse().ok(),
    }
}

/// Minutes after midnight as "09:05".
pub(super) fn time(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60 % 24, minute % 60)
}

/// The minutes after midnight of "9:05". "9" is 9 o'clock.
pub(super) fn parse_time(text: &str) -> Option<u32> {
    let (hours, minutes) = text.trim().split_once([':', '.']).unwrap_or((text.trim(), "0"));
    let (hours, minutes): (u32, u32) = (hours.trim().parse().ok()?, minutes.trim().parse().ok()?);
    let minute = hours.checked_mul(60)?.checked_add(minutes)?;
    (minutes < 60 && minute < MINUTES_PER_DAY).then_some(minute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        for (bytes, text) in [
            (0, "0 B"),
            (500, "500 B"),
            (1024, "1 KB"),
            (372_070, "363.35 KB"),
            (487_955_005, "465.35 MB"),
            (1_181_116_006, "1.1 GB"),
            (3 << 40, "3072 GB"),
        ] {
            assert_eq!(size(bytes), text);
        }
        assert_eq!(rate(5_148_508), "4.91 MB/s");
    }

    #[test]
    fn times() {
        for (seconds, text) in [(0, "0 s left"), (142, "2 m 22 s left"), (3605, "1 hr 5 s left"), (90_061, "1 d 1 hr 1 m left")] {
            assert_eq!(left(seconds), text);
        }
        assert_eq!(duration(3725.4), "1:02:05");
        assert_eq!(duration(65.0), "1:05");
    }

    #[test]
    fn dates_are_told_from_today() {
        let at = |year, month, day| LocalDateTime { year, month, day, hour: 9, minute: 5 };
        let now = at(2027, 1, 1);
        assert_eq!(date_seen_from(now, now), "Today, 09:05");
        assert_eq!(date_seen_from(at(2026, 12, 31), now), "Yesterday, 09:05");
        assert_eq!(date_seen_from(at(2026, 12, 16), now), "Dec 16, 2026");
        assert_eq!(date_seen_from(at(2026, 12, 16), at(2026, 12, 20)), "Dec 16, 09:05");
    }

    #[test]
    fn a_list_by_day_has_headings() {
        let at = |year, month, day| LocalDateTime { year, month, day, hour: 9, minute: 5 };
        let now = at(2026, 12, 25);
        for (then, heading, rest) in [
            (at(2026, 12, 26), "Today", "09:05"),
            (now, "Today", "09:05"),
            (at(2026, 12, 24), "Yesterday", "09:05"),
            (at(2026, 12, 23), "Wednesday", "09:05"),
            (at(2026, 12, 19), "Saturday", "09:05"),
            (at(2026, 12, 18), "December", "Dec 18, 09:05"),
            (at(2025, 12, 31), "December 2025", "Dec 31, 2025"),
        ] {
            assert_eq!(heading_seen_from(then, now), (heading.into(), rest.into()));
        }
    }

    #[test]
    fn long_texts_lose_their_middle() {
        assert_eq!(middle("https://a.bc/é", 20), "https://a.bc/é");
        assert_eq!(middle("0123456789é123456789", 10), "012345…789");
    }

    #[test]
    fn what_the_user_types() {
        assert_eq!((parse_number(""), parse_number(" 12 "), parse_number("12a"), parse_number("-1")), (Some(0), Some(12), None, None));
        for (text, minute) in [(" 23:59 ", Some(1439)), ("9:05", Some(545)), ("7", Some(420)), ("24:00", None), ("9:60", None), ("x", None)]
        {
            assert_eq!(parse_time(text), minute, "{text}");
        }
        assert_eq!(time(545), "09:05");
    }

    #[test]
    fn hosts() {
        assert_eq!(host("https://www.example.com:8080/a?b"), "example.com");
        assert_eq!(host("not a link"), "");
    }
}
