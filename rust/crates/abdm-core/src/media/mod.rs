//! Video and audio from web pages (YouTube and about 1,800 other sites) through yt-dlp, with
//! FFmpeg to join separate video and audio streams.
//!
//! Neither program comes with the app. They are fetched from their official GitHub releases
//! when the user turns video downloads on:
//! * yt-dlp is used only if the release's `SHA2-256SUMS` carries a valid OpenPGP signature
//!   from yt-dlp's signing key (built into this app) and `yt-dlp.exe` matches its line there;
//! * FFmpeg (yt-dlp's own Windows builds) must match the release's SHA-256 list.
//!
//! The programs' hashes are recorded when they are installed and checked again before every
//! run. yt-dlp always runs with `--ignore-config --no-plugin-dirs`, so no configuration file
//! or plugin on the PC can add commands to it, the page's address is passed after `--`, and
//! the whole process tree (yt-dlp and the FFmpeg it starts) is ended when a download stops.

#[cfg(feature = "media")]
mod install;
#[cfg(feature = "media")]
mod openpgp;
#[cfg(feature = "media")]
mod output;
#[cfg(feature = "media")]
mod run;
#[cfg(feature = "media")]
mod tools;

#[cfg(feature = "media")]
pub use install::InstallProgress;
#[cfg(feature = "media")]
pub(crate) use run::MediaJob;
#[cfg(feature = "media")]
pub use tools::MediaTools;

use serde::{Deserialize, Serialize};

/// The formats to choose from when a video is added.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaFormat {
    /// The best video there is.
    #[default]
    #[serde(rename = "best")]
    Best,
    /// Video, at most 2160 lines high (4K).
    #[serde(rename = "2160p")]
    P2160,
    /// Video, at most 1440 lines high.
    #[serde(rename = "1440p")]
    P1440,
    /// Video, at most 1080 lines high (Full HD).
    #[serde(rename = "1080p")]
    P1080,
    /// Video, at most 720 lines high (HD).
    #[serde(rename = "720p")]
    P720,
    /// Video, at most 480 lines high.
    #[serde(rename = "480p")]
    P480,
    /// Video, at most 360 lines high.
    #[serde(rename = "360p")]
    P360,
    /// The best audio as it is published (usually `.m4a`), without converting it.
    #[serde(rename = "audio")]
    Audio,
    /// The best audio, converted to MP3 (needs FFmpeg).
    #[serde(rename = "mp3")]
    Mp3,
}

impl MediaFormat {
    /// The most lines the video may have; `None` = as many as there are, or no video at all.
    pub fn height(self) -> Option<u32> {
        match self {
            Self::P2160 => Some(2160),
            Self::P1440 => Some(1440),
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
            Self::P480 => Some(480),
            Self::P360 => Some(360),
            Self::Best | Self::Audio | Self::Mp3 => None,
        }
    }

    /// Whether there is only sound.
    pub fn is_audio(self) -> bool {
        matches!(self, Self::Audio | Self::Mp3)
    }

    /// The extension the file will most likely get (the real one is known when it is done).
    pub fn likely_extension(self) -> &'static str {
        match self {
            Self::Audio => "m4a",
            Self::Mp3 => "mp3",
            _ => "mp4",
        }
    }
}

/// What is saved with a download from a video site.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaItem {
    /// The chosen format.
    pub format: MediaFormat,
    /// The title of the page, which becomes the file's name. Empty until somebody has looked at it.
    pub title: String,
    /// Bytes received, while it is not running.
    pub downloaded: u64,
    /// The size that is expected.
    pub total: Option<u64>,
}

/// What a page offers.
#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    /// The title of the video or playlist.
    pub title: String,
    /// How long it is, in seconds.
    pub duration: Option<f64>,
    /// Who published it.
    pub uploader: Option<String>,
    /// The site, as yt-dlp names it ("Youtube", "Vimeo"...).
    pub site: String,
    /// The address of a preview picture.
    pub thumbnail: Option<String>,
    /// The heights the video comes in, the largest first.
    pub heights: Vec<u32>,
    /// The heights it comes in as one stream with sound (all that works without FFmpeg).
    pub combined_heights: Vec<u32>,
    /// Whether there is sound.
    pub has_audio: bool,
    /// The link leads to a playlist or channel, not to a single video.
    pub playlist: bool,
    /// How many videos the playlist has.
    pub playlist_count: Option<u64>,
}

/// Which helper programs are installed.
#[derive(Debug, Clone, Default)]
pub struct ToolsStatus {
    /// The version of yt-dlp, if it is installed.
    pub ytdlp: Option<String>,
    /// The build of FFmpeg, if it is installed.
    pub ffmpeg: Option<String>,
}

impl ToolsStatus {
    /// Whether everything is there.
    pub fn ready(&self) -> bool {
        self.ytdlp.is_some() && self.ffmpeg.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_saved_under_stable_names() {
        for (format, name, height) in [
            (MediaFormat::Best, "best", None),
            (MediaFormat::P2160, "2160p", Some(2160)),
            (MediaFormat::P1440, "1440p", Some(1440)),
            (MediaFormat::P1080, "1080p", Some(1080)),
            (MediaFormat::P720, "720p", Some(720)),
            (MediaFormat::P480, "480p", Some(480)),
            (MediaFormat::P360, "360p", Some(360)),
            (MediaFormat::Audio, "audio", None),
            (MediaFormat::Mp3, "mp3", None),
        ] {
            assert_eq!(serde_json::to_string(&format).unwrap(), format!("{name:?}"));
            assert_eq!(serde_json::from_str::<MediaFormat>(&format!("{name:?}")).unwrap(), format);
            assert_eq!(format.height(), height);
        }
        let item: MediaItem = serde_json::from_str(r#"{"format":"720p","title":"T","downloaded":5,"total":null}"#).unwrap();
        assert_eq!(item, MediaItem { format: MediaFormat::P720, title: "T".into(), downloaded: 5, total: None });
    }
}
