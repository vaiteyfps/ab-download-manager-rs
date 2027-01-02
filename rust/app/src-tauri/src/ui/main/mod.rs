//! The main window: the downloads with what is going on, the queues with their schedule, and the
//! settings.
//!
//! The window is dropped when it closes to the notification area. How it looked then is kept, so
//! it comes back the same.

mod commands;
mod details;
mod list;
mod live;
mod menus;
mod models;
mod schedule;
pub(super) mod settings;

use super::backdrop::{Colours, Lights};
use super::frame::{self, MaximizeButton};
use super::generated::{
    Chip, Command, Dialogs, DownloadRow, Downloads, Frame, Glyph, Live, MainWindow, MenuEntry, MenuKind, Menus, Page, Question as Asked,
    Shell, Theme, Toasts,
};
use super::message::{Agreed, Answer, Question};
use super::previews::{Of, Previews};
use super::speeds::Speeds;
use super::taskbar::{Progress, Taskbar};
use super::window::{self, Entrance, Place};
use super::{spawn, text};
use crate::app::app;
use crate::browser::BrowserStatus;
use crate::power::PowerAction;
use crate::sandbox;
use crate::updater::UpdateState;
use abdm_core::{DownloadId, DownloadSnapshot, Queue, Settings, SpeedLimitNow};
use list::{Keys, List, SortBy, View};
use live::Totals;
use menus::next_entry;
use models::{update, update_rows};
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::event::WindowEvent;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, PhysicalPosition, PhysicalSize, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// The size of the window when it opens for the first time, in logical pixels.
const SIZE: (f32, f32) = (1180.0, 740.0);
/// So long a download that has finished stays where it is. The card shows it meanwhile (see
/// downloads.slint).
const FINISHING: Duration = Duration::from_millis(1700);
/// And so long it takes to come in at its new place.
const SETTLING: Duration = Duration::from_millis(450);

/// What stays the same when the window is closed and opened again.
#[derive(Default)]
struct Kept {
    view: View,
    /// In logical pixels.
    size: Option<(f32, f32)>,
    maximized: bool,
    /// The new version the user does not want to hear about now.
    dismissed: Option<String>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<Main>>> = const { RefCell::new(None) };
    static KEPT: RefCell<Kept> = RefCell::default();
}

struct Main {
    window: MainWindow,
    list: RefCell<List>,
    /// The downloads the rows below belong to.
    shown: RefCell<Vec<DownloadId>>,
    rows: Rc<VecModel<DownloadRow>>,
    chips: Rc<VecModel<Chip>>,
    previews: Rc<Previews>,
    speeds: RefCell<Speeds>,
    /// Takes a sample of the speed every second, while something is going on.
    sampling: Timer,
    limit: Cell<SpeedLimitNow>,
    taskbar: Taskbar,
    /// What the light was painted for: dark or not, and the scale of the screen (its bits).
    lit: Cell<Option<(bool, bool, u32, u32)>>,
    /// The download the mouse has just been pressed on.
    touched: Cell<Option<DownloadId>>,
    /// The download in the details, if they are open.
    detailed: Cell<Option<DownloadId>>,
    details: details::Models,
    schedule: schedule::Schedule,
    settings: settings::Page,
    /// Where the answer to the question goes that is shown.
    answer: RefCell<Option<Answer>>,
}

fn open() -> Option<Rc<Main>> {
    OPEN.with_borrow(Clone::clone)
}

/// Do something with the window, if it is open.
fn with(work: impl FnOnce(&Rc<Main>)) {
    if let Some(main) = open() {
        work(&main);
    }
}

// ---------------------------------------------------------------- from outside

/// Show the window, or bring it to the front.
pub(super) fn show() {
    if let Some(main) = open() {
        window::bring_to_front(&main.window);
        return;
    }
    let Some(window) = window::create::<MainWindow>(Entrance::InFront) else { return };
    let main = Main::new(window);
    OPEN.set(Some(Rc::clone(&main)));
    spawn(async move { main.appear().await });
}

pub(super) fn downloads_changed(changed: Vec<DownloadSnapshot>, removed: &[DownloadId]) {
    with(|main| {
        if removed.is_empty() && main.list.borrow().progress_only(&changed) {
            for download in changed {
                let id = download.id;
                let row = main.list.borrow_mut().update_progress(download);
                let index = main.list.borrow().row_of(id);
                if let (Some(mut row), Some(index)) = (row, index)
                    && let Some(old) = main.rows.row_data(index)
                {
                    row.selected = old.selected;
                    row.heading = old.heading;
                    row.first = old.first;
                    row.last = old.last;
                    main.rows.set_row_data(index, row);
                }
            }
        } else {
            let finished = main.list.borrow_mut().downloads_changed(changed, removed);
            main.let_settle(finished);
            main.show_list();
        }
        main.show_live();
        main.show_details();
    });
}

pub(super) fn queues_changed(queues: Vec<Queue>) {
    with(|main| {
        main.list.borrow_mut().queues_changed(queues);
        main.show_list();
        main.show_live();
        main.show_details();
        main.show_schedule();
    });
}

pub(super) fn settings_changed(settings: Settings) {
    with(|main| {
        main.list.borrow_mut().settings_changed(&settings);
        main.paint_lights();
        main.show_list();
        main.settings.keep(settings);
        main.show_settings();
        main.offer_motion();
    });
}

pub(super) fn when_done_changed(_: PowerAction) {
    with(Main::show_live);
}

pub(super) fn speed_limit_changed(limit: SpeedLimitNow) {
    with(|main| {
        main.limit.set(limit);
        main.show_live();
    });
}

pub(super) fn browser_status_changed(status: &BrowserStatus) {
    with(|main| main.show_browser_status(status));
}

pub(super) fn update_changed(state: &UpdateState) {
    with(|main| {
        main.show_update_banner(state);
        main.show_update(state);
    });
}

/// Ask in this window, if the user is in it. Otherwise the way for the answer comes back.
pub(super) fn ask(question: &Question, answer: Answer) -> Option<Answer> {
    let Some(main) = open() else { return Some(answer) };
    let is_here = main.window.global::<Frame>().get_active() && main.window.window().is_visible();
    if !is_here || main.answer.borrow().is_some() {
        return Some(answer);
    }
    let dialogs = main.window.global::<Dialogs>();
    dialogs.set_question(Asked {
        glyph: question.glyph,
        title: question.title.as_str().into(),
        text: question.text.as_str().into(),
        yes: question.yes.as_str().into(),
        no: question.no.as_str().into(),
        danger: question.danger,
        option: question.option.as_str().into(),
    });
    dialogs.set_option(false);
    dialogs.set_open(true);
    main.answer.replace(Some(answer));
    None
}

// ---------------------------------------------------------------- the window

impl Main {
    fn new(window: MainWindow) -> Rc<Self> {
        let manager = &app().manager;
        let settings = manager.settings();
        let view = KEPT.with_borrow(|kept| kept.view.clone());
        let main = Rc::new(Self {
            list: RefCell::new(List::new(view, manager.list(), manager.queues(), &settings)),
            shown: RefCell::default(),
            rows: Rc::default(),
            chips: Rc::default(),
            previews: Previews::new(previews_changed(&window)),
            speeds: RefCell::default(),
            sampling: Timer::default(),
            limit: Cell::new(manager.speed_limit_now()),
            taskbar: Taskbar::default(),
            lit: Cell::new(None),
            touched: Cell::new(None),
            detailed: Cell::new(None),
            details: details::Models::default(),
            schedule: schedule::Schedule::default(),
            settings: settings::Page::new(settings),
            answer: RefCell::default(),
            window,
        });
        main.connect();
        main.fill();
        main
    }

    /// A callback of the window that needs all this. It does nothing once the window is gone.
    fn handler(self: &Rc<Self>, work: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let main = Rc::downgrade(self);
        move || {
            if let Some(main) = main.upgrade() {
                work(&main);
            }
        }
    }

    /// The same for a callback with something in it.
    fn handler_with<T>(self: &Rc<Self>, work: impl Fn(&Rc<Self>, T) + 'static) -> impl Fn(T) + 'static {
        let main = Rc::downgrade(self);
        move |value| {
            if let Some(main) = main.upgrade() {
                work(&main, value);
            }
        }
    }

    fn connect(self: &Rc<Self>) {
        let weak = self.window.as_weak();
        self.window.global::<Shell>().on_save_columns(move || {
            if let Some(w) = weak.upgrade() {
                settings::save_columns(w.global::<Shell>().get_columns().iter().map(|n| n as u32).collect());
            }
        });
        let shell = self.window.global::<Shell>();
        let main = Rc::downgrade(self);
        shell.on_run(move |command, argument| {
            if let Some(main) = main.upgrade() {
                main.run(command, argument);
            }
        });
        self.window.window().on_close_requested(|| {
            close();
            CloseRequestResponse::KeepWindowShown
        });
        let main = Rc::downgrade(self);
        window::listen(&self.window, move |event| native_event(&main, event));

        let downloads = self.window.global::<Downloads>();
        downloads.on_show_shelf(self.handler_with(|main, shelf| main.change_list(|list| list.show_shelf(shelf))));
        downloads.on_show_chip(self.handler_with(|main, index: i32| main.change_list(|list| list.show_chip(to_index(index)))));
        downloads.on_search(self.handler_with(|main, text: slint::SharedString| main.change_list(|list| list.search(&text))));
        downloads.on_touch(self.handler_with(|main, row: i32| main.touched.set(main.list.borrow().at(to_index(row)))));
        downloads.on_press_right(self.handler(|main| main.press(List::press_right)));
        let main = Rc::downgrade(self);
        downloads.on_press(move |control, shift| {
            if let Some(main) = main.upgrade() {
                let keys = Keys { control, shift };
                if main.touched.get().is_none() {
                    main.change_list(|list| list.press_nothing(keys));
                }
                main.press(|list, row| list.press(row, keys));
            }
        });
        downloads.on_drag(self.handler_with(|main, row: i32| {
            let has_changed = main.list.borrow_mut().drag(row);
            if has_changed {
                main.show_list();
                main.show_details();
            }
        }));
        let main = Rc::downgrade(self);
        downloads.on_move(move |by, extend| {
            if let Some(main) = main.upgrade() {
                let mut row = None;
                main.change_list(|list| row = list.move_by(by as isize, extend));
                if let Some(row) = row {
                    main.window.invoke_show_row(to_i32(row));
                }
            }
        });

        let main = Rc::downgrade(self);
        downloads.on_page(move |height, down, extend| {
            let by = main.upgrade().map_or(0, |main| main.list.borrow().page(height, down));
            if let Some(main) = main.upgrade() {
                main.window.global::<Downloads>().invoke_move(i32::try_from(by).unwrap_or(0), extend);
            }
        });
        let main = Rc::downgrade(self);
        downloads.on_preview(move |id, size, _| main.upgrade().map_or_default(|main| main.preview(id, size)));

        let menus = self.window.global::<Menus>();
        menus.on_open(self.handler_with(|main, kind| main.open_menu(kind)));
        let entries = self.window.as_weak();
        menus.on_next(move |from, by| {
            let entries = entries.upgrade().map(|window| window.global::<Menus>().get_entries().iter().collect::<Vec<_>>());
            next_entry(&entries.unwrap_or_default(), from, by)
        });
        self.window.global::<Dialogs>().on_answered(self.handler_with(|main, yes: bool| main.answered(yes)));
        self.connect_details();
        self.connect_schedule();
        self.connect_settings();
    }

    /// Show everything for the first time.
    fn fill(self: &Rc<Self>) {
        if sandbox::is_test_copy() {
            self.window.set_note(" (test copy)".into());
        }
        let downloads = self.window.global::<Downloads>();
        downloads.set_rows(ModelRc::from(Rc::clone(&self.rows) as Rc<dyn Model<Data = DownloadRow>>));
        downloads.set_chips(ModelRc::from(Rc::clone(&self.chips) as Rc<dyn Model<Data = Chip>>));
        self.paint_lights();
        self.show_list();
        self.show_live();
        self.show_schedule();
        self.show_settings();
        self.show_browser_status(&app().browser.status());
        let update = app().updater.state();
        self.show_update_banner(&update);
        self.show_update(&update);
        self.offer_motion();
    }

    /// Show the window as soon as Windows has made it. So its title bar is gone before anybody
    /// sees it.
    async fn appear(self: Rc<Self>) {
        let window = self.window.window();
        let native = match window.winit_window().await {
            Ok(native) => native,
            Err(e) => {
                tracing::error!("the main window could not be made: {e}");
                return;
            }
        };
        let shell = self.window.global::<Shell>();
        let button = MaximizeButton { right: shell.get_button_width(), width: shell.get_button_width(), height: shell.get_button_height() };
        let on_button = self.window.as_weak();
        frame::remove_title_bar(&native, button, move |now| {
            if let Some(window) = on_button.upgrade() {
                window.global::<Frame>().set_maximize_hover(now.hover);
                window.global::<Frame>().set_maximize_pressed(now.pressed);
            }
        });
        let scale = native.scale_factor() as f32;
        let missing = frame::missing_height(&native);
        drop(native);

        let (width, height) = KEPT.with_borrow(|kept| kept.size).unwrap_or(SIZE);
        let screen = super::platform::screen_with_mouse();
        let (width, height) = screen.map_or((width, height), |screen| {
            (width.min(screen.width as f32 / screen.scale - 40.0), height.min(screen.height as f32 / screen.scale - 40.0))
        });
        window.set_size(PhysicalSize::new((width * scale) as u32, ((height * scale) as u32).saturating_sub(missing)));
        if let Some((x, y)) = window::position(Place::Centre { after: 0 }, width, height) {
            window.set_position(PhysicalPosition::new(x, y));
        }
        self.paint_lights();
        window::bring_to_front(&self.window);
        if KEPT.with_borrow(|kept| kept.maximized) {
            window.set_maximized(true);
        }
        self.window.invoke_focus_list();
    }

    /// Paint the light behind the pages, if the colours or the screen are others than before.
    fn paint_lights(&self) {
        let theme = self.window.global::<Theme>();
        let scale = self.window.window().scale_factor();
        let shell = self.window.global::<Shell>();
        let prefs = app().manager.settings().app;
        let order = settings::toolbar(&prefs.toolbar).unwrap_or_else(|| (0..10).collect());
        if !shell.get_tools().iter().eq(order.iter().copied()) {
            shell.set_tools(super::list(order));
        }
        let widths = if prefs.columns.is_empty() { vec![98, 104, 86, 91, 96] } else { prefs.columns };
        if widths.len() == 5 && widths.iter().all(|w| (56..=300).contains(w)) && widths.iter().sum::<u32>() <= 620 {
            shell.set_columns(super::list(widths.into_iter().map(|n| n as i32)));
        }
        if theme.get_oled() || theme.get_classic() {
            self.lit.set(None);
            shell.set_light_above(Image::default());
            shell.set_light_below(Image::default());
            shell.set_light_panel(Image::default());
            return;
        }
        let colours = Colours {
            window: theme.get_window(),
            surface: theme.get_surface(),
            accent: theme.get_accent(),
            accent_2: theme.get_accent_2(),
            dark: theme.get_dark(),
        };
        let now = Some((theme.get_dark(), theme.get_blood(), scale.to_bits(), theme.get_accent().as_argb_encoded()));
        let changed = self.lit.replace(now) != now;
        let active = self.window.global::<Live>().get_active();
        if !active {
            shell.set_light_panel(Image::default());
        } else if changed || shell.get_light_panel().size().width == 0 {
            shell.set_light_panel(Lights::panel(&colours, scale));
        }
        if !changed {
            return;
        }
        let lights = Lights::new(&colours, scale, !theme.get_blood());
        shell.set_light_above(lights.above);
        shell.set_light_below(lights.below);
    }

    // ---------------------------------------------------------------- the list

    fn change_list(&self, change: impl FnOnce(&mut List)) {
        change(&mut self.list.borrow_mut());
        self.show_list();
        self.show_details();
    }

    /// Press the download that was touched, wherever its row is by now.
    fn press(&self, press: impl FnOnce(&mut List, usize)) {
        let row = self.touched.get().and_then(|id| self.list.borrow().row_of(id));
        if let Some(row) = row {
            self.change_list(|list| press(list, row));
        }
    }

    fn show_list(&self) {
        let list = self.list.borrow();
        let (ids, rows): (Vec<DownloadId>, Vec<DownloadRow>) = list.rows().into_iter().unzip();
        update_rows(&self.rows, &mut self.shown.borrow_mut(), ids, rows);

        let selected: Vec<&DownloadSnapshot> = list.selected().into_iter().filter_map(|id| list.get(id)).collect();
        let downloads = self.window.global::<Downloads>();
        downloads.set_selected_count(to_i32(selected.len()));
        downloads.set_can_resume(selected.iter().any(|download| super::status::can_start(download)));
        downloads.set_can_pause(selected.iter().any(|download| super::status::can_pause(download)));
        downloads.set_shelf(list.view.shelf);
        downloads.set_title(list.title().into());
        downloads.set_sort_name(list.view.sort.name().into());
        downloads.set_sort(SortBy::ALL.iter().position(|sort| *sort == list.view.sort).map_or(-1, to_i32));
        downloads.set_ascending(list.view.ascending);
        downloads.set_searching(list.is_searching());
        downloads.set_has_any(list.all().next().is_some());
        let chips = list.chips();
        downloads.set_chip(chips.iter().position(|chip| chip.selected).map_or(0, to_i32));
        // They stay the same ones, so that the light can move from one to another.
        update(&self.chips, chips);
    }

    /// Let the downloads that have just finished show it, and then go to their place.
    fn let_settle(self: &Rc<Self>, finished: Vec<DownloadId>) {
        if finished.is_empty() {
            return;
        }
        if window::Movement::now() != window::Movement::Everything {
            let mut list = self.list.borrow_mut();
            list.settle(&finished);
            list.end_settling(&finished);
            return;
        }
        let settle = self.handler(move |main| {
            main.list.borrow_mut().settle(&finished);
            main.show_list();
            let finished = finished.clone();
            let end = main.handler(move |main| {
                main.list.borrow_mut().end_settling(&finished);
                main.show_list();
            });
            Timer::single_shot(SETTLING, end);
        });
        Timer::single_shot(FINISHING, settle);
    }

    /// The small picture of a finished download, for a card in view.
    fn preview(&self, id: i32, size: i32) -> Image {
        let (Ok(id), Ok(size @ 1..)) = (DownloadId::try_from(id), u32::try_from(size)) else { return Image::default() };
        let list = self.list.borrow();
        let Some(download) = list.get(id) else { return Image::default() };
        let of = Of { id, finished: download.complete_time.unwrap_or(download.last_try), size };
        self.previews.picture(of, || download.folder.join(&download.name))
    }

    // ---------------------------------------------------------------- what is going on

    fn show_live(self: &Rc<Self>) {
        let list = self.list.borrow();
        let totals = Totals::of(list.all());
        let live = self.window.global::<Live>();
        let was_active = live.get_active();
        live.set_active(totals.is_active());
        live.set_running(totals.running > 0);
        if was_active != totals.is_active() {
            self.paint_lights();
        }
        let whole = totals.progress().filter(|_| totals.is_active());
        live.set_progress(whole.map_or(-1.0, |progress| progress as f32));
        live.set_percent(whole.map_or_default(|progress| format!("{:.0}%", (progress * 100.0).clamp(0.0, 100.0).floor())).into());
        live.set_headline(totals.headline().into());
        live.set_summary(totals.summary().into());
        live.set_left(totals.left().into());
        live.set_all_done(totals.all_done());
        live.set_note(self.note().into());
        live.set_queue_running(list.current_queue().is_some_and(|queue| queue.active));
        let progress = match totals.progress() {
            _ if !totals.is_active() => Progress::None,
            Some(progress) => Progress::at(progress),
            None => Progress::Unknown,
        };
        self.window.window().with_winit_window(|native| self.taskbar.show(native, progress));
        live.set_speed(totals.speed as f32);

        if totals.is_active() && !was_active {
            self.speeds.replace(Speeds::default());
            self.sample();
            let sample = self.handler(|main| main.sample());
            self.sampling.start(TimerMode::Repeated, Duration::from_secs(1), sample);
        } else if !totals.is_active() {
            self.sampling.stop();
        }
    }

    /// Add this second to the graph.
    fn sample(&self) {
        let speed = Totals::of(self.list.borrow().all()).speed;
        let mut speeds = self.speeds.borrow_mut();
        speeds.add(speed);
        let graph = speeds.graph();
        let live = self.window.global::<Live>();
        live.set_line(graph.line.into());
        live.set_area(graph.area.into());
        live.set_head(speeds.now() as f32);
        live.set_newest(graph.newest);
        live.set_highest(speeds.peak() as f32 / 1024.0);
        live.set_top(graph.top);
        live.set_peak(if speeds.peak() > 0 { format!("Peak {}", text::rate(speeds.peak())) } else { String::new() }.into());
    }

    /// What is special right now: a speed limit, or what the PC does later.
    fn note(&self) -> String {
        let limit = self.limit.get();
        let limit = (limit.limit > 0).then(|| {
            let schedule = if limit.scheduled { " by schedule" } else { "" };
            format!("Limited to {}{schedule}", text::rate(limit.limit))
        });
        let later = match app().power.when_done() {
            PowerAction::Nothing => None,
            PowerAction::Sleep => Some("Sleeps when done"),
            PowerAction::Hibernate => Some("Hibernates when done"),
            PowerAction::ShutDown => Some("Shuts down when done"),
        };
        limit.into_iter().chain(later.map(str::to_owned)).collect::<Vec<_>>().join("  ·  ")
    }

    // ---------------------------------------------------------------- menus, questions and news

    fn open_menu(&self, kind: MenuKind) {
        let menus = self.window.global::<Menus>();
        if kind != MenuKind::None {
            let (title, entries) = self.menu(kind);
            menus.set_title(title.into());
            menus.set_entries(super::list(entries));
        }
        menus.set_kind(kind);
    }

    fn answered(&self, yes: bool) {
        let dialogs = self.window.global::<Dialogs>();
        dialogs.set_open(false);
        if let Some(answer) = self.answer.take() {
            // Whoever asked may be gone by now.
            let _ = answer.send(yes.then(|| Agreed { option: dialogs.get_option() }));
        }
    }

    /// Say something for a moment, at the bottom of the window.
    fn toast(&self, glyph: Glyph, text: &str) {
        self.show_toast(glyph, text, false);
    }

    fn complain(&self, text: &str) {
        self.show_toast(Glyph::Alert, text, true);
    }

    fn show_toast(&self, glyph: Glyph, text: &str, bad: bool) {
        let toasts = self.window.global::<Toasts>();
        toasts.set_glyph(glyph);
        toasts.set_text(text.into());
        toasts.set_bad(bad);
        toasts.set_number(toasts.get_number().wrapping_add(1));
    }

    fn show_update_banner(&self, state: &UpdateState) {
        let version = state.available.as_ref().map_or_default(|update| update.version.clone());
        let is_dismissed = KEPT.with_borrow(|kept| kept.dismissed.as_ref() == Some(&version));
        self.window.global::<Shell>().set_new_version(if is_dismissed { String::new() } else { version }.into());
    }

    /// Offer animations to somebody who has them switched off in Windows, until they decide.
    fn offer_motion(&self) {
        self.window.global::<Shell>().set_offers_motion(window::Movement::is_undecided());
    }

    fn go_to(&self, page: Page) {
        self.window.global::<Shell>().set_page(page);
    }
}

/// The user closes the window: it goes away, or the whole app does.
fn close() {
    if !app().manager.settings().app.close_to_tray {
        app().quit();
        return;
    }
    let Some(main) = OPEN.take() else { return };
    let native = main.window.window();
    let size = native.size().to_logical(native.scale_factor());
    KEPT.with_borrow_mut(|kept| {
        kept.view = main.list.borrow().view.clone();
        kept.maximized = native.is_maximized();
        if !kept.maximized {
            kept.size = Some((size.width, size.height));
        }
    });
    main.sampling.stop();
    window::close(main.window.clone_strong());
    super::later(move || drop(main));
}

fn native_event(main: &Weak<Main>, event: &WindowEvent) {
    let Some(main) = main.upgrade() else { return };
    match event {
        WindowEvent::ScaleFactorChanged { .. } => super::later(move || main.paint_lights()),
        WindowEvent::ThemeChanged(_) => super::later(move || {
            window::dress_all();
            main.paint_lights();
        }),
        _ => {}
    }
}

/// Makes the cards in view ask for their previews again.
fn previews_changed(window: &MainWindow) -> impl Fn() + 'static {
    let window = window.as_weak();
    move || {
        if let Some(window) = window.upgrade() {
            let downloads = window.global::<Downloads>();
            downloads.set_previews(downloads.get_previews().wrapping_add(1));
        }
    }
}

// ---------------------------------------------------------------- small helpers

fn to_index(number: i32) -> usize {
    usize::try_from(number).unwrap_or(usize::MAX)
}

fn to_i32(number: usize) -> i32 {
    i32::try_from(number).unwrap_or(i32::MAX)
}
