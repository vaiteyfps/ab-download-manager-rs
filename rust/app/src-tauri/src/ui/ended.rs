//! What appears when a download ends, as in AB Download Manager: the "Download Completed"
//! window (Open, Open Folder, drag the file to another app), or "Download Error" with an
//! explanation and what to do about it.

use super::{fmt, manager, shared, CompletedWindow, DownloadErrorWindow};
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{AppBehavior, DownloadId, DownloadSnapshot, DownloadStatus};
use slint::{CloseRequestResponse, ComponentHandle};
use std::cell::RefCell;
use std::collections::HashMap;

/// At most this many of these windows at once; after that it is a notification.
const MAX_OPEN: usize = 5;

thread_local! {
    static DONE: RefCell<HashMap<DownloadId, CompletedWindow>> = RefCell::default();
    static FAILED: RefCell<HashMap<DownloadId, DownloadErrorWindow>> = RefCell::default();
}

fn open_count() -> usize {
    DONE.with(|d| d.borrow().len()) + FAILED.with(|f| f.borrow().len())
}

#[derive(Debug, PartialEq, Eq)]
enum Show {
    Nothing,
    Window,
    Notification,
}

/// How to tell the user that `s` ended. `progress_open`: its progress window is open.
/// `room`: a window may pop up (not too many of them, no full-screen game or presentation).
fn how(s: &DownloadSnapshot, prefs: &AppBehavior, progress_open: bool, room: bool) -> Show {
    // Downloads that a queue started by itself do not pop up, unless they are being watched.
    // A progress window that is open already shows the error.
    let (window, notification) = match s.status {
        DownloadStatus::Completed => (!s.by_queue || progress_open, prefs.notify_on_complete),
        DownloadStatus::Error => (!s.by_queue && !progress_open, prefs.notify_on_error),
        _ => return Show::Nothing,
    };
    let window = window && prefs.complete_window;
    if window && room {
        Show::Window
    } else if window || notification {
        Show::Notification
    } else {
        Show::Nothing
    }
}

/// These downloads just finished or failed.
pub fn ended(snaps: &[DownloadSnapshot]) {
    let prefs = manager().settings().app;
    for s in snaps {
        let progress_open = super::progress::is_open(s.id);
        let room = open_count() < MAX_OPEN && !super::imp::full_screen();
        let show = how(s, &prefs, progress_open, room);
        let shown = show == Show::Window && if s.status == DownloadStatus::Completed { completed(s) } else { failed(s) };
        if s.status == DownloadStatus::Completed {
            super::progress::close(s.id);
        }
        if show != Show::Nothing && !shown {
            notify(s);
        }
    }
}

fn is_threat(s: &DownloadSnapshot) -> bool {
    matches!(s.scan, Some(ScanResult::Threat(_)))
}

fn notify(s: &DownloadSnapshot) {
    if s.status == DownloadStatus::Completed {
        crate::notify("Download complete", &s.name);
    } else {
        let title = if is_threat(s) { "Threat found in download" } else { "Download failed" };
        crate::notify(title, &format!("{}: {}", s.name, s.error.as_deref().unwrap_or_default()));
    }
}

/// Downloads changed: close the windows of those that are gone or were started again.
pub fn changed(snaps: &[DownloadSnapshot], removed: &[DownloadId]) {
    let restarted = snaps.iter().filter(|s| s.status == DownloadStatus::Downloading).map(|s| s.id);
    for id in removed.iter().copied().chain(restarted) {
        close(id);
    }
}

pub fn retheme() {
    DONE.with(|d| {
        for w in d.borrow().values() {
            super::themed(w);
            super::abdm_title_bar(w);
        }
    });
    FAILED.with(|f| {
        for w in f.borrow().values() {
            super::themed(w);
            super::abdm_title_bar(w);
        }
    });
}

fn close(id: DownloadId) {
    let done = DONE.with(|d| d.borrow_mut().remove(&id));
    let failed = FAILED.with(|f| f.borrow_mut().remove(&id));
    if let Some(w) = &done {
        let _ = w.hide();
    }
    if let Some(w) = &failed {
        let _ = w.hide();
    }
    if done.is_some() || failed.is_some() {
        super::later(move || drop((done, failed)));
    }
}

// ------------------------------------------------------------------ finished

/// The line under the file name: what the virus scan and extracting had to say. (text,
/// kind as in the window, is a link to the extracted files)
fn note(s: &DownloadSnapshot) -> (String, i32, bool) {
    match (&s.extracted, &s.scan) {
        (Some(ExtractResult::Extracted(p)), _) => {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (format!("Extracted to \"{name}\" (click to show)"), 1, true)
        }
        (Some(ExtractResult::Failed(e)), _) => (format!("Not extracted: {e}"), 2, false),
        (None, Some(ScanResult::Clean)) => ("Virus scan: no threats found".into(), 0, false),
        _ => (String::new(), 0, false),
    }
}

fn completed(s: &DownloadSnapshot) -> bool {
    let id = s.id;
    close(id);
    let shift = open_count();
    let w = match super::create(super::Kind::Quiet, CompletedWindow::new) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open the finished window: {e}");
            return false;
        }
    };
    super::themed(&w);
    w.set_window_title(shared(format!("100%-{}", s.name)));
    w.set_name(shared(s.name.as_str()));
    w.set_size(shared(fmt::size(s.content_length.unwrap_or(s.downloaded))));
    w.set_kind(if s.media_format.is_some() && !s.name.contains('.') { 3 } else { fmt::file_kind(&s.name) });
    let (text, kind, link) = note(s);
    w.set_note(shared(text));
    w.set_note_kind(kind);
    w.set_note_link(link);
    w.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::HideWindow
    });
    w.on_close_window(move || close(id));
    w.on_open(move || match crate::open_file(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the file", &e),
    });
    w.on_open_with(move || match crate::finished_file(super::app(), id) {
        Ok(path) => super::imp::open_with(path),
        Err(e) => super::dialogs::message("Cannot open the file", &e),
    });
    w.on_open_folder(move || match crate::show_in_folder(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the folder", &e),
    });
    w.on_open_extracted(move || match crate::open_extracted(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the folder", &e),
    });
    w.on_drag_file(move || {
        let Some(w) = DONE.with(|d| d.borrow().get(&id).map(|w| w.clone_strong())) else { return };
        match crate::finished_file(super::app(), id) {
            // Once this callback is over: it takes until the user drops the file.
            Ok(path) => super::later(move || {
                super::drag::out(w.window(), &path);
                if !path.exists() {
                    // Moved (Shift was down): there is nothing left to open here.
                    close(id);
                }
            }),
            Err(e) => super::dialogs::message("Cannot drag the file", &e),
        }
    });
    super::place_shifted(w.window(), 450.0, 160.0, shift);
    DONE.with(|d| d.borrow_mut().insert(id, w.clone_strong()));
    super::show_quietly(&w)
}

// ------------------------------------------------------------------ failed

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    None,
    Retry,
    Restart,
}

struct Explained {
    title: &'static str,
    description: String,
    suggestion: &'static str,
    action: Action,
}

/// AB Download Manager's explanations for each kind of failure.
fn explain(s: &DownloadSnapshot) -> Explained {
    let error = s.error.as_deref().unwrap_or_default();
    let with_error = |text: &str| if error.is_empty() { text.to_string() } else { format!("{text}\n\nMessage: {error}") };
    let e = |title, description: String, suggestion, action| Explained { title, description, suggestion, action };
    match s.error_code.as_deref().unwrap_or_default() {
        "http_401" => e(
            "Authentication Required",
            "The server requires authentication before allowing the download. Your current session does not have valid credentials.".into(),
            "Log in through your browser and download the file again from there, or enter the user name and password when you add the download.",
            Action::None,
        ),
        "http_403" => e(
            "Access Denied",
            "The server is blocking access to this file. This may be due to missing permissions, region restrictions, or expired access.".into(),
            "Ensure you have permission to access the file. If the link has expired, start the download again from the website.",
            Action::Retry,
        ),
        "http_404" => e(
            "Not Found",
            "The requested file does not exist on the server. It may have been moved, renamed, or deleted.".into(),
            "Verify the download URL or check for an updated link on the source website.",
            Action::None,
        ),
        "http_407" => e(
            "Proxy Authentication Required",
            "The proxy server requires authentication before it can forward your request.".into(),
            "Check your proxy credentials in settings or disable the proxy if it is not required.",
            Action::Retry,
        ),
        "http_429" => e(
            "Too Many Requests",
            "The server is limiting requests because too many downloads were started in a short period of time.".into(),
            "Wait before retrying or reduce the number of parallel downloads and connections.",
            Action::Retry,
        ),
        "http_4xx" => e(
            "Request Failed",
            with_error("The server rejected the download request due to a client-side issue such as an invalid request, missing permissions, or an incorrect URL."),
            "Check the download link, login status, or access permissions.",
            Action::Retry,
        ),
        "http_503" => e(
            "Service Unavailable",
            "The server is temporarily unavailable due to maintenance or overload.".into(),
            "Try again later or check the service status if available.",
            Action::Retry,
        ),
        "http_5xx" => e(
            "Server Error",
            with_error("The server encountered an internal error while processing the download request. This is usually temporary and not caused by your device."),
            "Try again later.",
            Action::Retry,
        ),
        "http" => e(
            "Download Failed",
            with_error("The server responded with an unexpected HTTP status."),
            "Try again later or verify the download link. If you are using a proxy or VPN, try disabling it.",
            Action::Retry,
        ),
        "changed" => e(
            "File Changed",
            "The file on the server has changed since the download started. The partial download may no longer match the current file.".into(),
            "Restart the download to ensure file integrity.",
            Action::Restart,
        ),
        "checksum" => e(
            "File Damaged",
            with_error("The file that arrived is not the one the checksum belongs to."),
            "Restart the download. If it happens again, check that the checksum is the right one for this file.",
            Action::Restart,
        ),
        "no_resume" => e(
            "Resume No Longer Supported",
            "The server no longer supports resuming this download.".into(),
            "Restart the download from the beginning.",
            Action::Restart,
        ),
        "no_space" => e(
            "Not Enough Disk Space",
            with_error("There is not enough free disk space to complete the download."),
            "Free up disk space and try again.",
            Action::Retry,
        ),
        "write" => e(
            "Write Error",
            with_error("Cannot write to the download destination."),
            "Choose a different download folder or update folder permissions. Ensure the application has the correct permissions to write to this location.",
            Action::Retry,
        ),
        "timeout" => e(
            "Connection Timed Out",
            "The server took too long to respond and the connection was closed. This usually happens due to slow internet, high server load, or unstable network conditions.".into(),
            "Check your internet connection and try again.",
            Action::Retry,
        ),
        "unknown_host" => e(
            "Server Not Found",
            "The server address could not be resolved. This usually means the domain name is incorrect, the server is down, or there is a DNS issue on your network.".into(),
            "Ensure you are connected to the internet, verify the download URL, and try again. If the issue continues, try switching networks.",
            Action::Retry,
        ),
        "unreachable" => e(
            "Cannot Connect",
            with_error("The server could not be reached, or it refused the connection."),
            "Check your internet connection and try again. If you are using a VPN or proxy, try disabling it.",
            Action::Retry,
        ),
        "reset" => e(
            "Connection Reset",
            "The connection was unexpectedly closed while downloading the file. This usually happens due to network instability, server interruption, or a firewall closing the connection.".into(),
            "Check your internet connection and try again. If you are using a VPN or proxy, try disabling it. If the issue persists, it may be caused by the server.",
            Action::Retry,
        ),
        "ssl" => e(
            "Secure Connection Failed",
            "The secure connection could not be established because the server's certificate could not be verified. This may be caused by an incorrect system clock, a misconfigured server, or network interception.".into(),
            "Check your system date and time.\nIf you are using a proxy, VPN, or antivirus with HTTPS inspection, try disabling it.\nIf the issue persists, the server may have an invalid or misconfigured certificate.",
            Action::Retry,
        ),
        "threat" => e(
            "Threat Found",
            if error.is_empty() { "Microsoft Defender found a threat in this file.".into() } else { error.to_string() },
            "Do not open the file. Delete this download together with its file, and only get it again from a source you trust.",
            Action::None,
        ),
        _ => e(
            "Something Went Wrong",
            with_error("An unexpected error occurred while downloading the file."),
            "Try restarting the download. If the issue continues, check your internet connection and the download link.",
            Action::Retry,
        ),
    }
}

/// Is starting over the way out of this failure?
pub fn needs_restart(s: &DownloadSnapshot) -> bool {
    s.status == DownloadStatus::Error && explain(s).action == Action::Restart
}

/// "Access Denied", "Not Found", ...
pub fn error_title(s: &DownloadSnapshot) -> &'static str {
    explain(s).title
}

/// The user asks what went wrong.
pub fn show_error(s: &DownloadSnapshot) {
    if s.status == DownloadStatus::Error {
        failed(s);
    }
}

fn failed(s: &DownloadSnapshot) -> bool {
    let id = s.id;
    close(id);
    let shift = open_count();
    let w = match super::create(super::Kind::Quiet, DownloadErrorWindow::new) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open the error window: {e}");
            return false;
        }
    };
    super::themed(&w);
    let x = explain(s);
    w.set_heading(shared(x.title));
    w.set_link(shared(fmt::middle(&s.link, 54)));
    w.set_description(shared(format!("{}\n\n{}", s.name, x.description)));
    w.set_suggestion(shared(x.suggestion));
    w.set_action(shared(match x.action {
        Action::None => "",
        Action::Retry => "Try Again",
        Action::Restart => "Restart Download",
    }));
    w.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::HideWindow
    });
    w.on_close_window(move || close(id));
    let text = format!("{}\n{}\n{}\n\n{}\n\nSuggestion: {}", x.title, s.name, s.link, x.description, x.suggestion);
    w.on_copy(move || {
        crate::clipboard::copy(super::app(), &text);
    });
    w.on_act(move || {
        close(id);
        if x.action == Action::Restart {
            super::main_win::restart(vec![id]);
        } else {
            super::main_win::resume(&[id]);
        }
    });
    super::place_shifted(w.window(), 400.0, 300.0, shift);
    FAILED.with(|f| f.borrow_mut().insert(id, w.clone_strong()));
    super::show_quietly(&w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(status: DownloadStatus, by_queue: bool) -> DownloadSnapshot {
        DownloadSnapshot { status, by_queue, ..crate::test_snapshot() }
    }

    #[test]
    fn who_gets_a_window() {
        use DownloadStatus::*;
        let on = AppBehavior::default();
        let off = AppBehavior { complete_window: false, ..on.clone() };
        let silent = AppBehavior { notify_on_complete: false, notify_on_error: false, ..on.clone() };
        // Started by the user: with or without the progress window.
        assert_eq!(how(&snap(Completed, false), &on, false, true), Show::Window);
        assert_eq!(how(&snap(Completed, false), &on, true, true), Show::Window);
        // A queue works through its list without popping up, except for the one on screen.
        assert_eq!(how(&snap(Completed, true), &on, false, true), Show::Notification);
        assert_eq!(how(&snap(Completed, true), &on, true, true), Show::Window);
        assert_eq!(how(&snap(Completed, true), &silent, false, true), Show::Nothing);
        // Not over a game, and not dozens; the user still hears about it.
        assert_eq!(how(&snap(Completed, false), &on, false, false), Show::Notification);
        assert_eq!(how(&snap(Completed, false), &silent, false, false), Show::Notification);
        // Turned off in the settings.
        assert_eq!(how(&snap(Completed, false), &off, true, true), Show::Notification);
        // Failures: the open progress window already shows it.
        assert_eq!(how(&snap(Error, false), &on, false, true), Show::Window);
        assert_eq!(how(&snap(Error, false), &on, true, true), Show::Notification);
        assert_eq!(how(&snap(Error, true), &silent, false, true), Show::Nothing);
        assert_eq!(how(&snap(Paused, false), &on, false, true), Show::Nothing);
    }

    #[test]
    fn failures_are_explained() {
        let codes = [
            "http_401",
            "http_403",
            "http_404",
            "http_407",
            "http_429",
            "http_4xx",
            "http_503",
            "http_5xx",
            "http",
            "changed",
            "checksum",
            "no_resume",
            "no_space",
            "write",
            "timeout",
            "unknown_host",
            "unreachable",
            "reset",
            "ssl",
            "threat",
        ];
        for code in codes {
            let mut s = snap(DownloadStatus::Error, false);
            s.error_code = Some(code.into());
            let x = explain(&s);
            assert_ne!(x.title, "Something Went Wrong", "{code}");
            assert!(!x.description.is_empty() && !x.suggestion.is_empty());
            assert_eq!(needs_restart(&s), matches!(code, "changed" | "checksum" | "no_resume"));
        }
        // From an older version's list, without a code.
        let mut s = snap(DownloadStatus::Error, false);
        s.error = Some("boom".into());
        assert!(explain(&s).description.contains("boom"));
    }
}
