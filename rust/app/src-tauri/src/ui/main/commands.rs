//! What the buttons, keys and menu entries of the main window do.

use super::super::failures::needs_restart;
use super::super::{actions, add, background, message, progress, renew, spawn, status, text, window};
use super::list::Pick;
use super::settings::choose_theme;
use super::{Command, Glyph, KEPT, Main, Page, SortBy, to_index};
use crate::app::app;
use crate::files;
use crate::incoming::Incoming;
use crate::power::PowerAction;
use abdm_core::{Animations, DownloadId, DownloadSnapshot, DownloadStatus, QueueId, Theme};
use slint::ComponentHandle;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

/// Only so many windows open when many downloads are to be downloaded again.
const MAX_AGAIN: usize = 6;
/// Only so many folders open at once.
const MAX_FOLDERS: usize = 5;

impl Main {
    /// Do what a button, a key or a menu asks for, with the selected downloads.
    pub(super) fn run(self: &Rc<Self>, command: Command, argument: i32) {
        let selected = self.list.borrow().selected();
        self.run_for(selected, command, argument);
    }

    /// The same with these downloads.
    pub(super) fn run_for(self: &Rc<Self>, selected: Vec<DownloadId>, command: Command, argument: i32) {
        match command {
            Command::None => {}
            Command::Add => add::open(None),
            Command::AddFromClipboard => add::from_clipboard(),
            Command::StartQueue => self.run_queue(true),
            Command::StopQueue => self.run_queue(false),
            Command::PauseAll => app().manager.pause_all(),

            Command::Activate => self.activate(selected.first().copied()),
            Command::Open => self.each_finished(&selected, actions::open),
            Command::OpenWith => self.each_finished(&selected, |id| actions::with_file(id, files::open_with)),
            Command::ShowInFolder => self.one_of_each_folder(&selected).into_iter().for_each(actions::show_in_folder),
            Command::ShowExtracted => selected.first().into_iter().for_each(|id| actions::with_file(*id, files::show_extracted)),
            Command::CopyLink => self.copy(&selected, ("Address copied", "Addresses copied"), |download| download.link.clone()),
            Command::CopyNames => self.copy(&selected, ("Name copied", "Names copied"), |download| download.name.clone()),
            Command::CopyPlaces => self.copy(&selected, ("Location copied", "Locations copied"), |download| {
                download.folder.join(&download.name).to_string_lossy().into_owned()
            }),
            Command::Details => self.open_details(selected.first().copied()),
            Command::Resume => self.resume(&selected),
            Command::Pause => actions::pause(&self.those(&selected, status::can_pause)),
            Command::Toggle => self.toggle(&selected),
            Command::Restart => actions::restart(selected),
            Command::Renew => selected.first().copied().into_iter().for_each(renew::ask),
            Command::DownloadAgain => download_again(&selected),
            Command::MoveToQueue => self.move_to_queue(&selected, argument),
            Command::MoveToFolder => self.move_to_folder(selected, argument),
            Command::SetLimit => {
                let Some(limit) = LIMITS.get(to_index(argument)) else { return };
                self.change_each(&selected, |id| app().manager.set_speed_limit(id, *limit));
            }
            Command::SetConnections => {
                let Some(count) = CONNECTIONS.get(to_index(argument)) else { return };
                self.change_each(&selected, |id| app().manager.set_connections(id, *count));
            }
            Command::Delete => actions::delete(selected),
            Command::DeleteWithFiles => actions::delete_with_files(selected),
            Command::DeleteFinished => {
                let list = self.list.borrow();
                let finished = list.all().filter(|download| download.status == DownloadStatus::Completed);
                actions::delete(finished.map(|download| download.id).collect());
            }
            Command::SelectAll => self.change_list(super::List::select_all),
            Command::SelectNone => self.change_list(super::List::select_none),
            Command::SelectSome => {
                if let Some(pick) = Pick::ALL.get(to_index(argument)) {
                    self.change_list(|list| list.pick(*pick));
                }
            }

            Command::SortBy => {
                if let Some(sort) = SortBy::ALL.get(to_index(argument)) {
                    self.change_list(|list| list.sort_by(*sort));
                }
            }
            Command::WhenDone => {
                if let Some((action, _, _)) = WHEN_DONE.get(to_index(argument)) {
                    app().power.set_when_done(*action);
                }
            }
            Command::Theme => {
                if let Some((theme, _, _)) = THEMES.get(to_index(argument)) {
                    choose_theme(*theme);
                }
            }
            Command::Animations => {
                let choice = if argument == 1 { Animations::Full } else { Animations::Windows };
                self.change_settings(move |settings| settings.app.animations = choice);
            }
            Command::ShowSchedule => self.go_to(Page::Schedule),
            Command::ShowSettings => self.go_to(Page::Settings),
            Command::CheckForUpdates => {
                self.show_about();
                check_for_updates();
            }
            Command::InstallUpdate => {
                self.show_about();
                install_update();
            }
            Command::DismissUpdate => {
                let state = app().updater.state();
                KEPT.with_borrow_mut(|kept| kept.dismissed = state.available.as_ref().map(|update| update.version.clone()));
                self.show_update_banner(&state);
            }
            Command::ShowAbout => self.show_about(),
            Command::Quit => app().quit(),
        }
    }

    /// The selected downloads that `can` be meant.
    fn those(&self, selected: &[DownloadId], can: impl Fn(&DownloadSnapshot) -> bool) -> Vec<DownloadId> {
        let list = self.list.borrow();
        selected.iter().copied().filter(|id| list.get(*id).is_some_and(&can)).collect()
    }

    /// Open a finished file, and show what is going on with every other download.
    fn activate(&self, id: Option<DownloadId>) {
        let Some(id) = id else { return };
        let status = self.list.borrow().get(id).map(|download| download.status);
        match status {
            Some(DownloadStatus::Completed) => actions::open(id),
            Some(DownloadStatus::Downloading) => progress::open(id),
            Some(_) => self.open_details(Some(id)),
            None => {}
        }
    }

    fn each_finished(&self, selected: &[DownloadId], open: impl Fn(DownloadId)) {
        let finished = self.those(selected, |download| download.status == DownloadStatus::Completed);
        finished.into_iter().take(1).for_each(open);
    }

    /// Go on with downloads. What failed in a way that only a new start helps begins again.
    fn resume(&self, selected: &[DownloadId]) {
        let (over, on): (Vec<_>, Vec<_>) =
            self.those(selected, status::can_start).into_iter().partition(|id| self.list.borrow().get(*id).is_some_and(needs_restart));
        actions::start(&on);
        if !over.is_empty() {
            actions::restart(over);
        }
    }

    /// Go on with what stands still. If nothing does, pause.
    fn toggle(&self, selected: &[DownloadId]) {
        if self.those(selected, status::can_start).is_empty() {
            actions::pause(&self.those(selected, status::can_pause));
        } else {
            self.resume(selected);
        }
    }

    /// Copy something about each download, one in a line. The words say so, for one and for several.
    fn copy(&self, selected: &[DownloadId], (one, many): (&str, &str), what: impl Fn(&DownloadSnapshot) -> String) {
        let list = self.list.borrow();
        let lines: Vec<String> = selected.iter().filter_map(|id| list.get(*id)).map(what).collect();
        if !lines.is_empty() {
            app().clipboard.copy(&lines.join("\r\n"));
            self.toast(Glyph::Copy, if lines.len() == 1 { one } else { many });
        }
    }

    /// The first download in each folder, as far as so many folders should open.
    fn one_of_each_folder(&self, selected: &[DownloadId]) -> Vec<DownloadId> {
        let list = self.list.borrow();
        let mut seen = HashSet::new();
        let first = selected.iter().copied().filter(|id| list.get(*id).is_some_and(|download| seen.insert(download.folder.clone())));
        first.take(MAX_FOLDERS).collect()
    }

    /// Change something about every unfinished download.
    fn change_each(&self, selected: &[DownloadId], change: impl Fn(DownloadId) -> abdm_core::Result<()>) {
        let unfinished = self.those(selected, |download| download.status != DownloadStatus::Completed);
        if let Some(e) = unfinished.iter().filter_map(|id| change(*id).err()).last() {
            self.complain(&e.to_string());
        } else if !unfinished.is_empty() {
            self.toast(Glyph::Check, &format!("{} changed", text::count(unfinished.len(), "download")));
        }
    }

    /// Move downloads with their files: `choice` is 0 to ask for the folder, or the number of a category.
    fn move_to_folder(self: &Rc<Self>, selected: Vec<DownloadId>, choice: i32) {
        let Some(&first) = selected.first() else { return };
        let main = Rc::clone(self);
        spawn(async move {
            let settings = app().manager.settings();
            let folder = if let Some(index) = to_index(choice).checked_sub(1) {
                settings.categories.get(index).map(|category| settings.folder_of(category))
            } else {
                let start = main.list.borrow().get(first).map_or(settings.default_folder, |download| download.folder.clone());
                window::choose_folder(main.window.window(), &start).await
            };
            let Some(folder) = folder else { return };
            // What runs stays where it is.
            let (still, running): (Vec<_>, Vec<_>) = selected
                .into_iter()
                .partition(|id| main.list.borrow().get(*id).is_some_and(|download| download.status != DownloadStatus::Downloading));
            if !still.is_empty() {
                main.toast(Glyph::Folder, &format!("Moving {}…", text::count(still.len(), "download")));
            }
            let (mut moved, mut problems) = (0, Vec::new());
            for id in still {
                let (manager, to) = (Arc::clone(&app().manager), folder.clone());
                match background(async move { manager.move_to_folder(id, &to).await }).await {
                    Ok(()) => moved += 1,
                    Err(e) => problems.push(e),
                }
            }
            if !running.is_empty() {
                problems.push(match running.len() {
                    1 => "1 download still runs and stays where it is. Pause it first.".into(),
                    many => format!("{many} downloads still run and stay where they are. Pause them first."),
                });
            }
            if moved > 0 {
                let name = folder.file_name().map_or_else(|| folder.display().to_string(), |name| name.to_string_lossy().into_owned());
                main.toast(Glyph::Folder, &format!("{} moved to \"{name}\"", text::count(moved, "download")));
            }
            if !problems.is_empty() {
                problems.dedup();
                let more = problems.len().saturating_sub(4);
                problems.truncate(4);
                if more > 0 {
                    problems.push(format!("…and {more} more."));
                }
                message::show("Not everything was moved", problems.join("\n"));
            }
        });
    }

    fn run_queue(&self, start: bool) {
        let Some((id, name)) = self.list.borrow().current_queue().map(|queue| (queue.id, queue.name.clone())) else { return };
        let manager = &app().manager;
        match if start { manager.start_queue(id) } else { manager.stop_queue(id) } {
            Ok(()) if start => self.toast(Glyph::ListPlay, &format!("Queue \"{name}\" started")),
            Ok(()) => self.toast(Glyph::ListStop, &format!("Queue \"{name}\" stopped")),
            Err(e) => self.complain(&e.to_string()),
        }
    }

    fn move_to_queue(&self, selected: &[DownloadId], queue: i32) {
        let Some((id, name)) = self.queue_at(queue) else { return };
        for download in selected {
            if let Err(e) = app().manager.move_to_queue(*download, id) {
                self.complain(&e.to_string());
                return;
            }
        }
        self.toast(Glyph::Layers, &format!("Moved to \"{name}\""));
    }

    pub(super) fn queue_at(&self, index: i32) -> Option<(QueueId, String)> {
        self.list.borrow().queues().get(to_index(index)).map(|queue| (queue.id, queue.name.clone()))
    }
}

pub(super) fn check_for_updates() {
    tauri::async_runtime::spawn(app().updater.check());
}

pub(super) fn install_update() {
    tauri::async_runtime::spawn(app().updater.install());
}

fn download_again(selected: &[DownloadId]) {
    for item in selected.iter().take(MAX_AGAIN).filter_map(|id| app().manager.item(*id)) {
        add::open(Some(Incoming::again(item)));
    }
}

/// What the menu offers as the speed limit of a download, in bytes per second. 0 is no limit.
pub(super) const LIMITS: [u64; 8] = [0, 128 << 10, 256 << 10, 512 << 10, 1 << 20, 2 << 20, 5 << 20, 10 << 20];

/// And as its number of connections.
pub(super) const CONNECTIONS: [u32; 6] = [1, 2, 4, 8, 16, 32];

/// What the PC can do when all downloads are finished.
pub(super) const WHEN_DONE: [(PowerAction, &str, Glyph); 4] = [
    (PowerAction::Nothing, "Do nothing", Glyph::Monitor),
    (PowerAction::Sleep, "Sleep", Glyph::Moon),
    (PowerAction::Hibernate, "Hibernate", Glyph::Clock),
    (PowerAction::ShutDown, "Shut down", Glyph::Power),
];

pub(super) const THEMES: [(Theme, &str, Glyph); 6] = [
    (Theme::System, "Same as Windows", Glyph::Monitor),
    (Theme::Light, "Light", Glyph::Sun),
    (Theme::Dark, "Dark", Glyph::Moon),
    (Theme::Blood, "Blood", Glyph::Sparkle),
    (Theme::Classic, "Classic", Glyph::Layers),
    (Theme::Oled, "OLED", Glyph::Moon),
];
