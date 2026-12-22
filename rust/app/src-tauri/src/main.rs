#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! The desktop app. Tauri runs the process (notification-area icon, notifications, single
//! instance, `abdm://` links); every window is native (Slint, see `ui`), so there is no web
//! view and the app stays small in memory.

use abdm_core::{DownloadId, DownloadKind, DownloadManager, DownloadSnapshot, ManagerEvent, NewDownload, Settings};
use abdm_integration::{
    AddDownloadsRequest, ApiQueue, BoxFuture, IntegrationHandler, NewDownloadTask, RecentRequests, ServerConfig, ServerHandle,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
mod clipboard;
mod deeplink;
mod system;
mod ui;
mod updater;

use abdm_core::DownloadStatus;
use std::collections::HashMap;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

type CmdResult<T> = Result<T, String>;

pub struct AppState {
    pub manager: Arc<DownloadManager>,
    server: tokio::sync::Mutex<Option<ServerHandle>>,
    integration_status: Mutex<String>,
    pub updates: Arc<updater::UpdateState>,
    when_done: Mutex<PowerAction>,
    /// Bumped to cancel a running countdown.
    power_generation: AtomicU64,
    /// Extension requests already received (over HTTP or `abdm://`), to skip repeats.
    recent: Arc<RecentRequests>,
}

/// What to do once every download has finished. One-shot: it goes back to `Nothing` after
/// it runs or is cancelled, so the PC never shuts down by surprise days later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PowerAction {
    #[default]
    Nothing,
    Sleep,
    Hibernate,
    Shutdown,
}

impl PowerAction {
    fn verb(self) -> &'static str {
        match self {
            PowerAction::Nothing => "",
            PowerAction::Sleep => "The PC will go to sleep",
            PowerAction::Hibernate => "The PC will hibernate",
            PowerAction::Shutdown => "The PC will shut down",
        }
    }
    pub fn index(self) -> i32 {
        match self {
            PowerAction::Nothing => 0,
            PowerAction::Sleep => 1,
            PowerAction::Hibernate => 2,
            PowerAction::Shutdown => 3,
        }
    }
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => PowerAction::Sleep,
            2 => PowerAction::Hibernate,
            3 => PowerAction::Shutdown,
            _ => PowerAction::Nothing,
        }
    }
}

/// Seconds the user has to cancel a sleep / hibernate / shutdown.
const POWER_COUNTDOWN_SECS: u64 = 60;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn state(app: &AppHandle) -> tauri::State<'_, AppState> {
    app.state::<AppState>()
}

// ------------------------------------------------------------------ files (paths come from the manager, never from a window)

/// The path of a finished file, if it may be opened.
pub fn finished_file(app: &AppHandle, id: DownloadId) -> CmdResult<PathBuf> {
    let item = state(app).manager.item(id).ok_or("download not found")?;
    if item.status != DownloadStatus::Completed {
        return Err("the download is not finished yet".into());
    }
    if matches!(item.scan, Some(abdm_core::scan::ScanResult::Threat(_))) {
        return Err("Microsoft Defender found a threat in this file".into());
    }
    let path = item.final_path();
    if !path.exists() {
        return Err("The file is no longer in its folder. It was moved, renamed or deleted.".into());
    }
    Ok(path)
}

pub fn open_file(app: &AppHandle, id: DownloadId) -> CmdResult<()> {
    app.opener().open_path(finished_file(app, id)?.to_string_lossy(), None::<&str>).map_err(err)
}

pub fn show_in_folder(app: &AppHandle, id: DownloadId) -> CmdResult<()> {
    let item = state(app).manager.item(id).ok_or("download not found")?;
    let path = if item.final_path().exists() { item.final_path() } else { item.temp_path() };
    if path.exists() {
        app.opener().reveal_item_in_dir(path).map_err(err)
    } else {
        app.opener().open_path(item.folder.to_string_lossy(), None::<&str>).map_err(err)
    }
}

/// Show what a finished archive was extracted to.
pub fn open_extracted(app: &AppHandle, id: DownloadId) -> CmdResult<()> {
    let item = state(app).manager.item(id).ok_or("download not found")?;
    match item.extracted {
        Some(abdm_core::extract::ExtractResult::Extracted(p)) if p.exists() => app.opener().reveal_item_in_dir(p).map_err(err),
        _ => Err("the extracted files are no longer there".into()),
    }
}

// ------------------------------------------------------------------ settings

/// Save settings and apply what changed outside the manager (Windows registrations, the
/// browser integration server, the clipboard watcher).
pub async fn save_settings(app: &AppHandle, settings: Settings) -> CmdResult<Settings> {
    let st = state(app);
    abdm_core::update::validate_repo(settings.updates.repo.trim().trim_matches('/')).map_err(err)?;
    let before = st.manager.settings();
    let saved = st.manager.update_settings(settings).map_err(err)?;
    if !saved.app.clipboard_watch {
        ui::clip_hide();
    }
    if sandboxed() {
        // Nothing outside its own data folder.
        return Ok(saved);
    }
    if before.app.start_with_windows != saved.app.start_with_windows {
        system::set_autostart(saved.app.start_with_windows).map_err(|e| format!("start with Windows: {e}"))?;
    }
    if before.app.deep_links != saved.app.deep_links {
        sync_deep_link(saved.app.deep_links);
    }
    if before.integration.enabled != saved.integration.enabled {
        sync_native_host(&st.manager);
    }
    let (b, a) = (&before.integration, &saved.integration);
    if b.enabled != a.enabled || b.port != a.port || b.api_key != a.api_key || b.api_key_enforced != a.api_key_enforced {
        restart_integration(app).await;
    }
    Ok(saved)
}

pub fn when_done(app: &AppHandle) -> PowerAction {
    state(app).when_done.lock().map(|a| *a).unwrap_or_default()
}

pub fn set_when_done(app: &AppHandle, action: PowerAction) {
    if let Ok(mut a) = state(app).when_done.lock() {
        *a = action;
    }
    ui::when_done_changed(action);
}

pub fn cancel_power_action(app: &AppHandle) {
    state(app).power_generation.fetch_add(1, Ordering::SeqCst);
    ui::power_cancelled();
}

pub fn integration_status(app: &AppHandle) -> String {
    state(app).integration_status.lock().map(|s| s.clone()).unwrap_or_default()
}

/// The `abdm://` link the app was started with (or a second launch passed on). Only `argv[1]`
/// counts, so a crafted link cannot smuggle in extra options.
fn launch_arg<S: AsRef<str>>(args: &[S]) -> Option<String> {
    let a = args.get(1)?.as_ref();
    deeplink::is_deep_link(a).then(|| a.to_string())
}

// ------------------------------------------------------------------ integration

struct Handler {
    app: AppHandle,
    manager: Arc<DownloadManager>,
}

/// A link from the browser, an `abdm://` link or the clipboard, waiting for the user.
#[derive(Debug, Clone, Default, Serialize)]
pub struct IncomingItem {
    pub link: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub download_page: Option<String>,
    pub suggested_name: Option<String>,
    /// "http" or "hls"
    pub kind: String,
}

/// Only web addresses are downloads (magnet links and other schemes are not).
pub fn is_web_link(link: &str) -> bool {
    url::Url::parse(link.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

pub fn kind_of(s: &str) -> Option<DownloadKind> {
    if s.eq_ignore_ascii_case("http") {
        Some(DownloadKind::Http)
    } else if s.eq_ignore_ascii_case("hls") {
        Some(DownloadKind::Hls)
    } else {
        None
    }
}

impl IntegrationHandler for Handler {
    fn add_by_gui(&self, req: AddDownloadsRequest) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let items: Vec<IncomingItem> = req
                .items
                .into_iter()
                .filter(|i| {
                    let ok = kind_of(&i.kind).is_some() && is_web_link(&i.link);
                    if !ok {
                        tracing::warn!("skipping an unsupported {} link from the browser", i.kind);
                    }
                    ok
                })
                .map(|i| IncomingItem {
                    kind: i.kind.to_ascii_lowercase(),
                    link: i.link,
                    headers: i.headers.unwrap_or_default(),
                    download_page: i.download_page,
                    suggested_name: i.suggested_name,
                })
                .collect();
            if items.is_empty() {
                return Err("no supported links".into());
            }
            if req.options.silent_add {
                let requests = items
                    .into_iter()
                    .map(|i| NewDownload {
                        link: i.link,
                        headers: i.headers,
                        download_page: i.download_page,
                        name: i.suggested_name,
                        start: req.options.silent_start,
                        kind: kind_of(&i.kind),
                        ..Default::default()
                    })
                    .collect();
                let added: Result<Vec<_>, _> = self.manager.add_all(requests).into_iter().collect();
                return added.map(|_| ()).map_err(err);
            }
            // Let the user review the links: "Download File Info" for one, a list for more.
            deliver_incoming(&self.app, items);
            Ok(())
        })
    }

    fn list_queues(&self) -> Vec<ApiQueue> {
        self.manager.queues().into_iter().map(|q| ApiQueue { id: q.id, name: q.name }).collect()
    }

    fn add_download(&self, task: NewDownloadTask) -> BoxFuture<'_, Result<u64, String>> {
        Box::pin(async move {
            let Some(kind) = kind_of(&task.download_source.kind) else {
                return Err("unsupported download type".into());
            };
            let start_queue = task.start_queue && task.queue_id.is_some();
            let id = self
                .manager
                .add(NewDownload {
                    link: task.download_source.link,
                    headers: task.download_source.headers.unwrap_or_default(),
                    download_page: task.download_source.download_page,
                    folder: task.folder.map(PathBuf::from),
                    name: task.name.or(task.download_source.suggested_name),
                    queue_id: task.queue_id,
                    start: task.start_download && !start_queue,
                    kind: Some(kind),
                    ..Default::default()
                })
                .map_err(err)?;
            if let (true, Some(q)) = (start_queue, task.queue_id) {
                self.manager.start_queue(q).map_err(err)?;
            }
            Ok(id)
        })
    }
}

async fn restart_integration(app: &AppHandle) {
    let st = state(app);
    let mut server = st.server.lock().await;
    if let Some(s) = server.take() {
        s.stop().await;
    }
    let cfg = st.manager.settings().integration;
    let status = if !cfg.enabled {
        "Browser integration is off".to_string()
    } else {
        let handler = Arc::new(Handler { app: app.clone(), manager: st.manager.clone() });
        let config = ServerConfig {
            port: cfg.port,
            api_key: cfg.api_key.clone(),
            api_key_enforced: cfg.api_key_enforced,
            recent: st.recent.clone(),
        };
        match abdm_integration::start(config, handler).await {
            Ok(h) => {
                let s = format!("Browser integration on 127.0.0.1:{}", h.addr.port());
                *server = Some(h);
                s
            }
            Err(e) => format!("Browser integration failed on port {}: {e}", cfg.port),
        }
    };
    tracing::info!("{status}");
    if let Ok(mut s) = st.integration_status.lock() {
        *s = status.clone();
    }
    ui::integration_status(status);
}

/// Let the user confirm links: one opens "Download File Info", several a list to pick from.
pub fn deliver_incoming(_app: &AppHandle, items: Vec<IncomingItem>) {
    ui::incoming(items);
}

fn handle_deep_link(app: &AppHandle, link: String) {
    let st = state(app);
    if !st.manager.settings().app.deep_links {
        tracing::warn!("ignoring an abdm:// link: deep links are turned off in Options");
        return;
    }
    let req = match deeplink::parse(&link) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("invalid abdm:// link: {e}");
            ui::show_main();
            let _ = app.notification().builder().title("Could not open link").body(format!("The abdm:// link is not valid: {e}")).show();
            return;
        }
    };
    // The extension falls back to an abdm:// link when its direct request failed or timed
    // out; if that request did reach us, this is the same click again.
    let request_id = req.request_id.clone();
    if !st.recent.first_time(request_id.as_deref()) {
        tracing::info!("ignoring an abdm:// link for a request that already arrived");
        return;
    }
    let recent = st.recent.clone();
    let handler = Handler { app: app.clone(), manager: st.manager.clone() };
    tauri::async_runtime::spawn(async move {
        if let Err(e) = handler.add_by_gui(req).await {
            recent.forget(request_id.as_deref());
            tracing::warn!("abdm:// link: {e}");
        }
    });
}

fn sync_deep_link(enabled: bool) {
    match system::sync_deep_link(enabled) {
        Ok(s) => tracing::info!("abdm:// links: {s}"),
        Err(e) => tracing::warn!("abdm:// links: {e}"),
    }
}

/// A side-by-side copy (built with another identifier, so it has its own data) that
/// registers nothing with Windows or the browsers, opens no API port and never updates
/// itself. Debug builds become one with `ABDM_PREVIEW` set when run; the UI prototype is
/// built with `ABDM_PROTOTYPE` set (official builds never set it).
pub fn sandboxed() -> bool {
    option_env!("ABDM_PROTOTYPE").is_some() || (cfg!(debug_assertions) && std::env::var_os("ABDM_PREVIEW").is_some())
}

/// The prototype's first run: a few downloads to play with (not started).
fn seed_prototype(manager: &Arc<DownloadManager>) {
    if !manager.list().is_empty() {
        return;
    }
    let links = [
        "https://www.7-zip.org/a/7z2409-x64.exe",
        "https://www.w3.org/WAI/ER/tests/xhtml/testfiles/resources/pdf/dummy.pdf",
        "https://nbg1-speed.hetzner.com/100MB.bin",
        "https://nbg1-speed.hetzner.com/1GB.bin",
        "https://download.blender.org/release/Blender4.2/blender-4.2.3-windows-x64.msi",
        "https://releases.ubuntu.com/24.04/ubuntu-24.04.1-desktop-amd64.iso",
    ];
    for link in links {
        let req = abdm_core::NewDownload { link: link.into(), ..Default::default() };
        if let Err(e) = manager.add(req) {
            tracing::warn!("prototype sample {link}: {e}");
        }
    }
    // The real app already watches the clipboard; two popups for one copy would be noise.
    let mut s = manager.settings();
    s.app.clipboard_watch = false;
    if let Err(e) = manager.update_settings(s) {
        tracing::warn!("prototype settings: {e}");
    }
}

fn sync_native_host(manager: &DownloadManager) {
    let enabled = manager.settings().integration.enabled;
    match system::sync_native_host(manager.data_dir(), enabled) {
        Ok(s) => tracing::info!("browser native messaging: {s}"),
        Err(e) => tracing::warn!("browser native messaging: {e}"),
    }
}

/// A Windows notification.
pub fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    tauri::async_runtime::spawn_blocking(move || {
        let shown = ui::app().notification().builder().title(title).body(body).show();
        if let Err(e) = shown {
            tracing::debug!("notification failed: {e}");
        }
    });
}

/// Finds the downloads that just finished or failed. Updates come in batches, so a small
/// file may never have been seen running: what counts is that this attempt was not over yet
/// the last time.
struct Endings(HashMap<DownloadId, (DownloadStatus, i64)>);

impl Endings {
    fn new(now: &[DownloadSnapshot]) -> Self {
        Self(now.iter().map(|s| (s.id, (s.status, s.last_try))).collect())
    }

    fn update(&mut self, snaps: &[DownloadSnapshot]) -> Vec<DownloadSnapshot> {
        snaps
            .iter()
            .filter(|s| {
                let now = (s.status, s.last_try);
                let before = self.0.insert(s.id, now);
                matches!(s.status, DownloadStatus::Completed | DownloadStatus::Error) && before != Some(now)
            })
            .cloned()
            .collect()
    }

    fn removed(&mut self, id: DownloadId) {
        self.0.remove(&id);
    }
}

/// Every download has finished: play the sound and run the chosen power action after a
/// countdown the user can cancel.
fn all_done(app: &AppHandle) {
    let st = state(app);
    if st.manager.settings().app.sound_when_done {
        abdm_core::sys::notification_sound();
    }
    let action = st.when_done.lock().map(|mut a| std::mem::take(&mut *a)).unwrap_or_default();
    if action == PowerAction::Nothing {
        return;
    }
    ui::when_done_changed(PowerAction::Nothing);
    let generation = st.power_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = app
        .notification()
        .builder()
        .title("All downloads finished")
        .body(format!("{} in {POWER_COUNTDOWN_SECS} seconds unless you cancel.", action.verb()))
        .show();
    ui::power_countdown(action.verb().to_string(), POWER_COUNTDOWN_SECS);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(POWER_COUNTDOWN_SECS)).await;
        let st = state(&app);
        ui::power_cancelled();
        // Cancelled, or something new started downloading meanwhile.
        if st.power_generation.load(Ordering::SeqCst) != generation || !st.manager.is_idle() {
            return;
        }
        st.manager.shutdown().await;
        tracing::info!("all downloads finished: {action:?}");
        let result = tauri::async_runtime::spawn_blocking(move || match action {
            PowerAction::Sleep => abdm_core::sys::suspend(false),
            PowerAction::Hibernate => abdm_core::sys::suspend(true),
            PowerAction::Shutdown => abdm_core::sys::shut_down(),
            PowerAction::Nothing => Ok(()),
        })
        .await;
        if let Ok(Err(e)) = result {
            tracing::warn!("{action:?} failed: {e}");
            let _ = app.notification().builder().title("Could not change power state").body(format!("{}: {e}", action.verb())).show();
        }
    });
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Open AB Download Manager", true, None::<&str>)?;
    let add = MenuItem::with_id(app, "add", "Add new download…", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause_all", "Stop all downloads", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Exit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &add, &sep, &pause, &sep2, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip(if sandboxed() { "AB Download Manager (prototype)" } else { "AB Download Manager" })
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id.as_ref() {
            "show" => ui::show_main(),
            "add" => ui::add_url(),
            "pause_all" => state(app).manager.pause_all(),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|_tray, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                ui::show_main();
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Forward engine events to the windows, batched to at most ~3 updates per second.
fn forward_events(app: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let mut rx = manager.subscribe();
        let mut changed = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut queues = false;
        let mut settings = false;
        let mut endings = Endings::new(&manager.list());
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(ManagerEvent::Changed(id)) => { changed.insert(id); }
                    Ok(ManagerEvent::Removed(id)) => { changed.remove(&id); removed.insert(id); }
                    Ok(ManagerEvent::QueuesChanged) => queues = true,
                    Ok(ManagerEvent::SettingsChanged) => settings = true,
                    Ok(ManagerEvent::AllDone) => all_done(&app),
                    Ok(ManagerEvent::SpeedLimitChanged) => ui::speed_limit(manager.speed_limit_now()),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        changed.extend(manager.list().into_iter().map(|s| s.id));
                        queues = true;
                    }
                    Err(_) => return,
                },
                _ = tick.tick() => {
                    if !changed.is_empty() || !removed.is_empty() {
                        let snaps: Vec<_> = changed.iter().filter_map(|id| manager.get(*id)).collect();
                        changed.clear();
                        let ended = endings.update(&snaps);
                        for id in &removed {
                            endings.removed(*id);
                        }
                        ui::downloads_ended(ended);
                        ui::downloads_changed(snaps, std::mem::take(&mut removed).into_iter().collect());
                    }
                    if std::mem::take(&mut queues) {
                        ui::queues_changed(manager.queues());
                    }
                    if std::mem::take(&mut settings) {
                        ui::settings_changed(manager.settings());
                    }
                }
            }
        }
    });
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    tauri::Builder::default()
        // A second launch shows the running app instead of opening the same data twice.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(link) = launch_arg(&args) {
                handle_deep_link(app, link);
            } else if !args.iter().any(|a| a == "--background") {
                // The browser host starts us with --background: it only needs the API running.
                ui::show_main();
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let manager = tauri::async_runtime::block_on(async { DownloadManager::open(data_dir) })?;
            // First launch: create an API key so headless/script use works out of the box.
            let mut s = manager.settings();
            if s.integration.api_key.is_empty() {
                s.integration.api_key = abdm_integration::generate_api_key();
                manager.update_settings(s)?;
            }
            app.manage(AppState {
                manager: manager.clone(),
                server: tokio::sync::Mutex::new(None),
                integration_status: Mutex::new(String::new()),
                updates: Arc::new(updater::UpdateState::default()),
                when_done: Mutex::new(PowerAction::Nothing),
                power_generation: AtomicU64::new(0),
                recent: Arc::default(),
            });
            app.manage(clipboard::ClipState::default());
            let preview = sandboxed();
            if preview {
                seed_prototype(&manager);
            }
            let args: Vec<String> = std::env::args().collect();
            ui::start(app.handle().clone());
            clipboard::spawn(app.handle().clone());
            if !preview {
                sync_native_host(&manager);
                sync_deep_link(manager.settings().app.deep_links);
                system::remove_torrent_registrations();
            }
            if !preview && manager.settings().app.start_with_windows {
                // Keep the Run entry pointing at this copy of the app (e.g. after an update).
                let _ = system::set_autostart(true);
            }
            forward_events(app.handle().clone(), manager);
            build_tray(app)?;
            if let Some(link) = launch_arg(&args) {
                handle_deep_link(app.handle(), link);
            } else if !args.iter().any(|a| a == "--background") {
                ui::show_main();
            }
            if !preview {
                let st = state(app.handle());
                updater::spawn_background(app.handle().clone(), st.manager.clone(), st.updates.clone());
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move { restart_integration(&handle).await });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build the app")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
                // Quitting always goes through `exit` (Exit in a menu, closing the window
                // without close-to-tray, installing an update), which sets a code.
                if code.is_none() {
                    api.prevent_exit();
                    return;
                }
                // Save progress of running downloads before exiting.
                ui::stop();
                tauri::async_runtime::block_on(state(app).manager.shutdown());
            }
        });
}

/// A plain download for tests.
#[cfg(test)]
fn test_snapshot() -> DownloadSnapshot {
    DownloadSnapshot {
        id: 1,
        name: "file.zip".into(),
        folder: "C:\\Downloads".into(),
        link: "https://example.com/file.zip".into(),
        status: DownloadStatus::Added,
        error: None,
        error_code: None,
        queued: false,
        by_queue: false,
        content_length: Some(100),
        downloaded: 0,
        speed: 0,
        eta_seconds: None,
        resume_support: None,
        connections: 8,
        active_connections: 0,
        speed_limit: 0,
        queue_id: 0,
        date_added: 1,
        complete_time: None,
        last_try: 1,
        kind: DownloadKind::Http,
        segments: None,
        parts: Vec::new(),
        parts_busy: Vec::new(),
        scan: None,
        scanning: false,
        extracting: false,
        extract: false,
        extracted: None,
        media_format: None,
        processing: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ending_is_noticed_once() {
        let mut s = test_snapshot();
        s.status = DownloadStatus::Completed;
        // Finished before this start of the app: old news.
        let mut e = Endings::new(std::slice::from_ref(&s));
        assert!(e.update(std::slice::from_ref(&s)).is_empty());
        // A small file that was added and finished between two updates.
        s.id = 2;
        assert_eq!(e.update(std::slice::from_ref(&s)).len(), 1);
        assert!(e.update(std::slice::from_ref(&s)).is_empty());
        // Running, then failed.
        s.id = 3;
        s.status = DownloadStatus::Downloading;
        assert!(e.update(std::slice::from_ref(&s)).is_empty());
        s.status = DownloadStatus::Error;
        assert_eq!(e.update(std::slice::from_ref(&s)).len(), 1);
        // Tried again, and failed again before the next update.
        s.last_try += 5;
        assert_eq!(e.update(std::slice::from_ref(&s)).len(), 1);
        assert!(e.update(std::slice::from_ref(&s)).is_empty());
        // Paused is not an ending.
        s.status = DownloadStatus::Paused;
        assert!(e.update(std::slice::from_ref(&s)).is_empty());
    }

    #[test]
    fn launch_argument_kinds() {
        assert_eq!(launch_arg(&["app.exe", "abdm://add?data=x"]).as_deref(), Some("abdm://add?data=x"));
        // Only the first argument counts; magnet links and files are not opened any more.
        assert!(launch_arg(&["app.exe", "--background", "abdm://add?data=x"]).is_none());
        assert!(launch_arg(&["app.exe", "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"]).is_none());
        assert!(launch_arg(&["app.exe", "C:\\Windows\\notepad.exe"]).is_none());
        assert!(!is_web_link("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_web_link("file:///C:/Windows/notepad.exe"));
        assert!(is_web_link("https://example.com/a.zip") && is_web_link(" http://example.com/a.zip "));
    }

    #[test]
    fn power_action_indexes() {
        for a in [PowerAction::Nothing, PowerAction::Sleep, PowerAction::Hibernate, PowerAction::Shutdown] {
            assert_eq!(PowerAction::from_index(a.index()), a);
        }
        assert_eq!(PowerAction::from_index(99), PowerAction::Nothing);
    }
}
