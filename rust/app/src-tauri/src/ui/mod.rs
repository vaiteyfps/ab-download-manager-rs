//! The native windows (Slint, drawn by the CPU on a thread of their own). There is no web
//! view, so the app stays small in memory; every window is created when it is needed and
//! dropped when it closes.
//!
//! Other threads talk to the windows only through the functions at the bottom of this file,
//! which hand the work to the UI thread.

slint::include_modules!();

mod add;
mod dialogs;
mod fmt;
mod icons;
mod main_win;
mod options;
mod progress;

use crate::{IncomingItem, PowerAction};
use abdm_core::{DownloadId, DownloadManager, DownloadSnapshot, Queue, Settings, SpeedLimitNow};
use slint::language::ColorScheme;
use slint::ComponentHandle;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::AppHandle;

static APP: OnceLock<AppHandle> = OnceLock::new();
/// Downloads that have a progress window open (asked from other threads).
static PROGRESS_OPEN: Mutex<Vec<DownloadId>> = Mutex::new(Vec::new());

fn app() -> &'static AppHandle {
    APP.get().expect("the UI was started")
}

fn manager() -> Arc<DownloadManager> {
    crate::state(app()).manager.clone()
}

/// Run `f` on the UI thread.
fn post(f: impl FnOnce() + Send + 'static) {
    if let Err(e) = slint::invoke_from_event_loop(f) {
        tracing::debug!("the UI thread is gone: {e}");
    }
}

/// Run `f` on the UI thread once the current callback has returned (to drop a window from
/// inside one of its own callbacks, for example).
fn later(f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(Duration::ZERO, f);
}

/// Run `work` on the async runtime, then `done` with its result on the UI thread.
fn run<T: Send + 'static>(work: impl std::future::Future<Output = T> + Send + 'static, done: impl FnOnce(T) + Send + 'static) {
    tauri::async_runtime::spawn(async move {
        let r = work.await;
        post(move || done(r));
    });
}

fn shared(s: impl Into<slint::SharedString>) -> slint::SharedString {
    s.into()
}

fn strings(v: impl IntoIterator<Item = String>) -> slint::ModelRc<slint::SharedString> {
    let v: Vec<slint::SharedString> = v.into_iter().map(Into::into).collect();
    slint::ModelRc::new(slint::VecModel::from(v))
}

// ------------------------------------------------------------------ look

fn scheme() -> ColorScheme {
    match manager().settings().app.theme {
        abdm_core::Theme::Dark => ColorScheme::Dark,
        abdm_core::Theme::Light => ColorScheme::Light,
        abdm_core::Theme::System => match imp::system_dark() {
            Some(true) => ColorScheme::Dark,
            Some(false) => ColorScheme::Light,
            None => ColorScheme::Unknown,
        },
    }
}

/// Give a window the chosen light / dark look (before it is shown).
fn themed<T: ComponentHandle>(w: &T)
where
    for<'a> Palette<'a>: slint::Global<'a, T>,
{
    w.global::<Palette>().set_color_scheme(scheme());
}

/// The title bar and menu bar colours for the chosen look (`None` = follow Windows).
fn winit_theme() -> Option<slint::winit_030::winit::window::Theme> {
    use slint::winit_030::winit::window::Theme;
    match scheme() {
        ColorScheme::Dark => Some(Theme::Dark),
        ColorScheme::Light => Some(Theme::Light),
        _ => None,
    }
}

/// Re-colour the title bar of a window that is already on screen (after a theme
/// change). New windows get it when they are created (see `start`).
fn title_bar(w: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    w.with_winit_window(|ww| ww.set_theme(winit_theme()));
}

/// The title bar of the windows in AB Download Manager's look ("Add download", progress):
/// the same colour as the window, as in ABDM (Windows 11; older Windows keep their own).
fn abdm_title_bar(w: &slint::Window) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    title_bar(w);
    let dark = match scheme() {
        ColorScheme::Light => false,
        ColorScheme::Dark => true,
        _ => imp::system_dark().unwrap_or(true),
    };
    w.with_winit_window(|ww| {
        if let Ok(h) = ww.window_handle() {
            if let RawWindowHandle::Win32(h) = h.as_raw() {
                imp::caption_colours(h.hwnd.get(), dark);
            }
        }
    });
}

/// Show a window (or bring it back) in front of the others.
fn show_front(w: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    if let Err(e) = w.show() {
        tracing::warn!("could not show a window: {e}");
        return;
    }
    title_bar(w);
    w.with_winit_window(|ww| {
        ww.set_minimized(false);
        ww.focus_window();
    });
}

/// Where a new window goes: centred on the screen the mouse is on (where the user just
/// clicked), a little above the middle.
fn place(w: &slint::Window, logical_w: f32, logical_h: f32) {
    if let Some((x, y)) = imp::centre_on_cursor_screen(logical_w, logical_h) {
        w.set_position(slint::PhysicalPosition::new(x, y));
    }
}

/// Bottom-right corner of the screen the mouse is on, above the taskbar.
fn place_corner(w: &slint::Window, logical_w: f32, logical_h: f32) {
    if let Some((x, y)) = imp::corner_of_cursor_screen(logical_w, logical_h) {
        w.set_position(slint::PhysicalPosition::new(x, y));
    }
}

/// Ask for a folder (the Windows folder picker), then call `done` with it.
fn pick_folder(parent: &slint::Window, start: &str, done: impl FnOnce(std::path::PathBuf) + 'static) {
    let mut d = rfd::AsyncFileDialog::new().set_title("Choose a folder");
    let start = std::path::Path::new(start.trim());
    let start = if start.is_dir() { Some(start) } else { start.parent().filter(|p| p.is_dir()) };
    if let Some(s) = start {
        d = d.set_directory(s);
    }
    let handle = parent.window_handle();
    let d = d.set_parent(&handle);
    let picked = d.pick_folder();
    if let Err(e) = slint::spawn_local(async move {
        if let Some(f) = picked.await {
            done(f.path().to_path_buf());
        }
    }) {
        tracing::warn!("folder picker: {e}");
    }
}

/// Re-apply the look to every open window (the theme setting changed).
fn retheme_all() {
    main_win::retheme();
    add::retheme();
    progress::retheme();
    dialogs::retheme();
    options::retheme();
}

// ------------------------------------------------------------------ the UI thread

/// Start the UI thread. Returns once windows can be created.
pub fn start(app: AppHandle) {
    let _ = APP.set(app);
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("ui".into()).spawn(move || {
        icons::init_thread();
        #[allow(unused_mut)]
        let mut builder = slint::winit_030::winit::event_loop::EventLoop::with_user_event();
        #[cfg(windows)]
        {
            use slint::winit_030::winit::platform::windows::EventLoopBuilderExtWindows;
            builder.with_any_thread(true);
        }
        let selected = slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .with_winit_event_loop_builder(builder)
            .with_winit_window_attributes_hook(|attrs| {
                // The title bar matches the app's look from the start: the native
                // window does not exist yet when `show()` returns.
                let attrs = attrs.with_theme(winit_theme());
                // The frameless clipboard offer pops up without taking the keyboard from
                // the app the user is in, and stays off the taskbar.
                if attrs.decorations {
                    return attrs;
                }
                #[cfg(windows)]
                let attrs = {
                    use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
                    attrs.with_skip_taskbar(true)
                };
                attrs.with_active(false)
            })
            .select();
        let ok = selected.is_ok();
        if let Err(e) = selected {
            tracing::error!("cannot start the windows: {e}");
        }
        let _ = tx.send(ok);
        if ok {
            if let Err(e) = slint::run_event_loop_until_quit() {
                tracing::error!("the window loop stopped: {e}");
            }
        }
    });
    if let Err(e) = spawned {
        tracing::error!("cannot start the UI thread: {e}");
        return;
    }
    let _ = rx.recv_timeout(Duration::from_secs(10));
}

/// Close every window (the app is exiting).
pub fn stop() {
    let _ = slint::quit_event_loop();
}

// ------------------------------------------------------------------ called from other threads

pub fn show_main() {
    post(main_win::show);
}

/// "Add new download" (tray menu): Download File Info, with a copied link already filled in.
pub fn add_url() {
    post(|| add::open_new(None));
}

/// Links from the browser or an `abdm://` link: Download File Info for one, a list for more.
pub fn incoming(items: Vec<IncomingItem>) {
    post(move || {
        let popup = manager().settings().app.download_popup;
        if !popup {
            main_win::show();
        }
        add::incoming(items, popup);
    });
}

pub fn clip_show(offer: crate::clipboard::Offer) {
    post(move || dialogs::clip_show(offer));
}

pub fn clip_hide() {
    post(dialogs::clip_close);
}

pub fn when_done_changed(a: PowerAction) {
    post(move || {
        main_win::when_done(a);
        progress::when_done(a);
    });
}

pub fn power_countdown(heading: String, secs: u64) {
    post(move || dialogs::power_show(heading, secs));
}

pub fn power_cancelled() {
    post(dialogs::power_close);
}

pub fn integration_status(s: String) {
    post(move || {
        main_win::integration(&s);
        options::integration(&s);
    });
}

pub fn speed_limit(l: SpeedLimitNow) {
    post(move || main_win::speed_limit(l));
}

pub fn downloads_changed(snaps: Vec<DownloadSnapshot>, removed: Vec<DownloadId>) {
    if snaps.is_empty() && removed.is_empty() {
        return;
    }
    post(move || {
        main_win::changed(&snaps, &removed);
        progress::changed(&snaps, &removed);
        dialogs::props_changed(&snaps, &removed);
    });
}

pub fn queues_changed(queues: Vec<Queue>) {
    post(move || {
        main_win::queues(&queues);
        options::queues(&queues);
    });
}

pub fn settings_changed(s: Settings) {
    post(move || {
        retheme_all();
        main_win::settings(&s);
    });
}

pub fn has_progress_window(id: DownloadId) -> bool {
    PROGRESS_OPEN.lock().map(|v| v.contains(&id)).unwrap_or(false)
}

pub fn update_available(version: String) {
    post(move || {
        main_win::update_available(&version);
        dialogs::update_refresh();
        options::update_refresh();
    });
}

pub fn update_progress(got: u64, total: u64) {
    post(move || dialogs::update_progress(got, total));
}

// ------------------------------------------------------------------ Windows specifics

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    /// The work area (left, top, right, bottom) and scale of the screen the mouse is on.
    fn cursor_screen() -> Option<((i32, i32, i32, i32), f32)> {
        // SAFETY: plain queries filling structs we own.
        unsafe {
            let mut p = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut p) == 0 {
                return None;
            }
            let mon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
            if mon.is_null() {
                return None;
            }
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let scale = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0 { dx as f32 / 96.0 } else { 1.0 };
            let w = mi.rcWork;
            Some(((w.left, w.top, w.right, w.bottom), scale))
        }
    }

    pub fn centre_on_cursor_screen(lw: f32, lh: f32) -> Option<(i32, i32)> {
        let ((l, t, r, b), s) = cursor_screen()?;
        let (w, h) = ((lw * s) as i32, (lh * s) as i32);
        Some((l + ((r - l) - w).max(0) / 2, t + ((b - t) - h).max(0) * 2 / 5))
    }

    pub fn corner_of_cursor_screen(lw: f32, lh: f32) -> Option<(i32, i32)> {
        let ((_, _, r, b), s) = cursor_screen()?;
        let (w, h, gap) = ((lw * s) as i32, (lh * s) as i32, (10.0 * s) as i32);
        Some((r - w - gap, b - h - gap))
    }

    /// Whether Windows apps use the dark look (Settings → Personalisation → Colours).
    pub fn system_dark() -> Option<bool> {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
        let key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0".encode_utf16().collect();
        let name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
        let mut value = 0u32;
        let mut size = 4u32;
        // SAFETY: reads one DWORD into `value`, whose size is passed.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        (r == 0).then_some(value == 0)
    }

    /// Colour a window's title bar: ABDM's background (#16161E dark, #E5E5E5 light) with
    /// its text colour. Windows 10 does not support it and keeps its own colours.
    pub fn caption_colours(hwnd: isize, dark: bool) {
        use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR};
        // COLORREF is 0x00BBGGRR.
        let (caption, text): (u32, u32) = if dark { (0x001E_1616, 0x00AA_AAAA) } else { (0x00E5_E5E5, 0x0035_3535) };
        let size = std::mem::size_of::<u32>() as u32;
        for (attr, value) in [(DWMWA_CAPTION_COLOR, caption), (DWMWA_BORDER_COLOR, caption), (DWMWA_TEXT_COLOR, text)] {
            // SAFETY: `hwnd` is a live window of this thread; the value is a u32 we own,
            // and its size is passed.
            unsafe {
                DwmSetWindowAttribute(hwnd as _, attr as u32, (&value as *const u32).cast(), size);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn centre_on_cursor_screen(_: f32, _: f32) -> Option<(i32, i32)> {
        None
    }
    pub fn corner_of_cursor_screen(_: f32, _: f32) -> Option<(i32, i32)> {
        None
    }
    pub fn system_dark() -> Option<bool> {
        None
    }
    pub fn caption_colours(_: isize, _: bool) {}
}
