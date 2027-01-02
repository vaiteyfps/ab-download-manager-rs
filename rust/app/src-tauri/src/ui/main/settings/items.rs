//! The settings that are a single row: what each one is called, and where its value is.

use crate::ui::generated::Section;
use crate::ui::text;
use abdm_core::{Animations, MAX_CONNECTIONS, ProxyMode, Settings, Theme};
use url::Url;

/// One setting.
pub(super) struct Item {
    /// Stands above it, if it begins a new group.
    pub(super) group: Option<&'static str>,
    pub(super) title: &'static str,
    pub(super) hint: &'static str,
    pub(super) control: Control,
    /// Without this it has no effect.
    pub(super) needs: Option<fn(&Settings) -> bool>,
}

/// How a setting is changed.
#[derive(Clone, Copy)]
pub(super) enum Control {
    Toggle {
        get: fn(&Settings) -> bool,
        set: fn(&mut Settings, bool),
    },
    /// One of a few words.
    Choice {
        options: &'static [&'static str],
        get: fn(&Settings) -> usize,
        set: fn(&mut Settings, usize),
    },
    Stepper {
        range: RangeOf,
        get: fn(&Settings) -> u32,
        set: fn(&mut Settings, u32),
    },
    /// Something to type in. `check` says what is wrong with it.
    Text {
        kind: TextKind,
        placeholder: &'static str,
        get: fn(&Settings) -> String,
        check: fn(&str) -> Result<(), &'static str>,
        set: fn(&mut Settings, &str),
    },
    /// The folder for downloads.
    Folder,
}

#[derive(Clone, Copy)]
pub(super) struct RangeOf {
    pub(super) from: u32,
    pub(super) to: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextKind {
    Plain,
    /// A password. It is not shown.
    Secret,
    /// A number, in this unit.
    Number(&'static str),
}

impl Item {
    const fn new(title: &'static str, hint: &'static str, control: Control) -> Self {
        Self { group: None, title, hint, control, needs: None }
    }

    const fn toggle(title: &'static str, hint: &'static str, get: fn(&Settings) -> bool, set: fn(&mut Settings, bool)) -> Self {
        Self::new(title, hint, Control::Toggle { get, set })
    }

    const fn under(self, group: &'static str) -> Self {
        Self { group: Some(group), ..self }
    }

    const fn needs(self, needs: fn(&Settings) -> bool) -> Self {
        Self { needs: Some(needs), ..self }
    }
}

pub(super) fn of(section: Section) -> &'static [Item] {
    match section {
        Section::General => GENERAL,
        Section::Folders => FOLDERS,
        Section::Downloads => DOWNLOADS,
        Section::Speed => SPEED,
        Section::Connection => CONNECTION,
        Section::Video => VIDEO,
        Section::Browser => BROWSER,
        Section::Updates => UPDATES,
    }
}

const TOOLS: &str = "add resume stop all delete info schedule startq stopq options";

pub(crate) fn toolbar(value: &str) -> Option<Vec<i32>> {
    let mut ids = Vec::new();
    if value.len() > 256 {
        return None;
    }
    for word in value.split_ascii_whitespace() {
        let index = i32::try_from(TOOLS.split_ascii_whitespace().position(|t| t.eq_ignore_ascii_case(word))?).ok()?;
        if ids.contains(&index) {
            return None;
        }
        ids.push(index);
    }
    Some(if ids.is_empty() { (0..10).collect() } else { ids })
}

pub(crate) fn accent(value: &str) -> Option<u32> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

const GENERAL: &[Item] = &[
    Item::new(
        "Theme",
        "",
        Control::Choice {
            options: &["Windows", "Light", "Dark", "Blood", "Classic", "OLED"],
            get: |settings| match settings.app.theme {
                Theme::System => 0,
                Theme::Light => 1,
                Theme::Dark => 2,
                Theme::Blood => 3,
                Theme::Classic => 4,
                Theme::Oled => 5,
            },
            set: |settings, choice| {
                settings.app.theme = [Theme::System, Theme::Light, Theme::Dark, Theme::Blood, Theme::Classic, Theme::Oled]
                    .get(choice)
                    .copied()
                    .unwrap_or_default();
            },
        },
    )
    .under("Look"),
    Item::new(
        "Accent color",
        "Use #RRGGBB or clear to restore the theme color.",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "#00B8A9",
            get: |s| s.app.accent.clone(),
            check: |v| if v.trim().is_empty() || accent(v).is_some() { Ok(()) } else { Err("Enter a color like #00B8A9.") },
            set: |s, v| v.trim().clone_into(&mut s.app.accent),
        },
    ),
    Item::new(
        "Animations",
        "Choose Full to see them here even if they are off in Windows.",
        Control::Choice {
            options: &["Like Windows", "Full", "Reduced"],
            get: |s| match s.app.animations {
                Animations::Undecided | Animations::Windows => 0,
                Animations::Full => 1,
                Animations::Reduced => 2,
            },
            set: |s, choice| {
                s.app.animations = [Animations::Windows, Animations::Full, Animations::Reduced].get(choice).copied().unwrap_or_default();
            },
        },
    ),
    Item::new(
        "Classic toolbar",
        "Choose and order buttons from add resume stop all delete info schedule startq stopq options. Clear to reset.",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "add resume stop options",
            get: |s| s.app.toolbar.clone(),
            check: |v| toolbar(v).map(|_| ()).ok_or("Use each button name at most once."),
            set: |s, v| v.trim().clone_into(&mut s.app.toolbar),
        },
    ),
    Item::toggle(
        "Keep running when the window is closed",
        "The app stays in the notification area, ready for your browser.",
        |settings| settings.app.close_to_tray,
        |settings, on| settings.app.close_to_tray = on,
    )
    .under("Start and close"),
    Item::toggle(
        "Start with Windows",
        "Quietly, in the notification area.",
        |settings| settings.app.start_with_windows,
        |settings, on| settings.app.start_with_windows = on,
    ),
    Item::toggle(
        "Go on with downloads after a restart",
        "What was running when the app was closed goes on by itself. What you paused stays paused.",
        |settings| settings.app.go_on_at_start,
        |settings, on| settings.app.go_on_at_start = on,
    ),
    Item::toggle(
        "Offer to download links you copy",
        "Links to files and to videos. What you copy never leaves this PC.",
        |settings| settings.app.clipboard_watch,
        |settings, on| settings.app.clipboard_watch = on,
    )
    .under("Links"),
    Item::toggle(
        "Open abdm:// links",
        "The app always asks before it adds anything.",
        |settings| settings.app.deep_links,
        |settings, on| settings.app.deep_links = on,
    ),
    Item::toggle(
        "Show the progress of each download in its own window",
        "For the downloads you start yourself.",
        |settings| settings.app.progress_window,
        |settings, on| settings.app.progress_window = on,
    )
    .under("Windows and news"),
    Item::toggle(
        "Show a window when a download has finished or failed",
        "Never over a game or a presentation.",
        |settings| settings.app.complete_window,
        |settings, on| settings.app.complete_window = on,
    ),
    Item::toggle(
        "Notify me when a download finishes",
        "",
        |settings| settings.app.notify_on_complete,
        |settings, on| settings.app.notify_on_complete = on,
    ),
    Item::toggle(
        "Notify me when a download fails",
        "",
        |settings| settings.app.notify_on_error,
        |settings, on| settings.app.notify_on_error = on,
    ),
    Item::toggle(
        "Play a sound when all downloads are finished",
        "",
        |settings| settings.app.sound_when_done,
        |settings, on| settings.app.sound_when_done = on,
    ),
];

const FOLDERS: &[Item] = &[
    Item::new("Downloads go to", "", Control::Folder).under("Where files go"),
    Item::toggle(
        "Sort downloads into folders",
        "Compressed, Documents, Music, Video, Programs and so on, each in its own folder.",
        |settings| settings.category_subfolders,
        |settings, on| settings.category_subfolders = on,
    ),
];

const DOWNLOADS: &[Item] = &[
    Item::new(
        "Connections per download",
        "More of them are often faster. Some servers do not like many.",
        Control::Stepper {
            range: RangeOf { from: 1, to: MAX_CONNECTIONS },
            get: |settings| settings.default_connections,
            set: |settings, count| settings.default_connections = count,
        },
    )
    .under("Speed"),
    Item::toggle(
        "Keep every connection busy",
        "One that is finished takes over half of what another one still has to do.",
        |settings| settings.dynamic_part_creation,
        |settings, on| settings.dynamic_part_creation = on,
    ),
    Item::toggle(
        "Extract archives when they are finished",
        "zip, 7z, rar and tar, each into a folder with its name.",
        |settings| settings.extract.enabled,
        |settings, on| settings.extract.enabled = on,
    )
    .under("Archives"),
    Item::toggle(
        "Delete the archive after that",
        "Only if everything in it could be extracted.",
        |settings| settings.extract.delete_archive,
        |settings, on| settings.extract.delete_archive = on,
    )
    .needs(|settings| settings.extract.enabled),
    Item::toggle(
        "Scan finished files for viruses",
        "With Microsoft Defender, before you open them.",
        |settings| settings.scan_downloads,
        |settings, on| settings.scan_downloads = on,
    )
    .under("Safety"),
    Item::toggle(
        "Mark files as from the internet",
        "Windows is more careful with them then.",
        |settings| settings.mark_of_the_web,
        |settings, on| settings.mark_of_the_web = on,
    ),
    Item::toggle(
        "Reserve the disk space at the start",
        "Only useful when the disk is nearly full: Windows then writes large files twice.",
        |settings| settings.preallocate,
        |settings, on| settings.preallocate = on,
    )
    .under("Disk and energy"),
    Item::new(
        "Always keep this much disk space free",
        "Downloads stop before there is less.",
        Control::Text {
            kind: TextKind::Number("MB"),
            placeholder: "0",
            get: |settings| (settings.min_free_space / MB).to_string(),
            check: is_number,
            set: |settings, text| settings.min_free_space = number(text).saturating_mul(MB),
        },
    ),
    Item::toggle(
        "Keep the PC awake while downloading",
        "The screen may still turn off.",
        |settings| settings.prevent_sleep,
        |settings, on| settings.prevent_sleep = on,
    ),
];

const SPEED: &[Item] = &[Item::new(
    "Limit all downloads together",
    "Leave it empty for no limit.",
    Control::Text {
        kind: TextKind::Number("KB/s"),
        placeholder: "no limit",
        get: |settings| if settings.global_speed_limit > 0 { (settings.global_speed_limit / KB).to_string() } else { String::new() },
        check: is_number,
        set: |settings, text| settings.global_speed_limit = number(text).saturating_mul(KB),
    },
)];

const CONNECTION: &[Item] = &[
    Item::new(
        "Tries after an error",
        "How often a connection is tried again before the download fails.",
        Control::Stepper {
            range: RangeOf { from: 0, to: 100 },
            get: |settings| settings.max_retries,
            set: |settings, count| settings.max_retries = count,
        },
    )
    .under("Connections"),
    Item::new(
        "Smallest part",
        "Files are not split into parts smaller than this.",
        Control::Text {
            kind: TextKind::Number("KB"),
            placeholder: "512",
            get: |settings| (settings.min_part_size / KB).to_string(),
            check: |text| match text::parse_number(text) {
                Some(1..) => Ok(()),
                _ => Err("A number from 1."),
            },
            set: |settings, text| settings.min_part_size = number(text).saturating_mul(KB),
        },
    ),
    Item::new(
        "Browser name",
        "What servers are told about this app (the user agent).",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "the app's own",
            get: |settings| settings.default_user_agent.clone().unwrap_or_default(),
            check: |text| if text.chars().any(char::is_control) { Err("One line of text.") } else { Ok(()) },
            set: |settings, text| settings.default_user_agent = Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        },
    ),
    Item::new(
        "Proxy",
        "",
        Control::Choice {
            options: &["Windows", "None", "This one"],
            get: |settings| match settings.proxy.mode {
                ProxyMode::System => 0,
                ProxyMode::None => 1,
                ProxyMode::Manual => 2,
            },
            set: |settings, choice| {
                settings.proxy.mode = [ProxyMode::System, ProxyMode::None, ProxyMode::Manual].get(choice).copied().unwrap_or_default();
            },
        },
    )
    .under("Proxy"),
    Item::new(
        "Address",
        "For example socks5h://127.0.0.1:1080. It is used as soon as there is one.",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "http://proxy:8080",
            get: |settings| settings.proxy.url.clone(),
            check: is_proxy,
            set: |settings, text| {
                text.trim().clone_into(&mut settings.proxy.url);
                settings.proxy.mode = ProxyMode::Manual;
            },
        },
    )
    .needs(has_own_proxy),
    Item::new(
        "User name",
        "",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "",
            get: |settings| settings.proxy.username.clone(),
            check: anything,
            set: |settings, text| text.clone_into(&mut settings.proxy.username),
        },
    )
    .needs(has_own_proxy),
    Item::new(
        "Password",
        "",
        Control::Text {
            kind: TextKind::Secret,
            placeholder: "",
            get: |settings| settings.proxy.password.clone(),
            check: anything,
            set: |settings, text| text.clone_into(&mut settings.proxy.password),
        },
    )
    .needs(has_own_proxy),
];

const VIDEO: &[Item] = &[Item::toggle(
    "Keep yt-dlp up to date",
    "Video sites change often. The app looks at most once a day, when you add a video.",
    |settings| settings.media.auto_update,
    |settings, on| settings.media.auto_update = on,
)
.under("Options")];

const BROWSER: &[Item] = &[
    Item::toggle(
        "Take downloads from the browser extension",
        "Only programs on this PC can reach the app.",
        |settings| settings.integration.enabled,
        |settings, on| settings.integration.enabled = on,
    ),
    Item::new(
        "Port",
        "The extension uses the same one.",
        Control::Text {
            kind: TextKind::Number(""),
            placeholder: "15151",
            get: |settings| settings.integration.port.to_string(),
            check: |text| match text::parse_number(text) {
                Some(1024..=65535) => Ok(()),
                _ => Err("A number from 1024 to 65535."),
            },
            set: |settings, text| {
                if let Ok(port) = u16::try_from(number(text)) {
                    settings.integration.port = port;
                }
            },
        },
    )
    .needs(|settings| settings.integration.enabled),
    Item::toggle(
        "Ask for the API key every time",
        "Then the key below also belongs into the settings of the extension. In Firefox it always does if downloads are to be added silently; in Chrome and Edge that works without it.",
        |settings| settings.integration.api_key_enforced,
        |settings, on| settings.integration.api_key_enforced = on,
    )
    .needs(|settings| settings.integration.enabled),
];

const UPDATES: &[Item] = &[
    Item::toggle(
        "Look for updates by itself",
        "Twice a day. An update is only installed if its publisher signed it.",
        |settings| settings.updates.auto_check,
        |settings, on| settings.updates.auto_check = on,
    )
    .under("Updates"),
    Item::new(
        "Repository",
        "Where updates come from, on GitHub.",
        Control::Text {
            kind: TextKind::Plain,
            placeholder: "owner/name",
            get: |settings| settings.updates.repo.clone(),
            check: anything,
            set: |settings, text| text.trim().clone_into(&mut settings.updates.repo),
        },
    ),
    Item::new(
        "GitHub token",
        "Only needed while the repository is private.",
        Control::Text {
            kind: TextKind::Secret,
            placeholder: "",
            get: |settings| settings.updates.token.clone(),
            check: anything,
            set: |settings, text| text.trim().clone_into(&mut settings.updates.token),
        },
    ),
];

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;

fn number(text: &str) -> u64 {
    text::parse_number(text).unwrap_or(0)
}

fn is_number(text: &str) -> Result<(), &'static str> {
    text::parse_number(text).map(drop).ok_or("A whole number.")
}

#[expect(clippy::unnecessary_wraps, reason = "it is one of several checks")]
fn anything(_: &str) -> Result<(), &'static str> {
    Ok(())
}

fn is_proxy(address: &str) -> Result<(), &'static str> {
    let url = Url::parse(address.trim()).ok();
    let is_known = |url: &Url| matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") && url.host_str().is_some();
    url.filter(is_known).map(drop).ok_or("An address like http://proxy:8080 or socks5h://127.0.0.1:1080.")
}

fn has_own_proxy(settings: &Settings) -> bool {
    settings.proxy.mode == ProxyMode::Manual
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTIONS: [Section; 8] = [
        Section::General,
        Section::Folders,
        Section::Downloads,
        Section::Speed,
        Section::Connection,
        Section::Video,
        Section::Browser,
        Section::Updates,
    ];

    fn all() -> impl Iterator<Item = &'static Item> {
        SECTIONS.into_iter().flat_map(of)
    }

    #[test]
    fn toolbar_order_and_color_are_validated() {
        assert_eq!(toolbar("options Add stop"), Some(vec![9, 0, 2]));
        assert_eq!(toolbar(""), Some((0..10).collect()));
        assert_eq!(toolbar("add ADD"), None);
        assert_eq!(toolbar("unknown"), None);
        assert_eq!(accent("#00B8a9"), Some(0x0000_b8a9));
        assert_eq!(accent("#12a"), None);
        assert_eq!(accent("#ggffff"), None);
    }

    #[test]
    fn every_setting_changes_only_itself() {
        let start = Settings::default();
        let mut seen: Vec<Settings> = vec![start.clone()];
        for item in all() {
            let mut settings = start.clone();
            match item.control {
                Control::Toggle { get, set } => {
                    let on = get(&settings);
                    set(&mut settings, !on);
                    assert_ne!(get(&settings), on, "{}", item.title);
                }
                Control::Choice { options, get, set } => {
                    for choice in (0..options.len()).rev() {
                        set(&mut settings, choice);
                        assert_eq!(get(&settings), choice, "{}", item.title);
                    }
                    set(&mut settings, options.len() - 1);
                }
                Control::Stepper { range, get, set } => {
                    set(&mut settings, range.to);
                    assert_eq!(get(&settings), range.to, "{}", item.title);
                }
                Control::Text { kind, get, check, set, .. } => {
                    let text = match kind {
                        TextKind::Number(_) => "4321",
                        _ if item.title == "Address" => "http://proxy:8080",
                        _ if item.title == "Accent color" => "#22CCAA",
                        _ if item.title == "Classic toolbar" => "resume add options",
                        _ => "some text",
                    };
                    assert_eq!(check(text), Ok(()), "{}", item.title);
                    set(&mut settings, text);
                    assert_eq!(get(&settings), text, "{}", item.title);
                }
                Control::Folder => continue,
            }
            assert!(!seen.contains(&settings), "{} changes what another one does", item.title);
            seen.push(settings);
        }
    }

    /// The app only knows the official extension by its name in Chrome and Edge.
    #[test]
    fn the_browser_page_says_that_firefox_needs_the_key() {
        assert!(
            BROWSER.iter().any(|item| item.title.contains("API key") && item.hint.contains("Firefox") && item.hint.contains("silently"))
        );
    }

    #[test]
    fn what_cannot_be_used_is_refused() {
        let check = |title: &str, text: &str| {
            let item = all().find(|item| item.title == title).unwrap();
            let Control::Text { check, .. } = item.control else { panic!("{title} is not typed in") };
            check(text).is_ok()
        };
        assert!(check("Port", "15151") && !check("Port", "80") && !check("Port", "65536") && !check("Port", ""));
        assert!(check("Address", "socks5h://127.0.0.1:1080") && !check("Address", "ftp://x") && !check("Address", ""));
        assert!(check("Smallest part", "1") && !check("Smallest part", "0"));
        assert!(check("Limit all downloads together", "") && !check("Limit all downloads together", "fast"));
        assert!(!check("Browser name", "two\nlines"));
    }
}
