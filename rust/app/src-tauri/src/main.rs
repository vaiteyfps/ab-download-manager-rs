#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Vaitex, the desktop app for Windows.
//!
//! Tauri runs the process: only one at a time, the icon in the notification area, notifications
//! and opening files. Every window is native (Slint, see [`ui`]). There is no web view, so the app
//! stays small in memory.

mod app;
mod browser;
mod clipboard;
mod deeplink;
mod events;
mod files;
mod incoming;
mod launch;
mod lock;
mod notifications;
mod power;
mod prefs;
mod registry;
mod sandbox;
mod tray;
mod ui;
mod updater;

use abdm_core::DownloadManager;
use app::{App, app};
use clipboard::Clipboard;
use launch::Launch;
use lock::DataLock;
use registry::Registry;
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::async_runtime::{block_on, spawn};
use tauri::{Manager, RunEvent};
use tracing_subscriber::EnvFilter;

/// More than the downloads need to stop.
const TIME_TO_LEAVE: Duration = Duration::from_secs(20);
/// Windows ends every program that needs more than five seconds when it shuts down.
const TIME_AT_SHUTDOWN: Duration = Duration::from_secs(4);

fn main() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    // Network requests share async workers. File operations and blocking work
    // still use Tokio's separate blocking pool. Respect explicit worker settings.
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        runtime.worker_threads(cores.min(4));
    }
    let runtime = runtime.enable_all().build().unwrap_or_else(|e| fail(&e));
    tauri::async_runtime::set(runtime.handle().clone());

    let built = tauri::Builder::default()
        // Started a second time, the app hands over to the one that runs.
        .plugin(tauri_plugin_single_instance::init(|_, arguments, _| launch::again(&arguments)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|tauri| {
            start(tauri).unwrap_or_else(|e| fail(&*e));
            Ok(())
        })
        .build(tauri::generate_context!());
    match built {
        Ok(tauri) => tauri.run(|_, event| on_event(&event)),
        Err(e) => fail(&e),
    }
    // App::leave already waited for downloads. Avoid waiting again on blocking I/O.
    runtime.shutdown_background();
}

/// Start everything. What fails here is what the app cannot do without.
fn start(tauri: &tauri::App) -> Result<(), Box<dyn Error + Send + Sync>> {
    let data_dir = tauri.path().app_data_dir()?;
    let lock = DataLock::take(&data_dir)?;
    let app = App::start(tauri.handle().clone(), open_engine(data_dir)?, lock);
    ui::start()?;
    tray::create(tauri)?;
    Clipboard::watch();
    spawn(events::forward());
    if !sandbox::is_test_copy() {
        register(app);
        updater::clean_up();
        spawn(app.updater.check_regularly());
        spawn(app.browser.keep_open());
    }
    if app.manager.settings().app.go_on_at_start {
        app.manager.go_on();
    }
    let arguments: Vec<String> = std::env::args().collect();
    Launch::from_arguments(&arguments).carry_out();
    Ok(())
}

/// Open the downloads and settings of the user, and bring them up to date.
fn open_engine(data_dir: PathBuf) -> Result<Arc<DownloadManager>, Box<dyn Error + Send + Sync>> {
    let manager = block_on(async { DownloadManager::open(data_dir) })?;
    if sandbox::is_test_copy() {
        sandbox::prepare(&manager)?;
    }
    manager.upgrade()?;
    // Scripts need a key to add downloads without asking.
    let mut settings = manager.settings();
    if settings.integration.api_key.is_empty() {
        settings.integration.api_key = abdm_integration::random_token();
        manager.update_settings(settings)?;
    }
    Ok(manager)
}

/// Bring what is registered with Windows and the browsers in line with the settings, and with
/// where this copy of the app is.
fn register(app: &App) {
    let settings = app.manager.settings();
    let registry = Registry::of_user();
    registry.sync_browser_host(app.manager.data_dir(), settings.integration.enabled);
    registry.sync_links(settings.app.deep_links);
    registry.remove_torrent_entries();
    if settings.app.start_with_windows
        && let Err(e) = registry.set_autostart(true)
    {
        tracing::warn!("the app will not start with Windows: {e}");
    }
}

fn on_event(event: &RunEvent) {
    match event {
        // Only `App::quit` ends the app. This is Tauri, which has no window of its own left.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        RunEvent::ExitRequested { .. } => app().leave(TIME_TO_LEAVE),
        // This comes after a request, but also without one: when Windows shuts down, the user signs
        // out, or the installer closes the app.
        RunEvent::Exit => {
            if let Some(app) = App::running() {
                app.leave(TIME_AT_SHUTDOWN);
                app.start_again();
            }
        }
        _ => {}
    }
}

/// Tell the user why the app cannot start, and end it.
fn fail(why: &dyn Error) -> ! {
    tracing::error!("the app cannot start: {why}");
    notifications::alert(&format!("Vaitex could not start.\n\n{why}"));
    std::process::exit(1)
}
