//! Options and the Scheduler (queues).

use super::{fmt, manager, shared, CatRow, OptionsWindow, QueueRow, RuleRow, SchedulerWindow};
use abdm_core::{Category, ProxyMode, Queue, QueueId, Schedule, Settings, SpeedRule, MAIN_QUEUE_ID};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Default)]
struct RuleEdit {
    days: [bool; 7],
    from: String,
    to: String,
    limit: String,
}

struct Opts {
    win: OptionsWindow,
    cats: Rc<VecModel<CatRow>>,
    cat_vals: Vec<(String, String)>,
    rules: Rc<VecModel<RuleRow>>,
    rule_vals: Vec<RuleEdit>,
    api_key: String,
}

struct Sched {
    win: SchedulerWindow,
    queues: Vec<Queue>,
    selected: usize,
    days: Rc<VecModel<bool>>,
}

thread_local! {
    static OPTS: RefCell<Option<Opts>> = const { RefCell::new(None) };
    static SCHED: RefCell<Option<Sched>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Opts) -> R) -> Option<R> {
    OPTS.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.as_mut().map(f)))
}

fn with_sched<R>(f: impl FnOnce(&mut Sched) -> R) -> Option<R> {
    SCHED.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.as_mut().map(f)))
}

pub fn retheme() {
    with(|o| {
        super::themed(&o.win);
        super::title_bar(o.win.window());
    });
    with_sched(|s| {
        super::themed(&s.win);
        super::title_bar(s.win.window());
    });
}

fn rule_row(r: &RuleEdit) -> RuleRow {
    RuleRow {
        days: ModelRc::new(VecModel::from(r.days.to_vec())),
        from: shared(r.from.as_str()),
        to: shared(r.to.as_str()),
        limit: shared(r.limit.as_str()),
    }
}

fn rule_edit(r: &SpeedRule) -> RuleEdit {
    let mut days = [false; 7];
    for d in &r.days {
        if let Some(x) = days.get_mut(*d as usize) {
            *x = true;
        }
    }
    RuleEdit { days, from: fmt::hhmm(r.start_minute), to: fmt::hhmm(r.end_minute), limit: (r.limit / 1024).to_string() }
}

fn kb(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        (n / 1024).to_string()
    }
}

// ------------------------------------------------------------------ Options

pub fn open() {
    if let Some(w) = with(|o| o.win.clone_strong()) {
        super::show_front(w.window());
        return;
    }
    let Ok(w) = OptionsWindow::new() else { return };
    super::themed(&w);
    let s = manager().settings();
    let cat_vals: Vec<(String, String)> = s.categories.iter().map(|c| (c.name.clone(), c.extensions.join(" "))).collect();
    let cats = Rc::new(VecModel::from(
        cat_vals.iter().map(|(n, e)| CatRow { name: shared(n.as_str()), exts: shared(e.as_str()) }).collect::<Vec<_>>(),
    ));
    let rule_vals: Vec<RuleEdit> = s.speed_schedule.iter().map(rule_edit).collect();
    let rules = Rc::new(VecModel::from(rule_vals.iter().map(rule_row).collect::<Vec<_>>()));
    w.set_cats(ModelRc::from(cats.clone()));
    w.set_rules(ModelRc::from(rules.clone()));
    fill(&w, &s);
    wire(&w);
    super::place(w.window(), 820.0, 600.0);
    super::show_front(w.window());
    OPTS.with(|o| *o.borrow_mut() = Some(Opts { win: w, cats, cat_vals, rules, rule_vals, api_key: s.integration.api_key.clone() }));
    refresh_media();
    update_refresh();
}

fn fill(w: &OptionsWindow, s: &Settings) {
    let a = &s.app;
    w.set_theme(match a.theme {
        abdm_core::Theme::System => 0,
        abdm_core::Theme::Light => 1,
        abdm_core::Theme::Dark => 2,
    });
    w.set_design(a.design.index());
    w.set_clipboard(a.clipboard_watch);
    w.set_progress_win(a.progress_window);
    w.set_complete_win(a.complete_window);
    w.set_tray(a.close_to_tray);
    w.set_autostart(a.start_with_windows);
    w.set_notify_done(a.notify_on_complete);
    w.set_notify_err(a.notify_on_error);
    w.set_sound_done(a.sound_when_done);
    w.set_deeplinks(a.deep_links);
    w.set_folder(shared(s.default_folder.to_string_lossy().as_ref()));
    w.set_catdirs(s.category_subfolders);
    w.set_connections(shared(s.default_connections.to_string()));
    w.set_limit(shared(kb(s.global_speed_limit)));
    w.set_extract(s.extract.enabled);
    w.set_extract_delete(s.extract.delete_archive);
    w.set_dynamic(s.dynamic_part_creation);
    w.set_prealloc(s.preallocate);
    w.set_motw(s.mark_of_the_web);
    w.set_scan(s.scan_downloads);
    w.set_awake(s.prevent_sleep);
    w.set_minfree(shared((s.min_free_space / (1024 * 1024)).to_string()));
    w.set_minpart(shared((s.min_part_size / 1024).to_string()));
    w.set_retries(shared(s.max_retries.to_string()));
    w.set_ua(shared(s.default_user_agent.clone().unwrap_or_default()));
    w.set_proxy_mode(match s.proxy.mode {
        ProxyMode::System => 0,
        ProxyMode::None => 1,
        ProxyMode::Manual => 2,
    });
    w.set_proxy_url(shared(s.proxy.url.as_str()));
    w.set_proxy_user(shared(s.proxy.username.as_str()));
    w.set_proxy_pass(shared(s.proxy.password.as_str()));
    w.set_media_auto(s.media.auto_update);
    w.set_int_enabled(s.integration.enabled);
    w.set_port(shared(s.integration.port.to_string()));
    w.set_api_key(shared(s.integration.api_key.as_str()));
    w.set_enforce(s.integration.api_key_enforced);
    w.set_int_status(shared(crate::integration_status(super::app())));
    w.set_version(shared(crate::updater::VERSION));
    w.set_update_auto(s.updates.auto_check);
    w.set_update_repo(shared(s.updates.repo.as_str()));
    w.set_update_token(shared(s.updates.token.as_str()));
}

fn close() {
    let o = OPTS.with(|o| o.borrow_mut().take());
    if let Some(o) = o {
        let _ = o.win.hide();
        super::later(move || drop(o));
    }
}

/// The settings as the window shows them; an error names the field to fix.
fn collect(o: &Opts) -> Result<Settings, String> {
    let w = &o.win;
    let mut s = manager().settings();
    let num = |label: &str, text: slint::SharedString| fmt::number(&text).ok_or(format!("{label}: enter a number."));
    s.app.theme = match w.get_theme() {
        1 => abdm_core::Theme::Light,
        2 => abdm_core::Theme::Dark,
        _ => abdm_core::Theme::System,
    };
    s.app.design = abdm_core::Design::from_index(w.get_design());
    s.app.clipboard_watch = w.get_clipboard();
    s.app.progress_window = w.get_progress_win();
    s.app.complete_window = w.get_complete_win();
    s.app.close_to_tray = w.get_tray();
    s.app.start_with_windows = w.get_autostart();
    s.app.notify_on_complete = w.get_notify_done();
    s.app.notify_on_error = w.get_notify_err();
    s.app.sound_when_done = w.get_sound_done();
    s.app.deep_links = w.get_deeplinks();

    let folder = PathBuf::from(w.get_folder().trim());
    if !folder.is_absolute() {
        return Err("Save to: choose a folder (a full path, like C:\\Downloads).".into());
    }
    s.default_folder = folder;
    s.category_subfolders = w.get_catdirs();
    let mut cats = Vec::new();
    for (name, exts) in &o.cat_vals {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        cats.push(Category {
            name: name.to_string(),
            extensions: exts.split(|c: char| c.is_whitespace() || c == ',').filter(|e| !e.is_empty()).map(str::to_string).collect(),
        });
    }
    s.categories = cats;

    let conns = num("Connections", w.get_connections())?;
    if !(1..=abdm_core::MAX_CONNECTIONS as u64).contains(&conns) {
        return Err(format!("Connections: a number from 1 to {}.", abdm_core::MAX_CONNECTIONS));
    }
    s.default_connections = conns as u32;
    s.global_speed_limit = num("Speed limit", w.get_limit())?.saturating_mul(1024);
    s.extract.enabled = w.get_extract();
    s.extract.delete_archive = w.get_extract_delete();
    s.dynamic_part_creation = w.get_dynamic();
    s.preallocate = w.get_prealloc();
    s.mark_of_the_web = w.get_motw();
    s.scan_downloads = w.get_scan();
    s.prevent_sleep = w.get_awake();
    s.min_free_space = num("Keep free on disk", w.get_minfree())?.saturating_mul(1024 * 1024);

    let mut rules = Vec::new();
    for (i, r) in o.rule_vals.iter().enumerate() {
        let n = i + 1;
        let start = fmt::parse_hhmm(&r.from).ok_or(format!("Speed rule {n}: the start time is HH:MM, like 09:00."))?;
        let end = fmt::parse_hhmm(&r.to).ok_or(format!("Speed rule {n}: the end time is HH:MM, like 18:00."))?;
        let limit = fmt::number(&r.limit).ok_or(format!("Speed rule {n}: the limit is a number of KB/s."))?;
        let days: Vec<u8> = (0..7u8).filter(|d| r.days[*d as usize]).collect();
        if days.is_empty() {
            return Err(format!("Speed rule {n}: pick at least one day."));
        }
        rules.push(SpeedRule { days, start_minute: start, end_minute: end, limit: limit.saturating_mul(1024) });
    }
    s.speed_schedule = rules;

    s.min_part_size = num("Smallest part", w.get_minpart())?.max(1).saturating_mul(1024);
    s.max_retries = num("Retries", w.get_retries())?.min(100) as u32;
    let ua = w.get_ua().trim().to_string();
    if ua.chars().any(char::is_control) {
        return Err("User agent: one line of text.".into());
    }
    s.default_user_agent = (!ua.is_empty()).then_some(ua);
    s.proxy.mode = match w.get_proxy_mode() {
        1 => ProxyMode::None,
        2 => ProxyMode::Manual,
        _ => ProxyMode::System,
    };
    s.proxy.url = w.get_proxy_url().trim().to_string();
    if s.proxy.mode == ProxyMode::Manual {
        let ok = url::Url::parse(&s.proxy.url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h") && u.host_str().is_some());
        if !ok {
            return Err("Proxy: an address like http://proxy:8080 or socks5://127.0.0.1:1080.".into());
        }
    }
    s.proxy.username = w.get_proxy_user().to_string();
    s.proxy.password = w.get_proxy_pass().to_string();
    s.media.auto_update = w.get_media_auto();

    s.integration.enabled = w.get_int_enabled();
    let port = num("Port", w.get_port())?;
    if !(1024..=65535).contains(&port) {
        return Err("Port: a number from 1024 to 65535.".into());
    }
    s.integration.port = port as u16;
    s.integration.api_key = o.api_key.clone();
    s.integration.api_key_enforced = w.get_enforce();

    s.updates.auto_check = w.get_update_auto();
    s.updates.repo = w.get_update_repo().trim().to_string();
    s.updates.token = w.get_update_token().trim().to_string();
    Ok(s)
}

fn wire(w: &OptionsWindow) {
    w.window().on_close_requested(|| {
        close();
        CloseRequestResponse::HideWindow
    });
    w.on_cancel(close);
    w.on_browse(|| {
        let Some((win, current)) = with(|o| (o.win.as_weak(), o.win.get_folder().to_string())) else { return };
        let Some(win) = win.upgrade() else { return };
        super::pick_folder(win.window(), &current, |f| {
            with(|o| o.win.set_folder(shared(f.to_string_lossy().as_ref())));
        });
    });
    w.on_cat_edited(|i, field, text| {
        with(|o| {
            if let Some(c) = o.cat_vals.get_mut(i.max(0) as usize) {
                if field == 0 {
                    c.0 = text.to_string();
                } else {
                    c.1 = text.to_string();
                }
            }
        });
    });
    w.on_cat_add(|| {
        with(|o| {
            if o.cat_vals.len() < 64 {
                o.cat_vals.push(("New category".into(), String::new()));
                o.cats.push(CatRow { name: shared("New category"), exts: shared("") });
            }
        });
    });
    w.on_cat_remove(|i| {
        with(|o| {
            let i = i.max(0) as usize;
            if i < o.cat_vals.len() {
                o.cat_vals.remove(i);
                o.cats.remove(i);
            }
        });
    });
    w.on_rule_add(|| {
        with(|o| {
            if o.rule_vals.len() < abdm_core::MAX_SPEED_RULES {
                let r = rule_edit(&SpeedRule { days: (0..5).collect(), ..Default::default() });
                o.rules.push(rule_row(&r));
                o.rule_vals.push(r);
            }
        });
    });
    w.on_rule_remove(|i| {
        with(|o| {
            let i = i.max(0) as usize;
            if i < o.rule_vals.len() {
                o.rule_vals.remove(i);
                o.rules.remove(i);
            }
        });
    });
    w.on_rule_day(|i, d| {
        with(|o| {
            let i = i.max(0) as usize;
            if let Some(r) = o.rule_vals.get_mut(i) {
                if let Some(x) = r.days.get_mut(d.max(0) as usize) {
                    *x = !*x;
                }
                let row = rule_row(r);
                o.rules.set_row_data(i, row);
            }
        });
    });
    w.on_rule_edited(|i, field, text| {
        with(|o| {
            if let Some(r) = o.rule_vals.get_mut(i.max(0) as usize) {
                match field {
                    0 => r.from = text.to_string(),
                    1 => r.to = text.to_string(),
                    _ => r.limit = text.to_string(),
                }
            }
        });
    });
    w.on_media_install(media_install);
    w.on_media_remove(|| {
        with(|o| {
            o.win.set_media_busy(true);
            o.win.set_media_status(shared("Removing…"));
        });
        let mgr = manager();
        super::run(async move { mgr.uninstall_media_tools().await.map_err(|e| e.to_string()) }, |r| {
            with(|o| o.win.set_media_busy(false));
            refresh_media();
            if let Err(e) = r {
                with(|o| o.win.set_media_status(shared(format!("Could not remove: {e}"))));
            }
        });
    });
    w.on_copy_key(|| {
        if let Some(k) = with(|o| o.api_key.clone()) {
            crate::clipboard::copy(super::app(), &k);
        }
    });
    w.on_new_key(|| {
        with(|o| {
            o.api_key = abdm_integration::generate_api_key();
            o.win.set_api_key(shared(o.api_key.as_str()));
        });
    });
    w.on_check_update(|| {
        with(|o| o.win.set_update_busy(true));
        let app = super::app().clone();
        super::run(
            async move {
                let st = crate::state(&app);
                crate::updater::check(&app, &st.manager, &st.updates).await.map(|_| ())
            },
            |_| {
                with(|o| o.win.set_update_busy(false));
                update_refresh();
            },
        );
    });
    w.on_ok(|| {
        let Some(result) = with(|o| collect(o)) else { return };
        let s = match result {
            Ok(s) => s,
            Err(e) => {
                with(|o| o.win.set_error(shared(e)));
                return;
            }
        };
        with(|o| {
            o.win.set_saving(true);
            o.win.set_error(shared(""));
        });
        super::run(async move { crate::save_settings(super::app(), s).await }, |r| match r {
            Ok(_) => close(),
            Err(e) => {
                with(|o| {
                    o.win.set_saving(false);
                    o.win.set_error(shared(e));
                });
            }
        });
    });
}

fn refresh_media() {
    let st = manager().media_tools_status();
    with(|o| {
        o.win.set_media_installed(st.ytdlp.is_some() || st.ffmpeg.is_some());
        o.win.set_media_status(shared(match (&st.ytdlp, &st.ffmpeg) {
            (Some(y), Some(f)) => format!("Ready: yt-dlp {y}, FFmpeg {f}"),
            (Some(y), None) => format!("yt-dlp {y} is installed; FFmpeg is missing"),
            (None, Some(_)) => "FFmpeg is installed; yt-dlp is missing".into(),
            (None, None) => "Not set up. Video downloads from sites like YouTube need yt-dlp and FFmpeg (about 100 MB, checked before they are installed).".into(),
        }));
        o.win.set_media_progress(-1.0);
    });
}

fn media_install() {
    with(|o| {
        o.win.set_media_busy(true);
        o.win.set_media_status(shared("Starting…"));
        o.win.set_media_progress(0.0);
    });
    let mgr = manager();
    let progress = |what: &str, got: u64, total: Option<u64>| {
        let (text, p) = match total {
            Some(t) if t > 0 => (format!("Downloading {what}… {} of {}", fmt::bytes(got), fmt::bytes(t)), got as f32 / t as f32),
            _ => (format!("Downloading {what}… {}", fmt::bytes(got)), 0.0),
        };
        super::post(move || {
            with(|o| {
                o.win.set_media_status(shared(text));
                o.win.set_media_progress(p);
            });
        });
    };
    super::run(
        async move {
            let p = progress;
            mgr.install_media_tools(&p).await.map_err(|e| e.to_string())
        },
        |r| {
            with(|o| o.win.set_media_busy(false));
            refresh_media();
            if let Err(e) = r {
                with(|o| o.win.set_media_status(shared(format!("Could not set up video downloads: {e}"))));
            }
        },
    );
}

pub fn integration(s: &str) {
    with(|o| o.win.set_int_status(shared(s)));
}

pub fn update_refresh() {
    let st = crate::state(super::app()).updates.status();
    with(|o| {
        o.win.set_update_status(shared(match (&st.available, st.message.is_empty()) {
            (Some(u), _) => format!("Version {} is available: Help → Check for updates installs it.", u.version),
            (None, true) => "Checks GitHub releases; every update is signed and verified.".to_string(),
            (None, false) => st.message.clone(),
        }));
    });
}

// ------------------------------------------------------------------ Scheduler

pub fn scheduler_open() {
    if let Some(w) = with_sched(|s| s.win.clone_strong()) {
        super::show_front(w.window());
        return;
    }
    let Ok(w) = SchedulerWindow::new() else { return };
    super::themed(&w);
    let days = Rc::new(VecModel::from(vec![true; 7]));
    w.set_days(ModelRc::from(days.clone()));
    wire_sched(&w);
    super::place(w.window(), 760.0, 500.0);
    super::show_front(w.window());
    SCHED.with(|s| *s.borrow_mut() = Some(Sched { win: w, queues: manager().queues(), selected: 0, days }));
    with_sched(|s| {
        s.list();
        s.load(0);
    });
}

fn sched_close() {
    let s = SCHED.with(|s| s.borrow_mut().take());
    if let Some(s) = s {
        let _ = s.win.hide();
        super::later(move || drop(s));
    }
}

impl Sched {
    fn list(&self) {
        let rows: Vec<QueueRow> = self
            .queues
            .iter()
            .map(|q| QueueRow {
                name: shared(q.name.as_str()),
                running: q.active,
                count: shared(match q.items.len() {
                    0 => String::new(),
                    1 => "1 file".into(),
                    n => format!("{n} files"),
                }),
                scheduled: q.schedule.start_enabled || q.schedule.stop_enabled,
            })
            .collect();
        self.win.set_queues(ModelRc::new(VecModel::from(rows)));
        self.win.set_selected(self.selected as i32);
        if let Some(q) = self.queues.get(self.selected) {
            self.win.set_running(q.active);
        }
    }

    fn load(&mut self, i: usize) {
        let Some(q) = self.queues.get(i) else { return };
        self.selected = i;
        let w = &self.win;
        w.set_selected(i as i32);
        w.set_is_main(q.id == MAIN_QUEUE_ID);
        w.set_running(q.active);
        w.set_name(shared(q.name.as_str()));
        w.set_max(shared(q.max_concurrent.to_string()));
        w.set_start_on(q.schedule.start_enabled);
        w.set_start_at(shared(fmt::hhmm(q.schedule.start_minute)));
        w.set_stop_on(q.schedule.stop_enabled);
        w.set_stop_at(shared(fmt::hhmm(q.schedule.stop_minute)));
        for d in 0..7 {
            self.days.set_row_data(d, q.schedule.days.contains(&(d as u8)));
        }
        w.set_error(shared(""));
        w.set_saved(shared(""));
    }

    fn current(&self) -> Option<QueueId> {
        self.queues.get(self.selected).map(|q| q.id)
    }

    fn save(&self) -> Result<(), String> {
        let id = self.current().ok_or("No queue is selected.")?;
        let w = &self.win;
        let name = w.get_name().trim().to_string();
        if name.is_empty() {
            return Err("Give the queue a name.".into());
        }
        let max = fmt::number(&w.get_max()).filter(|m| (1..=16).contains(m)).ok_or("Downloads at a time: a number from 1 to 16.")?;
        let start = fmt::parse_hhmm(&w.get_start_at()).ok_or("Start time: HH:MM, like 02:30.")?;
        let stop = fmt::parse_hhmm(&w.get_stop_at()).ok_or("Stop time: HH:MM, like 07:30.")?;
        let days: Vec<u8> = (0..7).filter(|d| self.days.row_data(*d).unwrap_or(false)).map(|d| d as u8).collect();
        if days.is_empty() && (w.get_start_on() || w.get_stop_on()) {
            return Err("Pick at least one day.".into());
        }
        let mgr = manager();
        mgr.update_queue(id, &name, max as u32).map_err(|e| e.to_string())?;
        mgr.set_queue_schedule(
            id,
            Schedule { start_enabled: w.get_start_on(), start_minute: start, stop_enabled: w.get_stop_on(), stop_minute: stop, days },
        )
        .map_err(|e| e.to_string())
    }
}

/// Queues changed (from the engine).
pub fn queues(q: &[Queue]) {
    with_sched(|s| {
        let keep = s.current();
        s.queues = q.to_vec();
        let i = keep.and_then(|id| s.queues.iter().position(|q| q.id == id));
        s.list();
        match i {
            Some(i) => {
                s.selected = i;
                s.win.set_selected(i as i32);
            }
            None => s.load(0),
        }
    });
}

fn wire_sched(w: &SchedulerWindow) {
    w.window().on_close_requested(|| {
        sched_close();
        CloseRequestResponse::HideWindow
    });
    w.on_close_window(sched_close);
    w.on_select(|i| {
        with_sched(|s| s.load(i.max(0) as usize));
    });
    w.on_day(|k| {
        with_sched(|s| {
            let k = k.max(0) as usize;
            if let Some(v) = s.days.row_data(k) {
                s.days.set_row_data(k, !v);
            }
        });
    });
    w.on_new_queue(|| {
        let mgr = manager();
        let n = mgr.queues().len() + 1;
        match mgr.create_queue(&format!("Queue {n}"), 1) {
            Ok(id) => {
                with_sched(|s| {
                    s.queues = mgr.queues();
                    s.list();
                    if let Some(i) = s.queues.iter().position(|q| q.id == id) {
                        s.load(i);
                    }
                });
            }
            Err(e) => {
                with_sched(|s| s.win.set_error(shared(e.to_string())));
            }
        }
    });
    w.on_delete_queue(|| {
        let mgr = manager();
        let Some(id) = with_sched(|s| s.current()).flatten() else { return };
        if id == MAIN_QUEUE_ID {
            return;
        }
        match mgr.delete_queue(id) {
            Ok(()) => {
                with_sched(|s| {
                    s.queues = mgr.queues();
                    s.list();
                    s.load(0);
                });
            }
            Err(e) => {
                with_sched(|s| s.win.set_error(shared(e.to_string())));
            }
        }
    });
    w.on_start_now(|| {
        let Some(id) = with_sched(|s| s.current()).flatten() else { return };
        if let Err(e) = manager().start_queue(id) {
            with_sched(|s| s.win.set_error(shared(e.to_string())));
        }
    });
    w.on_stop_now(|| {
        let Some(id) = with_sched(|s| s.current()).flatten() else { return };
        if let Err(e) = manager().stop_queue(id) {
            with_sched(|s| s.win.set_error(shared(e.to_string())));
        }
    });
    w.on_save(|| {
        with_sched(|s| match s.save() {
            Ok(()) => {
                s.win.set_error(shared(""));
                s.win.set_saved(shared("Saved"));
            }
            Err(e) => {
                s.win.set_saved(shared(""));
                s.win.set_error(shared(e));
            }
        });
    });
}
