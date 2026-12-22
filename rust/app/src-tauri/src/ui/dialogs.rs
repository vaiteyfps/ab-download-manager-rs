//! The small windows: delete, properties, the power countdown, the clipboard offer,
//! updates, About and plain messages.

use super::{fmt, icons, manager, shared, strings, AboutWindow, ClipWindow, DeleteWindow, PowerWindow, PropertiesWindow, UpdateWindow};
use abdm_core::{DownloadId, DownloadSnapshot, DownloadStatus, QueueId};
use slint::{CloseRequestResponse, ComponentHandle};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

thread_local! {
    static DELETE: RefCell<Option<(DeleteWindow, Vec<DownloadId>)>> = const { RefCell::new(None) };
    static PROPS: RefCell<HashMap<DownloadId, (PropertiesWindow, Vec<QueueId>)>> = RefCell::default();
    static POWER: RefCell<Option<(PowerWindow, slint::Timer)>> = const { RefCell::new(None) };
    static CLIP: RefCell<Option<(ClipWindow, slint::Timer)>> = const { RefCell::new(None) };
    static UPDATE: RefCell<Option<UpdateWindow>> = const { RefCell::new(None) };
    static ABOUT: RefCell<Option<AboutWindow>> = const { RefCell::new(None) };
}

/// Take a window out of its slot, hide it and drop it once the current callback is over.
fn drop_later<T: ComponentHandle + 'static>(w: Option<T>) {
    if let Some(w) = w {
        let _ = w.hide();
        super::later(move || drop(w));
    }
}

fn restyle<T: ComponentHandle>(w: &T)
where
    for<'a> super::Palette<'a>: slint::Global<'a, T>,
{
    super::themed(w);
    super::title_bar(w.window());
}

pub fn retheme() {
    DELETE.with(|d| d.borrow().as_ref().map(|(w, _)| restyle(w)));
    PROPS.with(|p| p.borrow().values().for_each(|(w, _)| restyle(w)));
    POWER.with(|p| p.borrow().as_ref().map(|(w, _)| restyle(w)));
    CLIP.with(|c| c.borrow().as_ref().map(|(w, _)| super::themed(w)));
    UPDATE.with(|u| u.borrow().as_ref().map(restyle));
    ABOUT.with(|a| a.borrow().as_ref().map(restyle));
}

/// A short message (an error from an action).
pub fn message(title: &str, text: &str) {
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::Ok);
    let shown = dialog.show();
    if let Err(e) = slint::spawn_local(async move {
        shown.await;
    }) {
        tracing::warn!("{title}: {text} ({e})");
    }
}

/// Ask before something that cannot be undone; `yes` runs on OK.
pub fn confirm(title: &str, text: &str, yes: impl FnOnce() + 'static) {
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancel);
    let shown = dialog.show();
    if let Err(e) = slint::spawn_local(async move {
        if shown.await == rfd::MessageDialogResult::Ok {
            yes();
        }
    }) {
        tracing::warn!("{title}: {text} ({e})");
    }
}

// ------------------------------------------------------------------ delete

pub fn delete_open(ids: Vec<DownloadId>) {
    DELETE.with(|d| drop_later(d.borrow_mut().take().map(|(w, _)| w)));
    let Ok(w) = DeleteWindow::new() else { return };
    super::themed(&w);
    let mgr = manager();
    let names: Vec<String> = ids.iter().filter_map(|id| mgr.get(*id)).map(|s| s.name).collect();
    w.set_heading(shared(match names.as_slice() {
        [one] => format!("Remove \"{one}\" from the list?"),
        _ => format!("Remove {} downloads from the list?", ids.len()),
    }));
    w.set_detail(shared("Unfinished parts are always deleted. Tick the box to delete finished files from the disk too."));
    w.set_also_files(false);
    w.window().on_close_requested(|| {
        DELETE.with(|d| drop_later(d.borrow_mut().take().map(|(w, _)| w)));
        CloseRequestResponse::HideWindow
    });
    w.on_cancel(|| DELETE.with(|d| drop_later(d.borrow_mut().take().map(|(w, _)| w))));
    w.on_confirm(|| {
        let Some((w, ids)) = DELETE.with(|d| d.borrow_mut().take()) else { return };
        let files = w.get_also_files();
        drop_later(Some(w));
        let mgr = manager();
        super::run(
            async move {
                let mut errors = Vec::new();
                for id in ids {
                    if let Err(e) = mgr.remove(id, files).await {
                        errors.push(e.to_string());
                    }
                }
                errors
            },
            |errors| {
                if let Some(e) = errors.first() {
                    message("Delete", e);
                }
            },
        );
    });
    super::place(w.window(), 460.0, 220.0);
    super::show_front(w.window());
    DELETE.with(|d| *d.borrow_mut() = Some((w, ids)));
}

// ------------------------------------------------------------------ properties

pub fn props_open(id: DownloadId) {
    if let Some(w) = PROPS.with(|p| p.borrow().get(&id).map(|(w, _)| w.clone_strong())) {
        super::show_front(w.window());
        return;
    }
    let mgr = manager();
    let Some(s) = mgr.get(id) else { return };
    let Ok(w) = PropertiesWindow::new() else { return };
    super::themed(&w);
    let queues = mgr.queues();
    let ids: Vec<QueueId> = queues.iter().map(|q| q.id).collect();
    w.set_queues(strings(queues.iter().map(|q| q.name.clone())));
    w.set_queue(ids.iter().position(|q| *q == s.queue_id).unwrap_or(0) as i32);
    w.set_connections(shared(s.connections.to_string()));
    w.set_limit_kb(shared(if s.speed_limit > 0 { (s.speed_limit / 1024).to_string() } else { String::new() }));
    w.set_file_icon(icons::for_name(&s.name));
    fill_props(&w, &s);
    w.window().on_close_requested(move || {
        props_close(id);
        CloseRequestResponse::HideWindow
    });
    w.on_cancel(move || props_close(id));
    w.on_open(move || {
        if let Err(e) = crate::open_file(super::app(), id) {
            message("Cannot open the file", &e);
        }
    });
    w.on_open_folder(move || {
        if let Err(e) = crate::show_in_folder(super::app(), id) {
            message("Cannot open the folder", &e);
        }
    });
    w.on_open_extracted(move || {
        if let Err(e) = crate::open_extracted(super::app(), id) {
            message("Cannot show the extracted files", &e);
        }
    });
    w.on_copy_link(move || {
        if let Some(s) = manager().get(id) {
            crate::clipboard::copy(super::app(), &s.link);
        }
    });
    w.on_ok(move || {
        let Some((w, queue_ids)) = PROPS.with(|p| p.borrow().get(&id).map(|(w, q)| (w.clone_strong(), q.clone()))) else { return };
        match apply_props(&w, id, &queue_ids) {
            Ok(()) => props_close(id),
            Err(e) => w.set_error(shared(e)),
        }
    });
    super::place(w.window(), 600.0, 520.0);
    super::show_front(w.window());
    PROPS.with(|p| p.borrow_mut().insert(id, (w, ids)));
}

fn apply_props(w: &PropertiesWindow, id: DownloadId, queue_ids: &[QueueId]) -> Result<(), String> {
    let mgr = manager();
    let Some(s) = mgr.get(id) else { return Ok(()) };
    if s.status == DownloadStatus::Completed {
        return Ok(());
    }
    let conns = fmt::number(&w.get_connections())
        .filter(|c| (1..=abdm_core::MAX_CONNECTIONS as u64).contains(c))
        .ok_or(format!("Connections: a number from 1 to {}.", abdm_core::MAX_CONNECTIONS))?;
    let limit = fmt::number(&w.get_limit_kb()).ok_or("Speed limit: a number of KB/s (empty for none).")?;
    if conns as u32 != s.connections {
        mgr.set_connections(id, conns as u32).map_err(|e| e.to_string())?;
    }
    if limit.saturating_mul(1024) != s.speed_limit {
        mgr.set_speed_limit(id, limit.saturating_mul(1024)).map_err(|e| e.to_string())?;
    }
    if let Some(&q) = queue_ids.get(w.get_queue().max(0) as usize) {
        if q != s.queue_id {
            mgr.move_to_queue(id, q).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn props_close(id: DownloadId) {
    drop_later(PROPS.with(|p| p.borrow_mut().remove(&id)).map(|(w, _)| w));
}

fn fill_props(w: &PropertiesWindow, s: &DownloadSnapshot) {
    w.set_name(shared(s.name.as_str()));
    w.set_state(fmt::state_of(s));
    w.set_status_text(shared(fmt::status_text(s)));
    w.set_size_text(shared(match s.content_length {
        Some(t) => format!("{} ({} downloaded)", fmt::bytes(t), fmt::bytes(s.downloaded.min(t))),
        None if s.downloaded > 0 => format!("{} downloaded", fmt::bytes(s.downloaded)),
        None => "Unknown".into(),
    }));
    w.set_saved_path(shared(s.folder.join(&s.name).to_string_lossy().as_ref()));
    w.set_url(shared(s.link.as_str()));
    w.set_resume_text(shared(fmt::resume_text(s.resume_support)));
    w.set_scan_text(shared(match &s.scan {
        Some(abdm_core::scan::ScanResult::Clean) => "No threats found (Microsoft Defender)".to_string(),
        Some(abdm_core::scan::ScanResult::Threat(t)) => format!("Threat found: {t}"),
        Some(abdm_core::scan::ScanResult::NotScanned(why)) => format!("Not scanned: {why}"),
        None if s.scanning => "Scanning…".into(),
        None => String::new(),
    }));
    w.set_archive_text(shared(match &s.extracted {
        Some(abdm_core::extract::ExtractResult::Extracted(p)) => format!("Extracted to {}", p.display()),
        Some(abdm_core::extract::ExtractResult::Failed(e)) => format!("Not extracted: {e}"),
        None if s.extract => "Will be extracted when it finishes".into(),
        None => String::new(),
    }));
    w.set_error_text(shared(if s.status == DownloadStatus::Error { s.error.clone().unwrap_or_default() } else { String::new() }));
    let mut added = format!("Added {}", fmt::date(s.date_added));
    if let Some(t) = s.complete_time {
        added.push_str(&format!(" · finished {}", fmt::date(t)));
    }
    w.set_added_text(shared(added));
    w.set_editable(s.status != DownloadStatus::Completed);
    w.set_can_open(s.status == DownloadStatus::Completed && !matches!(s.scan, Some(abdm_core::scan::ScanResult::Threat(_))));
    w.set_has_extracted(matches!(s.extracted, Some(abdm_core::extract::ExtractResult::Extracted(_))));
}

pub fn props_changed(snaps: &[DownloadSnapshot], removed: &[DownloadId]) {
    for id in removed {
        props_close(*id);
    }
    for s in snaps {
        if let Some(w) = PROPS.with(|p| p.borrow().get(&s.id).map(|(w, _)| w.clone_strong())) {
            fill_props(&w, s);
        }
    }
}

// ------------------------------------------------------------------ power countdown

pub fn power_show(heading: String, secs: u64) {
    power_close();
    let Ok(w) = PowerWindow::new() else { return };
    super::themed(&w);
    w.set_heading(shared(format!("{heading} in {secs} seconds.")));
    w.set_total(secs as i32);
    w.set_seconds(secs as i32);
    w.on_cancel(|| crate::cancel_power_action(super::app()));
    w.window().on_close_requested(|| {
        crate::cancel_power_action(super::app());
        CloseRequestResponse::HideWindow
    });
    let timer = slint::Timer::default();
    let weak = w.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(w) = weak.upgrade() {
            let left = (w.get_seconds() - 1).max(0);
            w.set_seconds(left);
            w.set_heading(shared(format!("{heading} in {left} seconds.")));
        }
    });
    super::place(w.window(), 440.0, 220.0);
    super::show_front(w.window());
    POWER.with(|p| *p.borrow_mut() = Some((w, timer)));
}

pub fn power_close() {
    if let Some((w, t)) = POWER.with(|p| p.borrow_mut().take()) {
        t.stop();
        drop_later(Some(w));
    }
}

// ------------------------------------------------------------------ clipboard offer

/// Seconds the offer stays up.
const CLIP_SECONDS: u64 = 12;

pub fn clip_show(offer: crate::clipboard::Offer) {
    let existing = CLIP.with(|c| c.borrow().as_ref().map(|(w, _)| w.clone_strong()));
    let w = match existing {
        Some(w) => w,
        None => {
            let Ok(w) = super::create(super::Kind::Offer, ClipWindow::new) else { return };
            super::themed(&w);
            w.on_download(|| {
                clip_close();
                if let Some(o) = crate::clipboard::take(super::app()) {
                    super::add::open(crate::IncomingItem { link: o.link, kind: "http".into(), ..Default::default() }, true);
                }
            });
            w.on_dismiss(|| {
                crate::clipboard::forget(super::app());
                clip_close();
            });
            w.on_never(|| {
                crate::clipboard::forget(super::app());
                clip_close();
                let mut s = manager().settings();
                s.app.clipboard_watch = false;
                super::run(async move { crate::save_settings(super::app(), s).await }, |_| {});
            });
            super::place_corner(w.window(), 400.0, 118.0);
            CLIP.with(|c| *c.borrow_mut() = Some((w.clone_strong(), slint::Timer::default())));
            w
        }
    };
    w.set_file_icon(if offer.kind == "video" { icons::video() } else { icons::for_name(&offer.name) });
    w.set_heading(shared(if offer.kind == "video" { "Download the video from this page?".to_string() } else { offer.name.clone() }));
    w.set_host(shared(offer.host.as_str()));
    if let Err(e) = w.show() {
        tracing::warn!("clipboard offer: {e}");
    }
    // It goes away on its own after a while.
    CLIP.with(|c| {
        if let Some((_, t)) = c.borrow().as_ref() {
            t.start(slint::TimerMode::SingleShot, Duration::from_secs(CLIP_SECONDS), || {
                crate::clipboard::forget(super::app());
                clip_close();
            });
        }
    });
}

pub fn clip_close() {
    if let Some((w, t)) = CLIP.with(|c| c.borrow_mut().take()) {
        t.stop();
        drop_later(Some(w));
    }
}

// ------------------------------------------------------------------ updates

pub fn update_open(install: bool) {
    if crate::sandboxed() {
        message("Updates", "This copy is a sandboxed preview: it does not update itself. Update the installed app instead.");
        return;
    }
    let existing = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong()));
    let w = match existing {
        Some(w) => w,
        None => {
            let Ok(w) = UpdateWindow::new() else { return };
            super::themed(&w);
            w.set_auto_check(manager().settings().updates.auto_check);
            w.on_check(check_updates);
            w.on_install(install_update);
            w.on_auto_changed(|on| {
                let mut s = manager().settings();
                s.updates.auto_check = on;
                super::run(async move { crate::save_settings(super::app(), s).await }, |_| {});
            });
            w.on_close_window(|| drop_later(UPDATE.with(|u| u.borrow_mut().take())));
            w.window().on_close_requested(|| {
                drop_later(UPDATE.with(|u| u.borrow_mut().take()));
                CloseRequestResponse::HideWindow
            });
            super::place(w.window(), 480.0, 260.0);
            UPDATE.with(|u| *u.borrow_mut() = Some(w.clone_strong()));
            w
        }
    };
    update_refresh();
    super::show_front(w.window());
    if install {
        install_update();
    } else if !w.get_busy() && !w.get_can_install() {
        check_updates();
    }
}

/// Show what the updater knows.
pub fn update_refresh() {
    let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) else { return };
    let st = crate::state(super::app()).updates.status();
    match &st.available {
        Some(u) => {
            w.set_heading(shared(format!("Version {} is available", u.version)));
            let notes = u.notes.lines().map(str::trim).filter(|l| !l.is_empty()).take(6).collect::<Vec<_>>().join("\n");
            w.set_detail(shared(format!("You have version {}. Download size {}.\n{notes}", st.current, fmt::bytes(u.size))));
            w.set_detail_kind(2);
        }
        None => {
            w.set_heading(shared(format!("AB Download Manager {}", st.current)));
            w.set_detail(shared(if st.message.is_empty() { "Checking for updates…".to_string() } else { st.message.clone() }));
            w.set_detail_kind(if st.message.starts_with("Update check failed") { 4 } else { 0 });
        }
    }
    w.set_can_install(st.available.is_some() && !st.installing);
    w.set_busy(st.installing);
}

fn check_updates() {
    if let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) {
        w.set_busy(true);
        w.set_detail(shared("Checking for updates…"));
        w.set_detail_kind(1);
    }
    let app = super::app().clone();
    super::run(
        async move {
            let st = crate::state(&app);
            updater_check(&app, &st).await
        },
        |r| {
            if let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) {
                w.set_busy(false);
            }
            update_refresh();
            super::options::update_refresh();
            if let Err(e) = r {
                tracing::info!("update check: {e}");
            }
        },
    );
}

async fn updater_check(app: &tauri::AppHandle, st: &crate::AppState) -> Result<(), String> {
    crate::updater::check(app, &st.manager, &st.updates).await.map(|_| ())
}

fn install_update() {
    if let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) {
        w.set_busy(true);
        w.set_can_install(false);
        w.set_progress(-1.0);
        w.set_detail(shared("Downloading the update…"));
        w.set_detail_kind(1);
    }
    let app = super::app().clone();
    super::run(
        async move {
            let st = crate::state(&app);
            crate::updater::install(&app, &st.manager, &st.updates).await
        },
        |r| {
            if let Err(e) = r {
                if let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) {
                    w.set_busy(false);
                    w.set_detail(shared(format!("Could not install the update: {e}")));
                    w.set_detail_kind(4);
                    w.set_can_install(true);
                }
            }
        },
    );
}

pub fn update_progress(got: u64, total: u64) {
    if let Some(w) = UPDATE.with(|u| u.borrow().as_ref().map(|w| w.clone_strong())) {
        let p = if total > 0 { got as f32 / total as f32 } else { -1.0 };
        w.set_progress(p);
        w.set_detail(shared(format!("Downloading the update… {} of {}", fmt::bytes(got), fmt::bytes(total))));
    }
}

// ------------------------------------------------------------------ about

pub fn about_open() {
    if let Some(w) = ABOUT.with(|a| a.borrow().as_ref().map(|w| w.clone_strong())) {
        super::show_front(w.window());
        return;
    }
    let Ok(w) = AboutWindow::new() else { return };
    super::themed(&w);
    w.set_version(shared(crate::updater::VERSION));
    w.on_close_window(|| drop_later(ABOUT.with(|a| a.borrow_mut().take())));
    w.window().on_close_requested(|| {
        drop_later(ABOUT.with(|a| a.borrow_mut().take()));
        CloseRequestResponse::HideWindow
    });
    super::place(w.window(), 420.0, 380.0);
    super::show_front(w.window());
    ABOUT.with(|a| *a.borrow_mut() = Some(w));
}
