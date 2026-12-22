//! The frame of the main window.
//!
//! The window has no title bar: its own content reaches to the top. For everything else it stays
//! a normal window for Windows, with its shadow and round corners, the edges to resize it, the
//! animations, and the snap layouts of Windows 11 when the mouse rests on the maximize button.

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::Window;
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HTCLIENT, HTMAXBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CYCAPTION,
    SM_CYSIZEFRAME, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE,
};

/// Tells the window's frame apart from other subclasses of it.
const ID: usize = 1;

/// Where the maximize button is, in logical pixels from the top right corner of the window.
#[derive(Debug, Clone, Copy)]
pub(super) struct MaximizeButton {
    /// From the right edge of the window to the button's right edge.
    pub(super) right: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

/// What the mouse does on the maximize button. Windows sees it there, not Slint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct OnButton {
    pub(super) hover: bool,
    pub(super) pressed: bool,
}

struct Frame {
    button: MaximizeButton,
    now: Cell<OnButton>,
    changed: Box<dyn Fn(OnButton)>,
}

impl Frame {
    fn go_to(&self, now: OnButton) {
        if self.now.replace(now) != now {
            (self.changed)(now);
        }
    }
}

/// Take the title bar off a window. `changed` hears what the mouse does on the maximize button.
pub(super) fn remove_title_bar(window: &Window, button: MaximizeButton, changed: impl Fn(OnButton) + 'static) {
    let Some(hwnd) = handle(window) else { return };
    let frame = Box::into_raw(Box::new(Frame { button, now: Cell::default(), changed: Box::new(changed) }));
    // SAFETY: the window belongs to this thread and lives. `frame` stays valid until the window
    // is destroyed, when `on_message` takes it back.
    unsafe {
        if SetWindowSubclass(hwnd, Some(on_message), ID, frame as usize) == 0 {
            drop(Box::from_raw(frame));
            tracing::warn!("the main window keeps its title bar");
            return;
        }
        // Have Windows ask for the frame again.
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, flags);
    }
}

/// The height of the title bar that is not there, in physical pixels. winit adds it to every
/// height it is asked for.
pub(super) fn missing_height(window: &Window) -> u32 {
    // SAFETY: only asks for numbers.
    let height = handle(window).map_or(0, |hwnd| unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYCAPTION, dpi) + edge(dpi)
    });
    height.unsigned_abs()
}

fn handle(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

/// How thick the edge is that resizes a window.
fn edge(dpi: u32) -> i32 {
    // SAFETY: only asks for numbers.
    unsafe { GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) }
}

/// Sees every message of the window before winit does.
unsafe extern "system" fn on_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
    // SAFETY: `data` is the `Frame` from `remove_title_bar`. It is only given back below, with
    // the last message this window gets.
    let frame = unsafe { &*(data as *const Frame) };
    // SAFETY: passes the message on as it came.
    let pass_on = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    let on_button = wparam == HTMAXBUTTON as usize;
    match message {
        WM_NCCALCSIZE if wparam != 0 => {
            // SAFETY: with this message and `wparam`, `lparam` points to these parameters.
            let area = unsafe { &raw mut (*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0] };
            // SAFETY: as above. Nothing else uses them at the same time.
            let top = unsafe { (*area).top };
            let result = pass_on();
            // All edges stay as they are, but the content begins at the very top. A maximized
            // window sticks out of the screen by the thickness of its edges.
            // SAFETY: as above.
            unsafe { (*area).top = top + if IsZoomed(hwnd) != 0 { edge(GetDpiForWindow(hwnd)) } else { 0 } };
            result
        }
        WM_NCHITTEST => match pass_on() {
            result if result == HTCLIENT as LRESULT => frame.hit(hwnd, lparam) as LRESULT,
            result => result,
        },
        WM_NCMOUSEMOVE => {
            frame.go_to(OnButton { hover: on_button, pressed: on_button && frame.now.get().pressed });
            if on_button {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` is complete and lives during the call.
                unsafe { TrackMouseEvent(&raw mut track) };
            }
            pass_on()
        }
        WM_NCMOUSELEAVE | WM_MOUSELEAVE => {
            frame.go_to(OnButton::default());
            pass_on()
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if on_button => {
            frame.go_to(OnButton { hover: true, pressed: true });
            0
        }
        WM_NCLBUTTONUP if on_button => {
            if frame.now.get().pressed {
                frame.go_to(OnButton { hover: true, pressed: false });
                // SAFETY: the window belongs to this thread and lives.
                unsafe { ShowWindow(hwnd, if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE }) };
            }
            0
        }
        WM_NCDESTROY => {
            // SAFETY: this is the last message, so nobody uses the frame after this.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(on_message), ID);
                drop(Box::from_raw(data as *mut Frame));
            }
            pass_on()
        }
        _ => pass_on(),
    }
}

impl Frame {
    /// What is at a point of the screen, for Windows.
    fn hit(&self, hwnd: HWND, position: LPARAM) -> u32 {
        // The two halves are signed: screens can be to the left of the first one.
        let mut point = POINT { x: i32::from(position as i16), y: i32::from((position >> 16) as i16) };
        let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: these only fill in the values given to them.
        let (dpi, is_maximized) = unsafe {
            ScreenToClient(hwnd, &raw mut point);
            GetClientRect(hwnd, &raw mut area);
            (GetDpiForWindow(hwnd), IsZoomed(hwnd) != 0)
        };
        self.hit_in(point, area.right, dpi, is_maximized)
    }

    fn hit_in(&self, POINT { x, y }: POINT, window_width: i32, dpi: u32, is_maximized: bool) -> u32 {
        let pixels = |length: f32| (length * dpi as f32 / 96.0).round() as i32;
        // The upper edge is inside of the content, so it is thinner than the others.
        let edge = pixels(5.0);
        if !is_maximized && y < edge {
            return match x {
                _ if x < 2 * edge => HTTOPLEFT,
                _ if x >= window_width - 2 * edge => HTTOPRIGHT,
                _ => HTTOP,
            };
        }
        let right = window_width - pixels(self.button.right);
        let is_on_button = (right - pixels(self.button.width)..right).contains(&x) && (0..pixels(self.button.height)).contains(&y);
        if is_on_button { HTMAXBUTTON } else { HTCLIENT }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_finds_the_edge_and_the_button() {
        let button = MaximizeButton { right: 46.0, width: 46.0, height: 34.0 };
        let frame = Frame { button, now: Cell::default(), changed: Box::new(|_| {}) };
        let hit = |x, y, is_maximized| frame.hit_in(POINT { x, y }, 1200, 144, is_maximized);
        assert_eq!((hit(3, 3, false), hit(600, 3, false), hit(1198, 3, false)), (HTTOPLEFT, HTTOP, HTTOPRIGHT));
        // The button is from 92 to 46 logical pixels, 138 to 69 physical ones, from the right.
        assert_eq!((hit(1062, 20, false), hit(1130, 50, false)), (HTMAXBUTTON, HTMAXBUTTON));
        assert_eq!((hit(1061, 20, false), hit(1131, 20, false), hit(1100, 51, false)), (HTCLIENT, HTCLIENT, HTCLIENT));
        assert_eq!(hit(1100, 0, true), HTMAXBUTTON, "a maximized window has no edge there");
    }
}
