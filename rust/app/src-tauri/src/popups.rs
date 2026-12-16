//! The small windows a download manager opens on its own, like IDM and the original AB
//! Download Manager: "Download file info" when a link is clicked in the browser, and a
//! progress window for a download that was started from it, which becomes "Download complete"
//! when it finishes. Each is its own small web view, created when needed and destroyed when
//! closed, so nothing stays in memory while no window is open.
//!
//! A popup can only act on its own link or download: the commands below look it up by the
//! calling window's label, never by an id or a link the page sends.

use crate::{err, AppState, CmdResult, IncomingItem};
use abdm_core::{DownloadId, NewDownload};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const ADD_PREFIX: &str = "add-";
const PROGRESS_PREFIX: &str = "dl-";
/// Window sizes in logical pixels.
const ADD_SIZE: (f64, f64) = (560.0, 372.0);
const PROGRESS_SIZE: (f64, f64) = (540.0, 344.0);
const MIN_HEIGHT: f64 = 200.0;
const MAX_HEIGHT: f64 = 720.0;

#[derive(Default)]
pub struct Popups {
    /// The link each "Download file info" window is showing, by window label.
    adds: Mutex<HashMap<String, IncomingItem>>,
    seq: AtomicU64,
}

impl Popups {
    fn adds(&self) -> std::sync::MutexGuard<'_, HashMap<String, IncomingItem>> {
        self.adds.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// What a popup window is for (asked by the page when it loads).
#[derive(Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum PopupInfo {
    Add {
        item: IncomingItem,
    },
    Progress {
        id: DownloadId,
    },
    /// The window's link was already used or cancelled.
    Gone,
}

/// "Download file info" for one link clicked in the browser.
pub fn open_add(app: &AppHandle, item: IncomingItem) {
    let popups = app.state::<Popups>();
    let label = format!("{ADD_PREFIX}{}", popups.seq.fetch_add(1, Ordering::Relaxed) + 1);
    popups.adds().insert(label.clone(), item);
    build_later(app, label, ADD_SIZE, "Download file info", true);
}

/// The progress window of a download (focused if it is already open).
pub fn open_progress(app: &AppHandle, id: DownloadId) {
    let label = format!("{PROGRESS_PREFIX}{id}");
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    build_later(app, label, PROGRESS_SIZE, "Download", false);
}

/// Web views are created on the main thread, but never from inside a command (that can
/// deadlock WebView2), so the work is handed over from another thread.
fn build_later(app: &AppHandle, label: String, size: (f64, f64), title: &'static str, on_top: bool) {
    let app = app.clone();
    std::thread::spawn(move || {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || build(&a, &label, size, title, on_top));
    });
}

fn build(app: &AppHandle, label: &str, (w, h): (f64, f64), title: &str, on_top: bool) {
    if app.get_webview_window(label).is_some() {
        return;
    }
    let built = WebviewWindowBuilder::new(app, label, WebviewUrl::App("popup.html".into()))
        .title(title)
        .inner_size(w, h)
        .resizable(false)
        .maximizable(false)
        .transparent(true)
        .always_on_top(on_top)
        .visible(false)
        .build();
    let win = match built {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("could not open the {title} window: {e}");
            app.state::<Popups>().adds().remove(label);
            return;
        }
    };
    crate::apply_mica_to(app, &win);
    center_on_cursor_monitor(app, &win, w, h);
    // Shown when the page says it is ready (no blank flash), or after a moment regardless.
    let win2 = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        if !win2.is_visible().unwrap_or(true) {
            let _ = win2.show();
            let _ = win2.set_focus();
        }
    });
}

/// Centre a new window on the screen the mouse is on (where the user just clicked).
fn center_on_cursor_monitor(app: &AppHandle, win: &WebviewWindow, w: f64, h: f64) {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let wa = m.work_area();
        let scale = m.scale_factor();
        let (pw, ph) = ((w * scale) as i32, (h * scale) as i32);
        let x = wa.position.x + (wa.size.width as i32 - pw) / 2;
        let y = wa.position.y + (wa.size.height as i32 - ph) * 2 / 5;
        let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// Close a popup a moment later, outside the command that asked (a web view must not be
/// destroyed from inside its own call).
fn close_later(win: WebviewWindow) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        let _ = win.destroy();
    });
}

fn is_popup(label: &str) -> bool {
    label.starts_with(ADD_PREFIX) || label.starts_with(PROGRESS_PREFIX)
}

fn progress_id(label: &str) -> Option<DownloadId> {
    label.strip_prefix(PROGRESS_PREFIX)?.parse().ok()
}

/// A popup window was closed with its title bar button: a link it showed is cancelled.
pub fn closed(app: &AppHandle, label: &str) {
    if label.starts_with(ADD_PREFIX) {
        app.state::<Popups>().adds().remove(label);
    }
}

#[tauri::command]
pub fn popup_info(window: WebviewWindow, popups: State<'_, Popups>) -> PopupInfo {
    let label = window.label();
    if let Some(id) = progress_id(label) {
        return PopupInfo::Progress { id };
    }
    match popups.adds().get(label) {
        Some(item) => PopupInfo::Add { item: item.clone() },
        None => PopupInfo::Gone,
    }
}

/// The page has drawn itself: show the window.
#[tauri::command]
pub fn popup_ready(window: WebviewWindow) {
    if is_popup(window.label()) {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Fit the window to its content (details shown or hidden).
#[tauri::command]
pub fn popup_fit(window: WebviewWindow, height: f64) {
    if !is_popup(window.label()) || !height.is_finite() {
        return;
    }
    let width = if window.label().starts_with(ADD_PREFIX) { ADD_SIZE.0 } else { PROGRESS_SIZE.0 };
    let _ = window.set_size(tauri::LogicalSize::new(width, height.clamp(MIN_HEIGHT, MAX_HEIGHT)));
}

#[tauri::command]
pub fn popup_close(app: AppHandle, window: WebviewWindow) {
    if is_popup(window.label()) {
        closed(&app, window.label());
        close_later(window);
    }
}

/// "Start download" or "Download later". The browser's headers (cookies, referrer) are only
/// sent to the link they came with: if the user edited the address, they are left out.
#[tauri::command]
pub fn popup_add(
    app: AppHandle,
    window: WebviewWindow,
    st: State<'_, AppState>,
    popups: State<'_, Popups>,
    mut req: NewDownload,
) -> CmdResult<DownloadId> {
    let label = window.label().to_string();
    let item = popups.adds().get(&label).cloned().ok_or("this window's link was already used")?;
    req.link = req.link.trim().to_string();
    if !crate::is_web_link(&req.link) {
        return Err("Use an http:// or https:// link.".into());
    }
    if req.link == item.link.trim() {
        req.headers = item.headers;
        req.download_page = item.download_page;
    } else {
        req.headers = Default::default();
        req.download_page = None;
    }
    req.username = None;
    req.password = None;
    req.user_agent = None;
    req.media_format = None;
    req.media_title = None;
    req.hls_variant = None;
    req.kind = Some(abdm_core::DownloadKind::Http);
    let start = req.start;
    let id = st.manager.add(req).map_err(err)?;
    popups.adds().remove(&label);
    if start && st.manager.settings().app.progress_window {
        open_progress(&app, id);
    }
    close_later(window);
    Ok(id)
}

/// The link is a web page (a video site) or a stream: continue in the main window's New
/// download dialog, which can pick a video quality.
#[tauri::command]
pub fn popup_to_main(app: AppHandle, window: WebviewWindow, popups: State<'_, Popups>) -> CmdResult<()> {
    let item = popups.adds().remove(window.label()).ok_or("this window's link was already used")?;
    close_later(window);
    crate::deliver_to_main(&app, vec![item])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(progress_id("dl-42"), Some(42));
        assert_eq!(progress_id("dl-x"), None);
        assert_eq!(progress_id("add-1"), None);
        assert!(is_popup("add-3") && is_popup("dl-3"));
        assert!(!is_popup("main") && !is_popup("clip"));
    }
}
