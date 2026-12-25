//! Offers to download a link that the user copies in another program: one to a file of a known
//! kind, or to a page of a video site.
//!
//! The copied text is neither kept nor sent anywhere, and nothing is downloaded before the user
//! says so. What another program marks as private (as password managers do) is not even read.

mod windows;

use crate::app::app;
use crate::ui;
use abdm_core::{Settings, filename};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use url::Url;

/// A longer text is not a link.
const MAX_LINK: usize = 4096;
/// Of a list of links, this much is read: thousands of them.
const MAX_LIST: usize = 512 * 1024;
/// Some programs put their text on the clipboard in several steps.
const SETTLE: Duration = Duration::from_millis(120);

/// Sites whose pages are offered as videos. There are many more that work, by pasting the link
/// into the app.
const VIDEO_SITES: [&str; 14] = [
    "youtube.com",
    "youtu.be",
    "vimeo.com",
    "dailymotion.com",
    "twitch.tv",
    "x.com",
    "twitter.com",
    "tiktok.com",
    "instagram.com",
    "facebook.com",
    "reddit.com",
    "soundcloud.com",
    "bilibili.com",
    "streamable.com",
];
/// Pages of these sites that are not videos.
const LISTS: [&str; 5] = ["/", "/feed", "/results", "/explore", "/home"];

/// A copied link that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) link: String,
    /// The site it is from.
    pub(crate) host: String,
    pub(crate) what: Offered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Offered {
    File { name: String },
    Video,
}

#[derive(Default)]
pub(crate) struct Clipboard {
    /// The last link that was offered, or that the app itself copied. It is not offered again.
    last: Mutex<String>,
}

impl Clipboard {
    /// Watch the clipboard from now on, on a thread of its own.
    pub(crate) fn watch() {
        let watch = || {
            if let Err(e) = windows::on_change(|| app().clipboard.changed()) {
                tracing::warn!("copied links are not offered: {e}");
            }
        };
        if let Err(e) = std::thread::Builder::new().name("clipboard".into()).spawn(watch) {
            tracing::warn!("copied links are not offered: {e}");
        }
    }

    fn changed(&self) {
        let settings = app().manager.settings();
        // What is copied in the app itself is not news.
        if !settings.app.clipboard_watch || windows::is_app_in_front() {
            return;
        }
        std::thread::sleep(SETTLE);
        let Some(offer) = windows::copied_text(MAX_LINK).and_then(|text| offer(&text, &settings)) else { return };
        if self.is_new(&offer.link) {
            ui::offer(offer);
        }
    }

    /// Remember a link. Whether it was another one before.
    fn is_new(&self, link: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let is_new = *last != link;
        link.clone_into(&mut last);
        is_new
    }

    /// Put text on the clipboard.
    pub(crate) fn copy(&self, text: &str) {
        self.is_new(text.trim());
        if let Err(e) = windows::set_text(text) {
            tracing::warn!("could not copy: {e}");
        }
    }

    /// The text on the clipboard, for the user who asked to look for links in it. The end of a
    /// very long one is missing.
    pub(crate) fn text() -> Option<String> {
        let mut text = windows::text(MAX_LIST)?;
        if text.len() >= MAX_LIST {
            // The last link may be incomplete.
            text.truncate(text.rfind(char::is_whitespace).unwrap_or(0));
        }
        Some(text)
    }
}

/// What can be offered for a copied text.
fn offer(text: &str, settings: &Settings) -> Option<Offer> {
    let link = text.trim();
    if link.contains(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(link).ok().filter(|url| matches!(url.scheme(), "http" | "https"))?;
    let host = url.host_str()?;
    let host = host.trim_start_matches("www.").trim_start_matches("m.").to_owned();
    // As it would be saved: a link can have characters that make a program look like a document.
    let name = filename::from_url(link).map(|name| filename::sanitize_file_name(&name));
    let what = match name.filter(|name| is_known_file(name, settings)) {
        Some(name) => Offered::File { name },
        None if is_video_page(&host, url.path()) => Offered::Video,
        None => return None,
    };
    Some(Offer { link: link.to_owned(), host, what })
}

fn is_known_file(name: &str, settings: &Settings) -> bool {
    let is_stream = name.rsplit_once('.').is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("m3u8"));
    is_stream || settings.category_of(name).is_some()
}

/// Whether a link leads to a video on a page of a known site.
pub(crate) fn is_video_link(link: &str) -> bool {
    Url::parse(link).is_ok_and(|url| url.host_str().is_some_and(|host| is_video_page(host, url.path())))
}

fn is_video_page(host: &str, path: &str) -> bool {
    let is_site = |site: &&str| host.strip_suffix(*site).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    VIDEO_SITES.iter().any(is_site) && !LISTS.contains(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_files_and_videos_are_offered() {
        let settings = Settings::default();
        let offer = |text: &str| offer(text, &settings).unwrap();
        let file = offer("https://www.example.com/files/setup.exe");
        assert_eq!((file.what, file.host.as_str()), (Offered::File { name: "setup.exe".into() }, "example.com"));
        assert_eq!(offer("  https://example.com/a.ZIP?x=1  ").what, Offered::File { name: "a.ZIP".into() });
        assert_eq!(offer("https://example.com/live.m3u8").what, Offered::File { name: "live.m3u8".into() });
        let disguised = offer("https://example.com/Invoice%20%E2%80%AEfdp.exe");
        assert_eq!(disguised.what, Offered::File { name: "Invoice _fdp.exe".into() }, "it does not look like \"Invoice exe.pdf\"");
        for page in ["https://www.youtube.com/watch?v=abc", "https://youtu.be/abc", "https://clips.twitch.tv/abc"] {
            assert_eq!(offer(page).what, Offered::Video, "{page}");
        }
    }

    #[test]
    fn nothing_else_is_offered() {
        for text in [
            "https://example.com/page.html",
            "hello world",
            "",
            "ftp://example.com/a.zip",
            "see https://example.com/a.zip",
            "https://www.youtube.com/",
            "https://notyoutube.com/watch?v=1",
            "file:///C:/a.zip",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=My%20Show",
            "https://example.com/x.torrent",
        ] {
            assert_eq!(offer(text, &Settings::default()), None, "{text}");
        }
    }

    #[test]
    fn a_link_is_offered_once() {
        let clipboard = Clipboard::default();
        assert!(clipboard.is_new("a") && !clipboard.is_new("a"));
        assert!(clipboard.is_new("b") && clipboard.is_new("a"));
    }
}
