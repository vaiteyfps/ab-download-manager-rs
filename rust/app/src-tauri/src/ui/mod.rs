//! The windows. Slint draws them on the CPU, on a thread of their own. There is no web view, so
//! the app stays small in memory. Every window is created when it is needed, and dropped when it
//! closes.
//!
//! Other threads talk to the windows only through the functions in this file, which hand the
//! work over to the thread of the windows.

mod actions;
mod add;
mod backdrop;
mod clip;
mod drag;
mod ended;
mod failures;
mod file_kind;
mod frame;
mod glyphs;
mod main;
mod message;
mod pace;
mod platform;
mod power;
mod previews;
mod progress;
mod recovery;
pub(crate) mod renew;
mod rest;
#[cfg(test)]
pub(crate) mod sample;
mod speeds;
mod status;
mod taskbar;
pub(crate) mod text;
mod window;

/// The windows as Slint's compiler wrote them, from the files in `ui/`.
mod generated {
    #![allow(warnings, clippy::all, clippy::pedantic, clippy::restriction, reason = "this code is written by a machine")]
    slint::include_modules!();
}

use crate::browser::BrowserStatus;
use crate::clipboard::Offer;
use crate::incoming::Incoming;
use crate::power::PowerAction;
use crate::updater::UpdateState;
use abdm_core::{DownloadId, DownloadSnapshot, Queue, Settings, SpeedLimitNow};
use abdm_integration::LeftOut;
use slint::winit_030::winit::event_loop::EventLoop;
use slint::winit_030::winit::platform::windows::EventLoopBuilderExtWindows;
use slint::{BackendSelector, ModelRc, SharedString, Timer, VecModel};
use std::error::Error;
use std::fmt::Display;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

type StartError = Box<dyn Error + Send + Sync>;

/// Windows that need longer than this to begin with something are busy, but they are there.
const TIME_TO_BEGIN: Duration = Duration::from_millis(300);

/// Nobody can be asked or told anything any more.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the app has no windows any more")]
pub(crate) struct NoWindows;

/// Start the thread of the windows. Returns once windows can be shown.
pub(crate) fn start() -> Result<(), StartError> {
    let (ready, started) = mpsc::channel();
    std::thread::Builder::new().name("windows".into()).spawn(move || {
        let selected = select_backend().map_err(StartError::from);
        let is_ready = selected.is_ok();
        // Nobody listens only if the app is ending already.
        let _ = ready.send(selected);
        if is_ready {
            recovery::run_windows();
        }
    })?;
    started.recv()??;
    // Perhaps nothing else happens for hours.
    post(|| {});
    Ok(())
}

fn select_backend() -> Result<(), slint::PlatformError> {
    let mut event_loop = EventLoop::with_user_event();
    event_loop.with_any_thread(true);
    BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(event_loop)
        .with_winit_window_attributes_hook(window::native_options)
        .select()
}

/// Close every window. The app is ending.
pub(crate) fn stop() {
    recovery::let_end();
    if let Err(e) = slint::quit_event_loop() {
        tracing::debug!("the windows are gone already: {e}");
    }
}

// ---------------------------------------------------------------- for all threads

/// Show the main window, or bring it to the front.
pub(crate) fn show_main() {
    post(main::show);
}

/// Ask for a link to download.
pub(crate) fn add_new() {
    post(|| add::open(None));
}

/// Ask what should become of these links, which came from outside of the app. If that is not
/// possible, whoever sent them has to know: the browser can download them itself.
/// `left_out` says how many are missing among them.
pub(crate) fn incoming(links: Vec<Incoming>, left_out: LeftOut) -> Result<(), NoWindows> {
    let (signal, begun) = mpsc::channel();
    hand_over(move || {
        // Nobody may be waiting for this any more.
        let _ = signal.send(());
        add::incoming(links, left_out);
    })?;
    // If the windows stop before it is the turn of this task, the task is dropped, and `signal` with it.
    match begun.recv_timeout(TIME_TO_BEGIN) {
        Err(RecvTimeoutError::Disconnected) => Err(NoWindows),
        Ok(()) | Err(RecvTimeoutError::Timeout) => Ok(()),
    }
}

/// Offer to download a link that was copied.
pub(crate) fn offer(offer: Offer) {
    post(move || clip::show(offer));
}

pub(crate) fn hide_offer() {
    post(clip::hide);
}

/// What the PC does when all downloads are finished was chosen, or it is done.
pub(crate) fn when_done_changed(action: PowerAction) {
    post(move || {
        main::when_done_changed(action);
        progress::when_done_changed(action);
    });
}

/// Count down to `action`, and let the user stop it.
pub(crate) fn show_countdown(action: PowerAction, time: Duration) {
    post(move || power::show(action, time));
}

pub(crate) fn hide_countdown() {
    post(power::hide);
}

pub(crate) fn browser_status(status: BrowserStatus) {
    post(move || main::browser_status_changed(&status));
}

pub(crate) fn downloads_changed(changed: Vec<DownloadSnapshot>, removed: Vec<DownloadId>) {
    post(move || {
        progress::downloads_changed(&changed, &removed);
        ended::downloads_changed(&changed, &removed);
        main::downloads_changed(changed, &removed);
    });
}

/// These downloads have just finished or failed.
pub(crate) fn downloads_ended(ended: Vec<DownloadSnapshot>) {
    if !ended.is_empty() {
        post(move || ended::tell(&ended));
    }
}

pub(crate) fn queues_changed(queues: Vec<Queue>) {
    post(move || main::queues_changed(queues));
}

pub(crate) fn settings_changed(settings: Settings) {
    post(move || {
        window::dress_all();
        progress::settings_changed(&settings);
        main::settings_changed(settings);
    });
}

pub(crate) fn speed_limit_changed(limit: SpeedLimitNow) {
    post(move || main::speed_limit_changed(limit));
}

pub(crate) fn update_changed(state: UpdateState) {
    post(move || main::update_changed(&state));
}

/// Run `task` on the thread of the windows, if there are any.
fn post(task: impl FnOnce() + Send + 'static) {
    if let Err(e) = hand_over(task) {
        tracing::debug!("nothing is shown: {e}");
    }
}

/// Run `task` on the thread of the windows. Fails if that has ended.
fn hand_over(task: impl FnOnce() + Send + 'static) -> Result<(), NoWindows> {
    if recovery::are_gone() {
        return Err(NoWindows);
    }
    let task = move || {
        task();
        rest::soon();
    };
    slint::invoke_from_event_loop(task).map_err(|_| NoWindows)
}

// ---------------------------------------------------------------- for the windows

/// Run `task` once the current callback has returned, for example to drop a window from one of
/// its own callbacks.
fn later(task: impl FnOnce() + 'static) {
    Timer::single_shot(Duration::ZERO, task);
}

/// Run `task` on this thread, in between other things. It can wait for [`background`] work.
fn spawn(task: impl Future<Output = ()> + 'static) {
    if let Err(e) = slint::spawn_local(task) {
        tracing::warn!("a window could not finish its work: {e}");
    }
}

/// Do `work` on other threads, and wait for its result.
async fn background<T, E>(work: impl Future<Output = Result<T, E>> + Send + 'static) -> Result<T, String>
where
    T: Send + 'static,
    E: Display + Send + 'static,
{
    match tauri::async_runtime::spawn(work).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Like [`background`], for work that blocks its thread, as reading and writing files does.
async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, String>
where
    T: Send + 'static,
    E: Display + Send + 'static,
{
    match tauri::async_runtime::spawn_blocking(work).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// A list that does not change, for a window.
fn list<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from_iter(items))
}

/// A list of texts that does not change, for a window.
fn texts<T: Into<SharedString>>(items: impl IntoIterator<Item = T>) -> ModelRc<SharedString> {
    list(items.into_iter().map(Into::into))
}
