//! The entries of the main window's menus.

use super::super::{renew, status};
use super::commands::{THEMES, WHEN_DONE};
use super::{Command, Glyph, Main, MenuEntry, MenuKind, SortBy, to_i32, to_index};
use crate::app::app;
use abdm_core::{DownloadSnapshot, DownloadStatus};

fn entry(glyph: Glyph, title: &str, command: Command) -> MenuEntry {
    MenuEntry { glyph, title: title.into(), command, ..MenuEntry::default() }
}

/// An entry with another menu behind it.
fn more(glyph: Glyph, title: &str, opens: MenuKind) -> MenuEntry {
    MenuEntry { opens, ..entry(glyph, title, Command::None) }
}

/// One of several choices. `argument` says which one it is.
fn choice(glyph: Glyph, title: &str, command: Command, argument: usize, checked: bool) -> MenuEntry {
    MenuEntry { argument: to_i32(argument), checked, ..entry(glyph, title, command) }
}

/// The first entry of a new group.
fn apart(entry: MenuEntry) -> MenuEntry {
    MenuEntry { apart: true, ..entry }
}

fn enabled(entry: MenuEntry, enabled: bool) -> MenuEntry {
    MenuEntry { disabled: !enabled, ..entry }
}

fn key(entry: MenuEntry, shortcut: &str) -> MenuEntry {
    MenuEntry { shortcut: shortcut.into(), ..entry }
}

impl Main {
    /// The title and the entries of a menu.
    pub(super) fn menu(&self, kind: MenuKind) -> (&'static str, Vec<MenuEntry>) {
        let list = self.list.borrow();
        match kind {
            MenuKind::None => ("", Vec::new()),
            MenuKind::Help => (
                "",
                vec![
                    entry(Glyph::Sparkle, "Check for updates", Command::CheckForUpdates),
                    entry(Glyph::Info, "About Vaitex", Command::ShowAbout),
                ],
            ),
            MenuKind::Download => {
                let selected: Vec<&DownloadSnapshot> = list.selected().into_iter().filter_map(|id| list.get(id)).collect();
                ("", download_menu(&selected, list.queues().len() > 1))
            }
            MenuKind::More => {
                let has_finished = list.all().any(|download| download.status == DownloadStatus::Completed);
                let is_running = list.all().any(status::can_pause);
                ("", more_menu(is_running, has_finished))
            }
            MenuKind::Sort => {
                let choices = SortBy::ALL.iter().enumerate();
                let glyph = if list.view.ascending { Glyph::ChevronUp } else { Glyph::ChevronDown };
                let entry = |(index, sort): (usize, &SortBy)| {
                    let is_current = *sort == list.view.sort;
                    choice(if is_current { glyph } else { Glyph::None }, sort.name(), Command::SortBy, index, is_current)
                };
                ("Sort by", choices.map(entry).collect())
            }
            MenuKind::MoveToQueue => {
                let queue_of = list.selected().first().and_then(|id| list.get(*id)).map(|download| download.queue_id);
                let queues = list.queues().iter().enumerate();
                let entry = |(index, queue): (usize, &abdm_core::Queue)| {
                    choice(Glyph::Layers, &queue.name, Command::MoveToQueue, index, queue_of == Some(queue.id))
                };
                ("Move to queue", queues.map(entry).collect())
            }
            MenuKind::WhenDone => {
                let current = app().power.when_done();
                let choices = WHEN_DONE.iter().enumerate();
                let entry = |(index, (action, title, glyph)): (usize, &(_, &str, Glyph))| {
                    choice(*glyph, title, Command::WhenDone, index, *action == current)
                };
                ("When all downloads finish", choices.map(entry).collect())
            }
            MenuKind::Theme => {
                let current = app().manager.settings().app.theme;
                let choices = THEMES.iter().enumerate();
                let entry = |(index, (theme, title, glyph)): (usize, &(_, &str, Glyph))| {
                    choice(*glyph, title, Command::Theme, index, *theme == current)
                };
                ("Theme", choices.map(entry).collect())
            }
        }
    }
}

/// What can be done with the selected downloads. What makes no sense for them is left out.
fn download_menu(selected: &[&DownloadSnapshot], has_queues: bool) -> Vec<MenuEntry> {
    let any = |can: fn(&DownloadSnapshot) -> bool| selected.iter().any(|download| can(download));
    let is_one = selected.len() == 1;
    let mut entries = Vec::new();
    if any(|download| download.status == DownloadStatus::Completed) {
        entries.push(enabled(key(entry(Glyph::Open, "Open", Command::Open), "Enter"), is_one));
        entries.push(enabled(entry(Glyph::Program, "Open with…", Command::OpenWith), is_one));
    }
    entries.push(enabled(entry(Glyph::Folder, "Show in folder", Command::ShowInFolder), is_one));
    if is_one && any(status::is_extracted) {
        entries.push(entry(Glyph::BoxOpen, "Show extracted files", Command::ShowExtracted));
    }
    entries.push(key(entry(Glyph::Link, if is_one { "Copy address" } else { "Copy addresses" }, Command::CopyLink), "Ctrl+C"));

    let mut running = Vec::new();
    if any(status::can_start) {
        let title = if any(|download| download.downloaded > 0) { "Resume" } else { "Start" };
        running.push(key(entry(Glyph::Play, title, Command::Resume), "Space"));
    }
    if any(status::can_pause) {
        running.push(entry(Glyph::Pause, "Pause", Command::Pause));
    }
    if any(status::can_restart) {
        running.push(entry(Glyph::Refresh, "Start over", Command::Restart));
    }
    if is_one && any(renew::is_possible) {
        running.push(entry(Glyph::Link, "Get a new address…", Command::Renew));
    }
    running.push(entry(Glyph::Download, "Download again…", Command::DownloadAgain));
    if has_queues && any(|download| download.status != DownloadStatus::Completed) {
        running.push(more(Glyph::Layers, "Move to queue", MenuKind::MoveToQueue));
    }
    entries.extend(running.into_iter().enumerate().map(|(index, entry)| if index == 0 { apart(entry) } else { entry }));

    entries.push(apart(enabled(key(entry(Glyph::Info, "Details", Command::Details), "Alt+Enter"), is_one)));
    let delete = key(entry(Glyph::Trash, "Delete…", Command::Delete), "Del");
    entries.push(apart(MenuEntry { danger: true, ..delete }));
    entries
}

fn more_menu(is_running: bool, has_finished: bool) -> Vec<MenuEntry> {
    vec![
        key(entry(Glyph::Plus, "Add download…", Command::Add), "Ctrl+N"),
        entry(Glyph::Clipboard, "Add links from the clipboard…", Command::AddFromClipboard),
        apart(enabled(entry(Glyph::Pause, "Pause all downloads", Command::PauseAll), is_running)),
        enabled(entry(Glyph::TrashDone, "Delete finished downloads…", Command::DeleteFinished), has_finished),
        more(Glyph::Power, "When all downloads finish", MenuKind::WhenDone),
        apart(more(Glyph::Moon, "Theme", MenuKind::Theme)),
        entry(Glyph::Sparkle, "Check for updates", Command::CheckForUpdates),
        entry(Glyph::Info, "About", Command::ShowAbout),
        apart(entry(Glyph::Close, "Exit", Command::Quit)),
    ]
}

/// The next entry of a menu that can be chosen, `by` steps from `from`, around the ends.
pub(super) fn next_entry(entries: &[MenuEntry], from: i32, by: i32) -> i32 {
    let count = to_i32(entries.len());
    let steps = (1..=count).map(|step| if from < 0 && by < 0 { -step } else { from + by * step });
    let usable = |index: &i32| entries.get(to_index(*index)).is_some_and(|entry| !entry.disabled);
    steps.map(|index| index.rem_euclid(count.max(1))).find(usable).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    fn titles(selected: &[&DownloadSnapshot]) -> Vec<String> {
        let usable = |entry: &MenuEntry| !entry.disabled;
        download_menu(selected, true).into_iter().filter(usable).map(|entry| entry.title.into()).collect()
    }

    #[test]
    fn a_menu_only_offers_what_makes_sense() {
        let new = download();
        let finished = DownloadSnapshot { status: DownloadStatus::Completed, ..download() };
        let running = DownloadSnapshot { status: DownloadStatus::Downloading, downloaded: 5, ..download() };
        let common = ["Copy address", "Details", "Delete…"];
        for (download, offered, missing) in [
            (&new, vec!["Start", "Get a new address…", "Move to queue"], vec!["Open", "Pause", "Start over"]),
            (
                &finished,
                vec!["Open", "Open with…", "Download again…"],
                vec!["Start", "Pause", "Start over", "Get a new address…", "Move to queue"],
            ),
            (&running, vec!["Pause", "Start over"], vec!["Open", "Resume", "Start"]),
        ] {
            let titles = titles(&[download]);
            assert!(offered.iter().chain(&common).all(|title| titles.iter().any(|shown| shown == title)), "{titles:?}");
            assert!(!missing.iter().any(|title| titles.iter().any(|shown| shown == title)), "{titles:?}");
        }
        let both = titles(&[&finished, &running]);
        assert!(both.contains(&"Copy addresses".into()) && !both.contains(&"Details".into()) && !both.contains(&"Open".into()));
    }

    #[test]
    fn groups_begin_where_the_kind_of_entry_changes() {
        let entries = download_menu(&[&download()], false);
        let first: Vec<&str> = entries.iter().filter(|entry| entry.apart).map(|entry| entry.title.as_str()).collect();
        assert_eq!(first, ["Start", "Details", "Delete…"]);
    }

    #[test]
    fn arrow_keys_skip_what_cannot_be_chosen() {
        let entry = |disabled| MenuEntry { disabled, ..MenuEntry::default() };
        let entries = [entry(true), entry(false), entry(true), entry(false)];
        assert_eq!([(-1, 1), (1, 1), (3, 1), (-1, -1), (1, -1)].map(|(from, by)| next_entry(&entries, from, by)), [1, 3, 1, 3, 3]);
        assert_eq!((next_entry(&[entry(true)], -1, 1), next_entry(&[], -1, 1)), (-1, -1));
    }
}
