//! Finding out what a link leads to: a file, a stream, or a web page with a video.

use super::quality::{self, Quality};
use super::words;
use crate::app::app;
use crate::ui::generated::ResumeSupport;
use crate::ui::{background, text};
use abdm_core::media::{MediaFormat, MediaInfo};
use abdm_core::{NewDownload, ProbeInfo, filename};

/// Links that end like this lead to files or streams, not to pages with a video.
const FILES: [&str; 11] = ["zip", "exe", "msi", "iso", "7z", "rar", "pdf", "mp4", "mkv", "mp3", "m3u8"];
/// The browser puts one of these behind the title of a stream.
const STREAMS: [&str; 6] = ["m3u8", "m3u", "ts", "mp4", "mkv", "webm"];

/// What a link leads to.
#[derive(Debug)]
pub(super) enum Found {
    /// A file, or a stream that becomes one.
    File(ProbeInfo),
    /// A video on a web page.
    Video(MediaInfo),
}

/// Why it is not known what a link leads to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// It may be a video. The programs that can tell are not there yet.
    NeedsTools(String),
    Other(String),
}

/// What there is to show about something that was found.
#[derive(Debug, PartialEq)]
pub(super) struct Summary {
    pub(super) name: String,
    pub(super) size: String,
    pub(super) resume: ResumeSupport,
    pub(super) note: String,
    pub(super) qualities: Vec<Quality>,
}

/// Ask the server, and yt-dlp if it is a web page.
pub(super) async fn look_up(request: NewDownload) -> Result<Found, Failure> {
    let manager = &app().manager;
    let link = request.link.clone();
    let why_not = match background(async move { manager.probe(&request).await }).await {
        Ok(info) if !is_web_page(&info) => return Ok(Found::File(info)),
        Ok(_) => "This link is a web page, not a file.".to_owned(),
        // Some video sites refuse plain requests. yt-dlp may still read them.
        Err(e) if is_file(&link) || !manager.media_tools_status().ready() => {
            return Err(Failure::Other(format!("Could not check the link: {e}")));
        }
        Err(e) => format!("Could not check the link: {e}."),
    };
    if !manager.media_tools_status().ready() {
        return Err(Failure::NeedsTools(format!("{why_not} To save videos from pages like this:")));
    }
    match background(async move { manager.probe_media(&link).await }).await {
        Ok(video) => Ok(Found::Video(video)),
        Err(e) => Err(Failure::Other(format!("{why_not} No video was found on it: {e}"))),
    }
}

fn is_web_page(info: &ProbeInfo) -> bool {
    info.hls.is_none() && info.content_type.as_deref().is_some_and(|content| content.to_ascii_lowercase().contains("text/html"))
}

/// Whether the link itself says that it is a file.
pub(super) fn is_file(link: &str) -> bool {
    let name = filename::from_url(link).unwrap_or_default();
    name.rsplit_once('.').is_some_and(|(_, extension)| FILES.iter().any(|known| known.eq_ignore_ascii_case(extension)))
}

impl Found {
    pub(super) fn summary(&self) -> Summary {
        match self {
            Self::File(info) => summary_of_file(info),
            Self::Video(video) => summary_of_video(video),
        }
    }

    /// Whether it is a file as it is on the server, with a checksum.
    pub(super) fn is_plain_file(&self) -> bool {
        matches!(self, Self::File(info) if info.hls.is_none())
    }
}

fn summary_of_file(info: &ProbeInfo) -> Summary {
    let name = info.suggested_name.clone();
    let unknown = || "unknown".to_owned();
    let Some(stream) = &info.hls else {
        let resume = if info.resume_support { ResumeSupport::Yes } else { ResumeSupport::No };
        return Summary {
            name,
            size: info.content_length.map_or_else(unknown, text::size),
            resume,
            note: String::new(),
            qualities: Vec::new(),
        };
    };
    let encryption = if stream.encrypted { ", AES-128 encrypted" } else { "" };
    let sound = if stream.separate_sound { ", its sound becomes a second file" } else { "" };
    Summary {
        name,
        size: stream.duration_secs.map_or_else(unknown, text::duration),
        // Streams go on piece by piece.
        resume: ResumeSupport::Yes,
        note: format!("Video stream (HLS), {}{encryption}{sound}", stream.container.to_uppercase()),
        qualities: quality::of_stream(stream),
    }
}

/// The name for a stream on a page with this title. `None` if it is no stream.
pub(super) fn name_of_stream(found: &Found, title: &str) -> Option<String> {
    let Found::File(ProbeInfo { hls: Some(stream), .. }) = found else { return None };
    let title = title.trim();
    let stem = match title.rsplit_once('.') {
        Some((stem, extension)) if STREAMS.iter().any(|known| known.eq_ignore_ascii_case(extension)) => stem,
        _ => title,
    };
    let name = format!("{}.{}", stem.replace(['/', '\\'], "_"), stream.container);
    (!stem.is_empty()).then(|| filename::sanitize_file_name(&name))
}

/// The name the file of a video will have, as far as that is known before it is there.
pub(super) fn name_of_video(video: &MediaInfo, format: MediaFormat) -> String {
    format!("{}.{}", filename::sanitize_file_name(&title_of(video)), format.likely_extension())
}

/// The title of a video as a name. A slash in it does not lead into a folder.
pub(super) fn title_of(video: &MediaInfo) -> String {
    video.title.replace(['/', '\\'], "_")
}

fn summary_of_video(video: &MediaInfo) -> Summary {
    let size = match (quality::highest(video), video.duration) {
        (Some(height), _) => format!("{height}p"),
        (None, Some(duration)) => text::duration(duration),
        (None, None) => "video".into(),
    };
    Summary {
        name: name_of_video(video, MediaFormat::Best),
        size,
        resume: ResumeSupport::Unknown,
        note: words::about_video(video),
        qualities: quality::of_video(video),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abdm_core::hls::HlsInfo;

    fn file() -> ProbeInfo {
        ProbeInfo {
            final_url: "https://example.com/setup.exe".into(),
            suggested_name: "setup.exe".into(),
            content_length: Some(372_070),
            resume_support: true,
            etag: None,
            last_modified: None,
            content_type: Some("application/octet-stream".into()),
            hls: None,
        }
    }

    #[test]
    fn web_pages_are_told_from_files() {
        let served_as = |content: &str| ProbeInfo { content_type: Some(content.into()), ..file() };
        assert!(is_web_page(&served_as("Text/HTML; charset=utf-8")));
        assert!(!is_web_page(&served_as("application/zip")) && !is_web_page(&ProbeInfo { content_type: None, ..file() }));
        for link in ["https://example.com/a.ZIP?x=1", "https://example.com/film.mp4"] {
            assert!(is_file(link), "{link}");
        }
        for link in ["https://example.com/watch?v=a.zip", "https://example.com/page.html", "https://example.com"] {
            assert!(!is_file(link), "{link}");
        }
    }

    #[test]
    fn files_are_summed_up() {
        let summary = Found::File(file()).summary();
        let expected = Summary {
            name: "setup.exe".into(),
            size: "363.35 KB".into(),
            resume: ResumeSupport::Yes,
            note: String::new(),
            qualities: Vec::new(),
        };
        assert_eq!(summary, expected);
        let little_known = Found::File(ProbeInfo { content_length: None, resume_support: false, ..file() });
        assert_eq!((little_known.summary().size.as_str(), little_known.summary().resume), ("unknown", ResumeSupport::No));
    }

    #[test]
    fn streams_are_summed_up() {
        let stream = HlsInfo { variants: Vec::new(), duration_secs: Some(65.0), container: "ts", encrypted: true, separate_sound: true };
        let found = Found::File(ProbeInfo { hls: Some(stream), resume_support: false, ..file() });
        assert!(!found.is_plain_file() && Found::File(file()).is_plain_file());
        let summary = found.summary();
        assert_eq!((summary.size.as_str(), summary.resume), ("1:05", ResumeSupport::Yes));
        assert_eq!(summary.note, "Video stream (HLS), TS, AES-128 encrypted, its sound becomes a second file");
        let name = |title: &str| name_of_stream(&found, title);
        assert_eq!(name("Dr. Strange 1/2").as_deref(), Some("Dr. Strange 1_2.ts"));
        assert_eq!(name(" News-1080p.M3U8 ").as_deref(), Some("News-1080p.ts"));
        assert_eq!((name(""), name_of_stream(&Found::File(file()), "News")), (None, None));
    }

    #[test]
    fn videos_are_summed_up() {
        let mut video = MediaInfo { title: "A talk: part 1/2".into(), heights: vec![1080], duration: Some(65.0), ..MediaInfo::default() };
        let size = |video: &MediaInfo| Found::Video(video.clone()).summary().size;
        assert_eq!(size(&video), "1080p");
        let summary = Found::Video(video.clone()).summary();
        assert_eq!((summary.name.as_str(), summary.resume), ("A talk_ part 1_2.mp4", ResumeSupport::Unknown));
        assert_eq!(name_of_video(&video, MediaFormat::Mp3), "A talk_ part 1_2.mp3");
        video.heights.clear();
        assert_eq!(size(&video), "1:05");
        video.duration = None;
        assert_eq!(size(&video), "video");
    }
}
