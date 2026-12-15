//! Offer to download links the user copies: file links (by extension), magnet links and
//! pages of video sites. Only the clipboard's change counter is polled; the text is read
//! only when it changed, never stored, never sent anywhere, and nothing is added without
//! the user clicking Download in the popup and then confirming in the New download dialog.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// Longest clipboard text that is looked at (a link, not a document).
const MAX_TEXT: usize = 4096;
/// Popup size in logical pixels (the card plus room for its shadow).
const POPUP_W: f64 = 404.0;
const POPUP_H: f64 = 132.0;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Offer {
    pub link: String,
    /// "file", "torrent" or "video".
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
    if abdm_core::torrent::is_magnet(t) {
        let name = t
            .split(['?', '&'])
            .find_map(|kv| kv.strip_prefix("dn="))
            .map(|n| percent_decode(n).replace('+', " "))
            .unwrap_or_else(|| "Torrent".into());
        return Some(Offer { link: t.into(), kind: "torrent", name, host: "magnet link".into() });
    }
    let url = url::Url::parse(t).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_start_matches("www.").trim_start_matches("m.").to_ascii_lowercase();
    let file = abdm_core::filename::from_url(t);
    let ext = file.as_deref().and_then(|f| f.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase());
    if let (Some(f), Some(e)) = (&file, &ext) {
        if e == "torrent" || e == "m3u8" || extensions.iter().any(|x| x == e) {
            return Some(Offer { link: t.into(), kind: if e == "torrent" { "torrent" } else { "file" }, name: f.clone(), host });
        }
    }
    let path = url.path();
    let video = VIDEO_SITES.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")))
        && path.len() > 1
        && !matches!(path, "/feed" | "/results" | "/explore" | "/home");
    video.then(|| Offer { link: t.into(), kind: "video", name: "Video".into(), host })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).chars().take(200).collect()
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
                // Copying inside the app itself (Copy link) is not an offer.
                if app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false) {
                    continue;
                }
                let Some(text) = read_text() else { continue };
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
                let app2 = app.clone();
                let _ = app.run_on_main_thread(move || show(&app2, offer));
            }
        })
        .expect("clipboard thread");
}

fn show(app: &AppHandle, offer: Offer) {
    *app.state::<ClipState>().current.lock().unwrap_or_else(|p| p.into_inner()) = Some(offer.clone());
    let win = match app.get_webview_window("clip") {
        Some(w) => w,
        None => match WebviewWindowBuilder::new(app, "clip", WebviewUrl::App("clip.html".into()))
            .title("AB Download Manager")
            .inner_size(POPUP_W, POPUP_H)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .focused(false)
            .focusable(false)
            .visible(false)
            .build()
        {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("clipboard popup: {e}");
                return;
            }
        },
    };
    // Bottom-right corner of the screen the mouse is on, above the taskbar.
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let wa = m.work_area();
        let scale = m.scale_factor();
        let (w, h) = ((POPUP_W * scale) as i32, (POPUP_H * scale) as i32);
        let x = wa.position.x + wa.size.width as i32 - w - (8.0 * scale) as i32;
        let y = wa.position.y + wa.size.height as i32 - h - (8.0 * scale) as i32;
        let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    }
    let _ = win.emit_to("clip", "clip-offer", &offer);
    let _ = win.show();
}

pub fn current(app: &AppHandle) -> Option<Offer> {
    app.state::<ClipState>().current.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn take(app: &AppHandle) -> Option<Offer> {
    hide(app);
    app.state::<ClipState>().current.lock().unwrap_or_else(|p| p.into_inner()).take()
}

pub fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("clip") {
        let _ = w.hide();
    }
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

/// The clipboard's text, if it holds short text. Tries a few times: another program may
/// have the clipboard open for a moment.
#[cfg(windows)]
fn read_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: standard clipboard protocol; the handle is only used between Open and Close,
    // and the locked memory is read within its reported size.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        if !opened {
            return None;
        }
        let mut text = None;
        let h = GetClipboardData(CF_UNICODETEXT);
        if !h.is_null() {
            let size = GlobalSize(h as _) / 2;
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let max = size.min(MAX_TEXT + 1);
                let slice = std::slice::from_raw_parts(p, max);
                let len = slice.iter().position(|&c| c == 0).unwrap_or(max);
                if len <= MAX_TEXT {
                    text = Some(String::from_utf16_lossy(&slice[..len]));
                }
                GlobalUnlock(h as _);
            }
        }
        CloseClipboard();
        text
    }
}

#[cfg(not(windows))]
fn read_text() -> Option<String> {
    None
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
        assert_eq!(candidate("https://example.com/x.torrent", &ext).unwrap().kind, "torrent");
        let m = candidate("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=My%20Show", &ext).unwrap();
        assert_eq!((m.kind, m.name.as_str()), ("torrent", "My Show"));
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
        ] {
            assert!(candidate(t, &ext).is_none(), "{t}");
        }
    }
}
