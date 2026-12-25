//! Links that wait for the user to say what should become of them.

use abdm_core::{DownloadItem, DownloadKind, NewDownload};
use abdm_integration::{DownloadSource, SourceKind};
use std::collections::BTreeMap;
use url::Url;

/// A link from the browser, from an `abdm://` link or from the clipboard, or one that is to be
/// downloaded again.
#[derive(Clone, Default)]
pub(crate) struct Incoming {
    pub(crate) link: String,
    /// The headers the browser would send, with its cookies.
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) download_page: Option<String>,
    pub(crate) suggested_name: Option<String>,
    /// `None` = find out.
    pub(crate) kind: Option<DownloadKind>,
}

impl Incoming {
    /// A link without anything else.
    pub(crate) fn link(link: impl Into<String>) -> Self {
        Self { link: link.into(), ..Self::default() }
    }

    /// The same download once more.
    pub(crate) fn again(item: DownloadItem) -> Self {
        Self {
            link: item.link,
            headers: item.headers,
            download_page: item.download_page,
            suggested_name: Some(item.name),
            kind: Some(item.kind).filter(|kind| *kind != DownloadKind::Media),
        }
    }

    /// A link that came through the extension's API. `None` if it is one this app cannot
    /// download.
    pub(crate) fn from_source(source: DownloadSource) -> Option<Self> {
        let kind = match source.kind {
            SourceKind::Http => DownloadKind::Http,
            SourceKind::Hls => DownloadKind::Hls,
            SourceKind::Unsupported => return None,
        };
        is_web_link(&source.link).then(|| Self {
            link: source.link.trim().to_owned(),
            headers: source.headers,
            download_page: source.download_page,
            // The title of a page can have a slash in it. It is not a path.
            suggested_name: source.suggested_name.map(|name| name.replace(['/', '\\'], "_")),
            kind: Some(kind),
        })
    }

    /// The download this becomes when nobody chooses anything.
    pub(crate) fn into_download(self) -> NewDownload {
        NewDownload {
            link: self.link,
            headers: self.headers,
            download_page: self.download_page,
            name: self.suggested_name,
            kind: self.kind,
            ..NewDownload::default()
        }
    }
}

/// Whether `link` is a web address. Everything else (magnet links, files on this PC) cannot be
/// downloaded.
pub(crate) fn is_web_link(link: &str) -> bool {
    Url::parse(link.trim()).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The extension names a video after the title of its page.
    #[test]
    fn a_slash_in_a_title_does_not_cut_off_the_name() {
        let json = r#"[{"type":"hls","link":"https://example.com/v.m3u8","suggestedName":"AC/DC - Live-1920p.ts"}]"#;
        let source = abdm_integration::parse_add_request(json).unwrap().items.remove(0);
        assert_eq!(Incoming::from_source(source).unwrap().suggested_name.as_deref(), Some("AC_DC - Live-1920p.ts"));
    }

    #[test]
    fn only_web_addresses_are_downloads() {
        for link in ["https://example.com/a.zip", " http://example.com/a.zip "] {
            assert!(is_web_link(link), "{link}");
        }
        for link in ["magnet:?xt=urn:btih:0123456789abcdef", "file:///C:/Windows/notepad.exe", "example.com/a.zip", ""] {
            assert!(!is_web_link(link), "{link}");
        }
    }
}
