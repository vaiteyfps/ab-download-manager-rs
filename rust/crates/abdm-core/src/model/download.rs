//! A download as it is saved.

use super::{MAIN_QUEUE_ID, QueueId};
use crate::error::FailureKind;
use crate::extract::ExtractResult;
use crate::media::MediaItem;
use crate::scan::ScanResult;
use crate::sys;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Identifies a download.
pub type DownloadId = u64;

/// Where a download stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    /// On the list, not started yet.
    Added,
    /// Stopped; it can go on from where it is.
    Paused,
    /// Running (also while the finished file is checked or extracted).
    Downloading,
    /// The file is in its folder.
    Completed,
    /// Failed; it can be tried again.
    Error,
}

/// What a download was about to do when the app was closed, or crashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interrupted {
    /// It was running because the user had started it.
    Running,
    /// It was its turn, or would have been soon, in a queue that was running.
    InQueue,
}

/// How a download is fetched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadKind {
    /// A file, over several connections.
    #[default]
    Http,
    /// A video stream (HLS, `.m3u8`).
    Hls,
    /// Video or audio from a web page (YouTube and other sites), through yt-dlp.
    Media,
}

/// One byte range of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// The first byte.
    pub from: u64,
    /// The last byte (inclusive); `None` means "until the server stops" (used when the size is
    /// unknown).
    pub to: Option<u64>,
    /// The next byte to write; everything in `from..current` is on the disk.
    pub current: u64,
}

impl Part {
    /// A range of which nothing is there yet.
    pub fn new(from: u64, to: Option<u64>) -> Self {
        Self { from, to, current: from }
    }

    /// Whether every byte is on the disk.
    pub fn is_complete(&self) -> bool {
        self.to.is_some_and(|to| self.current > to)
    }

    /// Bytes on the disk.
    pub fn downloaded(&self) -> u64 {
        self.current - self.from
    }
}

/// How far a stopped video stream is. Saved as `[segments done, segments, bytes]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "(u32, u32, u64)", into = "(u32, u32, u64)")]
pub struct StreamProgress {
    /// Segments that are on the disk.
    pub segments_done: u32,
    /// All segments of the stream.
    pub segments: u32,
    /// Bytes on the disk.
    pub bytes: u64,
}

impl From<(u32, u32, u64)> for StreamProgress {
    fn from((segments_done, segments, bytes): (u32, u32, u64)) -> Self {
        Self { segments_done, segments, bytes }
    }
}

impl From<StreamProgress> for (u32, u32, u64) {
    fn from(p: StreamProgress) -> Self {
        (p.segments_done, p.segments, p.bytes)
    }
}

/// A download, as it is saved in the list of downloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadItem {
    /// Never changes.
    pub id: DownloadId,
    /// The address of the file, stream or page.
    pub link: String,
    /// Request headers to send (from the browser: cookies and so on).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// User name for the server.
    #[serde(default)]
    pub username: Option<String>,
    /// Password for the server.
    #[serde(default)]
    pub password: Option<String>,
    /// The page the link was on.
    #[serde(default)]
    pub download_page: Option<String>,
    /// The browser's name to send instead of the app's.
    #[serde(default)]
    pub user_agent: Option<String>,

    /// Where the file goes.
    pub folder: PathBuf,
    /// The name of the file.
    pub name: String,
    /// The user (or API caller) chose the name: the server's suggestion does not replace it.
    #[serde(default)]
    pub name_is_fixed: bool,
    /// The folder was chosen automatically (default or category folder), so it may follow the
    /// name the server gives into the right category's folder.
    #[serde(default)]
    pub auto_folder: bool,
    /// How it is fetched.
    #[serde(default)]
    pub kind: DownloadKind,
    /// Video streams: the playlist of the quality the user chose; `None` = the best.
    #[serde(default)]
    pub hls_variant: Option<String>,
    /// Video streams: how far it is, while it is not running.
    #[serde(default)]
    pub hls_progress: Option<StreamProgress>,

    /// The size in bytes, when the server told.
    #[serde(default)]
    pub content_length: Option<u64>,
    /// Whether the server can continue a stopped download, once that is known.
    #[serde(default)]
    pub resume_support: Option<bool>,
    /// The server's version mark of the file.
    #[serde(default)]
    pub server_etag: Option<String>,
    /// When the file last changed on the server.
    #[serde(default)]
    pub server_last_modified: Option<String>,

    /// When it was put on the list (milliseconds since 1970, like all times here).
    pub date_added: i64,
    /// When it was first started.
    #[serde(default)]
    pub start_time: Option<i64>,
    /// When it was last started.
    #[serde(default)]
    pub last_try: Option<i64>,
    /// When it finished.
    #[serde(default)]
    pub complete_time: Option<i64>,
    /// Where it stands.
    pub status: DownloadStatus,
    /// Why it failed, for the user.
    #[serde(default)]
    pub error: Option<String>,
    /// What kind of failure `error` is.
    #[serde(default)]
    pub error_code: Option<FailureKind>,
    /// Every byte is there and on the disk. Only the last steps are left: the final name, the virus
    /// scan and extracting. If the app is closed right then, it goes on from here.
    #[serde(default)]
    pub received: bool,
    /// Where a file that was `received` is (a path in `folder`) until it gets its final name. That
    /// can be another one than planned, if somebody else has it by now.
    #[serde(default)]
    pub arrived_as: Option<String>,
    /// Video streams: the name of the file with the sound, if that comes separately.
    #[serde(default)]
    pub sound: Option<String>,

    /// Connections to use; `None` = the setting.
    #[serde(default)]
    pub connections: Option<u32>,
    /// Bytes per second; 0 = no limit.
    #[serde(default)]
    pub speed_limit: u64,
    /// `sha256:<hex>` or `sha512:<hex>`: the finished file must have it.
    #[serde(default)]
    pub checksum: Option<String>,
    /// The queue it belongs to.
    #[serde(default)]
    pub queue_id: QueueId,
    /// What the virus scan of the finished file said.
    #[serde(default)]
    pub scan: Option<ScanResult>,
    /// Video sites: format, title and progress.
    #[serde(default)]
    pub media: Option<MediaItem>,
    /// Extract the archive when it is done; `None` = the setting.
    #[serde(default)]
    pub extract: Option<bool>,
    /// What came of extracting it.
    #[serde(default)]
    pub extracted: Option<ExtractResult>,

    /// What it was doing at the last save. It goes on with that when the app starts again (see
    /// [`DownloadManager::go_on`](crate::DownloadManager::go_on)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<Interrupted>,
    /// It has a new address, and nobody has checked yet whether the same file is there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub renewed: bool,
}

impl DownloadItem {
    /// A download that was just added and has not started yet.
    pub fn new(id: DownloadId, kind: DownloadKind, link: String, folder: PathBuf, name: String) -> Self {
        Self {
            id,
            link,
            headers: BTreeMap::new(),
            username: None,
            password: None,
            download_page: None,
            user_agent: None,
            folder,
            name,
            name_is_fixed: false,
            auto_folder: false,
            kind,
            hls_variant: None,
            hls_progress: None,
            content_length: None,
            resume_support: None,
            server_etag: None,
            server_last_modified: None,
            date_added: sys::now_millis(),
            start_time: None,
            last_try: None,
            complete_time: None,
            status: DownloadStatus::Added,
            error: None,
            error_code: None,
            received: false,
            arrived_as: None,
            sound: None,
            connections: None,
            speed_limit: 0,
            checksum: None,
            queue_id: MAIN_QUEUE_ID,
            scan: None,
            media: None,
            extract: None,
            extracted: None,
            interrupted: None,
            renewed: false,
        }
    }

    /// Where the finished file is.
    pub fn final_path(&self) -> PathBuf {
        self.folder.join(&self.name)
    }

    /// Where the file is until it gets its final name.
    pub fn temp_path(&self) -> PathBuf {
        match &self.arrived_as {
            Some(place) => self.folder.join(place),
            None => self.folder.join(format!("{}.abdm-part", self.name)),
        }
    }

    /// Where the finished file with the sound of a stream is, if there is one.
    pub(crate) fn sound_path(&self) -> Option<PathBuf> {
        self.sound.as_ref().map(|name| self.folder.join(name))
    }

    /// Where the sound of a stream is until it gets its final name.
    pub(crate) fn sound_temp_path(&self) -> PathBuf {
        self.stream_folder().join("sound.joined")
    }

    /// Where the segments of a video stream are kept until they are joined.
    pub(crate) fn stream_folder(&self) -> PathBuf {
        self.folder.join(format!(".abdm-hls-{}", self.id))
    }

    /// Where a download from a video site is put together.
    pub(crate) fn site_folder(&self) -> PathBuf {
        self.folder.join(format!(".abdm-media-{}", self.id))
    }

    /// The name without its extension. In a title like `Dr. Strange` or `Rocky Vol. 2` there is
    /// none, although there is a dot.
    pub(crate) fn stem(&self) -> &str {
        let is_extension = |text: &str| {
            (1..=5).contains(&text.len())
                && text.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && text.bytes().any(|byte| byte.is_ascii_alphabetic())
        };
        self.name.rsplit_once('.').filter(|(_, end)| is_extension(end)).map_or(self.name.as_str(), |(stem, _)| stem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_not_cut_at_a_dot() {
        let stem = |name: &str| DownloadItem::new(1, DownloadKind::Hls, String::new(), PathBuf::new(), name.into()).stem().to_owned();
        for (name, expected) in [("master.m3u8", "master"), ("a.b.MKV", "a.b"), ("Dr. Strange.mp4", "Dr. Strange")] {
            assert_eq!(stem(name), expected);
        }
        for title in ["Dr. Strange", "Rocky Vol. 2", "S01E01. The start", "Version 1.5", "watch", "The end."] {
            assert_eq!(stem(title), title);
        }
    }

    #[test]
    fn downloads_from_older_versions_can_be_read() {
        let old = r#"{"id":4,"link":"https://x.com/a.m3u8","folder":"C:\\d","name":"a.ts","kind":"Hls","hls_progress":[3,10,4096],
            "date_added":5,"status":"Error","error":"server responded with HTTP 403","error_code":"http_403","some_old_field":1}"#;
        let item: DownloadItem = serde_json::from_str(old).unwrap();
        assert_eq!(item.hls_progress, Some(StreamProgress { segments_done: 3, segments: 10, bytes: 4096 }));
        assert_eq!(item.error_code, Some(FailureKind::Forbidden));
        assert_eq!(item.stem(), "a");
        let saved = serde_json::to_value(&item).unwrap();
        assert_eq!(saved["hls_progress"], serde_json::json!([3, 10, 4096]));
        assert_eq!(saved["error_code"], "http_403");
        assert!(serde_json::from_str::<DownloadItem>(r#"{"id":4,"link":"https://x.com/a"}"#).is_err(), "damaged");
    }
}
