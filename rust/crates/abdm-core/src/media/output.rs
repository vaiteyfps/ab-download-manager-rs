//! What yt-dlp says: its progress lines, its errors, and its description of a page.

use super::MediaInfo;
use crate::model::Activity;
use crate::progress::Progress;
use crate::{Error, Result};
use serde_json::Value;
use std::cmp::Reverse;
use std::path::{Path, PathBuf};

/// Makes yt-dlp write the lines that [`Report`] understands.
pub(super) const REPORT_ARGUMENTS: [&str; 10] = [
    "--newline",
    "--progress",
    "--print",
    "before_dl:ABDM-S %(filesize,filesize_approx)s",
    "--print",
    "after_move:ABDM-F %(filepath)j",
    "--progress-template",
    "download:ABDM-P %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(info.format_id)j",
    "--progress-template",
    "postprocess:ABDM-PP %(progress.postprocessor)s %(progress.status)s",
];

/// The longest error text that is shown.
const MAX_MESSAGE: usize = 300;
/// From here on, a message is for people who use yt-dlp on a command line.
const FOR_EXPERTS: [&str; 5] = [" Use --", " (use --", " See  http", " Please DO NOT", "; please report this issue"];
/// What to tell the user instead, by words that are in the message.
const ADVICE: [(&str, &str); 3] = [
    ("not a bot", "The site distrusts this connection: try again later, or without a VPN."),
    ("--cookies", "This needs a sign-in, which this app cannot do."),
    ("please report this issue", "A newer yt-dlp may help (Settings → Video sites)."),
];

/// Follows a download line by line. Video and sound often come one after the other, as two
/// streams; this adds them up.
#[derive(Debug, Default)]
pub(super) struct Report {
    /// The size of everything, as far as yt-dlp knew before it began.
    announced: u64,
    /// Bytes of the streams that are complete.
    complete: u64,
    stream: Stream,
    file: Option<PathBuf>,
    error: Option<String>,
}

/// The stream that is being received.
#[derive(Debug, Default)]
struct Stream {
    format: String,
    received: u64,
    size: u64,
}

impl Report {
    /// Take in one line, and pass on what it says to `progress`.
    pub(super) fn line(&mut self, line: &str, progress: &Progress) {
        let Some((kind, rest)) = line.split_once(' ') else { return };
        let rest = rest.trim();
        match kind {
            "ABDM-S" => {
                self.announced = number(rest).unwrap_or(0);
                progress.update(|live| live.site_total = self.total());
            }
            "ABDM-P" => {
                self.received(rest);
                progress.update(|live| {
                    live.site_received = self.complete + self.stream.received;
                    live.site_total = self.total();
                    live.activity = Activity::Receiving;
                });
            }
            // Moving the finished file is over at once.
            "ABDM-PP" if !rest.starts_with("MoveFiles") => {
                let at_work = rest.ends_with("started") || rest.ends_with("processing");
                progress.set_activity(if at_work { Activity::Converting } else { Activity::Receiving });
            }
            "ABDM-F" => self.file = serde_json::from_str::<PathBuf>(rest).ok().or(self.file.take()),
            "ERROR:" if !rest.is_empty() => self.error = Some(rest.to_owned()),
            _ => {}
        }
    }

    /// `<received> <size> <estimated size> <format>`; what is not known is not a number.
    fn received(&mut self, rest: &str) {
        let words: Vec<&str> = rest.splitn(4, ' ').collect();
        let [received, size, estimate, format] = words[..] else { return };
        if format != self.stream.format {
            self.complete += self.stream.received.max(self.stream.size);
            self.stream = Stream { format: format.to_owned(), ..Stream::default() };
        }
        self.stream.size = number(size).or_else(|| number(estimate)).unwrap_or(self.stream.size);
        // Of a stream that is complete from an earlier run, only the size is reported.
        self.stream.received = number(received).unwrap_or(self.stream.size);
    }

    /// The size of everything, when it is known.
    fn total(&self) -> Option<u64> {
        Some(self.announced.max(self.complete + self.stream.size)).filter(|total| *total > 0)
    }

    /// The finished file, as yt-dlp names it.
    pub(super) fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// Why the download failed.
    pub(super) fn failure(&self) -> Error {
        failure(self.error.as_deref().unwrap_or_default())
    }
}

/// A size in bytes. yt-dlp writes `NA` for what it does not know, and fractions for estimates.
fn number(text: &str) -> Option<u64> {
    text.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as u64)
}

/// The error for what yt-dlp wrote before it gave up, readable for the user.
pub(super) fn failure(output: &str) -> Error {
    let last = output
        .lines()
        .rev()
        .map(|line| line.trim().trim_start_matches("ERROR: "))
        .find(|line| !line.is_empty() && !line.starts_with("WARNING") && !line.starts_with("Reading options from STDIN"))
        .unwrap_or("yt-dlp failed");
    if last.to_ascii_lowercase().contains("unsupported url") {
        return Error::Media("this page has no video or audio that can be downloaded".into());
    }
    // "[youtube] abc123: Video unavailable" becomes "Video unavailable".
    let message = match last.strip_prefix('[').and_then(|rest| rest.split_once("] ")) {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, message)| message),
        None => last,
    };
    Error::Media(for_users(message))
}

/// The part of a message that everyone understands, and some advice.
fn for_users(message: &str) -> String {
    let end = FOR_EXPERTS.iter().filter_map(|text| message.find(text)).min().unwrap_or(message.len());
    let text: String = message.get(..end).unwrap_or(message).chars().take(MAX_MESSAGE).collect();
    match ADVICE.iter().find(|(words, _)| message.contains(words)) {
        Some((_, advice)) => format!("{}. {advice}", text.trim_end_matches('.')),
        None => text,
    }
}

/// Read yt-dlp's description of a page (`-J`).
pub(super) fn page_info(json: &[u8]) -> Result<MediaInfo> {
    let page: Value = serde_json::from_slice(json).map_err(|e| Error::Media(format!("unexpected answer from yt-dlp: {e}")))?;
    let text = |key: &str| page.get(key).and_then(Value::as_str).map(str::to_owned);
    let mut info = MediaInfo {
        title: text("title").filter(|title| !title.trim().is_empty()).unwrap_or_else(|| "video".into()),
        duration: page.get("duration").and_then(Value::as_f64),
        uploader: text("uploader").or_else(|| text("channel")),
        site: text("extractor_key").or_else(|| text("extractor")).unwrap_or_default(),
        thumbnail: text("thumbnail").filter(|url| url.starts_with("https://")),
        ..MediaInfo::default()
    };
    let list = |key: &str| page.get(key).and_then(Value::as_array);
    if text("_type").as_deref() == Some("playlist") {
        info.playlist = true;
        let count = page.get("playlist_count").and_then(Value::as_u64);
        info.playlist_count = count.or_else(|| list("entries").map(|entries| entries.len() as u64));
        return Ok(info);
    }
    // A page with a single format describes it at the top.
    let formats = list("formats").filter(|formats| !formats.is_empty()).map_or(std::slice::from_ref(&page), Vec::as_slice);
    for offer in formats.iter().filter_map(Offer::read) {
        info.has_audio |= offer.has_audio;
        info.heights.extend(offer.height);
        info.combined_heights.extend(offer.height.filter(|_| offer.has_audio));
    }
    for heights in [&mut info.heights, &mut info.combined_heights] {
        heights.sort_unstable_by_key(|height| Reverse(*height));
        heights.dedup();
    }
    Ok(info)
}

/// One of the formats a page offers.
struct Offer {
    /// The height of the video, if there is one. If it is upright, its width: this is what
    /// "1080p" stands for, and what yt-dlp goes by.
    height: Option<u32>,
    has_audio: bool,
}

impl Offer {
    /// `None` for the preview pictures that some sites list as a format.
    fn read(format: &Value) -> Option<Self> {
        let is = |key: &str, value: &str| format.get(key).and_then(Value::as_str) == Some(value);
        if is("protocol", "mhtml") || is("ext", "mhtml") {
            return None;
        }
        let size = |key: &str| format.get(key).and_then(Value::as_u64).filter(|size| *size > 0 && !is("vcodec", "none"));
        let height = size("height").map(|height| size("width").map_or(height, |width| width.min(height)));
        Some(Self { height: height.map(|height| height as u32), has_audio: !is("acodec", "none") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(output: &str) -> String {
        failure(output).to_string()
    }

    #[test]
    fn progress_across_streams() {
        let progress = Progress::default();
        let mut report = Report::default();
        let mut after = |line: &str| {
            report.line(line, &progress);
            let live = progress.live();
            (live.site_received, live.site_total, live.activity)
        };
        assert_eq!(after("ABDM-S NA"), (0, None, Activity::Receiving), "not known");
        assert_eq!(after("ABDM-S 475961"), (0, Some(475_961), Activity::Receiving));
        assert_eq!(after("ABDM-P 1024 223779 NA \"395\""), (1024, Some(475_961), Activity::Receiving));
        assert_eq!(after("ABDM-P 223779 223779 NA \"395\""), (223_779, Some(475_961), Activity::Receiving));
        assert_eq!(after("ABDM-P 1000 252182 NA \"251\""), (224_779, Some(475_961), Activity::Receiving));
        assert_eq!(after("ABDM-P 2000 NA 262182.7 \"251\""), (225_779, Some(485_961), Activity::Receiving), "more than announced");
        assert_eq!(after("ABDM-PP Merger started").2, Activity::Converting);
        assert_eq!(after("ABDM-PP MoveFiles finished").2, Activity::Converting, "does not count");
        assert_eq!(after("ABDM-PP Merger finished").2, Activity::Receiving);
        for other in ["[download] some other line", "ABDM-P 5", "ABDM-P", "ABDM-F media.mkv", ""] {
            assert_eq!(after(other), (225_779, Some(485_961), Activity::Receiving), "{other}");
        }
        assert!(report.file().is_none());
        report.line("ABDM-F \"C:\\\\x\\\\media.mkv\"", &progress);
        assert_eq!(report.file(), Some(Path::new("C:\\x\\media.mkv")));
    }

    #[test]
    fn streams_from_an_earlier_run_count() {
        let progress = Progress::default();
        let mut report = Report::default();
        report.line("ABDM-S 475961", &progress);
        report.line("ABDM-P NA 223779 NA \"395\"", &progress);
        assert_eq!(progress.live().site_received, 223_779);
        report.line("ABDM-P 1000 252182 NA \"251\"", &progress);
        assert_eq!(progress.live().site_received, 224_779);
        assert_eq!(progress.live().site_total, Some(475_961));
    }

    #[test]
    fn errors_are_readable() {
        assert_eq!(message("WARNING: x\nERROR: [youtube] abc: Video unavailable"), "Video unavailable");
        assert_eq!(message("ERROR: [youtube] abc: Video unavailable\nWARNING: x\n\n"), "Video unavailable");
        assert!(message("ERROR: Unsupported URL: https://x").contains("no video"));
        assert_eq!(message("ERROR: something else"), "something else");
        assert_eq!(message(""), "yt-dlp failed");
        assert_eq!(message(&"é".repeat(1000)).chars().count(), MAX_MESSAGE);
        let mut report = Report::default();
        assert_eq!(report.failure().to_string(), "yt-dlp failed");
        report.line("ERROR: [x] 1: Private video. Use --cookies for the authentication", &Progress::default());
        assert_eq!(report.failure().to_string(), "Private video. This needs a sign-in, which this app cannot do.");
        report.line("ERROR: [vimeo] 1: Sign in first", &Progress::default());
        report.line("ERROR: ", &Progress::default());
        assert_eq!(report.failure().to_string(), "Sign in first");
    }

    #[test]
    fn errors_are_for_everyone() {
        for (error, says) in [
            (
                "Sign in to confirm you’re not a bot. Use --cookies-from-browser or --cookies for the authentication. See  https://x/",
                "Sign in to confirm you’re not a bot. The site distrusts this connection: try again later, or without a VPN.",
            ),
            (
                "Sign in to confirm your age. It may be inappropriate for some users. Use --cookies-from-browser or --cookies. See  https://x/",
                "Sign in to confirm your age. It may be inappropriate for some users. This needs a sign-in, which this app cannot do.",
            ),
            (
                "Unable to extract title; please report this issue on  https://x/ , filling out the template. Confirm it with  yt-dlp -U",
                "Unable to extract title. A newer yt-dlp may help (Settings → Video sites).",
            ),
            ("Requested format is not available. Use --list-formats for a list", "Requested format is not available."),
            ("Unable to download webpage: HTTP Error 404: Not Found", "HTTP Error 404: Not Found"),
        ] {
            assert_eq!(message(&format!("ERROR: [site] {}{error}", if error.starts_with("Unable to d") { "" } else { "1: " })), says);
        }
    }

    #[test]
    fn page_descriptions() {
        let video = br#"{"title":"T","duration":19,"extractor_key":"Youtube","thumbnail":"http://x/a.jpg","formats":[
            {"format_id":"sb0","ext":"mhtml","protocol":"mhtml","vcodec":"none","acodec":"none","height":180},
            {"format_id":"140","vcodec":"none","acodec":"mp4a.40.2"},
            {"format_id":"18","vcodec":"avc1","acodec":"mp4a","height":360},
            {"format_id":"137","vcodec":"avc1","acodec":"none","height":1080},
            {"format_id":"399","vcodec":"av01","acodec":"none","height":1080}]}"#;
        let info = page_info(video).unwrap();
        assert_eq!((info.title.as_str(), info.duration, info.site.as_str()), ("T", Some(19.0), "Youtube"));
        assert_eq!((info.heights, info.combined_heights), (vec![1080, 360], vec![360]));
        assert!(info.has_audio && !info.playlist);
        assert!(info.thumbnail.is_none(), "only over https");

        let single = page_info(br#"{"title":" ","height":480,"channel":"C"}"#).unwrap();
        assert_eq!((single.title.as_str(), single.uploader.as_deref()), ("video", Some("C")));
        assert_eq!((single.heights, single.has_audio), (vec![480], true), "nothing says that there is no sound");

        let upright = page_info(br#"{"title":"S","formats":[{"width":1080,"height":1920},{"width":480,"height":854}]}"#).unwrap();
        assert_eq!(upright.heights, [1080, 480], "the shorter side counts");

        let playlist = page_info(br#"{"_type":"playlist","title":"P","entries":[{},{}]}"#).unwrap();
        assert!(playlist.playlist);
        assert_eq!(playlist.playlist_count, Some(2));
        assert!(page_info(b"<html>").is_err());
    }
}
