#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AB Download Manager RS, the desktop app for Windows.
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
use registry::Registry;
use rfd::{MessageDialog, MessageLevel};
use std::error::Error;
use std::sync::Arc;
use tauri::async_runtime::{block_on, spawn};
use tauri::{Manager, RunEvent};
use tracing_subscriber::EnvFilter;

fn main() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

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
}

/// Start everything. What fails here is what the app cannot do without.
fn start(tauri: &tauri::App) -> Result<(), Box<dyn Error + Send + Sync>> {
    let manager = open_engine(tauri)?;
    let app = App::start(tauri.handle().clone(), manager);
    ui::start()?;
    tray::create(tauri)?;
    Clipboard::watch();
    spawn(events::forward());
    if !sandbox::is_test_copy() {
        register(app);
        updater::clean_up();
        spawn(app.updater.check_regularly());
        spawn(app.browser.restart());
    }
    let arguments: Vec<String> = std::env::args().collect();
    Launch::from_arguments(&arguments).carry_out();
    Ok(())
}

/// Open the downloads and settings of the user, and bring them up to date.
fn open_engine(tauri: &tauri::App) -> Result<Arc<DownloadManager>, Box<dyn Error + Send + Sync>> {
    let data_dir = tauri.path().app_data_dir()?;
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
    let RunEvent::ExitRequested { code, api, .. } = event else { return };
    if code.is_none() {
        // Only `App::quit` ends the app. This is Tauri, which has no window of its own left.
        api.prevent_exit();
        return;
    }
    ui::stop();
    block_on(app().manager.shutdown());
}

/// Tell the user why the app cannot start, and end it.
fn fail(why: &dyn Error) -> ! {
    tracing::error!("the app cannot start: {why}");
    let text = format!("AB Download Manager could not start.\n\n{why}");
    MessageDialog::new().set_level(MessageLevel::Error).set_title("AB Download Manager").set_description(text).show();
    std::process::exit(1)
}
