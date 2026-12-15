use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub type DownloadId = u64;
pub type QueueId = u64;

/// The queue every download belongs to unless another one is chosen.
pub const MAIN_QUEUE_ID: QueueId = 0;

pub const DEFAULT_CONNECTIONS: u32 = 8;
pub const MAX_CONNECTIONS: u32 = 32;
pub const DEFAULT_MIN_PART_SIZE: u64 = 512 * 1024;
pub const MIN_ALLOWED_MIN_PART_SIZE: u64 = 1024;
pub const MAX_ALLOWED_MIN_PART_SIZE: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Added,
    Paused,
    Downloading,
    Completed,
    Error,
}

/// One byte range of a download. `to` is inclusive; `None` means "until the server stops"
/// (used when the size is unknown or the server cannot resume).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub from: u64,
    pub to: Option<u64>,
    /// Next byte to write; everything in `from..current` is on disk.
    pub current: u64,
}

impl Part {
    pub fn new(from: u64, to: Option<u64>) -> Self {
        Self { from, to, current: from }
    }
    pub fn is_complete(&self) -> bool {
        matches!(self.to, Some(to) if self.current > to)
    }
    pub fn downloaded(&self) -> u64 {
        self.current - self.from
    }
    pub fn remaining(&self) -> Option<u64> {
        self.to.map(|to| (to + 1).saturating_sub(self.current))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadItem {
    pub id: DownloadId,
    pub link: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub download_page: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,

    pub folder: PathBuf,
    pub name: String,
    /// True when the user (or API caller) chose the name; the server's suggested
    /// name will then not replace it.
    #[serde(default)]
    pub name_is_fixed: bool,
    /// The folder was chosen automatically (default folder / category), so it may follow
    /// the server-provided name into the right category folder.
    #[serde(default)]
    pub auto_folder: bool,

    #[serde(default)]
    pub content_length: Option<u64>,
    #[serde(default)]
    pub resume_support: Option<bool>,
    #[serde(default)]
    pub server_etag: Option<String>,
    #[serde(default)]
    pub server_last_modified: Option<String>,

    pub date_added: i64,
    #[serde(default)]
    pub start_time: Option<i64>,
    #[serde(default)]
    pub complete_time: Option<i64>,
    pub status: DownloadStatus,
    #[serde(default)]
    pub error: Option<String>,

    #[serde(default)]
    pub connections: Option<u32>,
    /// Bytes per second; 0 = unlimited.
    #[serde(default)]
    pub speed_limit: u64,
    /// `sha256:<hex>` or `sha512:<hex>`.
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub queue_id: QueueId,
}

impl DownloadItem {
    pub fn final_path(&self) -> PathBuf {
        self.folder.join(&self.name)
    }
    pub fn temp_path(&self) -> PathBuf {
        self.folder.join(format!("{}.abdm-part", self.name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Queue {
    pub id: QueueId,
    pub name: String,
    pub max_concurrent: u32,
    /// Download ids in the order they will be started.
    #[serde(default)]
    pub items: Vec<DownloadId>,
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_folder: PathBuf,
    pub default_connections: u32,
    pub min_part_size: u64,
    /// Bytes per second for all downloads together; 0 = unlimited.
    pub global_speed_limit: u64,
    /// Attempts per part for transient network errors before the download fails.
    pub max_retries: u32,
    pub dynamic_part_creation: bool,
    pub preallocate: bool,
    /// Tag finished files as "from the internet" so SmartScreen / Protected View check them.
    pub mark_of_the_web: bool,
    pub default_user_agent: Option<String>,
    pub integration: IntegrationSettings,
    pub proxy: ProxySettings,
    /// Put files into a sub-folder of the default folder per category (Video, Music...).
    pub category_subfolders: bool,
    pub categories: Vec<Category>,
    /// Stop the transfer when free disk space would drop below this many bytes.
    pub min_free_space: u64,
    pub app: AppBehavior,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_folder: default_download_folder(),
            default_connections: DEFAULT_CONNECTIONS,
            min_part_size: DEFAULT_MIN_PART_SIZE,
            global_speed_limit: 0,
            max_retries: 8,
            dynamic_part_creation: true,
            preallocate: true,
            mark_of_the_web: true,
            default_user_agent: None,
            integration: IntegrationSettings::default(),
            proxy: ProxySettings::default(),
            category_subfolders: false,
            categories: default_categories(),
            min_free_space: 64 * 1024 * 1024,
            app: AppBehavior::default(),
        }
    }
}

impl Settings {
    /// Clamp every value into its allowed range.
    pub fn sanitized(mut self) -> Self {
        self.default_connections = self.default_connections.clamp(1, MAX_CONNECTIONS);
        self.min_part_size = self
            .min_part_size
            .clamp(MIN_ALLOWED_MIN_PART_SIZE, MAX_ALLOWED_MIN_PART_SIZE);
        self.max_retries = self.max_retries.min(100);
        if self.integration.port < 1024 {
            self.integration.port = IntegrationSettings::default().port;
        }
        self.proxy.url = self.proxy.url.trim().to_string();
        self.categories.retain(|c| !c.name.trim().is_empty());
        for c in &mut self.categories {
            c.name = crate::filename::sanitize_file_name(c.name.trim());
            c.extensions = c
                .extensions
                .iter()
                .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|e| !e.is_empty() && e.len() <= 16 && e.chars().all(|ch| ch.is_ascii_alphanumeric()))
                .collect();
        }
        self.categories.truncate(64);
        self
    }

    /// The category a file name belongs to, by extension.
    pub fn category_of(&self, name: &str) -> Option<&Category> {
        let ext = std::path::Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
        self.categories.iter().find(|c| c.extensions.contains(&ext))
    }

    /// Where a download with this name goes when no folder was chosen.
    pub fn auto_folder_for(&self, name: &str) -> PathBuf {
        match self.category_of(name) {
            Some(c) if self.category_subfolders => self.default_folder.join(&c.name),
            _ => self.default_folder.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Use the Windows / environment proxy configuration.
    #[default]
    System,
    /// Connect directly.
    None,
    /// Use `url` (http://, https://, socks5:// or socks5h://).
    Manual,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    /// Lower-case extensions without the dot.
    pub extensions: Vec<String>,
}

fn default_categories() -> Vec<Category> {
    let c = |name: &str, ext: &str| Category { name: name.into(), extensions: ext.split(' ').map(str::to_string).collect() };
    vec![
        c("Compressed", "zip rar 7z tar gz tgz bz2 xz zst iso cab"),
        c("Documents", "pdf doc docx xls xlsx ppt pptx odt ods odp txt rtf csv epub md"),
        c("Music", "mp3 flac wav aac ogg opus m4a wma"),
        c("Video", "mp4 mkv avi mov wmv webm flv m4v mpg mpeg ts 3gp"),
        c("Programs", "exe msi msix appx apk dmg pkg deb rpm appimage"),
        c("Images", "jpg jpeg png gif webp bmp svg tif tiff heic avif ico"),
    ]
}

/// Desktop-app behaviour (used by the GUI, stored with the other settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppBehavior {
    /// Closing the window keeps the app running in the notification area.
    pub close_to_tray: bool,
    pub notify_on_complete: bool,
    pub notify_on_error: bool,
    pub start_with_windows: bool,
}

impl Default for AppBehavior {
    fn default() -> Self {
        Self { close_to_tray: true, notify_on_complete: true, notify_on_error: true, start_with_windows: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationSettings {
    pub enabled: bool,
    pub port: u16,
    /// Require the API key on every endpoint (it is always required for headless downloads).
    pub api_key_enforced: bool,
    pub api_key: String,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self { enabled: true, port: 15151, api_key_enforced: false, api_key: String::new() }
    }
}

fn default_download_folder() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Request to create a new download.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NewDownload {
    pub link: String,
    pub headers: BTreeMap<String, String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub download_page: Option<String>,
    pub user_agent: Option<String>,
    pub folder: Option<PathBuf>,
    pub name: Option<String>,
    pub connections: Option<u32>,
    pub speed_limit: u64,
    pub checksum: Option<String>,
    pub queue_id: Option<QueueId>,
    /// Size reported by a previous probe; saves a request when starting.
    pub content_length: Option<u64>,
    pub start: bool,
}

/// What the server tells us about a link before downloading.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub final_url: String,
    pub suggested_name: String,
    pub content_length: Option<u64>,
    pub resume_support: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
}

/// A view of a download for UIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSnapshot {
    pub id: DownloadId,
    pub name: String,
    pub folder: PathBuf,
    pub link: String,
    pub status: DownloadStatus,
    pub error: Option<String>,
    pub content_length: Option<u64>,
    pub downloaded: u64,
    /// Bytes per second, averaged over the last few seconds.
    pub speed: u64,
    pub eta_seconds: Option<u64>,
    pub resume_support: Option<bool>,
    pub connections: u32,
    pub active_connections: u32,
    pub speed_limit: u64,
    pub queue_id: QueueId,
    pub date_added: i64,
    pub complete_time: Option<i64>,
    /// Per-part progress, as (start, end, downloaded) fractions of the file, for progress bars.
    pub parts: Vec<(f32, f32, f32)>,
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
