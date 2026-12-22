//! What every part of the app needs: the download engine, Tauri, and the state of each part.

use crate::browser::Browser;
use crate::clipboard::Clipboard;
use crate::power::Power;
use crate::updater::Updater;
use abdm_core::DownloadManager;
use std::sync::{Arc, OnceLock};
use tauri::AppHandle;
use tauri::async_runtime::Mutex as AsyncMutex;

static APP: OnceLock<App> = OnceLock::new();

pub(crate) struct App {
    pub(crate) handle: AppHandle,
    pub(crate) manager: Arc<DownloadManager>,
    pub(crate) browser: Browser,
    pub(crate) clipboard: Clipboard,
    pub(crate) power: Power,
    pub(crate) updater: Updater,
    /// Held while the settings are changed (see [`crate::prefs`]).
    pub(crate) changing_settings: AsyncMutex<()>,
}

impl App {
    /// Make the app available to everyone who calls [`app`].
    pub(crate) fn start(handle: AppHandle, manager: Arc<DownloadManager>) -> &'static Self {
        APP.get_or_init(|| Self {
            handle,
            manager,
            browser: Browser::default(),
            clipboard: Clipboard::default(),
            power: Power::default(),
            updater: Updater::default(),
            changing_settings: AsyncMutex::default(),
        })
    }

    /// The app, once it has started.
    pub(crate) fn running() -> Option<&'static Self> {
        APP.get()
    }

    /// Leave the app. The progress of running downloads is saved on the way out.
    pub(crate) fn quit(&self) {
        self.handle.exit(0);
    }
}

/// The app.
#[expect(clippy::expect_used, reason = "`main` starts the app before anything that calls this")]
pub(crate) fn app() -> &'static App {
    App::running().expect("the app has started")
}
