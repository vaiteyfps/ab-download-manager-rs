//! A download's progress window (IDM style: status, speed limiter, options on completion),
//! which turns into "Download complete" when it finishes.

use super::{fmt, icons, manager, shared, ConnRow, PartRow, ProgressWindow};
use crate::PowerAction;
use abdm_core::{DownloadId, DownloadSnapshot, DownloadStatus};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;

/// At most this many progress windows at once.
const MAX_OPEN: usize = 8;

thread_local! {
    static OPEN: RefCell<HashMap<DownloadId, ProgressWindow>> = RefCell::default();
}

fn set_open_list() {
    let ids: Vec<DownloadId> = OPEN.with(|o| o.borrow().keys().copied().collect());
    if let Ok(mut v) = super::PROGRESS_OPEN.lock() {
        *v = ids;
    }
}

fn get(id: DownloadId) -> Option<ProgressWindow> {
    OPEN.with(|o| o.borrow().get(&id).map(|w| w.clone_strong()))
}

/// Show the progress window of a download (bring it forward if it is open).
pub fn open(id: DownloadId) {
    if let Some(w) = get(id) {
        super::show_front(w.window());
        return;
    }
    if OPEN.with(|o| o.borrow().len()) >= MAX_OPEN {
        return;
    }
    let Some(s) = manager().get(id) else { return };
    let w = match ProgressWindow::new() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open a progress window: {e}");
            return;
        }
    };
    super::themed(&w);
    let settings = manager().settings();
    w.set_show_complete(settings.app.complete_window);
    w.set_when_done(crate::when_done(super::app()).index());
    w.set_limit_on(s.speed_limit > 0);
    w.set_limit_kb(shared(if s.speed_limit > 0 { (s.speed_limit / 1024).to_string() } else { "500".into() }));
    w.set_file_icon(icons::for_name(&s.name));
    fill(&w, &s);
    wire(&w, id);
    super::place(w.window(), 580.0, w.get_content_height());
    OPEN.with(|o| o.borrow_mut().insert(id, w.clone_strong()));
    set_open_list();
    super::show_front(w.window());
}

fn close(id: DownloadId) {
    let w = OPEN.with(|o| o.borrow_mut().remove(&id));
    set_open_list();
    if let Some(w) = w {
        let _ = w.hide();
        super::later(move || drop(w));
    }
}

pub fn retheme() {
    let all: Vec<ProgressWindow> = OPEN.with(|o| o.borrow().values().map(|w| w.clone_strong()).collect());
    for w in all {
        super::themed(&w);
        super::title_bar(w.window());
    }
}

pub fn when_done(a: PowerAction) {
    let all: Vec<ProgressWindow> = OPEN.with(|o| o.borrow().values().map(|w| w.clone_strong()).collect());
    for w in all {
        w.set_when_done(a.index());
    }
}

pub fn changed(snaps: &[DownloadSnapshot], removed: &[DownloadId]) {
    for id in removed {
        close(*id);
    }
    for s in snaps {
        let Some(w) = get(s.id) else { continue };
        if s.status == DownloadStatus::Completed && !s.extracting && !w.get_done() {
            if manager().settings().app.complete_window {
                w.set_file_icon(icons::for_name(&s.name));
                fill_done(&w, s);
                super::show_front(w.window());
            } else {
                close(s.id);
            }
            continue;
        }
        if w.get_done() {
            fill_done(&w, s);
        } else {
            fill(&w, s);
        }
    }
}

fn fill(w: &ProgressWindow, s: &DownloadSnapshot) {
    let p = fmt::progress_of(s);
    let state = fmt::state_of(s, false);
    let pct = if p >= 0.0 { format!("{:.0}%", (p * 100.0).floor()) } else { String::new() };
    w.set_window_title(shared(if pct.is_empty() { s.name.clone() } else { format!("{pct} {}", s.name) }));
    w.set_name(shared(s.name.as_str()));
    w.set_url(shared(s.link.as_str()));
    w.set_state(state);
    w.set_pct_text(shared(pct));
    w.set_progress(p.max(0.0));
    w.set_indeterminate(p < 0.0 && s.status == DownloadStatus::Downloading);
    let status = match s.status {
        DownloadStatus::Downloading if s.scanning => "Scanning for viruses…".to_string(),
        DownloadStatus::Downloading if s.extracting => "Extracting…".to_string(),
        DownloadStatus::Downloading if s.processing => "Converting…".to_string(),
        DownloadStatus::Downloading if s.downloaded == 0 && s.speed == 0 => "Connecting…".to_string(),
        DownloadStatus::Downloading => "Receiving data…".to_string(),
        DownloadStatus::Completed if s.extracting => "Extracting…".to_string(),
        DownloadStatus::Completed => "Complete".to_string(),
        DownloadStatus::Error => "Error".to_string(),
        DownloadStatus::Paused | DownloadStatus::Added => "Paused".to_string(),
    };
    w.set_status_text(shared(status));
    w.set_size_text(shared(match s.content_length {
        Some(t) => fmt::bytes(t),
        None => "(unknown)".into(),
    }));
    w.set_downloaded_text(shared(match (s.segments, p >= 0.0) {
        (Some((d, t)), _) => format!("{d} of {t} pieces"),
        (None, true) => format!("{} ({:.2} %)", fmt::bytes(s.downloaded), p * 100.0),
        (None, false) => fmt::bytes(s.downloaded),
    }));
    let running = s.status == DownloadStatus::Downloading;
    w.set_rate_text(shared(if running && s.speed > 0 { fmt::speed(s.speed) } else { "—".into() }));
    w.set_eta_text(shared(if running { s.eta_seconds.map(fmt::eta).unwrap_or_else(|| "—".into()) } else { "—".into() }));
    w.set_resume_text(shared(fmt::resume_text(s.resume_support)));
    w.set_toggle_text(shared(if running { "Pause" } else { "Resume" }));
    w.set_can_toggle(s.status != DownloadStatus::Completed && !(running && (s.scanning || s.extracting || s.processing)));
    w.set_error_text(shared(if s.status == DownloadStatus::Error { s.error.clone().unwrap_or_default() } else { String::new() }));
    let parts: Vec<PartRow> = s.parts.iter().map(|&(from, to, cur)| PartRow { from, to, cur }).collect();
    let conns: Vec<ConnRow> = s
        .parts
        .iter()
        .enumerate()
        .map(|(i, &(from, to, cur))| {
            let span = (to - from).max(f32::EPSILON);
            let frac = ((cur - from) / span).clamp(0.0, 1.0);
            ConnRow {
                n: shared((i + 1).to_string()),
                progress: frac,
                pct: shared(format!("{:.0}%", frac * 100.0)),
                state: if frac >= 1.0 { 2 } else { state },
            }
        })
        .collect();
    w.set_conn_title(shared(if s.parts.is_empty() {
        "Connections".to_string()
    } else {
        format!("Connections: {} active of {} parts", s.active_connections, s.parts.len())
    }));
    w.set_parts(ModelRc::new(VecModel::from(parts)));
    w.set_conns(ModelRc::new(VecModel::from(conns)));
}

fn fill_done(w: &ProgressWindow, s: &DownloadSnapshot) {
    w.set_done(true);
    w.set_window_title(shared("Download complete"));
    w.set_name(shared(s.name.as_str()));
    w.set_url(shared(s.link.as_str()));
    w.set_saved_path(shared(s.folder.join(&s.name).to_string_lossy().as_ref()));
    w.set_done_size(shared(fmt::bytes(s.content_length.unwrap_or(s.downloaded))));
    let threat = matches!(s.scan, Some(abdm_core::scan::ScanResult::Threat(_)));
    let (extra, kind) = match (&s.scan, &s.extracted) {
        (Some(abdm_core::scan::ScanResult::Threat(t)), _) => (format!("Microsoft Defender found a threat: {t}"), 4),
        (_, Some(abdm_core::extract::ExtractResult::Extracted(p))) => (format!("Extracted to {}", p.display()), 2),
        (_, Some(abdm_core::extract::ExtractResult::Failed(e))) => (format!("Not extracted: {e}"), 3),
        (Some(abdm_core::scan::ScanResult::Clean), _) => ("Scanned by Microsoft Defender: no threats found".into(), 2),
        _ => (String::new(), 0),
    };
    w.set_done_extra(shared(extra));
    w.set_done_extra_kind(kind);
    w.set_can_open(!threat);
}

fn wire(w: &ProgressWindow, id: DownloadId) {
    w.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::HideWindow
    });
    w.on_toggle(move || {
        let mgr = manager();
        let Some(s) = mgr.get(id) else { return };
        let r = if s.status == DownloadStatus::Downloading { mgr.pause(id) } else { mgr.start(id) };
        if let Err(e) = r {
            if let Some(w) = get(id) {
                w.set_error_text(shared(e.to_string()));
            }
        }
    });
    // Cancel stops the download (it stays in the list and can be resumed) and closes.
    w.on_cancel(move || {
        let mgr = manager();
        if mgr.get(id).is_some_and(|s| s.status == DownloadStatus::Downloading) {
            let _ = mgr.pause(id);
        }
        close(id);
    });
    w.on_details_changed(|_| {});
    w.on_limit_apply(move || {
        let Some(w) = get(id) else { return };
        let limit = if w.get_limit_on() {
            match fmt::number(&w.get_limit_kb()) {
                Some(kb) if kb > 0 => kb.saturating_mul(1024),
                _ => {
                    w.set_error_text(shared("Enter the speed in KB/s, for example 500."));
                    return;
                }
            }
        } else {
            0
        };
        match manager().set_speed_limit(id, limit) {
            Ok(()) => w.set_error_text(shared("")),
            Err(e) => w.set_error_text(shared(e.to_string())),
        }
    });
    w.on_show_complete_changed(set_complete_window);
    w.on_never_changed(|never| set_complete_window(!never));
    w.on_when_done_chosen(|i| crate::set_when_done(super::app(), PowerAction::from_index(i)));
    w.on_open(move || match crate::open_file(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the file", &e),
    });
    w.on_open_folder(move || match crate::show_in_folder(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the folder", &e),
    });
    w.on_close_window(move || close(id));
}

fn set_complete_window(on: bool) {
    let mut s = manager().settings();
    if s.app.complete_window == on {
        return;
    }
    s.app.complete_window = on;
    super::run(async move { crate::save_settings(super::app(), s).await }, |r| {
        if let Err(e) = r {
            tracing::warn!("saving settings: {e}");
        }
    });
}
