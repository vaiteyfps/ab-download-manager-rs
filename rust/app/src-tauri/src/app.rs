//! What every part of the app needs: the download engine, Tauri, and the state of each part.

use crate::browser::Browser;
use crate::clipboard::Clipboard;
use crate::launch::Launch;
use crate::lock::DataLock;
use crate::power::Power;
use crate::updater::Updater;
use crate::{notifications, ui};
use abdm_core::DownloadManager;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tauri::async_runtime::{Mutex as AsyncMutex, block_on};

/// An app whose windows stop this soon after its start would only do that again.
const TRIAL: Duration = Duration::from_mins(1);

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
    started: Instant,
    is_leaving: AtomicBool,
    /// What the app is started again for when it has ended (see [`Self::recover`]).
    next_start: Mutex<Option<Launch>>,
    _data: DataLock,
}

impl App {
    /// Make the app available to everyone who calls [`app`].
    pub(crate) fn start(handle: AppHandle, manager: Arc<DownloadManager>, data: DataLock) -> &'static Self {
        APP.get_or_init(|| Self {
            handle,
            manager,
            browser: Browser::default(),
            clipboard: Clipboard::default(),
            power: Power::default(),
            updater: Updater::default(),
            changing_settings: AsyncMutex::default(),
            started: Instant::now(),
            is_leaving: AtomicBool::default(),
            next_start: Mutex::default(),
            _data: data,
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

    /// The app is ending: close its windows and save the progress of the downloads, for at most
    /// `limit`. Only the first call does something, because an exit that was asked for comes by
    /// here twice.
    pub(crate) fn leave(&self, limit: Duration) {
        if self.is_leaving.swap(true, Ordering::SeqCst) {
            return;
        }
        ui::stop();
        let is_saved = block_on(async { tokio::time::timeout(limit, self.manager.shutdown()).await.is_ok() });
        if !is_saved {
            tracing::warn!("the progress of some downloads could not be saved in time");
        }
    }

    /// The windows have stopped although nobody wanted that. Start the app again, with its main window
    /// if there was a window. Soon after a start this would go on for ever, so then the user is told,
    /// and the app ends. Everything is saved on the way out.
    pub(crate) fn recover(&self, why: &str, had_window: bool) {
        if self.started.elapsed() < TRIAL {
            let text = format!(
                "The windows of AB Download Manager stopped working right after its start, so it has to close.\n\n\
                 {why}\n\nYour downloads are saved. Please report this if it happens again."
            );
            notifications::alert(&text);
        } else {
            let next = if had_window { Launch::Show } else { Launch::InBackground };
            *self.next_start.lock().unwrap_or_else(PoisonError::into_inner) = Some(next);
        }
        self.quit();
    }

    /// Start the app again, if [`Self::recover`] wants that. This is the last thing this copy does.
    pub(crate) fn start_again(&self) {
        let next = self.next_start.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(next) = next else { return };
        // Otherwise the new copy would find this one, hand over to it and end.
        tauri_plugin_single_instance::destroy(&self.handle);
        tracing::info!("starting again: {next:?}");
        if let Err(e) = next.start_app() {
            tracing::error!("the app could not be started again: {e}");
        }
    }
}

/// The app.
#[expect(clippy::expect_used, reason = "`main` starts the app before anything that calls this")]
pub(crate) fn app() -> &'static App {
    App::running().expect("the app has started")
}
