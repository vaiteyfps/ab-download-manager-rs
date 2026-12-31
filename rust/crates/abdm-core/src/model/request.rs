//! Asking for a download, and what is known before it starts.

use super::{DownloadId, DownloadKind, DownloadStatus, QueueId};
use crate::hls::HlsInfo;
use crate::media::MediaFormat;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Where an unfinished download is found now. Only the link is needed.
#[derive(Debug, Clone, Default)]
pub struct NewAddress {
    /// The new address of the file.
    pub link: String,
    /// Request headers to send, instead of those before.
    pub headers: BTreeMap<String, String>,
    /// The page the link was on.
    pub download_page: Option<String>,
    /// The browser's name to send instead of the app's.
    pub user_agent: Option<String>,
}

/// A request for a new download. Only the link is needed.
#[derive(Debug, Clone, Default)]
pub struct NewDownload {
    /// The address of the file, stream or page.
    pub link: String,
    /// Request headers to send.
    pub headers: BTreeMap<String, String>,
    /// User name for the server.
    pub username: Option<String>,
    /// Password for the server.
    pub password: Option<String>,
    /// The page the link was on.
    pub download_page: Option<String>,
    /// The browser's name to send instead of the app's.
    pub user_agent: Option<String>,
    /// Where the file goes; `None` = the category's folder.
    pub folder: Option<PathBuf>,
    /// The name of the file; `None` = what the server says.
    pub name: Option<String>,
    /// Connections to use; `None` = the setting.
    pub connections: Option<u32>,
    /// Bytes per second; 0 = no limit.
    pub speed_limit: u64,
    /// `sha256:<hex>` or `sha512:<hex>`: the finished file must have it.
    pub checksum: Option<String>,
    /// The queue it belongs to; `None` = the main queue.
    pub queue_id: Option<QueueId>,
    /// The size, if it is known already.
    pub content_length: Option<u64>,
    /// How to fetch it; `None` = find out (`.m3u8` links are video streams).
    pub kind: Option<DownloadKind>,
    /// Video streams: the chosen quality, one of the `uri`s in [`HlsInfo::variants`].
    pub hls_variant: Option<String>,
    /// Video sites: the chosen format.
    pub media_format: Option<MediaFormat>,
    /// Video sites: the title of the page, which becomes the file's name.
    pub media_title: Option<String>,
    /// Extract the archive when it is done; `None` = the setting.
    pub extract: Option<bool>,
    /// Start right away.
    pub start: bool,
}

/// What the server says about a link before anything is downloaded.
#[derive(Debug, Clone)]
pub struct ProbeInfo {
    /// The address after all redirects.
    pub final_url: String,
    /// A safe file name.
    pub suggested_name: String,
    /// The size in bytes, when the server told.
    pub content_length: Option<u64>,
    /// Whether the server can continue a stopped download.
    pub resume_support: bool,
    /// The server's version mark of the file.
    pub etag: Option<String>,
    /// When the file last changed on the server.
    pub last_modified: Option<String>,
    /// The kind of file, as the server names it.
    pub content_type: Option<String>,
    /// Set when the link is a video stream.
    pub hls: Option<HlsInfo>,
}

/// An earlier download of the same link.
#[derive(Debug, Clone)]
pub struct DuplicateInfo {
    /// The earlier download.
    pub id: DownloadId,
    /// Its file name.
    pub name: String,
    /// Where it stands.
    pub status: DownloadStatus,
    /// When it was put on the list.
    pub date_added: i64,
    /// When it finished.
    pub complete_time: Option<i64>,
    /// The finished file is still in its folder.
    pub file_exists: bool,
}
