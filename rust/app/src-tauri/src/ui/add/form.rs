//! From what the user has entered to the download that is asked for.

use super::lookup::{self, Found};
use super::quality::Source;
use crate::clipboard;
use crate::incoming::{Incoming, is_web_link};
use crate::ui::text;
use abdm_core::media::MediaFormat;
use abdm_core::{DownloadKind, MAX_CONNECTIONS, NewDownload};

/// A request for a link. What its source has told about it, like the cookies of the browser, is
/// only for the address it came with.
pub(super) fn request_for(link: &str, source: &Incoming) -> Result<NewDownload, String> {
    if !is_web_link(link) {
        return Err("Enter an http:// or https:// link.".into());
    }
    let is_untouched = link == source.link;
    Ok(if is_untouched { source.clone().into_download() } else { NewDownload { link: link.to_owned(), ..NewDownload::default() } })
}

/// Add what was found out about the link, and the quality that was chosen.
pub(super) fn with_findings(request: NewDownload, found: &Found, quality: Option<&Source>) -> NewDownload {
    match found {
        Found::Video(video) => NewDownload {
            kind: Some(DownloadKind::Media),
            media_format: Some(if let Some(Source::Site(format)) = quality { *format } else { MediaFormat::Best }),
            media_title: Some(lookup::title_of(video)),
            ..request
        },
        Found::File(info) if info.hls.is_some() => NewDownload {
            kind: Some(DownloadKind::Hls),
            hls_variant: if let Some(Source::Stream(variant)) = quality { variant.clone() } else { None },
            ..request
        },
        Found::File(info) => NewDownload { kind: Some(DownloadKind::Http), content_length: info.content_length, ..request },
    }
}

/// One of many links is not looked at before it is added. So a page of a known video site is taken
/// for a video: as it is, only the web page would be saved. The engine asks for its title later.
pub(super) fn video_if_known(request: NewDownload, can_read_videos: bool) -> NewDownload {
    let is_page = request.kind != Some(DownloadKind::Hls) && !lookup::is_file(&request.link);
    if can_read_videos && is_page && clipboard::is_video_link(&request.link) {
        NewDownload { kind: Some(DownloadKind::Media), media_format: Some(MediaFormat::Best), ..request }
    } else {
        request
    }
}

/// The options of a download, as they are typed.
#[derive(Debug, Default)]
pub(super) struct Options {
    pub(super) connections: String,
    /// In KB/s; `None` = no limit.
    pub(super) limit: Option<String>,
    pub(super) user: String,
    pub(super) password: String,
    pub(super) checksum: String,
    /// `None` = there is nothing to extract.
    pub(super) extract: Option<bool>,
}

impl Options {
    /// Add them to a request. The error tells the user what to correct.
    pub(super) fn add_to(self, request: NewDownload) -> Result<NewDownload, String> {
        let not_empty = |text: String| Some(text).filter(|text| !text.is_empty());
        Ok(NewDownload {
            connections: connections(&self.connections)?,
            speed_limit: self.limit.as_deref().map_or(Ok(0), speed_limit)?,
            username: not_empty(self.user),
            password: not_empty(self.password),
            checksum: checksum(&self.checksum)?,
            extract: self.extract,
            ..request
        })
    }
}

fn connections(text: &str) -> Result<Option<u32>, String> {
    match text.trim() {
        "" => Ok(None),
        text => match text.parse() {
            Ok(count @ 1..=MAX_CONNECTIONS) => Ok(Some(count)),
            _ => Err(format!("Connections: enter a number from 1 to {MAX_CONNECTIONS}, or leave it empty.")),
        },
    }
}

/// In bytes per second.
fn speed_limit(text: &str) -> Result<u64, String> {
    match text::parse_number(text) {
        Some(kilobytes) if kilobytes > 0 => Ok(kilobytes.saturating_mul(1024)),
        _ => Err("Speed limit: enter the speed in KB/s, for example 500.".into()),
    }
}

/// A checksum in the form the engine reads. Its kind can be left out, because its length tells it.
fn checksum(text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    match text.len() {
        0 => Ok(None),
        _ if text.contains(':') => Ok(Some(text.to_owned())),
        64 => Ok(Some(format!("sha256:{text}"))),
        128 => Ok(Some(format!("sha512:{text}"))),
        _ => Err("Checksum: enter the SHA-256 (64 characters) or the SHA-512 (128 characters) of the file.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abdm_core::ProbeInfo;
    use abdm_core::hls::HlsInfo;
    use abdm_core::media::MediaInfo;

    const LINK: &str = "https://example.com/a.zip";

    fn from_browser() -> Incoming {
        Incoming {
            headers: [("Cookie".to_owned(), "sid=1".to_owned())].into(),
            download_page: Some("https://example.com/".into()),
            kind: Some(DownloadKind::Http),
            ..Incoming::link(LINK)
        }
    }

    fn file(hls: Option<HlsInfo>) -> Found {
        Found::File(ProbeInfo {
            final_url: LINK.into(),
            suggested_name: "a.zip".into(),
            content_length: Some(5),
            resume_support: true,
            etag: None,
            last_modified: None,
            content_type: None,
            hls,
        })
    }

    #[test]
    fn cookies_stay_with_the_address_they_came_with() {
        let same = request_for(LINK, &from_browser()).unwrap();
        assert_eq!((same.headers.len(), same.download_page.is_some()), (1, true));
        let other = request_for("https://example.org/a.zip", &from_browser()).unwrap();
        assert_eq!((other.link.as_str(), other.headers.len(), other.download_page), ("https://example.org/a.zip", 0, None));
        assert_eq!(other.kind, None);
        assert!(request_for("example.com/a.zip", &from_browser()).is_err());
    }

    #[test]
    fn findings_decide_how_it_is_fetched() {
        let request = || request_for(LINK, &from_browser()).unwrap();
        let plain = with_findings(request(), &file(None), None);
        assert_eq!((plain.kind, plain.content_length), (Some(DownloadKind::Http), Some(5)));

        let stream = HlsInfo { variants: Vec::new(), duration_secs: None, container: "ts", encrypted: false, separate_sound: false };
        let variant = Source::Stream(Some("https://example.com/720.m3u8".into()));
        let chosen = with_findings(request(), &file(Some(stream.clone())), Some(&variant));
        assert_eq!((chosen.kind, chosen.hls_variant.as_deref()), (Some(DownloadKind::Hls), Some("https://example.com/720.m3u8")));
        assert_eq!(chosen.content_length, None, "the playlist is not the video");
        assert_eq!(with_findings(request(), &file(Some(stream)), None).hls_variant, None);

        let video = Found::Video(MediaInfo { title: "AC/DC".into(), ..MediaInfo::default() });
        let chosen = with_findings(request(), &video, Some(&Source::Site(MediaFormat::P720)));
        assert_eq!((chosen.kind, chosen.media_format), (Some(DownloadKind::Media), Some(MediaFormat::P720)));
        assert_eq!(chosen.media_title.as_deref(), Some("AC_DC"));
        assert_eq!(with_findings(request(), &video, None).media_format, Some(MediaFormat::Best));
    }

    #[test]
    fn a_page_of_a_video_site_is_a_video() {
        let request = |link: &str| NewDownload { link: link.into(), ..NewDownload::default() };
        let page = "https://www.youtube.com/watch?v=abc";
        assert_eq!(video_if_known(request(page), true).kind, Some(DownloadKind::Media));
        assert_eq!(video_if_known(request(page), false).kind, None, "nothing can read it");
        for other in [LINK, "https://video.twitch.tv/1/index.m3u8", "https://video.x.com/film.mp4"] {
            assert_eq!(video_if_known(request(other), true).kind, None, "{other}");
        }
    }

    #[test]
    fn options_are_checked() {
        let add = |options: Options| options.add_to(NewDownload::default());
        let nothing = add(Options::default()).unwrap();
        assert_eq!((nothing.connections, nothing.speed_limit, nothing.username, nothing.checksum), (None, 0, None, None));

        let options = Options {
            connections: " 4 ".into(),
            limit: Some("500".into()),
            user: "me".into(),
            password: " secret ".into(),
            extract: Some(false),
            ..Options::default()
        };
        let all = add(options).unwrap();
        assert_eq!((all.connections, all.speed_limit, all.extract), (Some(4), 512_000, Some(false)));
        assert_eq!((all.username.as_deref(), all.password.as_deref()), (Some("me"), Some(" secret ")));

        for text in ["0", "33", "-1", "many"] {
            assert!(add(Options { connections: text.into(), ..Options::default() }).is_err(), "{text}");
        }
        for text in ["", "0", "fast"] {
            assert!(add(Options { limit: Some(text.into()), ..Options::default() }).is_err(), "{text}");
        }
    }

    #[test]
    fn the_kind_of_a_checksum_is_known_by_its_length() {
        let (short, long) = ("a".repeat(64), "b".repeat(128));
        assert_eq!(checksum(&format!(" {short} ")), Ok(Some(format!("sha256:{short}"))));
        assert_eq!(checksum(&long), Ok(Some(format!("sha512:{long}"))));
        assert_eq!(checksum("sha256:abc"), Ok(Some("sha256:abc".into())), "the engine checks it");
        assert_eq!(checksum(""), Ok(None));
        assert!(checksum("abc").is_err());
    }
}
