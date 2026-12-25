//! What the windows want to know from Windows.

use std::mem;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// The part of a screen that windows can use, in physical pixels.
pub(super) struct Screen {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) width: i32,
    pub(super) height: i32,
    /// Physical pixels per logical one.
    pub(super) scale: f32,
}

/// The screen the mouse is on, where the user has just clicked something. While the PC is locked,
/// Windows does not tell where that is. Then it is the first screen.
pub(super) fn screen_with_mouse() -> Option<Screen> {
    // SAFETY: these only fill in the values given to them, which live here.
    unsafe {
        let mut mouse = POINT { x: 0, y: 0 };
        // If this fails, the point stays where the first screen begins.
        GetCursorPos(&raw mut mouse);
        let monitor = MonitorFromPoint(mouse, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..mem::zeroed() };
        if GetMonitorInfoW(monitor, &raw mut info) == 0 {
            return None;
        }
        let (mut dpi, mut same) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut same) != 0 {
            dpi = 96;
        }
        let area = info.rcWork;
        Some(Screen {
            left: area.left,
            top: area.top,
            width: area.right - area.left,
            height: area.bottom - area.top,
            scale: dpi as f32 / 96.0,
        })
    }
}

/// Whether a game has the whole screen, or a presentation is on, and nothing should pop up.
///
/// Windows also knows when any program fills the screen, but that is true for a browser after
/// F11 as well, and there a window is welcome.
pub(super) fn is_full_screen() -> bool {
    let mut state = 0;
    // SAFETY: this only fills in `state`.
    let known = unsafe { SHQueryUserNotificationState(&raw mut state) } >= 0;
    known && matches!(state, QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
}

/// Whether "Animation effects" are on in the settings of Windows.
pub(super) fn animations_are_on() -> bool {
    let mut on = 1_i32;
    // SAFETY: this only fills in `on`, a `BOOL`, which is what this question expects.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    on != 0
}

/// Whether the user prefers dark apps in the settings of Windows.
pub(super) fn prefers_dark() -> bool {
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    let light = RegKey::predef(HKEY_CURRENT_USER).open_subkey(PERSONALIZE).and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"));
    light.is_ok_and(|light| light == 0)
}
