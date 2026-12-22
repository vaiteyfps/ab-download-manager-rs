//! Offer to download links the user copies: file links (by extension) and pages of video
//! sites. Only the clipboard's change counter is polled; the text is read
//! only when it changed, never stored, never sent anywhere, and nothing is added without
//! the user clicking Download in the popup and then confirming in "Download File Info".

use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Longest clipboard text that is looked at (a link, not a document).
const MAX_TEXT: usize = 4096;
/// Longest text read for "Add links from the clipboard": thousands of links.
const MAX_LIST: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub link: String,
    /// "file" or "video".
    pub kind: &'static str,
    pub name: String,
    pub host: String,
}

#[derive(Default)]
pub struct ClipState {
    current: Mutex<Option<Offer>>,
    last_link: Mutex<String>,
}

/// Sites whose pages are worth offering as videos (yt-dlp supports many more; those can
/// still be pasted into New download).
const VIDEO_SITES: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "vimeo.com",
    "dailymotion.com",
    "twitch.tv",
    "x.com",
    "twitter.com",
    "tiktok.com",
    "instagram.com",
    "facebook.com",
    "reddit.com",
    "soundcloud.com",
    "bilibili.com",
    "streamable.com",
];

/// Whether copied text is a link worth offering, and how to describe it.
pub fn candidate(text: &str, extensions: &[String]) -> Option<Offer> {
    let t = text.trim();
    if t.is_empty() || t.len() > MAX_TEXT || t.chars().any(char::is_whitespace) {
        return None;
    }
    let url = url::Url::parse(t).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_start_matches("www.").trim_start_matches("m.").to_ascii_lowercase();
    let file = abdm_core::filename::from_url(t);
    let ext = file.as_deref().and_then(|f| f.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase());
    if let (Some(f), Some(e)) = (&file, &ext) {
        if e == "m3u8" || extensions.iter().any(|x| x == e) {
            return Some(Offer { link: t.into(), kind: "file", name: f.clone(), host });
        }
    }
    let path = url.path();
    let video = VIDEO_SITES.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")))
        && path.len() > 1
        && !matches!(path, "/feed" | "/results" | "/explore" | "/home");
    video.then(|| Offer { link: t.into(), kind: "video", name: "Video".into(), host })
}

/// Watch the clipboard on a background thread.
pub fn spawn(app: AppHandle) {
    std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let mut seen = sequence();
            loop {
                std::thread::sleep(Duration::from_millis(600));
                let now = sequence();
                if now == seen {
                    continue;
                }
                seen = now;
                let st = app.state::<crate::AppState>();
                let settings = st.manager.settings();
                if !settings.app.clipboard_watch {
                    continue;
                }
                // Copying inside the app itself (Copy address, a text field) is not an offer.
                if app_is_in_front() {
                    continue;
                }
                let Some(text) = read_text(MAX_TEXT, false) else { continue };
                let extensions: Vec<String> = settings.categories.iter().flat_map(|c| c.extensions.iter().cloned()).collect();
                let Some(offer) = candidate(&text, &extensions) else { continue };
                let clip = app.state::<ClipState>();
                {
                    let mut last = clip.last_link.lock().unwrap_or_else(|p| p.into_inner());
                    if *last == offer.link {
                        continue;
                    }
                    *last = offer.link.clone();
                }
                *clip.current.lock().unwrap_or_else(|p| p.into_inner()) = Some(offer.clone());
                crate::ui::clip_show(offer);
            }
        })
        .expect("clipboard thread");
}

/// The offer the popup shows, taken when the user clicks Download.
pub fn take(app: &AppHandle) -> Option<Offer> {
    app.state::<ClipState>().current.lock().unwrap_or_else(|p| p.into_inner()).take()
}

pub fn forget(app: &AppHandle) {
    app.state::<ClipState>().current.lock().unwrap_or_else(|p| p.into_inner()).take();
}

/// Put text on the clipboard (Copy address). The watcher does not offer it back.
pub fn copy(app: &AppHandle, text: &str) -> bool {
    *app.state::<ClipState>().last_link.lock().unwrap_or_else(|p| p.into_inner()) = text.trim().to_string();
    write_text(text)
}

/// Whether a window of this app is the one the user is working in.
#[cfg(windows)]
fn app_is_in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries; a null window gives process id 0.
    unsafe {
        let w = GetForegroundWindow();
        if w.is_null() {
            return false;
        }
        GetWindowThreadProcessId(w, &mut pid);
    }
    pid == std::process::id()
}

#[cfg(not(windows))]
fn app_is_in_front() -> bool {
    false
}

#[cfg(windows)]
fn sequence() -> u32 {
    // SAFETY: no arguments; returns a counter.
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn sequence() -> u32 {
    0
}

#[cfg(windows)]
fn open_clipboard() -> bool {
    use windows_sys::Win32::System::DataExchange::OpenClipboard;
    for _ in 0..5 {
        // SAFETY: no owner window; closed again by the caller.
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    false
}

/// Whether the program that copied asked others not to look (password managers do).
#[cfg(windows)]
fn is_private() -> bool {
    use windows_sys::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    ["ExcludeClipboardContentFromMonitorProcessing", "Clipboard Viewer Ignore"].iter().any(|name| {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a 0-terminated name; returns 0 on failure, which is no format.
        unsafe {
            let format = RegisterClipboardFormatW(wide.as_ptr());
            format != 0 && IsClipboardFormatAvailable(format) != 0
        }
    })
}

#[cfg(not(windows))]
fn is_private() -> bool {
    false
}

/// The clipboard's text, up to `max` characters. `asked`: the user asked for it, so a
/// longer text is cut off; the watcher ignores those, and everything marked as private.
/// Tries a few times: another program may have the clipboard open for a moment.
#[cfg(windows)]
fn read_text(max: usize, asked: bool) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: standard clipboard protocol; the handle is only used between Open and Close,
    // and the locked memory is read within its reported size.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || !open_clipboard() {
            return None;
        }
        let mut text = None;
        let h = if asked || !is_private() { GetClipboardData(CF_UNICODETEXT) } else { std::ptr::null_mut() };
        if !h.is_null() {
            let size = GlobalSize(h as _) / 2;
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let slice = std::slice::from_raw_parts(p, size.min(max + 1));
                let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                if len <= max || asked {
                    text = Some(String::from_utf16_lossy(&slice[..len.min(max)]));
                }
                GlobalUnlock(h as _);
            }
        }
        CloseClipboard();
        text
    }
}

#[cfg(not(windows))]
fn read_text(_: usize, _: bool) -> Option<String> {
    None
}

/// The text to look for links in (Add links from the clipboard).
pub fn read_any() -> Option<String> {
    let mut text = read_text(MAX_LIST, true)?;
    if text.len() >= MAX_LIST {
        // Cut off: the last link may be only half there.
        text.truncate(text.rfind(char::is_whitespace).unwrap_or(0));
    }
    Some(text)
}

#[cfg(windows)]
fn write_text(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the memory is allocated with the size of `wide`, filled while locked, and
    // handed to the clipboard (which then owns it); freed only if that fails.
    unsafe {
        if !open_clipboard() {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard() != 0 {
            let h = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if !h.is_null() {
                let p = GlobalLock(h) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                    GlobalUnlock(h);
                    ok = !SetClipboardData(CF_UNICODETEXT, h as _).is_null();
                }
                if !ok {
                    GlobalFree(h);
                }
            }
        }
        CloseClipboard();
        ok
    }
}

#[cfg(not(windows))]
fn write_text(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_offered() {
        let ext: Vec<String> = ["zip", "mp4", "exe"].map(String::from).to_vec();
        let o = candidate("https://example.com/files/setup.exe", &ext).unwrap();
        assert_eq!((o.kind, o.name.as_str(), o.host.as_str()), ("file", "setup.exe", "example.com"));
        assert_eq!(candidate("  https://example.com/a.zip?x=1  ", &ext).unwrap().name, "a.zip");
        assert_eq!(candidate("https://www.youtube.com/watch?v=abc", &ext).unwrap().kind, "video");
        assert_eq!(candidate("https://youtu.be/abc", &ext).unwrap().kind, "video");
        // Not offered: pages, plain text, other schemes, sentences with links, site home pages.
        for t in [
            "https://example.com/page.html",
            "hello world",
            "ftp://example.com/a.zip",
            "see https://example.com/a.zip",
            "https://www.youtube.com/",
            "https://notyoutube.com/watch?v=1",
            "file:///C:/a.zip",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=My%20Show",
            "https://example.com/x.torrent",
        ] {
            assert!(candidate(t, &ext).is_none(), "{t}");
        }
    }
}
