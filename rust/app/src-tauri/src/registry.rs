//! What the app registers with Windows: the program that lets browsers start it, `abdm://` links,
//! and its start when the user signs in.
//!
//! All of it is only for this user, so it needs no administrator. An entry that belongs to another
//! program is never changed, as long as that program is still there.

use crate::deeplink;
use abdm_integration::{CHROME_EXTENSION, FIREFOX_EXTENSION};
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS};

const APP_NAME: &str = "Vaitex";
const APP_PROGRAM: &str = "vaitex.exe";
/// What the program was called until 0.12.1.
const OLD_PROGRAM: &str = "abdm-app.exe";
const HOST_PROGRAM: &str = "abdm-native-host.exe";
/// The name the browser extension calls for.
const HOST_NAME: &str = "com.abdownloadmanager";

const CLASSES: &str = r"Software\Classes";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Browsers of one kind, which read the same description of the host program.
struct BrowserFamily {
    /// The file with the description.
    file: &'static str,
    /// Which extension may use the host, in the words of these browsers.
    allowed: (&'static str, &'static str),
    /// Where they look for host programs.
    keys: &'static [&'static str],
}

const BROWSERS: [BrowserFamily; 2] = [
    BrowserFamily {
        file: "chrome.json",
        allowed: ("allowed_origins", CHROME_EXTENSION),
        keys: &[
            r"Software\Google\Chrome\NativeMessagingHosts",
            r"Software\Chromium\NativeMessagingHosts",
            r"Software\Microsoft\Edge\NativeMessagingHosts",
            r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts",
        ],
    },
    BrowserFamily {
        file: "firefox.json",
        allowed: ("allowed_extensions", FIREFOX_EXTENSION),
        keys: &[r"Software\Mozilla\NativeMessagingHosts"],
    },
];

/// The part of the registry that belongs to the user.
pub(crate) struct Registry(RegKey);

impl Registry {
    pub(crate) fn of_user() -> Self {
        Self(RegKey::predef(HKEY_CURRENT_USER))
    }

    /// Let the browser extension start the app when it is closed, or take that back.
    pub(crate) fn sync_browser_host(&self, data_dir: &Path, wanted: bool) {
        let host = std::env::current_exe().ok().map(|app| app.with_file_name(HOST_PROGRAM)).filter(|host| wanted && host.is_file());
        if wanted && host.is_none() {
            tracing::warn!("{HOST_PROGRAM} is not next to the app: browsers cannot start it");
        }
        for family in &BROWSERS {
            let file = data_dir.join("native-messaging").join(family.file);
            if let Err(e) = self.sync_family(family, &file, host.as_deref()) {
                tracing::warn!("browsers cannot start the app ({}): {e}", family.file);
            }
        }
    }

    fn sync_family(&self, family: &BrowserFamily, file: &Path, host: Option<&Path>) -> io::Result<()> {
        if let Some(host) = host {
            write_if_new(file, &description(family, host))?;
        }
        let ours = file.to_string_lossy();
        for parent in family.keys {
            let key = format!(r"{parent}\{HOST_NAME}");
            let entry = self.text(&key, "");
            let is_ours = entry.as_deref().is_some_and(|entry| entry.eq_ignore_ascii_case(&ours));
            match host {
                Some(_) if is_ours => {}
                Some(_) if entry.as_deref().is_some_and(|entry| Path::new(entry).is_file()) => {
                    tracing::warn!("{key} belongs to another program and stays as it is");
                }
                Some(_) => self.0.create_subkey(&key)?.0.set_value("", &ours.as_ref())?,
                None if is_ours => self.delete(&key)?,
                None => {}
            }
        }
        Ok(())
    }

    /// Open `abdm://` links with this copy of the app, or no longer.
    pub(crate) fn sync_links(&self, wanted: bool) {
        let result = std::env::current_exe().and_then(|app| self.sync_links_of(&app, wanted));
        if let Err(e) = result {
            tracing::warn!("abdm:// links could not be registered: {e}");
        }
    }

    fn sync_links_of(&self, app: &Path, wanted: bool) -> io::Result<()> {
        let key = format!(r"{CLASSES}\{}", deeplink::SCHEME);
        let command = format!("\"{}\" \"%1\"", app.display());
        let entry = self.command_of(&key);
        let is_same = entry.as_deref() == Some(&command);
        if !wanted {
            return if is_same { self.delete(&key) } else { Ok(()) };
        }
        if is_same {
            return Ok(());
        }
        if entry.is_some_and(|entry| !is_this_app(&entry) && program_of(&entry).is_file()) {
            tracing::warn!("abdm:// links belong to another program and stay as they are");
            return Ok(());
        }
        let (link, _) = self.0.create_subkey(&key)?;
        link.set_value("", &format!("URL:{APP_NAME}"))?;
        link.set_value("URL Protocol", &"")?;
        link.create_subkey("DefaultIcon")?.0.set_value("", &format!("\"{}\",0", app.display()))?;
        link.create_subkey(r"shell\open\command")?.0.set_value("", &command)
    }

    /// Start the app, without its window, when the user signs in, or no longer.
    pub(crate) fn set_autostart(&self, wanted: bool) -> io::Result<()> {
        let (run, _) = self.0.create_subkey(RUN)?;
        if wanted {
            return run.set_value(APP_NAME, &format!("\"{}\" --background", std::env::current_exe()?.display()));
        }
        match run.delete_value(APP_NAME) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Versions before 0.7 opened magnet links and torrent files. Take these entries back where
    /// they start this app.
    pub(crate) fn remove_torrent_entries(&self) {
        const FILE_TYPE: &str = "ABDMRS.torrent";
        for class in ["magnet", FILE_TYPE] {
            let key = format!(r"{CLASSES}\{class}");
            if self.command_of(&key).is_some_and(|command| is_this_app(&command)) && self.delete(&key).is_ok() && class == FILE_TYPE {
                let open_with = self.0.open_subkey_with_flags(format!(r"{CLASSES}\.torrent\OpenWithProgids"), KEY_ALL_ACCESS);
                let _ = open_with.and_then(|key| key.delete_value(FILE_TYPE));
            }
        }
    }

    fn text(&self, key: &str, name: &str) -> Option<String> {
        self.0.open_subkey(key).ok()?.get_value(name).ok()
    }

    /// The command that opens something of a class.
    fn command_of(&self, class: &str) -> Option<String> {
        self.text(&format!(r"{class}\shell\open\command"), "")
    }

    /// Delete a key with everything in it.
    fn delete(&self, key: &str) -> io::Result<()> {
        self.0.delete_subkey_all(key)
    }
}

/// What the browsers read about the host program.
fn description(family: &BrowserFamily, host: &Path) -> String {
    let (allowed, extension) = family.allowed;
    let text = json!({ "name": HOST_NAME, "description": APP_NAME, "path": host, "type": "stdio", allowed: [extension] });
    format!("{text:#}")
}

fn write_if_new(file: &Path, text: &str) -> io::Result<()> {
    if std::fs::read(file).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, text)
}

/// The program that a command starts: `C:\x\app.exe` in `"C:\x\app.exe" "%1"`.
fn program_of(command: &str) -> PathBuf {
    let command = command.trim();
    let program = match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => command.split_whitespace().next(),
    };
    program.unwrap_or_default().into()
}

/// Whether a command starts this app, or a copy of it in another folder.
fn is_this_app(command: &str) -> bool {
    program_of(command).file_name().is_some_and(|name| [APP_PROGRAM, OLD_PROGRAM].iter().any(|program| name.eq_ignore_ascii_case(program)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key that stands for the user's part of the registry, and is deleted at the end.
    struct Scratch(Registry, String);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = format!(r"Software\abdm-rs-tests\{name}-{}", std::process::id());
            Self(Registry(Registry::of_user().0.create_subkey(&path).unwrap().0), path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            Registry::of_user().delete(&self.1).unwrap();
        }
    }

    #[test]
    fn browsers_find_the_host_and_lose_it_again() {
        let (scratch, dir) = (Scratch::new("host"), tempfile::tempdir().unwrap());
        let registry = &scratch.0;
        let [chrome, _] = &BROWSERS;
        let (file, host, other) =
            (dir.path().join("native-messaging").join("chrome.json"), dir.path().join("host.exe"), dir.path().join("other.json"));
        let entries = || chrome.keys.iter().map(|key| registry.text(&format!(r"{key}\{HOST_NAME}"), "")).collect::<Vec<_>>();
        // One browser is used by another program, and one by a program that is gone.
        std::fs::write(&other, "{}").unwrap();
        for (key, value) in chrome.keys.iter().zip([other.to_str().unwrap(), r"C:\gone\host.json"]) {
            registry.0.create_subkey(format!(r"{key}\{HOST_NAME}")).unwrap().0.set_value("", &value).unwrap();
        }

        registry.sync_family(chrome, &file, Some(&host)).unwrap();
        let ours = Some(file.to_str().unwrap().to_owned());
        assert_eq!(entries(), [Some(other.to_str().unwrap().to_owned()), ours.clone(), ours.clone(), ours]);
        let text: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((text["name"].as_str(), text["path"].as_str()), (Some(HOST_NAME), host.to_str()));
        assert_eq!(text["allowed_origins"][0], chrome.allowed.1);

        registry.sync_family(chrome, &file, None).unwrap();
        assert_eq!(entries(), [Some(other.to_str().unwrap().to_owned()), None, None, None]);
    }

    #[test]
    fn links_of_other_programs_are_left_alone() {
        let (scratch, dir) = (Scratch::new("links"), tempfile::tempdir().unwrap());
        let registry = &scratch.0;
        let key = format!(r"{CLASSES}\{}", deeplink::SCHEME);
        let app = Path::new(r"C:\Program Files\x\vaitex.exe");
        let ours = r#""C:\Program Files\x\vaitex.exe" "%1""#;

        registry.sync_links_of(app, true).unwrap();
        assert_eq!(registry.command_of(&key).as_deref(), Some(ours));
        assert_eq!(registry.text(&key, "URL Protocol").as_deref(), Some(""));
        registry.sync_links_of(app, false).unwrap();
        assert_eq!(registry.command_of(&key), None);

        let other = dir.path().join("other.exe");
        let set =
            |command: &str| registry.0.create_subkey(format!(r"{key}\shell\open\command")).unwrap().0.set_value("", &command).unwrap();
        let command = format!("\"{}\" \"%1\"", other.display());
        std::fs::write(&other, "").unwrap();
        set(&command);
        registry.sync_links_of(app, true).unwrap();
        registry.sync_links_of(app, false).unwrap();
        assert_eq!(registry.command_of(&key).as_deref(), Some(command.as_str()));
        // Once that program is gone, nobody else opens the links.
        std::fs::remove_file(&other).unwrap();
        registry.sync_links_of(app, true).unwrap();
        assert_eq!(registry.command_of(&key).as_deref(), Some(ours));
    }

    #[test]
    fn old_torrent_entries_of_this_app_are_removed() {
        let scratch = Scratch::new("torrent");
        let registry = &scratch.0;
        let set = |class: &str, command: &str| {
            registry.0.create_subkey(format!(r"{CLASSES}\{class}\shell\open\command")).unwrap().0.set_value("", &command).unwrap();
        };
        let open_with = registry.0.create_subkey(format!(r"{CLASSES}\.torrent\OpenWithProgids")).unwrap().0;
        for name in ["ABDMRS.torrent", "other"] {
            open_with.set_value(name, &"").unwrap();
        }
        set("magnet", r#""C:\other\client.exe" "%1""#);
        set("ABDMRS.torrent", r#""C:\old\abdm-app.exe" "%1""#);
        registry.remove_torrent_entries();
        assert!(registry.command_of(&format!(r"{CLASSES}\magnet")).is_some(), "another program's");
        assert!(registry.command_of(&format!(r"{CLASSES}\ABDMRS.torrent")).is_none());
        let names: Vec<String> = open_with.enum_values().map(|value| value.unwrap().0).collect();
        assert_eq!(names, ["other"]);
        set("magnet", r#""C:\old\ABDM-App.exe" "%1""#);
        registry.remove_torrent_entries();
        assert!(registry.command_of(&format!(r"{CLASSES}\magnet")).is_none());
    }

    #[test]
    fn links_go_on_from_the_old_name() {
        for (command, is_ours) in [
            (r#""C:\old\ABDM-App.exe" "%1""#, true),
            (r#""C:\new\Vaitex.exe" "%1""#, true),
            (r#""C:\new\vaitex-blood.exe" "%1""#, false),
            (r#""C:\old\abdm-blood.exe" "%1""#, false),
        ] {
            assert_eq!(is_this_app(command), is_ours, "{command}");
        }
    }

    #[test]
    fn programs_in_commands() {
        for (command, program) in [(r#" "C:\a b\x.exe" "%1""#, r"C:\a b\x.exe"), (r"C:\x.exe %1", r"C:\x.exe"), ("", "")] {
            assert_eq!(program_of(command), Path::new(program));
        }
    }
}
