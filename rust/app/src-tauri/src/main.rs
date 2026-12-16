#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use abdm_core::torrent::{TorrentInfo, TorrentSource};
use abdm_core::{
    DownloadId, DownloadKind, DownloadManager, DownloadSnapshot, ManagerEvent, NewDownload, ProbeInfo, Queue, QueueId, Schedule, Settings,
};
use abdm_integration::{
    AddDownloadsRequest, ApiQueue, BoxFuture, IntegrationHandler, NewDownloadTask, RecentRequests, ServerConfig, ServerHandle,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
mod clipboard;
mod deeplink;
mod system;
mod updater;

use abdm_core::DownloadStatus;
use std::collections::HashMap;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

type CmdResult<T> = Result<T, String>;

struct AppState {
    manager: Arc<DownloadManager>,
    server: tokio::sync::Mutex<Option<ServerHandle>>,
    integration_status: Mutex<String>,
    updates: Arc<updater::UpdateState>,
    /// Set once the web view has loaded; links that arrive earlier wait in `pending`.
    ui_ready: std::sync::atomic::AtomicBool,
    pending: Mutex<Vec<Vec<IncomingItem>>>,
    when_done: Mutex<PowerAction>,
    /// Bumped to cancel a running countdown.
    power_generation: std::sync::atomic::AtomicU64,
    /// The main window got the Mica backdrop.
    mica: std::sync::atomic::AtomicBool,
    /// Extension requests already received (over HTTP or `abdm://`), to skip repeats.
    recent: Arc<RecentRequests>,
}

/// What to do once every download has finished. One-shot: it goes back to `Nothing` after
/// it runs or is cancelled, so the PC never shuts down by surprise days later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PowerAction {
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
}

/// Seconds the user has to cancel a sleep / hibernate / shutdown.
const POWER_COUNTDOWN_SECS: u64 = 60;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ------------------------------------------------------------------ downloads

#[tauri::command]
fn list_downloads(st: State<'_, AppState>) -> Vec<DownloadSnapshot> {
    st.manager.list()
}

#[tauri::command]
async fn probe(st: State<'_, AppState>, req: NewDownload) -> CmdResult<ProbeInfo> {
    st.manager.probe(&req).await.map_err(err)
}

#[tauri::command]
fn add_download(st: State<'_, AppState>, req: NewDownload) -> CmdResult<DownloadId> {
    st.manager.add(req).map_err(err)
}

#[tauri::command]
fn start_downloads(st: State<'_, AppState>, ids: Vec<DownloadId>) -> CmdResult<()> {
    ids.into_iter().try_for_each(|id| st.manager.start(id)).map_err(err)
}

#[tauri::command]
fn pause_downloads(st: State<'_, AppState>, ids: Vec<DownloadId>) -> CmdResult<()> {
    ids.into_iter().try_for_each(|id| st.manager.pause(id)).map_err(err)
}

#[tauri::command]
async fn remove_downloads(st: State<'_, AppState>, ids: Vec<DownloadId>, delete_files: bool) -> CmdResult<()> {
    for id in ids {
        st.manager.remove(id, delete_files).await.map_err(err)?;
    }
    Ok(())
}

#[tauri::command]
fn set_speed_limit(st: State<'_, AppState>, id: DownloadId, bytes_per_sec: u64) -> CmdResult<()> {
    st.manager.set_speed_limit(id, bytes_per_sec).map_err(err)
}

#[tauri::command]
fn set_connections(st: State<'_, AppState>, id: DownloadId, connections: u32) -> CmdResult<()> {
    st.manager.set_connections(id, connections).map_err(err)
}

/// Paths come from the manager, never from the web view.
#[tauri::command]
fn open_file(app: AppHandle, st: State<'_, AppState>, id: DownloadId) -> CmdResult<()> {
    let item = st.manager.item(id).ok_or("download not found")?;
    if item.status != abdm_core::DownloadStatus::Completed {
        return Err("the download is not finished yet".into());
    }
    app.opener().open_path(item.final_path().to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
fn show_in_folder(app: AppHandle, st: State<'_, AppState>, id: DownloadId) -> CmdResult<()> {
    let item = st.manager.item(id).ok_or("download not found")?;
    let path = if item.final_path().exists() { item.final_path() } else { item.temp_path() };
    if path.exists() {
        app.opener().reveal_item_in_dir(path).map_err(err)
    } else {
        app.opener().open_path(item.folder.to_string_lossy(), None::<&str>).map_err(err)
    }
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |f| {
        let _ = tx.send(f.and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned()));
    });
    rx.await.ok().flatten()
}

// ------------------------------------------------------------------ queues

#[tauri::command]
fn list_queues(st: State<'_, AppState>) -> Vec<Queue> {
    st.manager.queues()
}

#[tauri::command]
fn create_queue(st: State<'_, AppState>, name: String, max_concurrent: u32) -> CmdResult<QueueId> {
    st.manager.create_queue(&name, max_concurrent).map_err(err)
}

#[tauri::command]
fn update_queue(st: State<'_, AppState>, id: QueueId, name: String, max_concurrent: u32) -> CmdResult<()> {
    st.manager.update_queue(id, &name, max_concurrent).map_err(err)
}

#[tauri::command]
fn set_queue_schedule(st: State<'_, AppState>, id: QueueId, schedule: Schedule) -> CmdResult<()> {
    st.manager.set_queue_schedule(id, schedule).map_err(err)
}

#[tauri::command]
fn delete_queue(st: State<'_, AppState>, id: QueueId) -> CmdResult<()> {
    st.manager.delete_queue(id).map_err(err)
}

#[tauri::command]
fn start_queue(st: State<'_, AppState>, id: QueueId) -> CmdResult<()> {
    st.manager.start_queue(id).map_err(err)
}

#[tauri::command]
fn stop_queue(st: State<'_, AppState>, id: QueueId) -> CmdResult<()> {
    st.manager.stop_queue(id).map_err(err)
}

#[tauri::command]
fn move_to_queue(st: State<'_, AppState>, ids: Vec<DownloadId>, queue: QueueId) -> CmdResult<()> {
    ids.into_iter().try_for_each(|id| st.manager.move_to_queue(id, queue)).map_err(err)
}

// ------------------------------------------------------------------ settings

#[tauri::command]
fn get_settings(st: State<'_, AppState>) -> Settings {
    st.manager.settings()
}

#[tauri::command]
async fn save_settings(app: AppHandle, st: State<'_, AppState>, settings: Settings) -> CmdResult<Settings> {
    abdm_core::update::validate_repo(settings.updates.repo.trim().trim_matches('/')).map_err(err)?;
    let before = st.manager.settings().integration;
    let before_app = st.manager.settings().app;
    let before_torrent = st.manager.settings().torrent;
    let saved = st.manager.update_settings(settings).map_err(err)?;
    if before_app.start_with_windows != saved.app.start_with_windows {
        system::set_autostart(saved.app.start_with_windows).map_err(|e| format!("start with Windows: {e}"))?;
    }
    if before_app.deep_links != saved.app.deep_links {
        sync_deep_link(saved.app.deep_links);
    }
    if before_torrent.magnet_links != saved.torrent.magnet_links {
        sync_magnet(saved.torrent.magnet_links);
    }
    if before.enabled != saved.integration.enabled {
        sync_native_host(&st.manager);
    }
    if before_app.theme != saved.app.theme {
        apply_theme(&app, saved.app.theme);
    }
    if !saved.app.clipboard_watch {
        clipboard::hide(&app);
    }
    let after = &saved.integration;
    if before.enabled != after.enabled
        || before.port != after.port
        || before.api_key != after.api_key
        || before.api_key_enforced != after.api_key_enforced
    {
        restart_integration(&app, &st).await;
    }
    Ok(saved)
}

#[tauri::command]
fn generate_api_key() -> String {
    abdm_integration::generate_api_key()
}

/// Called by the web view once it is listening; returns links that arrived before.
#[tauri::command]
fn frontend_ready(st: State<'_, AppState>) -> Vec<Vec<IncomingItem>> {
    st.ui_ready.store(true, std::sync::atomic::Ordering::SeqCst);
    st.pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default()
}

#[tauri::command]
fn update_status(st: State<'_, AppState>) -> updater::UpdateStatus {
    st.updates.status()
}

#[tauri::command]
async fn check_for_updates(app: AppHandle, st: State<'_, AppState>) -> CmdResult<updater::UpdateStatus> {
    updater::check(&app, &st.manager, &st.updates).await?;
    Ok(st.updates.status())
}

#[tauri::command]
async fn install_update(app: AppHandle, st: State<'_, AppState>) -> CmdResult<()> {
    updater::install(&app, &st.manager, &st.updates).await
}

#[tauri::command]
fn get_when_done(st: State<'_, AppState>) -> PowerAction {
    st.when_done.lock().map(|a| *a).unwrap_or_default()
}

#[tauri::command]
fn set_when_done(st: State<'_, AppState>, action: PowerAction) {
    if let Ok(mut a) = st.when_done.lock() {
        *a = action;
    }
}

#[tauri::command]
fn cancel_power_action(app: AppHandle, st: State<'_, AppState>) {
    st.power_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _ = app.emit("power-cancelled", ());
}

#[tauri::command]
fn integration_status(st: State<'_, AppState>) -> String {
    st.integration_status.lock().map(|s| s.clone()).unwrap_or_default()
}

// ------------------------------------------------------------------ 0.6: duplicates, speed schedule, video sites, archives, clipboard, look

#[tauri::command]
fn find_duplicates(st: State<'_, AppState>, link: String) -> Vec<abdm_core::DuplicateInfo> {
    st.manager.find_duplicates(&link)
}

#[tauri::command]
fn speed_limit_now(st: State<'_, AppState>) -> abdm_core::SpeedLimitNow {
    st.manager.speed_limit_now()
}

#[tauri::command]
async fn probe_media(st: State<'_, AppState>, link: String) -> CmdResult<abdm_core::media::MediaInfo> {
    st.manager.probe_media(&link).await.map_err(err)
}

#[tauri::command]
fn media_tools_status(st: State<'_, AppState>) -> abdm_core::media::ToolsStatus {
    st.manager.media_tools_status()
}

/// Download and verify yt-dlp and FFmpeg; progress goes out as "tools-progress" events.
#[tauri::command]
async fn install_media_tools(app: AppHandle, st: State<'_, AppState>) -> CmdResult<abdm_core::media::ToolsStatus> {
    let progress = move |what: &str, got: u64, total: Option<u64>| {
        let _ = app.emit("tools-progress", (what, got, total));
    };
    st.manager.install_media_tools(&progress).await.map_err(err)
}

#[tauri::command]
async fn uninstall_media_tools(st: State<'_, AppState>) -> CmdResult<()> {
    st.manager.uninstall_media_tools().await.map_err(err)
}

/// Show what a finished archive was extracted to (the path comes from the manager).
#[tauri::command]
fn open_extracted(app: AppHandle, st: State<'_, AppState>, id: DownloadId) -> CmdResult<()> {
    let item = st.manager.item(id).ok_or("download not found")?;
    match item.extracted {
        Some(abdm_core::extract::ExtractResult::Extracted(p)) if p.exists() => app.opener().reveal_item_in_dir(p).map_err(err),
        _ => Err("the extracted files are no longer there".into()),
    }
}

#[derive(Serialize)]
struct UiEnv {
    /// The window has the Windows 11 Mica backdrop (the page can be see-through).
    mica: bool,
    version: &'static str,
}

#[tauri::command]
fn ui_env(st: State<'_, AppState>) -> UiEnv {
    UiEnv { mica: st.mica.load(std::sync::atomic::Ordering::SeqCst), version: env!("CARGO_PKG_VERSION") }
}

fn apply_theme(app: &AppHandle, theme: abdm_core::Theme) {
    app.set_theme(match theme {
        abdm_core::Theme::System => None,
        abdm_core::Theme::Dark => Some(tauri::Theme::Dark),
        abdm_core::Theme::Light => Some(tauri::Theme::Light),
    });
}

/// The Windows 11 Mica backdrop behind the main window (Windows 10 keeps a solid window).
fn apply_mica(app: &AppHandle) -> bool {
    if !system::is_windows_11() {
        return false;
    }
    let Some(w) = app.get_webview_window("main") else { return false };
    let effects = tauri::window::EffectsBuilder::new().effect(tauri::window::Effect::Mica).build();
    w.set_effects(effects).is_ok()
}

#[tauri::command]
fn clip_current(app: AppHandle) -> Option<clipboard::Offer> {
    clipboard::current(&app)
}

/// "Download" in the popup: open the New download dialog with the link (nothing is added yet).
#[tauri::command]
fn clip_accept(app: AppHandle) -> CmdResult<()> {
    let Some(o) = clipboard::take(&app) else { return Ok(()) };
    let kind = if o.kind == "torrent" && abdm_core::torrent::is_magnet(&o.link) { "torrent" } else { "http" };
    deliver_incoming(
        &app,
        vec![IncomingItem {
            link: o.link,
            headers: Default::default(),
            download_page: None,
            suggested_name: None,
            kind: kind.into(),
            torrent: None,
        }],
    )
}

#[tauri::command]
fn clip_dismiss(app: AppHandle) {
    clipboard::take(&app);
}

#[tauri::command]
fn clip_disable(app: AppHandle, st: State<'_, AppState>) -> CmdResult<()> {
    clipboard::take(&app);
    let mut s = st.manager.settings();
    s.app.clipboard_watch = false;
    st.manager.update_settings(s).map_err(err)?;
    Ok(())
}

// ------------------------------------------------------------------ torrents

#[tauri::command]
async fn inspect_torrent(st: State<'_, AppState>, magnet: String) -> CmdResult<TorrentInfo> {
    st.manager.inspect_torrent(TorrentSource::Magnet(magnet)).await.map_err(err)
}

/// A web link to a `.torrent` file: download it (size-limited) and read it.
#[tauri::command]
async fn inspect_torrent_url(st: State<'_, AppState>, url: String) -> CmdResult<TorrentInfo> {
    st.manager.inspect_torrent_url(&url).await.map_err(err)
}

/// Choose a `.torrent` file in the system dialog (the path never comes from the web view).
#[tauri::command]
async fn pick_torrent_file(app: AppHandle, st: State<'_, AppState>) -> CmdResult<Option<TorrentInfo>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().add_filter("Torrent files", &["torrent"]).pick_file(move |f| {
        let _ = tx.send(f.and_then(|p| p.into_path().ok()));
    });
    let Some(path) = rx.await.ok().flatten() else { return Ok(None) };
    let bytes = read_torrent_file(&path)?;
    st.manager.inspect_torrent(TorrentSource::File(bytes)).await.map(Some).map_err(err)
}

fn read_torrent_file(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(err)?;
    if !meta.is_file() || meta.len() > abdm_core::torrent::MAX_TORRENT_FILE as u64 {
        return Err("not a torrent file, or too large".into());
    }
    std::fs::read(path).map_err(err)
}

/// What the app was started with (or what a second launch passed on). Only `argv[1]` counts.
enum Launch {
    Abdm(String),
    Magnet(String),
    TorrentFile(PathBuf),
}

fn launch_arg<S: AsRef<str>>(args: &[S]) -> Option<Launch> {
    let a = args.get(1)?.as_ref();
    if deeplink::is_deep_link(a) {
        return Some(Launch::Abdm(a.to_string()));
    }
    if abdm_core::torrent::is_magnet(a) {
        return Some(Launch::Magnet(a.to_string()));
    }
    let p = PathBuf::from(a);
    (p.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) && p.is_file()).then_some(Launch::TorrentFile(p))
}

/// Everything opens the confirmation dialog first; nothing is added silently.
fn handle_launch(app: &AppHandle, launch: Launch) {
    let torrent_item = |link: String, torrent: Option<TorrentInfo>| IncomingItem {
        link,
        headers: Default::default(),
        download_page: None,
        suggested_name: None,
        kind: "torrent".into(),
        torrent,
    };
    match launch {
        Launch::Abdm(link) => handle_deep_link(app, link),
        Launch::Magnet(m) => {
            let _ = deliver_incoming(app, vec![torrent_item(m, None)]);
        }
        Launch::TorrentFile(p) => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let st = app.state::<AppState>();
                let info = match read_torrent_file(&p) {
                    Ok(b) => st.manager.inspect_torrent(TorrentSource::File(b)).await.map_err(err),
                    Err(e) => Err(e),
                };
                match info {
                    Ok(info) => {
                        let _ = deliver_incoming(&app, vec![torrent_item(String::new(), Some(info))]);
                    }
                    Err(e) => {
                        show_main(&app);
                        let _ = app.notification().builder().title("Could not open the torrent").body(e).show();
                    }
                }
            });
        }
    }
}

// ------------------------------------------------------------------ integration

struct Handler {
    app: AppHandle,
    manager: Arc<DownloadManager>,
}

#[derive(Clone, Serialize)]
struct IncomingItem {
    link: String,
    headers: std::collections::BTreeMap<String, String>,
    download_page: Option<String>,
    suggested_name: Option<String>,
    /// "http", "hls" or "torrent"
    kind: String,
    /// A `.torrent` file that was already read (opened from Explorer).
    #[serde(skip_serializing_if = "Option::is_none")]
    torrent: Option<abdm_core::torrent::TorrentInfo>,
}

fn kind_of(s: &str) -> Option<DownloadKind> {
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
                    let ok = kind_of(&i.kind).is_some() || abdm_core::torrent::is_magnet(&i.link);
                    if !ok {
                        tracing::warn!("skipping unsupported {} link from browser", i.kind);
                    }
                    ok
                })
                .map(|i| IncomingItem {
                    kind: if abdm_core::torrent::is_magnet(&i.link) { "torrent".into() } else { i.kind.to_ascii_lowercase() },
                    link: i.link,
                    headers: i.headers.unwrap_or_default(),
                    download_page: i.download_page,
                    suggested_name: i.suggested_name,
                    torrent: None,
                })
                .collect();
            if items.is_empty() {
                return Err("no supported links".into());
            }
            // Magnet links always open the dialog: the files are chosen there.
            if req.options.silent_add && items.iter().all(|i| i.kind != "torrent") {
                for i in items {
                    self.manager
                        .add(NewDownload {
                            link: i.link,
                            headers: i.headers,
                            download_page: i.download_page,
                            name: i.suggested_name,
                            start: req.options.silent_start,
                            kind: kind_of(&i.kind),
                            ..Default::default()
                        })
                        .map_err(err)?;
                }
                return Ok(());
            }
            // Let the user review the links: the UI shows a confirmation dialog.
            deliver_incoming(&self.app, items)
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

async fn restart_integration(app: &AppHandle, st: &AppState) {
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
    let _ = app.emit("integration-status", status);
}

/// Show links in the confirmation dialog (queued until the web view is ready).
fn deliver_incoming(app: &AppHandle, items: Vec<IncomingItem>) -> Result<(), String> {
    show_main(app);
    let st = app.state::<AppState>();
    if st.ui_ready.load(std::sync::atomic::Ordering::SeqCst) {
        app.emit("integration-add", items).map_err(err)
    } else {
        st.pending.lock().map_err(err)?.push(items);
        Ok(())
    }
}

fn handle_deep_link(app: &AppHandle, link: String) {
    let st = app.state::<AppState>();
    if !st.manager.settings().app.deep_links {
        tracing::warn!("ignoring an abdm:// link: deep links are turned off in Settings");
        return;
    }
    let req = match deeplink::parse(&link) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("invalid abdm:// link: {e}");
            show_main(app);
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

fn sync_magnet(enabled: bool) {
    match system::sync_magnet(enabled) {
        Ok(s) => tracing::info!("magnet links: {s}"),
        Err(e) => tracing::warn!("magnet links: {e}"),
    }
}

fn sync_deep_link(enabled: bool) {
    match system::sync_deep_link(enabled) {
        Ok(s) => tracing::info!("abdm:// links: {s}"),
        Err(e) => tracing::warn!("abdm:// links: {e}"),
    }
}

/// Debug builds only: `ABDM_PREVIEW` runs a side-by-side copy (built with another
/// identifier) that registers nothing with Windows or the browsers and opens no API port.
fn preview_mode() -> bool {
    cfg!(debug_assertions) && std::env::var_os("ABDM_PREVIEW").is_some()
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn sync_native_host(manager: &DownloadManager) {
    let enabled = manager.settings().integration.enabled;
    match system::sync_native_host(manager.data_dir(), enabled) {
        Ok(s) => tracing::info!("browser native messaging: {s}"),
        Err(e) => tracing::warn!("browser native messaging: {e}"),
    }
}

/// Desktop notification when a download that was running finishes or fails.
fn notify_transitions(
    app: &AppHandle,
    manager: &DownloadManager,
    last: &mut HashMap<DownloadId, DownloadStatus>,
    snaps: &[DownloadSnapshot],
) {
    let prefs = manager.settings().app;
    for s in snaps {
        let prev = last.insert(s.id, s.status);
        if prev != Some(DownloadStatus::Downloading) || prev == Some(s.status) {
            continue;
        }
        let (title, body) = match s.status {
            DownloadStatus::Completed if prefs.notify_on_complete => ("Download complete", s.name.clone()),
            DownloadStatus::Error if prefs.notify_on_error => {
                let title = if matches!(s.scan, Some(abdm_core::scan::ScanResult::Threat(_))) {
                    "Threat found in download"
                } else {
                    "Download failed"
                };
                (title, format!("{}: {}", s.name, s.error.clone().unwrap_or_default()))
            }
            _ => continue,
        };
        if let Err(e) = app.notification().builder().title(title).body(body).show() {
            tracing::debug!("notification failed: {e}");
        }
    }
}

/// Every download has finished: play the sound and run the chosen power action after a
/// countdown the user can cancel in the window.
fn all_done(app: &AppHandle) {
    let st = app.state::<AppState>();
    if st.manager.settings().app.sound_when_done {
        abdm_core::sys::notification_sound();
    }
    let action = st.when_done.lock().map(|mut a| std::mem::take(&mut *a)).unwrap_or_default();
    if action == PowerAction::Nothing {
        return;
    }
    let _ = app.emit("when-done-changed", PowerAction::Nothing);
    let generation = st.power_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    show_main(app);
    let _ = app.emit("power-countdown", (action, POWER_COUNTDOWN_SECS));
    let body = format!("{} in {POWER_COUNTDOWN_SECS} seconds. Open the app to cancel.", action.verb());
    let _ = app.notification().builder().title("All downloads finished").body(body).show();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(POWER_COUNTDOWN_SECS)).await;
        let st = app.state::<AppState>();
        // Cancelled, or something new started downloading meanwhile.
        if st.power_generation.load(std::sync::atomic::Ordering::SeqCst) != generation || !st.manager.is_idle() {
            let _ = app.emit("power-cancelled", ());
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
        let _ = app.emit("power-cancelled", ());
        if let Ok(Err(e)) = result {
            tracing::warn!("{action:?} failed: {e}");
            let _ = app.notification().builder().title("Could not change power state").body(format!("{}: {e}", action.verb())).show();
        }
    });
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Open AB Download Manager", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause_all", "Pause all downloads", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &pause, &sep, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("AB Download Manager")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id.as_ref() {
            "show" => show_main(app),
            "pause_all" => app.state::<AppState>().manager.pause_all(),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Forward engine events to the UI, batched to at most ~3 updates per second.
fn forward_events(app: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let mut rx = manager.subscribe();
        let mut changed = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut queues = false;
        let mut settings = false;
        let mut last_status: HashMap<DownloadId, DownloadStatus> = manager.list().into_iter().map(|s| (s.id, s.status)).collect();
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(ManagerEvent::Changed(id)) => { changed.insert(id); }
                    Ok(ManagerEvent::Removed(id)) => { changed.remove(&id); removed.insert(id); }
                    Ok(ManagerEvent::QueuesChanged) => queues = true,
                    Ok(ManagerEvent::SettingsChanged) => settings = true,
                    Ok(ManagerEvent::AllDone) => all_done(&app),
                    Ok(ManagerEvent::SpeedLimitChanged) => { let _ = app.emit("speed-limit", manager.speed_limit_now()); }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        changed.extend(manager.list().into_iter().map(|s| s.id));
                        queues = true;
                    }
                    Err(_) => return,
                },
                _ = tick.tick() => {
                    if !changed.is_empty() {
                        let snaps: Vec<_> = changed.iter().filter_map(|id| manager.get(*id)).collect();
                        changed.clear();
                        notify_transitions(&app, &manager, &mut last_status, &snaps);
                        let _ = app.emit("downloads-updated", snaps);
                    }
                    if !removed.is_empty() {
                        let _ = app.emit("downloads-removed", removed.iter().copied().collect::<Vec<_>>());
                        removed.clear();
                    }
                    if std::mem::take(&mut queues) {
                        let _ = app.emit("queues-changed", manager.queues());
                    }
                    if std::mem::take(&mut settings) {
                        let _ = app.emit("settings-changed", ());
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
        // A second launch focuses the running window instead of opening the same data twice.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(launch) = launch_arg(&args) {
                handle_launch(app, launch);
            } else if !args.iter().any(|a| a == "--background") {
                // The browser host starts us with --background: it only needs the API running.
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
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
                ui_ready: std::sync::atomic::AtomicBool::new(false),
                pending: Mutex::new(Vec::new()),
                when_done: Mutex::new(PowerAction::Nothing),
                power_generation: std::sync::atomic::AtomicU64::new(0),
                mica: std::sync::atomic::AtomicBool::new(false),
                recent: Arc::default(),
            });
            app.manage(clipboard::ClipState::default());
            apply_theme(app.handle(), manager.settings().app.theme);
            let mica = apply_mica(app.handle());
            app.state::<AppState>().mica.store(mica, std::sync::atomic::Ordering::SeqCst);
            clipboard::spawn(app.handle().clone());
            let preview = preview_mode();
            if !preview {
                sync_native_host(&manager);
                sync_deep_link(manager.settings().app.deep_links);
                sync_magnet(manager.settings().torrent.magnet_links);
            }
            if !preview && manager.settings().app.start_with_windows {
                // Keep the Run entry pointing at this copy of the app (e.g. after an update).
                let _ = system::set_autostart(true);
            }
            forward_events(app.handle().clone(), manager);
            build_tray(app)?;
            let args: Vec<String> = std::env::args().collect();
            if let Some(launch) = launch_arg(&args) {
                handle_launch(app.handle(), launch);
            } else if !args.iter().any(|a| a == "--background") {
                show_main(app.handle());
            }
            if !preview {
                let st = app.state::<AppState>();
                updater::spawn_background(app.handle().clone(), st.manager.clone(), st.updates.clone());
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let st = handle.state::<AppState>();
                    restart_integration(&handle, &st).await;
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let st = window.app_handle().state::<AppState>();
                if st.manager.settings().app.close_to_tray {
                    // Keep downloading in the background; the tray icon brings it back.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_downloads,
            probe,
            add_download,
            start_downloads,
            pause_downloads,
            remove_downloads,
            set_speed_limit,
            set_connections,
            open_file,
            show_in_folder,
            pick_folder,
            list_queues,
            create_queue,
            update_queue,
            set_queue_schedule,
            delete_queue,
            start_queue,
            stop_queue,
            move_to_queue,
            get_settings,
            save_settings,
            generate_api_key,
            integration_status,
            frontend_ready,
            update_status,
            check_for_updates,
            install_update,
            get_when_done,
            set_when_done,
            cancel_power_action,
            inspect_torrent,
            inspect_torrent_url,
            pick_torrent_file,
            find_duplicates,
            speed_limit_now,
            probe_media,
            media_tools_status,
            install_media_tools,
            uninstall_media_tools,
            open_extracted,
            ui_env,
            clip_current,
            clip_accept,
            clip_dismiss,
            clip_disable,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build the app")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                // Save progress of running downloads before exiting.
                let st = app.state::<AppState>();
                tauri::async_runtime::block_on(st.manager.shutdown());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_argument_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("a.torrent");
        std::fs::write(&t, b"d4:infodee").unwrap();
        let t = t.to_string_lossy().into_owned();
        assert!(matches!(launch_arg(&["app.exe", "abdm://add?data=x"]), Some(Launch::Abdm(_))));
        assert!(matches!(
            launch_arg(&["app.exe", "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"]),
            Some(Launch::Magnet(_))
        ));
        assert!(matches!(launch_arg(&["app.exe", t.as_str()]), Some(Launch::TorrentFile(_))));
        // Only the first argument counts, missing files and other files are ignored.
        assert!(launch_arg(&["app.exe", "--background", "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"]).is_none());
        assert!(launch_arg(&["app.exe", "C:\\nope\\missing.torrent"]).is_none());
        assert!(launch_arg(&["app.exe", "C:\\Windows\\notepad.exe"]).is_none());
    }
}
