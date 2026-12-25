//! Video streams (HLS, "HTTP Live Streaming"): videos that come as a playlist of segments.
//!
//! * A master playlist lists several qualities. The best one with sound is taken, or the one
//!   the user picked. If its sound comes separately, that is downloaded too and saved next to
//!   the video.
//! * A media playlist lists the segments of one quality: MPEG-TS or fragmented MP4, as whole
//!   files or byte ranges, plain or encrypted with AES-128. DRM and live streams (playlists
//!   without an end) are refused with a clear message.
//! * The segments are downloaded side by side and kept as one file each, so a stream that was
//!   paused goes on with the segments that are missing. At the end they are joined in order.
//!
//! Playlists come from anyone's server and are not trusted: their size and every count in
//! them is limited, every address must lead to a web server, keys must be exactly 16 bytes,
//! and cookies and passwords only go to the server the link leads to.

mod crypt;
mod download;
mod plan;
mod playlist;
#[cfg(test)]
mod test_server;
mod work;

pub(crate) use download::HlsJob;
pub(crate) use plan::{inspect, plan};

use crate::Error;
use playlist::MediaPlaylist;
use url::Url;

/// What there is to know about a stream before it is downloaded.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsInfo {
    /// The qualities on offer, best first; empty if there is only one.
    pub variants: Vec<VariantInfo>,
    /// Its length in seconds; `None` if it has no end (a live stream).
    pub duration_secs: Option<f64>,
    /// The extension its file will get: `ts` or `mp4`, or `aac` or `mp3` if it is only sound.
    pub container: &'static str,
    /// Its segments are encrypted (which is no obstacle: the playlist says where the key is).
    pub encrypted: bool,
    /// The sound of the best quality is not in the video. It becomes a second file.
    pub separate_sound: bool,
}

/// One quality of a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantInfo {
    /// The address of its playlist, which [`NewDownload::hls_variant`] takes. Behind a `#` it
    /// says which quality it is, because many sites change the address every time.
    ///
    /// [`NewDownload::hls_variant`]: crate::NewDownload::hls_variant
    pub uri: String,
    /// Its name for the user, like "1080p (5000 kbps)".
    pub label: String,
}

/// A media playlist that becomes one file.
#[derive(Debug)]
pub(crate) struct Track {
    /// Goes at the end of the file's name, like " (audio)"; empty for the video.
    pub(crate) suffix: &'static str,
    url: Url,
    playlist: MediaPlaylist,
}

impl Track {
    /// Where its playlist came from, after all redirects.
    pub(crate) fn url(&self) -> &Url {
        &self.url
    }

    /// The extension of its file: `ts`, `mp4`, `aac` or `mp3`.
    pub(crate) fn container(&self) -> &'static str {
        self.playlist.container()
    }
}

/// Whether a link leads to a playlist, by its path.
pub(crate) fn looks_like_hls(link: &str) -> bool {
    Url::parse(link).is_ok_and(|url| matches!(extension(&url).as_deref(), Some("m3u8" | "m3u")))
}

/// The lower-case extension of the file an address leads to.
fn extension(url: &Url) -> Option<String> {
    url.path().rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase())
}

/// A failure, with its text for the user.
fn error(message: impl Into<String>) -> Error {
    Error::Hls(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlists_are_recognised_by_their_path() {
        for link in ["https://x.com/a/master.m3u8", "https://x.com/LIVE.M3U8?token=a.mp4", "http://x.com/list.m3u#t=1"] {
            assert!(looks_like_hls(link), "{link}");
        }
        for link in ["https://x.com/a.mp4?next=b.m3u8", "https://x.com/m3u8", "https://x.com/a.m3u8/video", "a.m3u8", ""] {
            assert!(!looks_like_hls(link), "{link}");
        }
    }
}
