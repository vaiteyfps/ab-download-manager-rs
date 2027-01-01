//! What the buttons, keys and menu entries of the main window do.

use super::super::failures::needs_restart;
use super::super::{actions, add, progress, renew, status};
use super::settings::choose_theme;
use super::{Command, Glyph, KEPT, Main, Page, SortBy, to_index};
use crate::app::app;
use crate::files;
use crate::incoming::Incoming;
use crate::power::PowerAction;
use abdm_core::{DownloadId, DownloadSnapshot, DownloadStatus, QueueId, Theme};
use std::rc::Rc;

/// Only so many windows open when many downloads are to be downloaded again.
const MAX_AGAIN: usize = 6;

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
            Command::ShowInFolder => selected.first().copied().into_iter().for_each(actions::show_in_folder),
            Command::ShowExtracted => selected.first().into_iter().for_each(|id| actions::with_file(*id, files::show_extracted)),
            Command::CopyLink => self.copy_links(&selected),
            Command::Details => self.open_details(selected.first().copied()),
            Command::Resume => self.resume(&selected),
            Command::Pause => actions::pause(&self.those(&selected, status::can_pause)),
            Command::Toggle => self.toggle(&selected),
            Command::Restart => actions::restart(selected),
            Command::Renew => selected.first().copied().into_iter().for_each(renew::ask),
            Command::DownloadAgain => download_again(&selected),
            Command::MoveToQueue => self.move_to_queue(&selected, argument),
            Command::Delete => actions::delete(selected),
            Command::DeleteFinished => {
                let list = self.list.borrow();
                let finished = list.all().filter(|download| download.status == DownloadStatus::Completed);
                actions::delete(finished.map(|download| download.id).collect());
            }
            Command::SelectAll => self.change_list(super::List::select_all),
            Command::SelectNone => self.change_list(super::List::select_none),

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

    fn copy_links(&self, selected: &[DownloadId]) {
        let list = self.list.borrow();
        let links: Vec<&str> = selected.iter().filter_map(|id| Some(list.get(*id)?.link.as_str())).collect();
        if !links.is_empty() {
            app().clipboard.copy(&links.join("\r\n"));
            self.toast(Glyph::Copy, if links.len() == 1 { "Address copied" } else { "Addresses copied" });
        }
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
