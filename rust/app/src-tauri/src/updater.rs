//! Checks for, downloads and installs signed updates (see `abdm_core::update`).

use abdm_core::update::{self, Source, UpdateInfo};
use abdm_core::DownloadManager;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tauri_plugin_notification::NotificationExt;

/// The publisher's Ed25519 key; only manifests signed with its private half are installed.
/// (Created with `abdm-release keygen`; the private key stays on the publisher's PC.)
pub const PUBLIC_KEY: &str = "08fa20992e5787293c952ab455dd4b2be49dcbefe013b4838dc6c70e40401d53";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);
const TEMP_PREFIX: &str = "abdm-rs-update-";

#[derive(Default)]
pub struct UpdateState {
    available: Mutex<Option<UpdateInfo>>,
    notified_version: Mutex<Option<String>>,
    installing: AtomicBool,
    last_status: Mutex<String>,
}

#[derive(Clone, serde::Serialize)]
pub struct UpdateStatus {
    pub current: String,
    pub available: Option<UpdateInfo>,
    pub message: String,
    pub installing: bool,
}

impl UpdateState {
    pub fn status(&self) -> UpdateStatus {
        UpdateStatus {
            current: VERSION.into(),
            available: self.available.lock().ok().and_then(|a| a.clone()),
            message: self.last_status.lock().map(|s| s.clone()).unwrap_or_default(),
            installing: self.installing.load(Ordering::Relaxed),
        }
    }
    fn set_message(&self, m: impl Into<String>) {
        if let Ok(mut s) = self.last_status.lock() {
            *s = m.into();
        }
    }
}

fn source_and_client(manager: &DownloadManager) -> Result<(Source, reqwest::Client), String> {
    let s = manager.settings();
    let source = Source::github(&s.updates.repo, &s.updates.token).map_err(|e| e.to_string())?;
    let client = abdm_core::http::build_client(&s.proxy).map_err(|e| e.to_string())?;
    Ok((source, client))
}

/// Check now; remembers and announces a newer version.
pub async fn check(app: &AppHandle, manager: &DownloadManager, state: &UpdateState) -> Result<Option<UpdateInfo>, String> {
    let key = update::parse_public_key(PUBLIC_KEY).map_err(|e| e.to_string())?;
    let (source, client) = source_and_client(manager)?;
    let result = tokio::time::timeout(Duration::from_secs(60), update::check(&client, &source, VERSION, &key))
        .await
        .map_err(|_| "timed out".to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    match &result {
        Ok(Some(info)) => {
            state.set_message(format!("Version {} is available", info.version));
            *state.available.lock().map_err(|_| "poisoned")? = Some(info.clone());
            let first_time = {
                let mut n = state.notified_version.lock().map_err(|_| "poisoned")?;
                let first = n.as_deref() != Some(info.version.as_str());
                *n = Some(info.version.clone());
                first
            };
            let _ = app.emit("update-available", info.clone());
            if first_time {
                let _ = app
                    .notification()
                    .builder()
                    .title("Update available")
                    .body(format!("AB Download Manager RS {} is ready to install (Settings → General).", info.version))
                    .show();
            }
        }
        Ok(None) => {
            state.set_message(format!("Up to date (version {VERSION})"));
            *state.available.lock().map_err(|_| "poisoned")? = None;
        }
        Err(e) => state.set_message(format!("Update check failed: {e}")),
    }
    result
}

/// Periodic background checks (when enabled in settings).
pub fn spawn_background(app: AppHandle, manager: Arc<DownloadManager>, state: Arc<UpdateState>) {
    cleanup_old_downloads();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        let mut last: Option<Instant> = None;
        loop {
            let due = last.is_none_or(|t| t.elapsed() >= CHECK_EVERY);
            if due && manager.settings().updates.auto_check && !state.installing.load(Ordering::Relaxed) {
                if let Err(e) = check(&app, &manager, &state).await {
                    tracing::info!("update check: {e}");
                }
                last = Some(Instant::now());
            }
            // Wake up regularly so turning the setting on takes effect without a restart.
            tokio::time::sleep(Duration::from_secs(15 * 60)).await;
        }
    });
}

/// Download, verify and run the installer, then quit so it can replace the app.
pub async fn install(app: &AppHandle, manager: &DownloadManager, state: &UpdateState) -> Result<(), String> {
    if state.installing.swap(true, Ordering::SeqCst) {
        return Err("an update is already being installed".into());
    }
    let result = install_inner(app, manager, state).await;
    if result.is_err() {
        state.installing.store(false, Ordering::SeqCst);
    }
    result
}

async fn install_inner(app: &AppHandle, manager: &DownloadManager, state: &UpdateState) -> Result<(), String> {
    // Always re-check: the manifest is verified again right before installing.
    let info = check(app, manager, state).await?.ok_or("no newer version is available")?;
    let (source, client) = source_and_client(manager)?;
    let rand = abdm_integration::generate_api_key();
    let dir = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}", &rand[..16]));
    std::fs::create_dir(&dir).map_err(|e| format!("cannot create a download folder: {e}"))?;
    state.set_message(format!("Downloading version {}…", info.version));
    let last_emit = Mutex::new(Instant::now());
    let path = update::download(&client, &source, &info, &dir, |got, total| {
        if let Ok(mut t) = last_emit.lock() {
            if t.elapsed() >= Duration::from_millis(200) || got == total {
                *t = Instant::now();
                let _ = app.emit("update-progress", (got, total));
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    update::verify_file(&path, &info).map_err(|e| e.to_string())?;
    state.set_message(format!("Installing version {}…", info.version));

    // Pause downloads and save their progress; they resume from where they were.
    manager.shutdown().await;
    launch_installer(&path)?;
    tracing::info!("started the installer for {}; exiting", info.version);
    app.exit(0);
    Ok(())
}

#[cfg(windows)]
fn launch_installer(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    // Passive install (progress only), update mode, and restart the app afterwards.
    let args = ["/P", "/UPDATE", "/R"];
    let spawn = |flags: u32| std::process::Command::new(path).args(args).creation_flags(flags).spawn();
    spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| spawn(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
        .map(|_| ())
        .map_err(|e| format!("could not start the installer: {e}"))
}

#[cfg(not(windows))]
fn launch_installer(_: &std::path::Path) -> Result<(), String> {
    Err("updates are only supported on Windows".into())
}

/// Remove installers left from earlier updates.
fn cleanup_old_downloads() {
    if let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(TEMP_PREFIX) && e.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}
