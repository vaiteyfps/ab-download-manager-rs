//! A download's progress window, in AB Download Manager's look: Info and Settings tabs, the
//! progress bar and Part Info; when the download finishes it offers Open and Folder.

use super::{fmt, manager, shared, InfoRow, PartLine, PartRow, ProgressWindow};
use crate::PowerAction;
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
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
        super::abdm_title_bar(w.window());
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
    if s.status == DownloadStatus::Completed && !s.extracting {
        fill_done(&w, &s);
    } else {
        fill(&w, &s);
    }
    wire(&w, id);
    // ABDM's window is 450 wide, 290 high with its title bar.
    super::place(w.window(), 450.0, w.get_content_height() + 34.0);
    OPEN.with(|o| o.borrow_mut().insert(id, w.clone_strong()));
    set_open_list();
    super::show_front(w.window());
    super::abdm_title_bar(w.window());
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
        super::abdm_title_bar(w.window());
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
                fill_done(&w, s);
                super::show_front(w.window());
                super::abdm_title_bar(w.window());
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

fn row(label: &str, value: impl Into<String>, kind: i32) -> InfoRow {
    InfoRow { label: shared(label), value: shared(value.into()), kind }
}

/// "39%-name", as ABDM titles the window.
fn title(s: &DownloadSnapshot) -> String {
    match fmt::progress_of(s) {
        p if p >= 0.0 => format!("{}%-{}", (p * 100.0).floor() as u32, s.name),
        _ => s.name.clone(),
    }
}

/// The Status line, in ABDM's words.
fn status(s: &DownloadSnapshot) -> &'static str {
    match s.status {
        DownloadStatus::Downloading if s.scanning => "Scanning for viruses",
        DownloadStatus::Downloading if s.extracting => "Extracting",
        DownloadStatus::Downloading if s.processing => "Converting",
        DownloadStatus::Downloading if s.downloaded == 0 && s.speed == 0 => "Resuming",
        DownloadStatus::Downloading => "Downloading",
        DownloadStatus::Completed if s.extracting => "Extracting",
        DownloadStatus::Completed => "Finished",
        DownloadStatus::Error => "Error",
        DownloadStatus::Paused => "Paused",
        DownloadStatus::Added => "IDLE",
    }
}

/// The scan and extract results, when there are any.
fn results(s: &DownloadSnapshot, rows: &mut Vec<InfoRow>) {
    match &s.scan {
        Some(ScanResult::Threat(t)) => rows.push(row("Virus Scan", format!("Threat found: {t}"), 2)),
        Some(ScanResult::Clean) => rows.push(row("Virus Scan", "No threats found", 1)),
        _ => {}
    }
    match &s.extracted {
        Some(ExtractResult::Extracted(p)) => rows.push(row("Extracted To", p.display().to_string(), 0)),
        Some(ExtractResult::Failed(e)) => rows.push(row("Extract", format!("Failed: {e}"), 2)),
        None => {}
    }
}

fn resume_row(r: Option<bool>) -> InfoRow {
    let kind = match r {
        Some(true) => 1,
        Some(false) => 2,
        None => 0,
    };
    row("Resume Support", fmt::resume_text(r), kind)
}

/// Each piece of the file: 0 idle, 1 receiving, 2 connecting, 3 finished, 4 disconnected
/// (stopped part-way).
fn part_kinds(s: &DownloadSnapshot) -> Vec<i32> {
    let running = s.status == DownloadStatus::Downloading && !(s.scanning || s.extracting || s.processing);
    s.parts
        .iter()
        .enumerate()
        .map(|(i, &(from, to, cur))| {
            let busy = running && s.parts_busy.get(i).copied().unwrap_or(false);
            if cur >= to {
                3
            } else if busy {
                if cur > from {
                    1
                } else {
                    2
                }
            } else if !running && cur > from {
                4
            } else {
                0
            }
        })
        .collect()
}

const PART_STATUS: [&str; 5] = ["IDLE", "Receiving Data", "Send Get", "Completed", "Disconnected"];

fn fill(w: &ProgressWindow, s: &DownloadSnapshot) {
    let p = fmt::progress_of(s);
    let running = s.status == DownloadStatus::Downloading;
    let busy = running && (s.scanning || s.extracting || s.processing);
    w.set_window_title(shared(title(s)));
    let mut rows = vec![
        row("Name", s.name.as_str(), 0),
        row("Status", status(s), 0),
        row("Size", s.content_length.map(fmt::size).unwrap_or_else(|| "unknown".into()), 0),
        row(
            "Downloaded",
            match s.segments {
                Some((d, t)) => format!("{} ({d} of {t} pieces)", fmt::size(s.downloaded)),
                None => fmt::size(s.downloaded),
            },
            0,
        ),
        row("Speed", fmt::rate(if running { s.speed } else { 0 }), 0),
        row("Remaining Time", if running { s.eta_seconds.map(fmt::left).unwrap_or_default() } else { String::new() }, 0),
        resume_row(s.resume_support),
    ];
    if let Some(e) = s.error.as_deref().filter(|_| s.status == DownloadStatus::Error) {
        rows.insert(2, row("Error", e, 2));
    }
    results(s, &mut rows);
    w.set_info(ModelRc::new(VecModel::from(rows)));
    w.set_progress(p.max(0.0));
    w.set_indeterminate(p < 0.0 && running);
    w.set_bar_kind(match s.status {
        DownloadStatus::Downloading if busy => 4,
        DownloadStatus::Downloading => 0,
        DownloadStatus::Completed => 1,
        DownloadStatus::Error => 3,
        DownloadStatus::Paused | DownloadStatus::Added => 2,
    });
    w.set_toggle_text(shared(if running { "Pause" } else { "Resume" }));
    w.set_can_toggle(s.status != DownloadStatus::Completed && !busy);
    // Pausing would lose what was downloaded: ask first, as ABDM does.
    w.set_toggle_warn(running && s.resume_support == Some(false));
    let kinds = part_kinds(s);
    let len = s.content_length.unwrap_or(0) as f64;
    let parts: Vec<PartRow> = s.parts.iter().zip(&kinds).map(|(&(from, to, cur), &kind)| PartRow { from, to, cur, kind }).collect();
    let lines: Vec<PartLine> = s
        .parts
        .iter()
        .zip(&kinds)
        .enumerate()
        // As in ABDM, only the pieces that are (or were) being downloaded.
        .filter(|(_, (_, &k))| matches!(k, 1 | 2 | 4))
        .map(|(n, (&(from, to, cur), &k))| PartLine {
            n: shared((n + 1).to_string()),
            status: shared(PART_STATUS[k as usize]),
            done: shared(fmt::size((f64::from(cur - from).max(0.0) * len) as u64)),
            total: shared(if len > 0.0 { fmt::size((f64::from(to - from) * len) as u64) } else { "Unknown".into() }),
        })
        .collect();
    w.set_parts(ModelRc::new(VecModel::from(parts)));
    w.set_lines(ModelRc::new(VecModel::from(lines)));
}

fn fill_done(w: &ProgressWindow, s: &DownloadSnapshot) {
    w.set_done(true);
    w.set_window_title(shared(title(s)));
    let mut rows = vec![
        row("Name", s.name.as_str(), 0),
        row("Status", status(s), 0),
        row("Size", fmt::size(s.content_length.unwrap_or(s.downloaded)), 0),
    ];
    results(s, &mut rows);
    w.set_info(ModelRc::new(VecModel::from(rows)));
    w.set_progress(1.0);
    w.set_indeterminate(false);
    w.set_bar_kind(1);
    w.set_can_open(!matches!(s.scan, Some(ScanResult::Threat(_))));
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
            super::dialogs::message("Cannot do that", &e.to_string());
        }
    });
    w.on_limit_apply(move || {
        let Some(w) = get(id) else { return };
        let limit = if w.get_limit_on() {
            match fmt::number(&w.get_limit_kb()) {
                Some(kb) if kb > 0 => kb.saturating_mul(1024),
                _ => {
                    w.set_limit_error(shared("Enter the speed in KB/s, for example 500."));
                    return;
                }
            }
        } else {
            0
        };
        match manager().set_speed_limit(id, limit) {
            Ok(()) => w.set_limit_error(shared("")),
            Err(e) => w.set_limit_error(shared(e.to_string())),
        }
    });
    w.on_show_complete_changed(set_complete_window);
    w.on_when_done_chosen(|i| crate::set_when_done(super::app(), PowerAction::from_index(i)));
    w.on_open(move || match crate::open_file(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the file", &e),
    });
    w.on_open_folder(move || match crate::show_in_folder(super::app(), id) {
        Ok(()) => close(id),
        Err(e) => super::dialogs::message("Cannot open the folder", &e),
    });
    // Close only closes the window; the download goes on.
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
