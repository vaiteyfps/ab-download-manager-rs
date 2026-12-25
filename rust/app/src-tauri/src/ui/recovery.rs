//! What happens when the thread of the windows stops although the app goes on: after a mistake in a
//! callback of a window, or when a window cannot be drawn.
//!
//! Without windows the app only looks alive. Its icon does nothing, and it cannot ask what should
//! become of a link. So it does not take any more links, and starts again.

use crate::app::app;
use std::any::Any;
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::async_runtime::spawn_blocking;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GWL_EXSTYLE, GetWindowLongW, IsWindowVisible, WS_EX_TOOLWINDOW};
use windows_sys::core::BOOL;

/// The app is ending, and its windows with it.
static MAY_END: AtomicBool = AtomicBool::new(false);
/// The windows have stopped.
static ARE_GONE: AtomicBool = AtomicBool::new(false);

/// From now on it is right that the windows stop.
pub(super) fn let_end() {
    MAY_END.store(true, Ordering::SeqCst);
}

/// Whether the windows have stopped, so that nobody would do what is handed over to them.
pub(super) fn are_gone() -> bool {
    ARE_GONE.load(Ordering::SeqCst)
}

/// Let the windows do their work until the app ends. If they stop before that, the app starts again.
pub(super) fn run_windows() {
    let ended = panic::catch_unwind(slint::run_event_loop_until_quit);
    ARE_GONE.store(true, Ordering::SeqCst);
    if MAY_END.load(Ordering::SeqCst) {
        return;
    }
    let why = match ended {
        Ok(Ok(())) => "their event loop ended".to_owned(),
        Ok(Err(e)) => e.to_string(),
        Err(panic) => said_by(&*panic),
    };
    tracing::error!("the windows stopped: {why}");
    let had_window = has_visible_window();
    // Not here: the windows only go away from the screen when this thread ends.
    spawn_blocking(move || app().recover(&why, had_window));
}

/// The message of a panic.
fn said_by(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
    text.or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_else(|| "an unknown error".to_owned())
}

/// Whether the user sees a window of this thread.
fn has_visible_window() -> bool {
    /// Looks at one window, and sets the `bool` that `found` points to if it is visible.
    unsafe extern "system" fn look(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: these only ask, about a window that exists during this call.
        let is_visible = unsafe { IsWindowVisible(window) != 0 && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0 };
        if is_visible {
            // SAFETY: `found` comes from below, where nobody else uses it at the same time.
            unsafe { *(found as *mut bool) = true };
        }
        // One is enough.
        BOOL::from(!is_visible)
    }
    let mut found = false;
    // SAFETY: `look` is only called until this returns, and `found` lives longer than that.
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(look), (&raw mut found) as LPARAM) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_of_a_panic_is_kept() {
        let said = |mistake: fn()| said_by(&*panic::catch_unwind(mistake).unwrap_err());
        assert_eq!(said(|| panic!("no window")), "no window");
        assert_eq!(said(|| panic!("no window {}", 7)), "no window 7");
        assert_eq!(said(|| panic::panic_any(7)), "an unknown error");
    }

    #[test]
    fn a_thread_without_windows_has_none_to_see() {
        assert!(!has_visible_window());
    }
}
