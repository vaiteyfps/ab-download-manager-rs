//! Windows integration: native-messaging registration for the browser extension and
//! "start with Windows". Everything is per-user (HKCU); no administrator rights needed.

use std::path::{Path, PathBuf};

pub const HOST_NAME: &str = "com.abdownloadmanager";
const CHROME_ORIGIN: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
const FIREFOX_ID: &str = "firefox-integration@abdownloadmanager.com";
const RUN_VALUE: &str = "AB Download Manager RS";

/// Registry keys browsers read native-messaging hosts from (Chromium family, then Firefox).
const CHROMIUM_KEYS: &[&str] = &[
    r"Software\Google\Chrome\NativeMessagingHosts",
    r"Software\Chromium\NativeMessagingHosts",
    r"Software\Microsoft\Edge\NativeMessagingHosts",
    r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts",
];
const FIREFOX_KEYS: &[&str] = &[r"Software\Mozilla\NativeMessagingHosts"];

pub fn host_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let host = exe.with_file_name(if cfg!(windows) { "abdm-native-host.exe" } else { "abdm-native-host" });
    host.is_file().then_some(host)
}

fn manifests_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("native-messaging")
}

/// Register (or, with `enabled == false`, unregister) the native-messaging host so the
/// extension can start the app when it is closed. Returns a short status for logs.
pub fn sync_native_host(data_dir: &Path, enabled: bool) -> Result<&'static str, String> {
    let dir = manifests_dir(data_dir);
    let chrome = dir.join("chrome.json");
    let firefox = dir.join("firefox.json");
    let host = match host_exe() {
        Some(h) if enabled => h,
        _ => {
            for k in CHROMIUM_KEYS {
                reg::remove_if_ours(k, HOST_NAME, &chrome);
            }
            for k in FIREFOX_KEYS {
                reg::remove_if_ours(k, HOST_NAME, &firefox);
            }
            return Ok(if enabled { "native host not installed next to the app" } else { "unregistered" });
        }
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let base = serde_json::json!({
        "name": HOST_NAME,
        "description": "AB Download Manager RS",
        "path": host,
        "type": "stdio",
    });
    let mut c = base.clone();
    c["allowed_origins"] = serde_json::json!([CHROME_ORIGIN]);
    let mut f = base;
    f["allowed_extensions"] = serde_json::json!([FIREFOX_ID]);
    write_if_changed(&chrome, &serde_json::to_vec_pretty(&c).unwrap_or_default())?;
    write_if_changed(&firefox, &serde_json::to_vec_pretty(&f).unwrap_or_default())?;
    for k in CHROMIUM_KEYS {
        reg::set_if_free(k, HOST_NAME, &chrome);
    }
    for k in FIREFOX_KEYS {
        reg::set_if_free(k, HOST_NAME, &firefox);
    }
    Ok("registered")
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Register (or remove) the `abdm://` link handler for this copy of the app. Another
/// program's registration is left alone, unless its program no longer exists.
pub fn sync_deep_link(enabled: bool) -> Result<&'static str, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let command = format!("\"{}\" \"%1\"", exe.display());
    if enabled {
        reg::set_protocol(crate::deeplink::SCHEME, &command, &exe.to_string_lossy())
    } else {
        reg::remove_protocol_if_ours(crate::deeplink::SCHEME, &command);
        Ok("unregistered")
    }
}

/// Torrents were removed in 0.7.0: take back the `magnet:` link handler and the `.torrent`
/// "Open with" entry that earlier versions added, but only where they start this app.
pub fn remove_torrent_registrations() {
    reg::remove_protocol_if_ours_any("magnet");
    reg::remove_open_with_if_ours("torrent", "ABDMRS.torrent");
}

/// Start the app (hidden, in the notification area) when the user signs in.
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    reg::set_run(RUN_VALUE, enabled)
}

#[cfg(windows)]
mod reg {
    use std::path::Path;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    fn current(parent: &str, name: &str) -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"{parent}\{name}")).ok()?.get_value::<String, _>("").ok()
    }

    /// Point the browser at our manifest, unless another installed program owns the name
    /// (e.g. the original AB Download Manager): then leave it alone.
    pub fn set_if_free(parent: &str, name: &str, manifest: &Path) {
        let ours = manifest.to_string_lossy().to_string();
        match current(parent, name) {
            Some(v) if v.eq_ignore_ascii_case(&ours) => return,
            Some(v) if Path::new(&v).is_file() => {
                tracing::warn!(r"HKCU\{parent}\{name} belongs to another program ({v}); not changed");
                return;
            }
            _ => {}
        }
        let r = RegKey::predef(HKEY_CURRENT_USER).create_subkey(format!(r"{parent}\{name}")).and_then(|(k, _)| k.set_value("", &ours));
        if let Err(e) = r {
            tracing::warn!(r"could not register HKCU\{parent}\{name}: {e}");
        }
    }

    pub fn remove_if_ours(parent: &str, name: &str, manifest: &Path) {
        if current(parent, name).is_some_and(|v| v.eq_ignore_ascii_case(&manifest.to_string_lossy())) {
            if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(parent, KEY_READ | KEY_WRITE) {
                let _ = k.delete_subkey_all(name);
            }
        }
    }

    fn protocol_command(scheme: &str) -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(format!(r"Software\Classes\{scheme}\shell\open\command"))
            .ok()?
            .get_value::<String, _>("")
            .ok()
    }

    /// The program a protocol command line starts (`"C:\x\app.exe" "%1"` -> `C:\x\app.exe`).
    fn command_program(cmd: &str) -> String {
        let cmd = cmd.trim();
        match cmd.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
            None => cmd.split_whitespace().next().unwrap_or("").to_string(),
        }
    }

    pub fn set_protocol(scheme: &str, command: &str, exe: &str) -> Result<&'static str, String> {
        if let Some(existing) = protocol_command(scheme) {
            if existing == command {
                return Ok("registered");
            }
            let program = command_program(&existing);
            let is_our_app = Path::new(&program).file_name().is_some_and(|n| n.eq_ignore_ascii_case("abdm-app.exe"));
            if Path::new(&program).is_file() && !is_our_app {
                return Ok("owned by another program; not changed");
            }
        }
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let set = || -> std::io::Result<()> {
            let (k, _) = root.create_subkey(format!(r"Software\Classes\{scheme}"))?;
            k.set_value("", &"URL:AB Download Manager RS")?;
            k.set_value("URL Protocol", &"")?;
            let (icon, _) = k.create_subkey("DefaultIcon")?;
            icon.set_value("", &format!("\"{exe}\",0"))?;
            let (cmd, _) = k.create_subkey(r"shell\open\command")?;
            cmd.set_value("", &command)
        };
        set().map_err(|e| e.to_string())?;
        Ok("registered")
    }

    pub fn remove_protocol_if_ours(scheme: &str, command: &str) {
        if protocol_command(scheme).as_deref() == Some(command) {
            if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Classes", KEY_READ | KEY_WRITE) {
                let _ = k.delete_subkey_all(scheme);
            }
        }
    }

    /// Remove a link handler that any copy of this app registered (an older install path too).
    pub fn remove_protocol_if_ours_any(scheme: &str) {
        if protocol_command(scheme).is_some_and(|c| is_our_command(&c)) {
            if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Classes", KEY_READ | KEY_WRITE) {
                let _ = k.delete_subkey_all(scheme);
            }
        }
    }

    /// Remove this app's "Open with" entry for `.<ext>` files.
    pub fn remove_open_with_if_ours(ext: &str, progid: &str) {
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let command: Option<String> =
            root.open_subkey(format!(r"Software\Classes\{progid}\shell\open\command")).ok().and_then(|k| k.get_value("").ok());
        if !command.is_some_and(|c| is_our_command(&c)) {
            return;
        }
        if let Ok(k) = root.open_subkey_with_flags(r"Software\Classes", KEY_READ | KEY_WRITE) {
            let _ = k.delete_subkey_all(progid);
        }
        if let Ok(k) = root.open_subkey_with_flags(format!(r"Software\Classes\.{ext}\OpenWithProgids"), KEY_READ | KEY_WRITE) {
            let _ = k.delete_value(progid);
        }
    }

    fn is_our_command(command: &str) -> bool {
        Path::new(&command_program(command)).file_name().is_some_and(|n| n.eq_ignore_ascii_case("abdm-app.exe"))
    }

    pub fn set_run(value: &str, enabled: bool) -> Result<(), String> {
        let (run, _) =
            RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run").map_err(|e| e.to_string())?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            run.set_value(value, &format!("\"{}\" --background", exe.display())).map_err(|e| e.to_string())
        } else {
            match run.delete_value(value) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(not(windows))]
mod reg {
    use std::path::Path;
    pub fn set_if_free(_: &str, _: &str, _: &Path) {}
    pub fn remove_if_ours(_: &str, _: &str, _: &Path) {}
    pub fn set_protocol(_: &str, _: &str, _: &str) -> Result<&'static str, String> {
        Ok("not supported on this platform")
    }
    pub fn remove_protocol_if_ours(_: &str, _: &str) {}
    pub fn remove_protocol_if_ours_any(_: &str) {}
    pub fn remove_open_with_if_ours(_: &str, _: &str) {}
    pub fn set_run(_: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
}

/// Windows 11 or later (build 22000+), where the Mica backdrop exists.
pub fn is_windows_11() -> bool {
    #[cfg(windows)]
    {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
        key.ok()
            .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber").ok())
            .and_then(|b| b.trim().parse::<u32>().ok())
            .is_some_and(|b| b >= 22000)
    }
    #[cfg(not(windows))]
    false
}
