//! Video and audio from web pages (YouTube and about 1,800 other sites) through yt-dlp, with
//! FFmpeg to join separate video and audio streams.
//!
//! Neither program is bundled. They are fetched from their official GitHub releases when the
//! user turns video downloads on:
//! * yt-dlp is used only if the release's `SHA2-256SUMS` carries a valid OpenPGP signature
//!   from yt-dlp's signing key (built into this app, fingerprint below) and `yt-dlp.exe`
//!   matches its line there;
//! * FFmpeg (yt-dlp's own Windows builds) must match the release's SHA-256 list.
//!
//! The programs' hashes are recorded at install time and checked again before every run.
//! yt-dlp always runs with `--ignore-config --no-plugin-dirs`, so no configuration file or
//! plugin on the PC can add commands to it, the page address is passed after `--`, and the
//! whole process tree (yt-dlp and the FFmpeg it starts) is ended when a download stops.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Quality presets offered in the New download dialog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaFormat {
    #[default]
    #[serde(rename = "best")]
    Best,
    #[serde(rename = "2160p")]
    P2160,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "480p")]
    P480,
    #[serde(rename = "360p")]
    P360,
    /// Best audio as it is published (usually `.m4a`), no conversion.
    #[serde(rename = "audio")]
    Audio,
    /// Best audio converted to MP3 (needs FFmpeg).
    #[serde(rename = "mp3")]
    Mp3,
}

impl MediaFormat {
    pub fn height(self) -> Option<u32> {
        Some(match self {
            Self::P2160 => 2160,
            Self::P1440 => 1440,
            Self::P1080 => 1080,
            Self::P720 => 720,
            Self::P480 => 480,
            Self::P360 => 360,
            _ => return None,
        })
    }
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

    /// yt-dlp arguments that choose the streams.
    #[cfg_attr(not(feature = "media"), allow(dead_code))]
    fn selection(self, ffmpeg: bool) -> Vec<String> {
        let s = |v: &str| v.to_string();
        match (self, ffmpeg) {
            (Self::Mp3, _) => vec![s("-f"), s("ba/b"), s("-x"), s("--audio-format"), s("mp3"), s("--audio-quality"), s("0")],
            (Self::Audio, _) => vec![s("-f"), s("ba[ext=m4a]/ba/b")],
            (f, true) => {
                let (filter, sort) = match f.height() {
                    Some(h) => (format!("bv*[height<={h}]+ba/b[height<={h}]/bv*+ba/b"), format!("res:{h},vcodec:h264,acodec:aac")),
                    None => ("bv*+ba/b".into(), "res,vcodec:h264,acodec:aac".into()),
                };
                vec![s("-f"), filter, s("-S"), sort, s("--merge-output-format"), s("mp4/mkv")]
            }
            // Without FFmpeg only formats that already hold both video and audio work.
            (f, false) => match f.height() {
                Some(h) => vec![s("-f"), format!("b[height<={h}]/b")],
                None => vec![s("-f"), s("b")],
            },
        }
    }
}

/// A video-site download (stored with the download).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaItem {
    pub format: MediaFormat,
    pub title: String,
    /// Progress kept while not running: bytes received and the expected total.
    pub downloaded: u64,
    pub total: Option<u64>,
}

/// What a page offers, for the New download dialog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    pub title: String,
    pub duration: Option<f64>,
    pub uploader: Option<String>,
    /// The site, as yt-dlp names it ("Youtube", "Vimeo", ...).
    pub site: String,
    pub thumbnail: Option<String>,
    /// Video heights available (any stream).
    pub heights: Vec<u32>,
    /// Heights available as one stream with sound (all that works without FFmpeg).
    pub combined_heights: Vec<u32>,
    pub has_audio: bool,
    /// The link is a playlist or channel, not a single video.
    pub playlist: bool,
    pub playlist_count: Option<u64>,
}

/// Installed helper programs, for the settings page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolsStatus {
    /// yt-dlp version, when installed.
    pub ytdlp: Option<String>,
    /// FFmpeg build, when installed.
    pub ffmpeg: Option<String>,
}

impl ToolsStatus {
    pub fn ready(&self) -> bool {
        self.ytdlp.is_some() && self.ffmpeg.is_some()
    }
}

/// Live progress of a video-site download.
#[derive(Debug, Default)]
#[cfg_attr(not(feature = "media"), allow(dead_code))]
pub(crate) struct MediaProgress {
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    /// Joining streams / converting.
    pub processing: AtomicBool,
}

#[cfg(feature = "media")]
mod openpgp;
#[cfg(feature = "media")]
mod tools;
#[cfg(feature = "media")]
pub(crate) use tools::MediaJob;
#[cfg(feature = "media")]
pub use tools::{InstallProgress, MediaTools};
