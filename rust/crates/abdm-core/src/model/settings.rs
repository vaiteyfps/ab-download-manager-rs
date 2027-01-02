//! The settings, as they are saved in `settings.json`. Values missing there get their
//! defaults, so files from older versions keep working.

use super::week::{MINUTES_PER_DAY, Weekdays, day_before};
use crate::{extract, filename, sys};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The most connections a download may use.
pub const MAX_CONNECTIONS: u32 = 32;
/// The most rules in the speed schedule.
pub const MAX_SPEED_RULES: usize = 32;
/// The GitHub repository updates come from.
pub const DEFAULT_UPDATE_REPO: &str = "vaiteyfps/vaitex";
/// What it was called until 0.12.1. It is still in the settings of whoever used the app before.
const OLD_UPDATE_REPO: &str = "vaiteyfps/ab-download-manager-rs";

const MAX_CATEGORIES: usize = 64;
const MAX_EXTENSION_LENGTH: usize = 16;
const PART_SIZES: std::ops::RangeInclusive<u64> = 1024..=2 * 1024 * 1024 * 1024;

/// All settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Which one-time changes these settings have been through
    /// (see [`DownloadManager::upgrade`](crate::DownloadManager::upgrade)).
    pub version: u32,
    /// Where downloads go.
    pub default_folder: PathBuf,
    /// Sort downloads into a folder per category (Video, Music...).
    pub category_subfolders: bool,
    /// The categories, by file extension.
    pub categories: Vec<Category>,
    /// Connections per download.
    pub default_connections: u32,
    /// Files are not split into parts smaller than this (in bytes).
    pub min_part_size: u64,
    /// A connection that is finished takes over half of what another one still has to do.
    pub dynamic_part_creation: bool,
    /// Reserve the whole space on the disk before downloading. Windows then writes large files
    /// twice (first zeros), so this is only useful when the disk is nearly full.
    pub preallocate: bool,
    /// Bytes per second for all downloads together; 0 = no limit.
    pub global_speed_limit: u64,
    /// Other limits at set times; the first rule that applies wins.
    pub speed_schedule: Vec<SpeedRule>,
    /// How often a request is tried again after passing errors before the download fails. While
    /// nothing answers at all, it goes on for an hour, unless this is 0.
    pub max_retries: u32,
    /// Stop when the free disk space would drop below this many bytes.
    pub min_free_space: u64,
    /// Tag finished files as "from the internet", so SmartScreen and Protected View check them.
    pub mark_of_the_web: bool,
    /// Check finished files with Microsoft Defender before they are reported as complete.
    pub scan_downloads: bool,
    /// Keep Windows from going to sleep on its own while downloads run.
    pub prevent_sleep: bool,
    /// The browser's name to send instead of the app's.
    pub default_user_agent: Option<String>,
    /// The browser extension.
    pub integration: IntegrationSettings,
    /// How to reach the internet.
    pub proxy: ProxySettings,
    /// How the app behaves.
    pub app: AppBehavior,
    /// Where new versions come from.
    pub updates: UpdateSettings,
    /// Extracting finished archives.
    pub extract: ExtractSettings,
    /// Video sites.
    pub media: MediaSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 0,
            default_folder: sys::downloads_folder(),
            category_subfolders: true,
            categories: default_categories(),
            default_connections: 8,
            min_part_size: 512 * 1024,
            dynamic_part_creation: true,
            preallocate: false,
            global_speed_limit: 0,
            speed_schedule: Vec::new(),
            max_retries: 8,
            min_free_space: 64 * 1024 * 1024,
            mark_of_the_web: true,
            scan_downloads: true,
            prevent_sleep: true,
            default_user_agent: None,
            integration: IntegrationSettings::default(),
            proxy: ProxySettings::default(),
            app: AppBehavior::default(),
            updates: UpdateSettings::default(),
            extract: ExtractSettings::default(),
            media: MediaSettings::default(),
        }
    }
}

impl Settings {
    /// The `version` that [`Self::upgrade`] leads to.
    const VERSION: u32 = 2;

    /// Apply the one-time changes that settings from an older version, or from a first start,
    /// have not been through yet. Returns the version they had if there were any.
    pub(crate) fn upgrade(&mut self) -> Option<u32> {
        let before = self.version;
        if before < 1 {
            // Since 0.10.0 downloads are sorted into category folders, like IDM and the original
            // app do. Before that it was off unless turned on.
            self.category_subfolders = true;
        }
        if before < 2 {
            // It was on for everybody, and made Windows write large files twice.
            self.preallocate = false;
        }
        self.version = before.max(Self::VERSION);
        (before < Self::VERSION).then_some(before)
    }

    /// The same settings with every value in its allowed range.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.default_connections = self.default_connections.clamp(1, MAX_CONNECTIONS);
        self.min_part_size = self.min_part_size.clamp(*PART_SIZES.start(), *PART_SIZES.end());
        self.max_retries = self.max_retries.min(100);
        if self.integration.port < 1024 {
            self.integration.port = IntegrationSettings::default().port;
        }
        self.proxy.url = self.proxy.url.trim().to_owned();
        self.updates.repo = self.updates.repo.trim().trim_matches('/').to_owned();
        self.updates.token = self.updates.token.trim().to_owned();
        if self.updates.repo.is_empty() || self.updates.repo.eq_ignore_ascii_case(OLD_UPDATE_REPO) {
            DEFAULT_UPDATE_REPO.clone_into(&mut self.updates.repo);
        }
        self.categories.retain(|c| !c.name.trim().is_empty());
        self.categories.truncate(MAX_CATEGORIES);
        self.categories.iter_mut().for_each(Category::sanitize);
        self.speed_schedule.truncate(MAX_SPEED_RULES);
        self.speed_schedule.iter_mut().for_each(SpeedRule::sanitize);
        self
    }

    /// The speed limit for all downloads that is in force at this local time, and whether a
    /// rule of the speed schedule set it.
    pub fn speed_limit_at(&self, weekday: u8, minute: u32) -> (u64, bool) {
        match self.speed_schedule.iter().find(|rule| rule.applies(weekday, minute)) {
            Some(rule) => (rule.limit, true),
            None => (self.global_speed_limit, false),
        }
    }

    /// Whether a finished download with this name is extracted. `choice` is what the user
    /// chose for this download.
    pub fn extracts(&self, choice: Option<bool>, name: &str) -> bool {
        choice.unwrap_or(self.extract.enabled) && extract::is_archive(name)
    }

    /// The category a file belongs to, by its extension.
    pub fn category_of(&self, name: &str) -> Option<&Category> {
        let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
        self.categories.iter().find(|c| c.extensions.contains(&extension))
    }

    /// Where the files of a category go while downloads are sorted.
    pub fn folder_of(&self, category: &Category) -> PathBuf {
        category.folder.clone().unwrap_or_else(|| self.default_folder.join(&category.name))
    }

    /// Where a file with this name goes when no folder was chosen.
    pub fn auto_folder_for(&self, name: &str) -> PathBuf {
        match self.category_of(name) {
            Some(category) if self.category_subfolders => self.folder_of(category),
            _ => self.default_folder.clone(),
        }
    }

    /// Every folder downloads go to without the user choosing one.
    pub fn download_folders(&self) -> Vec<PathBuf> {
        let categories = self.categories.iter().filter(|_| self.category_subfolders).map(|c| self.folder_of(c));
        std::iter::once(self.default_folder.clone()).chain(categories).collect()
    }
}

/// Files that belong together, like videos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    /// Shown to the user, and the name of its folder.
    pub name: String,
    /// Lower-case extensions without the dot.
    pub extensions: Vec<String>,
    /// Where its files go; `None` = a folder with its name in the default folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

impl Category {
    /// A category that has its folder in the default folder.
    pub fn new(name: &str, extensions: &[&str]) -> Self {
        Self { name: name.to_owned(), extensions: extensions.iter().map(|&e| e.to_owned()).collect(), folder: None }
    }

    fn sanitize(&mut self) {
        self.name = filename::sanitize_file_name(self.name.trim());
        self.extensions = self
            .extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= MAX_EXTENSION_LENGTH && e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .collect();
        self.folder = self.folder.take().filter(|f| filename::validate_folder(f).is_ok());
    }
}

/// IDM's categories, and Images.
fn default_categories() -> Vec<Category> {
    vec![
        Category::new("Compressed", &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab"]),
        Category::new(
            "Documents",
            &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "txt", "rtf", "csv", "epub", "md"],
        ),
        Category::new("Music", &["mp3", "flac", "wav", "aac", "ogg", "opus", "m4a", "wma", "aiff"]),
        Category::new("Video", &["mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "mpg", "mpeg", "ts", "3gp"]),
        Category::new("Programs", &["exe", "msi", "msix", "appx", "apk", "jar", "dmg", "pkg", "deb", "rpm", "appimage"]),
        Category::new("Images", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "tif", "tiff", "heic", "avif", "ico", "psd"]),
    ]
}

/// "From `start_minute` to `end_minute` on these days, limit all downloads together to `limit`".
/// An end before the start runs overnight into the next day; equal times mean all day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeedRule {
    /// The days it applies on.
    pub days: Weekdays,
    /// When it begins, in minutes after midnight.
    pub start_minute: u32,
    /// When it ends, in minutes after midnight.
    pub end_minute: u32,
    /// Bytes per second; 0 = no limit.
    pub limit: u64,
}

impl Default for SpeedRule {
    fn default() -> Self {
        Self { days: Weekdays::ALL, start_minute: 9 * 60, end_minute: 18 * 60, limit: 1024 * 1024 }
    }
}

impl SpeedRule {
    fn sanitize(&mut self) {
        self.start_minute %= MINUTES_PER_DAY;
        self.end_minute %= MINUTES_PER_DAY;
    }

    /// Whether the rule applies at `minute` (after midnight) on `weekday`.
    pub fn applies(&self, weekday: u8, minute: u32) -> bool {
        let today = self.days.contains(weekday);
        match self.start_minute.cmp(&self.end_minute) {
            std::cmp::Ordering::Equal => today,
            std::cmp::Ordering::Less => today && (self.start_minute..self.end_minute).contains(&minute),
            std::cmp::Ordering::Greater => {
                (today && minute >= self.start_minute) || (self.days.contains(day_before(weekday)) && minute < self.end_minute)
            }
        }
    }
}

/// How to reach the internet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySettings {
    /// Which proxy to use.
    pub mode: ProxyMode,
    /// The proxy's address, for [`ProxyMode::Manual`].
    pub url: String,
    /// User name for the proxy.
    pub username: String,
    /// Password for the proxy.
    pub password: String,
}

/// Which proxy to use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// What Windows (or the environment) is set to.
    #[default]
    System,
    /// Connect directly.
    None,
    /// The address in the settings (`http`, `https`, `socks5` or `socks5h`).
    Manual,
}

/// The browser extension's way into the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationSettings {
    /// Whether the extension can reach the app.
    pub enabled: bool,
    /// The port on this PC it uses.
    pub port: u16,
    /// Ask for the key on every request. (Without it, only the official extension in Chrome and
    /// its relatives can add downloads without asking.)
    pub api_key_enforced: bool,
    /// The key the extension and the app share.
    pub api_key: String,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self { enabled: true, port: 15151, api_key_enforced: false, api_key: String::new() }
    }
}

/// Where the app looks for new versions (GitHub releases, signed by the publisher).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Look for new versions regularly.
    pub auto_check: bool,
    /// `owner/name` of the GitHub repository.
    pub repo: String,
    /// A read-only GitHub token, needed only while the repository is private.
    pub token: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self { auto_check: true, repo: DEFAULT_UPDATE_REPO.to_owned(), token: String::new() }
    }
}

/// Extracting finished archives (zip, 7z, rar, tar...) with Windows' own `tar.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractSettings {
    /// Whether archives are extracted.
    pub enabled: bool,
    /// Delete the archive after it was extracted.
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
    /// Keep yt-dlp up to date (sites change often); looked up at most once a day.
    pub auto_update: bool,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self { auto_update: true }
    }
}

/// The colors of the windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// What Windows is set to.
    #[default]
    System,
    /// Always dark.
    Dark,
    /// Always light.
    Light,
    /// Crimson and ember on charcoal.
    Blood,
    /// Compact desktop toolbar, tree and table.
    Classic,
    /// Black backgrounds with minimal lighting.
    Oled,
}

/// Whether things in the windows move on their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Animations {
    /// As "Animation effects" in the settings of Windows say. The user was not asked yet.
    #[default]
    Undecided,
    /// As "Animation effects" in the settings of Windows say.
    Windows,
    /// All of them, whatever Windows says.
    Full,
    /// Only the short changes of what the user touches.
    Reduced,
}

/// How the desktop app behaves. The engine only stores this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppBehavior {
    /// Closing the window keeps the app running in the notification area.
    pub close_to_tray: bool,
    /// Show a notification when a download finishes.
    pub notify_on_complete: bool,
    /// Show a notification when a download fails.
    pub notify_on_error: bool,
    /// Start with Windows, in the notification area.
    pub start_with_windows: bool,
    /// Open `abdm://` links (they are always confirmed in a window).
    pub deep_links: bool,
    /// Play a sound when all downloads have finished.
    pub sound_when_done: bool,
    /// Offer to download links to files and videos when they are copied.
    pub clipboard_watch: bool,
    /// A download that is started from its own window shows its progress in one, too.
    pub progress_window: bool,
    /// The progress window turns into "Download complete" at the end (else it closes).
    pub complete_window: bool,
    /// What was running when the app was closed goes on when it starts again.
    pub go_on_at_start: bool,
    /// The colors of the windows.
    pub theme: Theme,
    /// Optional six-digit hex accent.
    pub accent: String,
    /// Whether things move on their own.
    pub animations: Animations,
    /// Ordered names of visible Classic commands.
    pub toolbar: String,
    /// Widths of the five trailing Classic columns in logical pixels.
    pub columns: Vec<u32>,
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
            progress_window: true,
            complete_window: true,
            go_on_at_start: true,
            theme: Theme::System,
            accent: String::new(),
            animations: Animations::Undecided,
            toolbar: String::new(),
            columns: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_themes_round_trip_with_the_same_names_as_blood() {
        for (theme, name) in [(Theme::Blood, "blood"), (Theme::Classic, "classic"), (Theme::Oled, "oled")] {
            let mut settings = Settings::default();
            settings.app.theme = theme;
            let json = serde_json::to_value(&settings).unwrap();
            assert_eq!(json["app"]["theme"], name);
            assert_eq!(serde_json::from_value::<Settings>(json).unwrap().app.theme, theme);
        }
    }

    #[test]
    fn the_choice_about_animations_has_the_same_names_as_in_blood() {
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap().app.animations, Animations::Undecided);
        for (choice, name) in [(Animations::Windows, "windows"), (Animations::Full, "full"), (Animations::Reduced, "reduced")] {
            let mut settings = Settings::default();
            settings.app.animations = choice;
            let json = serde_json::to_value(&settings).unwrap();
            assert_eq!(json["app"]["animations"], name);
            assert_eq!(serde_json::from_value::<Settings>(json).unwrap().app.animations, choice);
        }
    }

    fn rule(days: &[u8], start_minute: u32, end_minute: u32, limit: u64) -> SpeedRule {
        SpeedRule { days: days.iter().copied().collect(), start_minute, end_minute, limit }
    }

    #[test]
    fn speed_rules() {
        let day = rule(&[0], 9 * 60, 18 * 60, 100);
        assert!(day.applies(0, 9 * 60));
        assert!(!day.applies(0, 18 * 60));
        assert!(!day.applies(1, 12 * 60));
        // Overnight, from Monday 23:00 to Tuesday 06:00.
        let night = rule(&[0], 23 * 60, 6 * 60, 0);
        assert!(night.applies(0, 23 * 60 + 30));
        assert!(night.applies(1, 5 * 60));
        assert!(!night.applies(1, 23 * 60 + 30));
        assert!(!night.applies(0, 5 * 60));
        let weekend = rule(&[5, 6], 0, 0, 7);
        assert!(weekend.applies(6, 0) && weekend.applies(5, 1439) && !weekend.applies(4, 600));

        let settings = Settings { global_speed_limit: 50, speed_schedule: vec![day, weekend], ..Settings::default() };
        assert_eq!(settings.speed_limit_at(0, 600), (100, true));
        assert_eq!(settings.speed_limit_at(6, 600), (7, true));
        assert_eq!(settings.speed_limit_at(2, 600), (50, false));
    }

    #[test]
    fn files_are_sorted_into_category_folders() {
        let downloads = std::env::temp_dir().join("Downloads");
        let elsewhere = std::env::temp_dir().join("Films");
        let mut settings = Settings { default_folder: downloads.clone(), ..Settings::default() };
        for (name, folder) in [
            ("a.zip", "Compressed"),
            ("a.PDF", "Documents"),
            ("a.mp3", "Music"),
            ("a.mkv", "Video"),
            ("a.exe", "Programs"),
            ("a.jpg", "Images"),
            ("a.tar.gz", "Compressed"),
        ] {
            assert_eq!(settings.auto_folder_for(name), downloads.join(folder), "{name}");
        }
        assert_eq!(settings.auto_folder_for("a.unknown"), downloads);
        assert_eq!(settings.auto_folder_for("no extension"), downloads);
        assert_eq!(settings.download_folders().len(), 7);

        let video = settings.categories.iter_mut().find(|c| c.name == "Video").unwrap();
        video.folder = Some(elsewhere.clone());
        assert_eq!(settings.auto_folder_for("a.mkv"), elsewhere);
        settings.category_subfolders = false;
        assert_eq!(settings.auto_folder_for("a.mkv"), downloads);
        assert_eq!(settings.download_folders(), [downloads]);
    }

    #[test]
    fn older_settings_are_switched_to_category_folders_once() {
        let mut old: Settings = serde_json::from_str(r#"{"category_subfolders":false,"default_connections":4}"#).unwrap();
        assert_eq!(old.upgrade(), Some(0));
        assert!(old.category_subfolders);
        assert_eq!(old.default_connections, 4);
        // Whoever turns it off after that keeps it off.
        old.category_subfolders = false;
        let mut saved: Settings = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(saved.upgrade(), None);
        assert!(!saved.category_subfolders);
    }

    #[test]
    fn reserving_the_space_is_turned_off_once() {
        let mut old: Settings = serde_json::from_str(r#"{"version":1,"category_subfolders":false,"preallocate":true}"#).unwrap();
        assert_eq!(old.upgrade(), Some(1));
        assert!(!old.preallocate && !old.category_subfolders, "nothing else changes");
        old.preallocate = true;
        assert_eq!(old.upgrade(), None);
        assert!(old.preallocate, "whoever wants it keeps it");
    }

    #[test]
    fn updates_come_from_the_renamed_repository() {
        let repo = |repo: &str| {
            let updates = UpdateSettings { repo: repo.into(), ..UpdateSettings::default() };
            Settings { updates, ..Settings::default() }.sanitized().updates.repo
        };
        assert_eq!(repo(OLD_UPDATE_REPO), DEFAULT_UPDATE_REPO);
        assert_eq!(repo("somebody/else"), "somebody/else");
    }

    #[test]
    fn values_are_brought_into_range() {
        let settings = Settings {
            default_connections: 1000,
            min_part_size: 1,
            categories: vec![
                Category { name: "a/b:c".into(), extensions: vec![" .ZIP".into(), "a-b".into()], folder: Some("relative".into()) },
                Category::new("  ", &["x"]),
            ],
            updates: UpdateSettings { repo: " /".into(), ..UpdateSettings::default() },
            ..Settings::default()
        }
        .sanitized();
        assert_eq!((settings.default_connections, settings.min_part_size), (MAX_CONNECTIONS, 1024));
        assert_eq!(settings.categories, [Category::new("b_c", &["zip"])]);
        assert_eq!(settings.updates.repo, DEFAULT_UPDATE_REPO);
    }
}
