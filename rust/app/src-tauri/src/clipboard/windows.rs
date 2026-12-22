//! The clipboard of Windows.

use std::time::Duration;
use std::{io, ptr, slice, thread};
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
};
use windows_sys::core::w;

const TEXT: u32 = CF_UNICODETEXT as u32;
/// Another program may have the clipboard open for a moment.
const TRIES: u32 = 5;
const WAIT: Duration = Duration::from_millis(30);

/// Call `changed` whenever there is something new on the clipboard. Only returns if that is not
/// possible.
pub(super) fn on_change(mut changed: impl FnMut()) -> io::Result<()> {
    // SAFETY: an invisible window of a class that Windows brings along, which only this thread uses
    // and which lives as long as the thread. Its messages are read into a struct we own.
    unsafe {
        let window =
            CreateWindowExW(0, w!("STATIC"), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, ptr::null_mut(), ptr::null_mut(), ptr::null());
        if window.is_null() || AddClipboardFormatListener(window) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut message = MSG::default();
        while GetMessageW(&raw mut message, ptr::null_mut(), 0, 0) > 0 {
            if message.message == WM_CLIPBOARDUPDATE {
                changed();
            }
            DispatchMessageW(&raw const message);
        }
    }
    Err(io::Error::last_os_error())
}

/// Whether the user works in a window of this app.
pub(super) fn is_app_in_front() -> bool {
    let mut process = 0;
    // SAFETY: only asks; without a window, `process` stays 0.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &raw mut process) };
    process == std::process::id()
}

/// The text another program has just put on the clipboard. `None` if it is longer than `max`, or
/// marked as private.
pub(super) fn copied_text(max: usize) -> Option<String> {
    if is_private() {
        return None;
    }
    let text = read(max + 1)?;
    (text.len() <= max).then(|| String::from_utf16_lossy(&text))
}

/// The first `max` characters of the text on the clipboard.
pub(super) fn text(max: usize) -> Option<String> {
    read(max).map(|text| String::from_utf16_lossy(&text))
}

/// Whether the program that copied asks others not to look.
fn is_private() -> bool {
    let is_marked = |name| {
        // SAFETY: a 0-terminated name; 0 (no format) comes back if it fails.
        unsafe {
            let format = RegisterClipboardFormatW(name);
            format != 0 && IsClipboardFormatAvailable(format) != 0
        }
    };
    is_marked(w!("ExcludeClipboardContentFromMonitorProcessing")) || is_marked(w!("Clipboard Viewer Ignore"))
}

/// The open clipboard, which is closed when this is dropped.
struct Clipboard;

impl Clipboard {
    fn open() -> io::Result<Self> {
        for tries_left in (0..TRIES).rev() {
            // SAFETY: it is opened for no window, and closed in `drop`.
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            if tries_left > 0 {
                thread::sleep(WAIT);
            }
        }
        Err(io::Error::last_os_error())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: this value exists only while the clipboard is open.
        unsafe { CloseClipboard() };
    }
}

/// Up to `max` UTF-16 units of the text on the clipboard.
fn read(max: usize) -> Option<Vec<u16>> {
    // SAFETY: only asks.
    if unsafe { IsClipboardFormatAvailable(TEXT) } == 0 {
        return None;
    }
    let _open = Clipboard::open().ok()?;
    // SAFETY: the memory belongs to the clipboard, which stays open until the end of this function.
    // It is locked while it is read, and only read within its size.
    unsafe {
        let memory: HGLOBAL = GetClipboardData(TEXT);
        if memory.is_null() {
            return None;
        }
        let text = GlobalLock(memory).cast::<u16>();
        if text.is_null() {
            return None;
        }
        let text = slice::from_raw_parts(text, (GlobalSize(memory) / size_of::<u16>()).min(max));
        let text = text.iter().copied().take_while(|unit| *unit != 0).collect();
        GlobalUnlock(memory);
        Some(text)
    }
}

/// Put text on the clipboard.
pub(super) fn set_text(text: &str) -> io::Result<()> {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let _open = Clipboard::open()?;
    // SAFETY: the memory has the size of `text` and is filled while it is locked. Then it belongs to
    // the clipboard, or it is freed if the clipboard does not take it.
    unsafe {
        if EmptyClipboard() == 0 {
            return Err(io::Error::last_os_error());
        }
        let memory: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice()));
        let target = if memory.is_null() { ptr::null_mut() } else { GlobalLock(memory).cast::<u16>() };
        if target.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(memory);
            return Err(error);
        }
        ptr::copy_nonoverlapping(text.as_ptr(), target, text.len());
        GlobalUnlock(memory);
        let taken: HANDLE = SetClipboardData(TEXT, memory);
        if taken.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(memory);
            return Err(error);
        }
    }
    Ok(())
}
