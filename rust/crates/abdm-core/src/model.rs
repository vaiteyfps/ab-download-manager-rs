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
    pub kind: DownloadKind,
    /// HLS: the variant (quality) playlist the user chose; `None` = best available.
    #[serde(default)]
    pub hls_variant: Option<String>,
    /// HLS: (pieces done, pieces total, bytes stored), kept for display while not running.
    #[serde(default)]
    pub hls_progress: Option<(u32, u32, u64)>,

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
    /// When it was last started (the "Last Try Date" column).
    #[serde(default)]
    pub last_try: Option<i64>,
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
    /// Result of the virus scan of the finished file.
    #[serde(default)]
    pub scan: Option<crate::scan::ScanResult>,
    /// Video/audio from a web page (yt-dlp).
    #[serde(default)]
    pub media: Option<crate::media::MediaItem>,
    /// Extract the archive when done: `None` = follow the setting.
    #[serde(default)]
    pub extract: Option<bool>,
    /// What happened when the finished archive was extracted.
    #[serde(default)]
    pub extracted: Option<crate::extract::ExtractResult>,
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
    #[serde(default)]
    pub schedule: Schedule,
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
    /// Scan finished files with Microsoft Defender before they are reported as complete.
    pub scan_downloads: bool,
    /// Keep Windows from going to sleep on its own while downloads are running.
    pub prevent_sleep: bool,
    pub default_user_agent: Option<String>,
    pub integration: IntegrationSettings,
    pub proxy: ProxySettings,
    /// Put files into a sub-folder of the default folder per category (Video, Music...).
    pub category_subfolders: bool,
    pub categories: Vec<Category>,
    /// Stop the transfer when free disk space would drop below this many bytes.
    pub min_free_space: u64,
    pub app: AppBehavior,
    pub updates: UpdateSettings,
    /// Lower (or raise) the global speed limit at set times; the first matching rule wins.
    pub speed_schedule: Vec<SpeedRule>,
    pub extract: ExtractSettings,
    pub media: MediaSettings,
}

/// Where the app looks for new versions (GitHub releases, signed by the publisher).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    pub auto_check: bool,
    /// `owner/name` of the GitHub repository whose releases carry updates.
    pub repo: String,
    /// Read-only GitHub token, needed only while the repository is private.
    pub token: String,
}

pub const DEFAULT_UPDATE_REPO: &str = "vaiteyfps/ab-download-manager-rs";

impl Default for UpdateSettings {
    fn default() -> Self {
        Self { auto_check: true, repo: DEFAULT_UPDATE_REPO.into(), token: String::new() }
    }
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
            scan_downloads: true,
            prevent_sleep: true,
            default_user_agent: None,
            integration: IntegrationSettings::default(),
            proxy: ProxySettings::default(),
            category_subfolders: false,
            categories: default_categories(),
            min_free_space: 64 * 1024 * 1024,
            app: AppBehavior::default(),
            updates: UpdateSettings::default(),
            speed_schedule: Vec::new(),
            extract: ExtractSettings::default(),
            media: MediaSettings::default(),
        }
    }
}

impl Settings {
    /// Clamp every value into its allowed range.
    pub fn sanitized(mut self) -> Self {
        self.default_connections = self.default_connections.clamp(1, MAX_CONNECTIONS);
        self.min_part_size = self.min_part_size.clamp(MIN_ALLOWED_MIN_PART_SIZE, MAX_ALLOWED_MIN_PART_SIZE);
        self.max_retries = self.max_retries.min(100);
        if self.integration.port < 1024 {
            self.integration.port = IntegrationSettings::default().port;
        }
        self.proxy.url = self.proxy.url.trim().to_string();
        self.updates.repo = self.updates.repo.trim().trim_matches('/').to_string();
        self.updates.token = self.updates.token.trim().to_string();
        if self.updates.repo.is_empty() {
            self.updates.repo = DEFAULT_UPDATE_REPO.into();
        }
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
        self.speed_schedule.truncate(MAX_SPEED_RULES);
        self.speed_schedule = std::mem::take(&mut self.speed_schedule).into_iter().map(SpeedRule::sanitized).collect();
        self
    }

    /// The global speed limit in force at this local time, and whether a schedule rule set it.
    pub fn speed_limit_at(&self, weekday: u8, minute: u32) -> (u64, bool) {
        match self.speed_schedule.iter().find(|r| r.applies(weekday, minute)) {
            Some(r) => (r.limit, true),
            None => (self.global_speed_limit, false),
        }
    }

    /// Whether a finished download with this name is extracted.
    pub fn extracts(&self, item_choice: Option<bool>, name: &str) -> bool {
        item_choice.unwrap_or(self.extract.enabled) && crate::extract::is_archive(name)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadKind {
    #[default]
    Http,
    /// HLS video stream (`.m3u8`).
    Hls,
    /// Video or audio from a web page (YouTube and other sites), through yt-dlp.
    Media,
}

pub const MAX_SPEED_RULES: usize = 32;

/// "From `start` to `end` on these days, limit all downloads to `limit` bytes/s (0 = no limit)".
/// An end earlier than the start runs overnight into the next day; equal times mean all day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeedRule {
    pub days: Vec<u8>,
    pub start_minute: u32,
    pub end_minute: u32,
    pub limit: u64,
}

impl Default for SpeedRule {
    fn default() -> Self {
        Self { days: (0..7).collect(), start_minute: 9 * 60, end_minute: 18 * 60, limit: 1024 * 1024 }
    }
}

impl SpeedRule {
    pub fn sanitized(mut self) -> Self {
        self.start_minute %= 1440;
        self.end_minute %= 1440;
        self.days.retain(|d| *d < 7);
        self.days.sort_unstable();
        self.days.dedup();
        self
    }
    pub fn applies(&self, weekday: u8, minute: u32) -> bool {
        let yesterday = (weekday + 6) % 7;
        let (s, e) = (self.start_minute, self.end_minute);
        if s == e {
            self.days.contains(&weekday)
        } else if s < e {
            self.days.contains(&weekday) && (s..e).contains(&minute)
        } else {
            (self.days.contains(&weekday) && minute >= s) || (self.days.contains(&yesterday) && minute < e)
        }
    }
}

/// Extract finished archives (zip, 7z, rar, tar...) with Windows' own `tar.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractSettings {
    pub enabled: bool,
    /// Delete the archive after it was extracted successfully.
    pub delete_archive: bool,
}

impl Default for ExtractSettings {
    fn default() -> Self {
        Self { enabled: true, delete_archive: false }
    }
}

/// Video sites (yt-dlp).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSettings {
    /// Keep yt-dlp up to date (sites change often); checked at most once a day.
    pub auto_update: bool,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self { auto_update: true }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Follow the Windows light/dark setting.
    #[default]
    System,
    Dark,
    Light,
}

/// How the main window is laid out (the dialogs follow its colours).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Design {
    /// Toolbar, categories tree and columns, like IDM.
    #[default]
    Classic,
    /// A Windows 11 style navigation pane with a two-line list.
    Fluent,
    /// An icon rail, a live speed panel and download cards.
    Pulse,
}

impl Design {
    pub const ALL: [Design; 3] = [Design::Classic, Design::Fluent, Design::Pulse];

    pub fn index(self) -> i32 {
        match self {
            Design::Classic => 0,
            Design::Fluent => 1,
            Design::Pulse => 2,
        }
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Design::Fluent,
            2 => Design::Pulse,
            _ => Design::Classic,
        }
    }

    /// `classic`, `fluent` or `pulse` (as on the command line).
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" => Some(Design::Classic),
            "fluent" => Some(Design::Fluent),
            "pulse" => Some(Design::Pulse),
            _ => None,
        }
    }
}

/// When a queue starts and stops by itself (local time). Like the original app, both
/// times are optional and apply on the selected days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub start_enabled: bool,
    /// Minutes after midnight.
    pub start_minute: u32,
    pub stop_enabled: bool,
    pub stop_minute: u32,
    /// Days the schedule applies on; 0 = Monday ... 6 = Sunday.
    pub days: Vec<u8>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self { start_enabled: false, start_minute: 2 * 60 + 30, stop_enabled: false, stop_minute: 7 * 60 + 30, days: (0..7).collect() }
    }
}

impl Schedule {
    pub fn sanitized(mut self) -> Self {
        self.start_minute %= 1440;
        self.stop_minute %= 1440;
        self.days.retain(|d| *d < 7);
        self.days.sort_unstable();
        self.days.dedup();
        if self.days.is_empty() {
            self.days = (0..7).collect();
        }
        self
    }
    /// Should the queue start at `minute` on `weekday`?
    pub fn starts_at(&self, weekday: u8, minute: u32) -> bool {
        self.start_enabled && self.start_minute == minute && self.days.contains(&weekday)
    }
    /// Should the queue stop at `minute` on `weekday`? A stop time earlier than the start
    /// time belongs to the night after a selected day, so it also applies the day after.
    pub fn stops_at(&self, weekday: u8, minute: u32) -> bool {
        if !self.stop_enabled || self.stop_minute != minute {
            return false;
        }
        let yesterday = (weekday + 6) % 7;
        let overnight = self.start_enabled && self.stop_minute < self.start_minute;
        self.days.contains(&weekday) || (overnight && self.days.contains(&yesterday))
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
    /// Handle `abdm://` links (always confirmed in a dialog).
    pub deep_links: bool,
    /// Play the system notification sound when all downloads have finished.
    pub sound_when_done: bool,
    /// Offer to download links (files, videos) when they are copied.
    pub clipboard_watch: bool,
    /// A link clicked in the browser opens the "Download file info" window (like IDM) instead
    /// of the main window's dialog.
    pub download_popup: bool,
    /// A download started from that window shows its own progress window.
    pub progress_window: bool,
    /// The progress window turns into "Download complete" when it finishes (else it closes).
    pub complete_window: bool,
    pub theme: Theme,
    pub design: Design,
}

impl Default for AppBehavior {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            notify_on_complete: true,
            notify_on_error: true,
            start_with_windows: false,
            deep_links: true,
            sound_when_done: false,
            clipboard_watch: true,
            download_popup: true,
            progress_window: true,
            complete_window: true,
            theme: Theme::System,
            design: Design::Classic,
        }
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
    /// `None` = detect (`.m3u8` links are HLS).
    pub kind: Option<DownloadKind>,
    /// HLS quality: one of `ProbeInfo::hls.variants[].uri`.
    pub hls_variant: Option<String>,
    /// Video sites: the quality preset (`MediaFormat`), and the title from the probe.
    pub media_format: Option<crate::media::MediaFormat>,
    pub media_title: Option<String>,
    /// Extract the archive when done (`None` = follow the setting).
    pub extract: Option<bool>,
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
    /// Set when the link is an HLS stream.
    #[serde(default)]
    pub hls: Option<crate::hls::HlsInfo>,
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
    /// When it was last started (or added, if it never was).
    pub last_try: i64,
    pub kind: DownloadKind,
    /// HLS: (pieces done, pieces total).
    pub segments: Option<(u32, u32)>,
    /// Per-part progress, as (start, end, downloaded) fractions of the file, for progress bars.
    pub parts: Vec<(f32, f32, f32)>,
    pub scan: Option<crate::scan::ScanResult>,
    /// The finished file is being scanned for viruses right now.
    pub scanning: bool,
    /// The finished archive is being extracted.
    pub extracting: bool,
    /// Will be extracted when done.
    pub extract: bool,
    pub extracted: Option<crate::extract::ExtractResult>,
    /// Video sites: the quality preset.
    pub media_format: Option<crate::media::MediaFormat>,
    /// Video sites: joining video and audio / converting.
    pub processing: bool,
}

/// The speed limit in force right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedLimitNow {
    pub limit: u64,
    /// Set by a speed schedule rule (not the plain global limit).
    pub scheduled: bool,
}

/// An earlier download of the same link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateInfo {
    pub id: DownloadId,
    pub name: String,
    pub status: DownloadStatus,
    pub date_added: i64,
    pub complete_time: Option<i64>,
    /// The finished file is still in its folder.
    pub file_exists: bool,
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_rules() {
        let day = SpeedRule { days: vec![0], start_minute: 9 * 60, end_minute: 18 * 60, limit: 100 };
        assert!(day.applies(0, 9 * 60));
        assert!(!day.applies(0, 18 * 60));
        assert!(!day.applies(1, 12 * 60));
        // Overnight Monday 23:00 to Tuesday 06:00.
        let night = SpeedRule { days: vec![0], start_minute: 23 * 60, end_minute: 6 * 60, limit: 0 };
        assert!(night.applies(0, 23 * 60 + 30));
        assert!(night.applies(1, 5 * 60));
        assert!(!night.applies(1, 23 * 60 + 30));
        assert!(!night.applies(0, 5 * 60));
        let all_day = SpeedRule { days: vec![5, 6], start_minute: 0, end_minute: 0, limit: 7 };
        assert!(all_day.applies(6, 0) && all_day.applies(5, 1439) && !all_day.applies(4, 600));

        let s = Settings { global_speed_limit: 50, speed_schedule: vec![day, all_day], ..Default::default() };
        assert_eq!(s.speed_limit_at(0, 600), (100, true));
        assert_eq!(s.speed_limit_at(6, 600), (7, true));
        assert_eq!(s.speed_limit_at(2, 600), (50, false));
    }
}
