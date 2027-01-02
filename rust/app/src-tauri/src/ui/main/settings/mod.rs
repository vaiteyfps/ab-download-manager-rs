//! The settings page. A change counts at once: it shows in the window, and is saved while the
//! user goes on.

mod items;
pub(crate) use items::{accent, toolbar};

pub(super) fn save_columns(widths: Vec<u32>) {
    with(|main| main.change_settings(move |s| s.app.columns.clone_from(&widths)));
}
mod lists;

use super::super::generated::{Glyph, Preferences, Section, Setting, SettingKind};
use super::super::message::{self, Question};
use super::super::window::{self, choose_folder};
use super::super::{background, post, spawn, text, texts};
use super::commands::{check_for_updates, install_update};
use super::models::update;
use super::{Main, to_i32, to_index, with};
use crate::app::app;
use crate::browser::BrowserStatus;
use crate::updater::{self, Step, UpdateState};
use crate::{files, prefs, sandbox};
use abdm_core::media::ToolsStatus;
use abdm_core::{ProxyMode, Settings, Theme};
use items::{Control, Item, TextKind};
use lists::Lists;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const REPORT_EVERY: Duration = Duration::from_millis(100);

/// Where the browser extension of the original app is. Edge, Brave and the others take it from the shop
/// of Chrome.
const fn extension_page(for_firefox: bool) -> &'static str {
    if for_firefox {
        "https://addons.mozilla.org/firefox/addon/ab-download-manager/"
    } else {
        "https://chromewebstore.google.com/detail/bbobopahenonfdgjgaleledndnnfhooj"
    }
}
/// So many lines of what is new are shown.
const NEWS_LINES: usize = 12;

/// What the page shows.
pub(super) struct Page {
    /// The settings as the page shows them, with what is still being saved.
    settings: RefCell<Settings>,
    section: Cell<Section>,
    rows: Rc<VecModel<Setting>>,
    /// The settings that `rows` are.
    items: RefCell<Vec<&'static Item>>,
    /// What is wrong with a text that was typed, by the title of the setting.
    problems: RefCell<HashMap<&'static str, &'static str>>,
    /// The words of each choice. They stay the same, so their buttons do too.
    options: RefCell<HashMap<&'static str, ModelRc<SharedString>>>,
    lists: Lists,
    /// The user wants a proxy of their own, but has not said which one. Until then the old choice
    /// is used, and never a direct connection by mistake.
    wants_proxy: Cell<bool>,
    changing_tools: Cell<bool>,
}

impl Page {
    pub(super) fn new(settings: Settings) -> Self {
        Self {
            settings: RefCell::new(settings),
            section: Cell::new(Section::General),
            rows: Rc::default(),
            items: RefCell::default(),
            problems: RefCell::default(),
            options: RefCell::default(),
            lists: Lists::default(),
            wants_proxy: Cell::new(false),
            changing_tools: Cell::new(false),
        }
    }

    /// Show these settings from now on.
    pub(super) fn keep(&self, mut settings: Settings) {
        if settings.proxy.mode == ProxyMode::Manual {
            self.wants_proxy.set(false);
        } else if self.wants_proxy.get() {
            settings.proxy.mode = ProxyMode::Manual;
        }
        self.settings.replace(settings);
    }

    fn row(&self, item: &'static Item, is_first: bool, is_last: bool) -> Setting {
        let settings = self.settings.borrow();
        let row = Setting {
            group: item.group.unwrap_or_default().into(),
            first: is_first,
            last: is_last,
            title: item.title.into(),
            hint: item.hint.into(),
            problem: self.problems.borrow().get(item.title).copied().unwrap_or_default().into(),
            ..Setting::default()
        };
        match item.control {
            Control::Toggle { get, .. } => Setting { kind: SettingKind::Toggle, on: get(&settings), ..row },
            Control::Choice { options, get, .. } => {
                let words = self.options.borrow_mut().entry(item.title).or_insert_with(|| texts(options.iter().copied())).clone();
                Setting { kind: SettingKind::Choice, options: words, value: to_i32(get(&settings)), ..row }
            }
            Control::Stepper { range, get, .. } => {
                let number = |number: u32| i32::try_from(number).unwrap_or(i32::MAX);
                let (minimum, maximum) = (number(range.from), number(range.to));
                Setting { kind: SettingKind::Stepper, value: number(get(&settings)), minimum, maximum, ..row }
            }
            Control::Text { kind, placeholder, get, .. } => {
                let (kind, unit) = match kind {
                    TextKind::Plain => (SettingKind::Entry, ""),
                    TextKind::Secret => (SettingKind::Secret, ""),
                    TextKind::Number(unit) => (SettingKind::Number, unit),
                };
                Setting { kind, unit: unit.into(), text: get(&settings).into(), placeholder: placeholder.into(), ..row }
            }
            Control::Folder => Setting { kind: SettingKind::Folder, hint: settings.default_folder.display().to_string().into(), ..row },
        }
    }

    fn item(&self, row: i32) -> Option<&'static Item> {
        self.items.borrow().get(to_index(row)).copied()
    }
}

impl Main {
    pub(super) fn connect_settings(self: &Rc<Self>) {
        let page = self.window.global::<Preferences>();
        page.set_rows(ModelRc::from(Rc::clone(&self.settings.rows) as Rc<dyn Model<Data = Setting>>));
        page.set_version(updater::VERSION.into());
        page.on_show(self.handler_with(|main, section| main.show_section(section)));
        let main = Rc::downgrade(self);
        page.on_toggle(move |row, on| {
            if let Some(main) = main.upgrade()
                && let Some(Control::Toggle { set, .. }) = main.settings.item(row).map(|item| item.control)
            {
                main.change_settings(move |settings| set(settings, on));
            }
        });
        let main = Rc::downgrade(self);
        page.on_set(move |row, value| {
            if let Some(main) = main.upgrade() {
                main.set_value(row, value);
            }
        });
        let main = Rc::downgrade(self);
        page.on_enter(move |row, text| {
            if let Some(main) = main.upgrade() {
                main.enter(row, &text);
            }
        });
        page.on_browse(self.handler_with(|main, _: i32| main.choose_downloads_folder()));

        page.on_get_extension(self.handler_with(|main, for_firefox: bool| {
            if let Err(e) = files::open_website(extension_page(for_firefox)) {
                main.complain(&e.to_string());
            }
        }));
        page.on_install_tools(self.handler(Self::install_tools));
        page.on_remove_tools(self.handler(Self::remove_tools));
        page.on_copy_key(self.handler(|main| {
            app().clipboard.copy(&main.settings.settings.borrow().integration.api_key);
            main.toast(Glyph::Copy, "Key copied");
        }));
        page.on_new_key(self.handler(Self::new_key));
        page.on_check_for_updates(check_for_updates);
        page.on_install_update(install_update);
        self.connect_lists();
    }

    // ---------------------------------------------------------------- showing

    fn show_section(&self, section: Section) {
        self.settings.section.set(section);
        self.settings.problems.borrow_mut().clear();
        self.settings.lists.forget_problems();
        self.show_settings();
    }

    pub(super) fn show_about(&self) {
        self.show_section(Section::Updates);
        self.go_to(super::Page::Settings);
    }

    pub(super) fn show_settings(&self) {
        let page = &self.settings;
        let items: Vec<&'static Item> = {
            let settings = page.settings.borrow();
            items::of(page.section.get()).iter().filter(|item| item.needs.is_none_or(|needs| needs(&settings))).collect()
        };
        let begins_group = |index: usize| items.get(index).is_none_or(|item| item.group.is_some());
        let groups_above = |index: usize| items.iter().take(index + 1).skip(1).filter(|item| item.group.is_some()).count();
        let rows = items.iter().enumerate().map(|(index, item)| {
            let row = page.row(item, index == 0 || begins_group(index), begins_group(index + 1));
            Setting { order: to_i32(groups_above(index)), ..row }
        });
        let window = self.window.global::<Preferences>();
        if window.get_section() == page.section.get() {
            update(&page.rows, rows.collect());
        } else {
            // The rows of another section are made anew. Otherwise their switches would glide from what
            // the ones before them said.
            page.rows.set_vec(rows.collect::<Vec<_>>());
        }
        page.items.replace(items);
        self.show_lists();

        window.set_section(page.section.get());
        window.set_key(page.settings.borrow().integration.api_key.as_str().into());
        if !page.changing_tools.get() {
            self.show_tools(&app().manager.media_tools_status());
        }
    }

    pub(super) fn show_browser_status(&self, status: &BrowserStatus) {
        let text = match status {
            BrowserStatus::Off if sandbox::is_test_copy() => "This is a test copy: the extension reaches the real app.".into(),
            BrowserStatus::Off => "Turned off.".into(),
            BrowserStatus::Ready { port } => format!("Ready for the extension on port {port}."),
            BrowserStatus::Failed { port, why } => BrowserStatus::port_warning(*port, why),
        };
        let page = self.window.global::<Preferences>();
        page.set_browser_status(text.into());
        page.set_browser_ready(matches!(status, BrowserStatus::Ready { .. }));
    }

    pub(super) fn show_update(&self, state: &UpdateState) {
        let page = self.window.global::<Preferences>();
        let is_busy = matches!(state.step, Step::Checking | Step::Downloading { .. } | Step::Installing);
        let progress = match state.step {
            Step::Downloading { received, size } if size > 0 => (received as f64 / size as f64) as f32,
            Step::Installing => 1.0,
            _ => -1.0,
        };
        page.set_update_title(match &state.available {
            Some(update) => format!("Version {} is ready", update.version).into(),
            None => format!("Vaitex {}", updater::VERSION).into(),
        });
        page.set_update_text(update_text(state).into());
        page.set_update_ready(state.available.is_some());
        page.set_update_busy(is_busy);
        page.set_update_failed(matches!(state.step, Step::Failed(_)));
        page.set_update_progress(progress);
    }

    // ---------------------------------------------------------------- changing

    /// Change the settings: at once here, and then for real. What cannot be saved goes back.
    pub(super) fn change_settings(self: &Rc<Self>, edit: impl Fn(&mut Settings) + Send + 'static) {
        let mut settings = self.settings.settings.borrow().clone();
        edit(&mut settings);
        self.settings.keep(settings);
        self.show_settings();
        let main = Rc::downgrade(self);
        spawn(async move {
            let result = background(prefs::change(edit)).await;
            let Some(main) = main.upgrade() else { return };
            match result {
                Ok(settings) => {
                    window::dress_all();
                    main.paint_lights();
                    main.settings.keep(settings);
                }
                Err(e) => {
                    main.settings.keep(app().manager.settings());
                    main.complain(&e);
                }
            }
            main.show_settings();
        });
    }

    fn set_value(self: &Rc<Self>, row: i32, value: i32) {
        let page = &self.settings;
        match page.item(row).map(|item| item.control) {
            Some(Control::Choice { set, .. }) => {
                let choice = to_index(value);
                let mut wanted = page.settings.borrow().clone();
                set(&mut wanted, choice);
                page.wants_proxy.set(false);
                if wanted.proxy.mode == ProxyMode::Manual && wanted.proxy.url.is_empty() {
                    page.wants_proxy.set(true);
                    page.keep(wanted);
                    self.show_settings();
                    return;
                }
                self.change_settings(move |settings| set(settings, choice));
            }
            Some(Control::Stepper { set, .. }) => {
                let count = u32::try_from(value).unwrap_or(0);
                self.change_settings(move |settings| set(settings, count));
            }
            _ => {}
        }
    }

    fn enter(self: &Rc<Self>, row: i32, text: &str) {
        let Some(item) = self.settings.item(row) else { return };
        let Control::Text { check, set, .. } = item.control else { return };
        if let Err(problem) = check(text) {
            self.settings.problems.borrow_mut().insert(item.title, problem);
            self.show_settings();
            return;
        }
        self.settings.problems.borrow_mut().remove(item.title);
        let text = text.to_owned();
        self.change_settings(move |settings| set(settings, &text));
    }

    fn choose_downloads_folder(self: &Rc<Self>) {
        let main = Rc::clone(self);
        spawn(async move {
            let start = main.settings.settings.borrow().default_folder.clone();
            if let Some(folder) = choose_folder(main.window.window(), &start).await {
                main.change_settings(move |settings| settings.default_folder.clone_from(&folder));
            }
        });
    }

    fn new_key(self: &Rc<Self>) {
        let main = Rc::clone(self);
        spawn(async move {
            let question = Question {
                glyph: Glyph::Key,
                title: "Make a new key?".into(),
                text: "Scripts and extensions that use the old one have to get the new one.".into(),
                yes: "New key".into(),
                no: "Cancel".into(),
                ..Question::default()
            };
            if message::ask(question).await.is_some() {
                let key = abdm_integration::random_token();
                main.change_settings(move |settings| settings.integration.api_key.clone_from(&key));
            }
        });
    }

    // ---------------------------------------------------------------- the programs for video sites

    fn show_tools(&self, status: &ToolsStatus) {
        let text = match (&status.ytdlp, &status.ffmpeg) {
            (Some(ytdlp), Some(ffmpeg)) => format!("Ready: yt-dlp {ytdlp}, FFmpeg {ffmpeg}."),
            (Some(ytdlp), None) => format!("yt-dlp {ytdlp} is there, but FFmpeg is missing."),
            (None, Some(_)) => "FFmpeg is there, but yt-dlp is missing.".into(),
            (None, None) => {
                "This needs yt-dlp and FFmpeg, about 120 MB. They come from their official releases on GitHub, and are checked before they are used."
                    .into()
            }
        };
        let page = self.window.global::<Preferences>();
        page.set_tools_status(text.into());
        page.set_tools_ready(status.ready());
        page.set_tools_installed(status.ytdlp.is_some() || status.ffmpeg.is_some());
        page.set_tools_busy(false);
        page.set_tools_progress(-1.0);
    }

    fn tools_are_changing(&self, what: &str, progress: Option<f32>) {
        let page = self.window.global::<Preferences>();
        self.settings.changing_tools.set(true);
        page.set_tools_busy(true);
        page.set_tools_status(what.into());
        page.set_tools_progress(progress.unwrap_or(-1.0));
    }

    fn install_tools(self: &Rc<Self>) {
        self.tools_are_changing("Starting…", None);
        self.change_tools("Video downloads are ready", async {
            let reported = Mutex::new(Instant::now());
            let report = |what: &str, received: u64, size: Option<u64>| {
                let mut reported = reported.lock().unwrap_or_else(PoisonError::into_inner);
                if reported.elapsed() < REPORT_EVERY {
                    return;
                }
                *reported = Instant::now();
                let amount = size.map_or(text::size(received), |size| format!("{} of {}", text::size(received), text::size(size)));
                let words = format!("Downloading {what}: {amount}");
                let progress = size.filter(|size| *size > 0).map(|size| (received as f64 / size as f64) as f32);
                post(move || with(|main| main.tools_are_changing(&words, progress)));
            };
            app().manager.install_media_tools(&report).await.map(drop)
        });
    }

    fn remove_tools(self: &Rc<Self>) {
        self.tools_are_changing("Removing…", None);
        self.change_tools("yt-dlp and FFmpeg were removed", async { app().manager.uninstall_media_tools().await });
    }

    fn change_tools(self: &Rc<Self>, done: &'static str, work: impl Future<Output = abdm_core::Result<()>> + Send + 'static) {
        let main = Rc::downgrade(self);
        spawn(async move {
            let result = background(work).await;
            let Some(main) = main.upgrade() else { return };
            main.settings.changing_tools.set(false);
            main.show_tools(&app().manager.media_tools_status());
            match result {
                Ok(()) => main.toast(Glyph::CheckCircle, done),
                Err(e) => main.complain(&e),
            }
        });
    }
}

/// Show the windows in this theme from now on.
pub(super) fn choose_theme(theme: Theme) {
    with(|main| main.change_settings(move |settings| settings.app.theme = theme));
}

fn update_text(state: &UpdateState) -> String {
    match (&state.step, &state.available) {
        (Step::Checking, _) => "Looking for updates…".into(),
        (Step::Downloading { received, size }, _) => format!("Downloading the update: {} of {}", text::size(*received), text::size(*size)),
        (Step::Installing, _) => "The update is installed now. The app starts again in a moment.".into(),
        (Step::Failed(why), _) => why.clone(),
        (_, Some(update)) => {
            let news = update.notes.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).take(NEWS_LINES);
            let about = format!("You have version {}. The download is {}.", updater::VERSION, text::size(update.size));
            [about.as_str()].into_iter().chain(news).collect::<Vec<_>>().join("\n")
        }
        (Step::Checked, None) => "This is the newest version.".into(),
        (Step::NotChecked, None) => "Updates come from GitHub. Each one is checked before it is installed.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_without_an_address_is_only_wanted() {
        let page = Page::new(Settings::default());
        page.wants_proxy.set(true);
        page.keep(Settings::default());
        assert_eq!(page.settings.borrow().proxy.mode, ProxyMode::Manual, "the page shows the wish");
        let mut settings = Settings::default();
        settings.proxy.mode = ProxyMode::Manual;
        page.keep(settings);
        assert!(!page.wants_proxy.get(), "the wish came true");
        page.keep(Settings::default());
        assert_eq!(page.settings.borrow().proxy.mode, ProxyMode::System);
    }

    #[test]
    fn groups_have_round_ends() {
        let page = Page::new(Settings::default());
        let items: Vec<&Item> = items::of(Section::Connection).iter().collect();
        let row = page.row(items[0], true, false);
        assert_eq!((row.group.as_str(), row.kind, row.value, row.maximum), ("Connections", SettingKind::Stepper, 8, 100));
    }

    #[test]
    fn updates_in_words() {
        let state = |step| UpdateState { available: None, step };
        assert_eq!(update_text(&state(Step::Checked)), "This is the newest version.");
        assert_eq!(update_text(&state(Step::Failed("no".into()))), "no");
        assert_eq!(update_text(&state(Step::Downloading { received: 1024, size: 2048 })), "Downloading the update: 1 KB of 2 KB");
    }
}
