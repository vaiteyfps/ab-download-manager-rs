//! The main window. Rust fills the `MainUi` global; the window draws it in one of three
//! designs (Classic like IDM, Fluent, Pulse), switched live from the menus or Ctrl+1/2/3.
//!
//! The window is dropped when it is closed to the notification area; what it showed
//! (category, sort order, size...) is kept in `View` so it comes back the same.

use super::{fmt, icons, manager, shared, strings, DlRow, Icons, MainUi, MainWindow, NavItem};
use crate::PowerAction;
use abdm_core::{Design, DownloadId, DownloadSnapshot, DownloadStatus, Queue, QueueId, Settings, SpeedLimitNow, MAIN_QUEUE_ID};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

/// Seconds of total speed kept for the graphs.
const HISTORY: usize = 60;

/// What the window showed, kept while it is closed.
struct View {
    filter: String,
    expanded: HashSet<String>,
    sort_col: i32,
    sort_asc: bool,
    show_cats: bool,
    nav_width: f32,
    size: Option<(f32, f32)>,
    dismissed_update: Option<String>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            filter: "all".into(),
            expanded: ["all", "queues"].into_iter().map(String::from).collect(),
            sort_col: 5,
            sort_asc: false,
            show_cats: true,
            nav_width: 236.0,
            size: None,
            dismissed_update: None,
        }
    }
}

struct Main {
    win: MainWindow,
    rows: Rc<VecModel<DlRow>>,
    nav: Rc<VecModel<NavItem>>,
    chips: Rc<VecModel<NavItem>>,
    graph: Rc<VecModel<f32>>,
    /// Total speed, one sample a second, oldest first.
    history: VecDeque<u64>,
    all: HashMap<DownloadId, DownloadSnapshot>,
    /// The ids the list shows, in order.
    order: Vec<DownloadId>,
    selected: HashSet<DownloadId>,
    anchor: Option<DownloadId>,
    queues: Vec<Queue>,
    search: String,
    settings: Settings,
    _ticker: slint::Timer,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::default();
    static MAIN: RefCell<Option<Main>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Main) -> R) -> Option<R> {
    MAIN.with(|m| match m.try_borrow_mut() {
        Ok(mut m) => m.as_mut().map(f),
        Err(_) => {
            tracing::debug!("main window busy");
            None
        }
    })
}

fn view<R>(f: impl FnOnce(&mut View) -> R) -> R {
    VIEW.with(|v| f(&mut v.borrow_mut()))
}

// ------------------------------------------------------------------ open / close

pub fn show() {
    if with(|m| super::show_front(m.win.window())).is_some() {
        return;
    }
    let win = match MainWindow::new() {
        Ok(w) => w,
        Err(e) => {
            tracing::error!("cannot create the main window: {e}");
            return;
        }
    };
    super::themed(&win);
    if crate::sandboxed() {
        win.set_title_note(shared(" (prototype)"));
    }
    let mgr = manager();
    let settings = mgr.settings();
    let rows = Rc::new(VecModel::<DlRow>::default());
    let nav = Rc::new(VecModel::<NavItem>::default());
    let chips = Rc::new(VecModel::<NavItem>::default());
    let graph = Rc::new(VecModel::from(vec![0.0f32; HISTORY]));
    let ui = win.global::<MainUi>();
    ui.set_rows(ModelRc::from(rows.clone()));
    ui.set_nav(ModelRc::from(nav.clone()));
    ui.set_chips(ModelRc::from(chips.clone()));
    ui.set_speed_history(ModelRc::from(graph.clone()));
    let (w, h) = view(|v| {
        ui.set_sort_col(v.sort_col);
        ui.set_sort_asc(v.sort_asc);
        ui.set_show_categories(v.show_cats);
        ui.set_nav_width(v.nav_width);
        v.size.unwrap_or((1180.0, 720.0))
    });
    super::place(win.window(), w, h);
    ui.set_integration_text(shared(crate::integration_status(super::app())));
    ui.set_when_done(crate::when_done(super::app()).index());
    wire(&win);
    // Sample the total speed once a second for the graphs.
    let ticker = slint::Timer::default();
    ticker.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
        with(|m| m.sample());
    });
    let main = Main {
        win,
        rows,
        nav,
        chips,
        graph,
        history: VecDeque::with_capacity(HISTORY),
        all: mgr.list().into_iter().map(|s| (s.id, s)).collect(),
        order: Vec::new(),
        selected: HashSet::new(),
        anchor: None,
        queues: mgr.queues(),
        search: String::new(),
        settings,
        _ticker: ticker,
    };
    MAIN.with(|m| *m.borrow_mut() = Some(main));
    with(|m| {
        m.apply_settings();
        m.refresh();
        m.ui().set_update_version(shared(update_banner()));
        speed_limit_into(m, mgr.speed_limit_now());
        super::show_front(m.win.window());
        // A size the user chose earlier (set once shown: the scale is known then).
        if let Some((w, h)) = view(|v| v.size) {
            m.win.window().set_size(slint::LogicalSize::new(w, h));
        }
        m.win.invoke_focus_list();
    });
}

/// Drop the window (it was closed to the notification area).
fn close() {
    with(|m| {
        let s = m.win.window().size().to_logical(m.win.window().scale_factor());
        let nav_width = m.ui().get_nav_width();
        view(|v| {
            v.size = Some((s.width, s.height));
            v.nav_width = nav_width;
        });
        let _ = m.win.hide();
    });
    super::later(|| {
        let gone = MAIN.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.take()));
        drop(gone);
    });
}

pub fn retheme() {
    with(|m| {
        super::themed(&m.win);
        super::title_bar(m.win.window());
    });
}

fn update_banner() -> String {
    let st = crate::state(super::app());
    let available = st.updates.status().available.map(|u| u.version).unwrap_or_default();
    if view(|v| v.dismissed_update.as_deref() == Some(available.as_str())) {
        String::new()
    } else {
        available
    }
}

// ------------------------------------------------------------------ events from the engine

pub fn changed(snaps: &[DownloadSnapshot], removed: &[DownloadId]) {
    with(|m| {
        for s in snaps {
            m.all.insert(s.id, s.clone());
        }
        for id in removed {
            m.all.remove(id);
            m.selected.remove(id);
        }
        m.refresh();
    });
}

pub fn queues(q: &[Queue]) {
    with(|m| {
        m.queues = q.to_vec();
        m.refresh();
    });
}

pub fn settings(s: &Settings) {
    with(|m| {
        m.settings = s.clone();
        m.apply_settings();
        m.refresh();
    });
}

pub fn when_done(a: PowerAction) {
    with(|m| m.ui().set_when_done(a.index()));
}

pub fn integration(s: &str) {
    with(|m| m.ui().set_integration_text(shared(s)));
}

pub fn speed_limit(l: SpeedLimitNow) {
    with(|m| speed_limit_into(m, l));
}

fn speed_limit_into(m: &Main, l: SpeedLimitNow) {
    let text = if l.limit > 0 {
        format!("Limited to {}{}", fmt::speed(l.limit), if l.scheduled { " (scheduled)" } else { "" })
    } else {
        String::new()
    };
    m.ui().set_limit_text(shared(text));
}

pub fn update_available(version: &str) {
    let _ = version;
    with(|m| m.ui().set_update_version(shared(update_banner())));
}

/// Select a download (just added) and scroll to it.
pub fn select(id: DownloadId) {
    with(|m| {
        if let Some(s) = manager().get(id) {
            m.all.insert(id, s);
        }
        m.selected = HashSet::from([id]);
        m.anchor = Some(id);
        m.refresh();
        if let Some(i) = m.order.iter().position(|x| *x == id) {
            m.win.invoke_scroll_to_row(i as i32);
        }
    });
}

// ------------------------------------------------------------------ the list

/// Which part of the tree a download belongs to.
fn filter_parts(filter: &str) -> (&str, Option<&str>) {
    match filter.split_once('/') {
        Some((a, b)) => (a, Some(b)),
        None => (filter, None),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl Main {
    fn ui(&self) -> MainUi<'_> {
        self.win.global::<MainUi>()
    }

    fn apply_settings(&mut self) {
        let theme = match self.settings.app.theme {
            abdm_core::Theme::System => 0,
            abdm_core::Theme::Light => 1,
            abdm_core::Theme::Dark => 2,
        };
        self.ui().set_theme_choice(theme);
        self.ui().set_design(self.settings.app.design.index());
    }

    fn queued(&self) -> HashSet<DownloadId> {
        self.queues.iter().filter(|q| q.active).flat_map(|q| q.items.iter().copied()).collect()
    }

    fn category_of(&self, s: &DownloadSnapshot) -> Option<String> {
        self.settings.category_of(&s.name).map(|c| c.name.clone())
    }

    fn matches(&self, s: &DownloadSnapshot, filter: &str) -> bool {
        let (base, cat) = filter_parts(filter);
        let in_base = match base {
            "unfinished" => s.status != DownloadStatus::Completed,
            "finished" => s.status == DownloadStatus::Completed,
            "queues" => s.status != DownloadStatus::Completed,
            b if b.starts_with("queue:") => {
                b[6..].parse::<QueueId>().is_ok_and(|q| q == s.queue_id) && s.status != DownloadStatus::Completed
            }
            _ => true,
        };
        in_base && cat.is_none_or(|c| self.category_of(s).as_deref() == Some(c))
    }

    fn searched(&self, s: &DownloadSnapshot) -> bool {
        if self.search.is_empty() {
            return true;
        }
        let q = self.search.to_lowercase();
        s.name.to_lowercase().contains(&q) || s.link.to_lowercase().contains(&q) || s.folder.to_string_lossy().to_lowercase().contains(&q)
    }

    fn sort(&self, ids: &mut [DownloadId]) {
        let (col, asc) = view(|v| (v.sort_col, v.sort_asc));
        let key = |id: &DownloadId| self.all.get(id);
        ids.sort_by(|a, b| {
            let (Some(a), Some(b)) = (key(a), key(b)) else { return std::cmp::Ordering::Equal };
            let o = match col {
                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                1 => a.content_length.unwrap_or(a.downloaded).cmp(&b.content_length.unwrap_or(b.downloaded)),
                2 => fmt::progress_of(a).total_cmp(&fmt::progress_of(b)),
                3 => a.eta_seconds.unwrap_or(u64::MAX).cmp(&b.eta_seconds.unwrap_or(u64::MAX)),
                4 => a.speed.cmp(&b.speed),
                6 => fmt::description(a).cmp(&fmt::description(b)),
                _ => a.last_try.cmp(&b.last_try),
            }
            .then(a.id.cmp(&b.id));
            if asc {
                o
            } else {
                o.reverse()
            }
        });
    }

    /// Rebuild what the window shows from `all`. Rows whose text did not change are left
    /// alone, so only what changed is redrawn.
    fn refresh(&mut self) {
        let filter = view(|v| v.filter.clone());
        let queued = self.queued();
        let mut ids: Vec<DownloadId> = self.all.values().filter(|s| self.matches(s, &filter) && self.searched(s)).map(|s| s.id).collect();
        self.sort(&mut ids);
        // Keep the model's rows where possible (same length → update in place).
        for (i, id) in ids.iter().enumerate() {
            let s = &self.all[id];
            let row = self.row_of(s, queued.contains(id));
            if i < self.rows.row_count() {
                if self.rows.row_data(i).as_ref() != Some(&row) {
                    self.rows.set_row_data(i, row);
                }
            } else {
                self.rows.push(row);
            }
        }
        while self.rows.row_count() > ids.len() {
            self.rows.remove(self.rows.row_count() - 1);
        }
        self.order = ids;
        self.refresh_nav();
        self.refresh_actions(&queued);
    }

    fn row_of(&self, s: &DownloadSnapshot, queued: bool) -> DlRow {
        let running = s.status == DownloadStatus::Downloading;
        DlRow {
            id: s.id as i32,
            icon: if s.media_format.is_some() && !s.name.contains('.') { icons::video() } else { icons::for_name(&s.name) },
            name: shared(s.name.as_str()),
            size: shared(fmt::size_text(s)),
            status: shared(fmt::status_text(s, queued)),
            state: fmt::state_of(s, queued),
            progress: if s.status == DownloadStatus::Completed { 1.0 } else { fmt::progress_of(s) },
            eta: shared(if running { s.eta_seconds.map(fmt::eta).unwrap_or_default() } else { String::new() }),
            rate: shared(if running { fmt::speed(s.speed) } else { String::new() }),
            last: shared(fmt::date(s.last_try)),
            desc: shared(fmt::description(s)),
            selected: self.selected.contains(&s.id),
        }
    }

    fn count(&self, filter: &str) -> (usize, bool) {
        let mut n = 0;
        let mut running = false;
        for s in self.all.values() {
            if self.matches(s, filter) {
                n += 1;
                running |= s.status == DownloadStatus::Downloading;
            }
        }
        (n, running)
    }

    fn category_icon(&self, name: &str) -> Option<slint::Image> {
        let c = self.settings.categories.iter().find(|c| c.name == name)?;
        c.extensions.first().map(|e| icons::for_name(&format!("x.{e}")))
    }

    /// The categories tree (Classic, Fluent), the filter chips (Pulse) and the title.
    fn refresh_nav(&mut self) {
        let (filter, expanded, show) = view(|v| (v.filter.clone(), v.expanded.clone(), v.show_cats));
        let icons = self.win.global::<Icons>();
        let (base, cat) = filter_parts(&filter);
        let title = match cat {
            Some(c) => format!("{} › {c}", base_title(base, &self.queues)),
            None => base_title(base, &self.queues),
        };
        let ui = self.ui();
        ui.set_view_title(shared(title));
        ui.set_filter(shared(filter.as_str()));
        ui.set_filter_base(shared(base));

        // Chips: "All types", then the categories that have something here.
        let mut chips = Vec::new();
        let (n, running) = self.count(base);
        chips.push(NavItem {
            key: shared(base),
            title: shared("All types"),
            icon: icons.get_inbox(),
            native_icon: false,
            level: 0,
            expandable: false,
            expanded: false,
            count: shared(if n > 0 { n.to_string() } else { String::new() }),
            running,
            selected: cat.is_none(),
        });
        for c in &self.settings.categories {
            let key = format!("{base}/{}", c.name);
            let (n, running) = self.count(&key);
            let selected = cat == Some(c.name.as_str());
            if n == 0 && !selected {
                continue;
            }
            chips.push(NavItem {
                icon: self.category_icon(&c.name).unwrap_or_else(|| icons.get_tag()),
                key: shared(key),
                title: shared(c.name.as_str()),
                native_icon: true,
                level: 0,
                expandable: false,
                expanded: false,
                count: shared(n.to_string()),
                running,
                selected,
            });
        }
        set_model(&self.chips, chips);

        // The tree (Classic only builds it while the categories pane is shown).
        if !show && self.settings.app.design == Design::Classic {
            return;
        }
        let mut items: Vec<NavItem> = Vec::new();
        let mut node = |m: &Main, key: String, title: String, icon: slint::Image, native: bool, level: i32, expandable: bool| {
            let (n, running) = m.count(&key);
            items.push(NavItem {
                selected: key == filter,
                expanded: expandable && expanded.contains(&key),
                count: shared(if n > 0 { n.to_string() } else { String::new() }),
                running,
                key: shared(key),
                title: shared(title),
                icon,
                native_icon: native,
                level,
                expandable,
            });
        };
        for (key, title, icon) in [
            ("all", "All Downloads", icons.get_inbox()),
            ("unfinished", "Unfinished", icons.get_down()),
            ("finished", "Finished", icons.get_check_circle()),
        ] {
            node(self, key.into(), title.into(), icon, false, 0, true);
            if expanded.contains(key) {
                for c in &self.settings.categories {
                    let img = self.category_icon(&c.name).unwrap_or_else(|| icons.get_tag());
                    node(self, format!("{key}/{}", c.name), c.name.clone(), img, true, 1, false);
                }
            }
        }
        node(self, "queues".into(), "Queues".into(), icons.get_list(), false, 0, true);
        if expanded.contains("queues") {
            for q in &self.queues {
                let icon = if q.active { icons.get_list_play() } else { icons.get_list() };
                node(self, format!("queue:{}", q.id), q.name.clone(), icon, false, 1, false);
            }
        }
        set_model(&self.nav, items);
    }

    /// The queue the queue buttons act on: the one shown, or the main queue.
    fn current_queue(&self) -> Option<&Queue> {
        let filter = view(|v| v.filter.clone());
        let id = filter_parts(&filter).0.strip_prefix("queue:").and_then(|q| q.parse::<QueueId>().ok()).unwrap_or(MAIN_QUEUE_ID);
        self.queues.iter().find(|q| q.id == id).or_else(|| self.queues.first())
    }

    fn refresh_actions(&mut self, queued: &HashSet<DownloadId>) {
        let sel: Vec<&DownloadSnapshot> = self.selected.iter().filter_map(|id| self.all.get(id)).collect();
        let w = self.ui();
        w.set_sel_count(sel.len() as i32);
        w.set_can_resume(sel.iter().any(|s| matches!(s.status, DownloadStatus::Added | DownloadStatus::Paused | DownloadStatus::Error)));
        w.set_can_stop(sel.iter().any(|s| s.status == DownloadStatus::Downloading || queued.contains(&s.id)));
        w.set_sel_done(sel.iter().any(|s| s.status == DownloadStatus::Completed));
        w.set_sel_extracted(sel.len() == 1 && matches!(sel[0].extracted, Some(abdm_core::extract::ExtractResult::Extracted(_))));
        let running: Vec<&DownloadSnapshot> = self.all.values().filter(|s| s.status == DownloadStatus::Downloading).collect();
        let waiting = queued.iter().filter(|id| self.all.get(id).is_some_and(|s| s.status != DownloadStatus::Downloading)).count();
        let done = self.all.values().filter(|s| s.status == DownloadStatus::Completed).count();
        let failed = self.all.values().filter(|s| s.status == DownloadStatus::Error).count();
        w.set_any_running(!running.is_empty() || !queued.is_empty());
        w.set_has_done(done > 0);
        w.set_has_items(!self.all.is_empty());
        w.set_searching(!self.search.is_empty());
        w.set_running_count(running.len() as i32);
        w.set_queued_count(waiting as i32);
        w.set_done_count(done as i32);
        w.set_total_count(self.all.len() as i32);
        let total: u64 = running.iter().map(|s| s.speed).sum();
        w.set_speed_text(shared(fmt::speed(total)));
        w.set_active_text(shared(match running.len() {
            0 if waiting == 0 => "Idle".to_string(),
            0 => format!("{waiting} queued"),
            1 => "1 downloading".to_string(),
            n => format!("{n} downloading"),
        }));
        // "3 of 12 downloads · 1 downloading · 8 finished · 1 failed"
        let filtered = view(|v| v.filter != "all") || !self.search.is_empty();
        let mut parts = vec![if self.all.is_empty() {
            "No downloads yet".to_string()
        } else if filtered {
            format!("{} of {}", self.order.len(), plural(self.all.len(), "download", "downloads"))
        } else {
            plural(self.all.len(), "download", "downloads")
        }];
        if !running.is_empty() {
            parts.push(format!("{} downloading", running.len()));
        }
        if waiting > 0 {
            parts.push(format!("{waiting} queued"));
        }
        if done > 0 {
            parts.push(format!("{done} finished"));
        }
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        w.set_summary(shared(parts.join("  ·  ")));
        w.set_queue_names(strings(self.queues.iter().map(|q| q.name.clone())));
        if let Some(q) = self.current_queue() {
            w.set_queue_name(shared(q.name.as_str()));
            w.set_queue_active(q.active);
        }
    }

    /// One graph sample (every second). Nothing is redrawn while all stays idle.
    fn sample(&mut self) {
        let total: u64 = self.all.values().filter(|s| s.status == DownloadStatus::Downloading).map(|s| s.speed).sum();
        let was_idle = self.history.iter().all(|&v| v == 0);
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(total);
        if was_idle && total == 0 {
            return;
        }
        let peak = self.history.iter().copied().max().unwrap_or(0);
        // Small speeds are not blown up to full height.
        let scale = peak.max(64 * 1024) as f32;
        let pad = HISTORY - self.history.len();
        let values = std::iter::repeat_n(0.0, pad).chain(self.history.iter().map(|&v| v as f32 / scale));
        for (i, v) in values.enumerate() {
            if self.graph.row_data(i) != Some(v) {
                self.graph.set_row_data(i, v);
            }
        }
        self.ui().set_speed_peak(shared(if peak > 0 { fmt::speed(peak) } else { String::new() }));
    }

    fn selected_ids(&self) -> Vec<DownloadId> {
        // In list order, so "the first selected" is the top one.
        self.order.iter().copied().filter(|id| self.selected.contains(id)).collect()
    }

    fn set_selection(&mut self, ids: HashSet<DownloadId>) {
        self.selected = ids;
        let queued = self.queued();
        for (i, id) in self.order.iter().enumerate() {
            if let Some(mut r) = self.rows.row_data(i) {
                let sel = self.selected.contains(id);
                if r.selected != sel {
                    r.selected = sel;
                    self.rows.set_row_data(i, r);
                }
            }
        }
        self.refresh_actions(&queued);
    }
}

/// Update a model in place when only rows changed (so the list does not jump).
fn set_model(model: &VecModel<NavItem>, items: Vec<NavItem>) {
    if model.row_count() == items.len() {
        for (i, it) in items.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&it) {
                model.set_row_data(i, it);
            }
        }
    } else {
        model.set_vec(items);
    }
}

fn base_title(base: &str, queues: &[Queue]) -> String {
    match base {
        "unfinished" => "Unfinished".into(),
        "finished" => "Finished".into(),
        "queues" => "Queues".into(),
        b if b.starts_with("queue:") => {
            let id = b[6..].parse::<QueueId>().ok();
            queues.iter().find(|q| Some(q.id) == id).map(|q| q.name.clone()).unwrap_or_else(|| "Queue".into())
        }
        _ => "All Downloads".into(),
    }
}

// ------------------------------------------------------------------ user actions

/// Save a design choice; every window follows when the settings change.
pub fn set_design(d: Design) {
    let mut s = manager().settings();
    if s.app.design == d {
        return;
    }
    s.app.design = d;
    super::run(async move { crate::save_settings(super::app(), s).await }, |r| {
        if let Err(e) = r {
            tracing::warn!("design: {e}");
        }
    });
}

fn wire(win: &MainWindow) {
    win.window().on_close_requested(|| {
        if manager().settings().app.close_to_tray {
            close();
        } else {
            super::app().exit(0);
        }
        CloseRequestResponse::HideWindow
    });
    let ui = win.global::<MainUi>();
    ui.on_action(|a| action(a.as_str()));
    ui.on_nav_clicked(|key| {
        view(|v| v.filter = key.to_string());
        with(|m| {
            m.selected.clear();
            m.refresh();
        });
    });
    ui.on_nav_toggle(|key| {
        view(|v| {
            let k = key.to_string();
            if !v.expanded.remove(&k) {
                v.expanded.insert(k);
            }
        });
        with(|m| m.refresh());
    });
    ui.on_row_press(|idx, ctrl, shift, right| {
        with(|m| {
            let Some(&id) = m.order.get(idx as usize) else { return };
            let mut sel = m.selected.clone();
            if right {
                if !sel.contains(&id) {
                    sel = HashSet::from([id]);
                    m.anchor = Some(id);
                }
            } else if shift {
                let a = m.anchor.and_then(|a| m.order.iter().position(|x| *x == a)).unwrap_or(idx as usize);
                let (lo, hi) = (a.min(idx as usize), a.max(idx as usize));
                let range = m.order[lo..=hi].iter().copied();
                if ctrl {
                    sel.extend(range);
                } else {
                    sel = range.collect();
                }
            } else if ctrl {
                if !sel.remove(&id) {
                    sel.insert(id);
                }
                m.anchor = Some(id);
            } else {
                sel = HashSet::from([id]);
                m.anchor = Some(id);
            }
            m.set_selection(sel);
        });
    });
    ui.on_row_activate(|idx| {
        let id = with(|m| {
            let id = m.order.get(idx as usize).copied();
            if let Some(id) = id {
                m.set_selection(HashSet::from([id]));
                m.anchor = Some(id);
            }
            id
        })
        .flatten();
        if let Some(id) = id {
            activate(id);
        }
    });
    ui.on_move_sel(|delta, shift| {
        with(|m| {
            if m.order.is_empty() {
                return;
            }
            let cur = m.anchor.and_then(|a| m.order.iter().position(|x| *x == a));
            let last = m.order.len() as i64 - 1;
            let next = match cur {
                Some(c) => (c as i64 + delta as i64).clamp(0, last) as usize,
                None if delta < 0 => last as usize,
                None => 0,
            };
            let id = m.order[next];
            if shift {
                let from = m.selected_ids().first().and_then(|f| m.order.iter().position(|x| x == f)).unwrap_or(next);
                let (lo, hi) = (from.min(next), from.max(next));
                let sel = m.order[lo..=hi].iter().copied().collect();
                m.set_selection(sel);
            } else {
                m.set_selection(HashSet::from([id]));
            }
            m.anchor = Some(id);
            m.win.invoke_scroll_to_row(next as i32);
        });
    });
    ui.on_sort_by(|col| {
        view(|v| {
            if v.sort_col == col {
                v.sort_asc = !v.sort_asc;
            } else {
                v.sort_col = col;
                v.sort_asc = col == 0 || col == 6;
            }
        });
        with(|m| {
            let (c, a) = view(|v| (v.sort_col, v.sort_asc));
            m.ui().set_sort_col(c);
            m.ui().set_sort_asc(a);
            m.refresh();
        });
    });
    ui.on_search_edited(|t| {
        with(|m| {
            m.search = t.trim().to_string();
            m.refresh();
        });
    });
    ui.on_when_done_chosen(|i| crate::set_when_done(super::app(), PowerAction::from_index(i)));
    ui.on_move_to_queue(|i| {
        let mgr = manager();
        with(|m| {
            let Some(q) = m.queues.get(i as usize).map(|q| q.id) else { return };
            for id in m.selected_ids() {
                if let Err(e) = mgr.move_to_queue(id, q) {
                    tracing::warn!("move to queue: {e}");
                }
            }
        });
    });
    ui.on_theme_chosen(|i| {
        let mut s = manager().settings();
        s.app.theme = match i {
            1 => abdm_core::Theme::Light,
            2 => abdm_core::Theme::Dark,
            _ => abdm_core::Theme::System,
        };
        super::run(async move { crate::save_settings(super::app(), s).await }, |r| {
            if let Err(e) = r {
                tracing::warn!("theme: {e}");
            }
        });
    });
    ui.on_design_chosen(|i| set_design(Design::from_index(i)));
}

/// Double-click / Enter: open a finished file, show a running download's progress,
/// otherwise its properties.
fn activate(id: DownloadId) {
    let Some(s) = manager().get(id) else { return };
    match s.status {
        DownloadStatus::Completed => {
            if let Err(e) = crate::open_file(super::app(), id) {
                super::dialogs::message("Cannot open the file", &e);
            }
        }
        DownloadStatus::Downloading => super::progress::open(id),
        _ => super::dialogs::props_open(id),
    }
}

fn resume(ids: &[DownloadId]) {
    let mgr = manager();
    let show = mgr.settings().app.progress_window;
    let mut opened = 0;
    for &id in ids {
        if let Err(e) = mgr.start(id) {
            tracing::warn!("resume {id}: {e}");
            continue;
        }
        // A progress window for each (like IDM), but not dozens of them.
        if show && opened < 4 {
            super::progress::open(id);
            opened += 1;
        }
    }
}

fn action(a: &str) {
    let mgr = manager();
    let app = super::app();
    let (sel, first) = with(|m| {
        let ids = m.selected_ids();
        let first = ids.first().copied();
        (ids, first)
    })
    .unwrap_or_default();
    let resumable =
        |id: &DownloadId| mgr.get(*id).is_some_and(|s| !matches!(s.status, DownloadStatus::Completed | DownloadStatus::Downloading));
    match a {
        "add" => super::add::open_new(None),
        "batch-clip" => super::add::from_clipboard(),
        "quit" => app.exit(0),
        "open" => {
            if let Some(id) = sel.iter().copied().find(|id| mgr.get(*id).is_some_and(|s| s.status == DownloadStatus::Completed)) {
                if let Err(e) = crate::open_file(app, id) {
                    super::dialogs::message("Cannot open the file", &e);
                }
            }
        }
        "folder" => {
            if let Some(id) = first {
                if let Err(e) = crate::show_in_folder(app, id) {
                    super::dialogs::message("Cannot open the folder", &e);
                }
            }
        }
        "extracted" => {
            if let Some(id) = first {
                if let Err(e) = crate::open_extracted(app, id) {
                    super::dialogs::message("Cannot show the extracted files", &e);
                }
            }
        }
        "copy" => {
            let links: Vec<String> = sel.iter().filter_map(|id| mgr.get(*id)).map(|s| s.link).collect();
            if !links.is_empty() {
                crate::clipboard::copy(app, &links.join("\r\n"));
            }
        }
        "props" => {
            if let Some(id) = first {
                super::dialogs::props_open(id);
            }
        }
        "delete" => {
            if !sel.is_empty() {
                super::dialogs::delete_open(sel);
            }
        }
        "delete-done" => {
            let done: Vec<DownloadId> = mgr.list().into_iter().filter(|s| s.status == DownloadStatus::Completed).map(|s| s.id).collect();
            if !done.is_empty() {
                super::dialogs::delete_open(done);
            }
        }
        "resume" => resume(&sel.iter().copied().filter(resumable).collect::<Vec<_>>()),
        "stop" => {
            for id in sel {
                let _ = mgr.pause(id);
            }
        }
        "toggle" => {
            let to_start: Vec<DownloadId> = sel.iter().copied().filter(resumable).collect();
            if to_start.is_empty() {
                for id in sel {
                    let _ = mgr.pause(id);
                }
            } else {
                resume(&to_start);
            }
        }
        "stop-all" => mgr.pause_all(),
        "queue-start" | "queue-stop" => {
            if let Some(q) = with(|m| m.current_queue().map(|q| q.id)).flatten() {
                let r = if a == "queue-start" { mgr.start_queue(q) } else { mgr.stop_queue(q) };
                if let Err(e) = r {
                    super::dialogs::message("Queue", &e.to_string());
                }
            }
        }
        "scheduler" => super::options::scheduler_open(),
        "options" => super::options::open(),
        "toggle-cats" => {
            let show = view(|v| {
                v.show_cats = !v.show_cats;
                v.show_cats
            });
            with(|m| {
                m.ui().set_show_categories(show);
                m.refresh();
            });
        }
        "updates" => super::dialogs::update_open(false),
        "install-update" => super::dialogs::update_open(true),
        "dismiss-update" => {
            let v = crate::state(app).updates.status().available.map(|u| u.version);
            view(|vw| vw.dismissed_update = v);
            with(|m| m.ui().set_update_version(shared("")));
        }
        "about" => super::dialogs::about_open(),
        "redownload" => {
            for id in sel.into_iter().take(8) {
                if let Some(item) = mgr.item(id) {
                    super::add::open(
                        crate::IncomingItem {
                            link: item.link.clone(),
                            headers: item.headers.clone(),
                            download_page: item.download_page.clone(),
                            suggested_name: Some(item.name.clone()),
                            kind: if item.kind == abdm_core::DownloadKind::Hls { "hls".into() } else { "http".into() },
                        },
                        false,
                    );
                }
            }
        }
        "activate" => {
            if let Some(id) = first {
                activate(id);
            }
        }
        "select-all" => {
            with(|m| {
                let all = m.order.iter().copied().collect();
                m.set_selection(all);
            });
        }
        other => tracing::debug!("unknown action {other}"),
    }
}
