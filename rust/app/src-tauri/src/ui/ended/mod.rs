//! What the user hears of when a download ends, as in the original app: "Download Completed", or
//! "Download Error" with an explanation. These windows never take the keyboard, unless the user has
//! asked for one.

mod completed;
mod failed;

use super::generated::{CompletedWindow, FailedWindow};
use super::window::Entrance;
use super::{platform, progress, status, window};
use crate::app::app;
use crate::notifications;
use abdm_core::{AppBehavior, DownloadId, DownloadSnapshot, DownloadStatus};
use std::cell::RefCell;
use std::collections::HashMap;

/// So many of these windows can be open. After that there are only notifications.
const MAX_OPEN: usize = 5;

thread_local! {
    static OPEN: RefCell<HashMap<DownloadId, Ending>> = RefCell::default();
}

/// The window about the end of a download.
enum Ending {
    Completed(CompletedWindow),
    Failed(FailedWindow),
}

/// How the user hears of something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum News {
    Nothing,
    Notification,
    Window,
}

/// What else is on the screen.
#[derive(Debug, Clone, Copy)]
struct Screen {
    /// The progress window of the download is open.
    is_watched: bool,
    /// A window may pop up: there are not too many yet, and no game or presentation is on.
    has_room: bool,
}

/// These downloads have just finished or failed.
pub(super) fn tell(ended: &[DownloadSnapshot]) {
    let settings = app().manager.settings().app;
    for download in ended {
        let screen = Screen { is_watched: progress::is_open(download.id), has_room: count() < MAX_OPEN && !platform::is_full_screen() };
        match news_of(download, &settings, screen) {
            News::Window if show(download, Entrance::Quiet) => {}
            News::Window | News::Notification => notify(download),
            News::Nothing => {}
        }
        if download.status == DownloadStatus::Completed {
            progress::close(download.id);
        }
    }
}

/// The user asks why a download has failed.
pub(super) fn explain_failure(id: DownloadId) {
    if let Some(download) = app().manager.get(id).filter(|download| download.status == DownloadStatus::Error) {
        show(&download, Entrance::InFront);
    }
}

/// Close the windows of downloads that are gone, or that run again.
pub(super) fn downloads_changed(changed: &[DownloadSnapshot], removed: &[DownloadId]) {
    let restarted = changed.iter().filter(|download| download.status == DownloadStatus::Downloading).map(|download| download.id);
    for id in removed.iter().copied().chain(restarted) {
        close(id);
    }
}

fn news_of(download: &DownloadSnapshot, settings: &AppBehavior, screen: Screen) -> News {
    // What a queue starts by itself does not pop up, unless the user watches it. A failure is
    // seen in the progress window already.
    let (pops_up, notifies) = match download.status {
        DownloadStatus::Completed => (!download.by_queue || screen.is_watched, settings.notify_on_complete),
        DownloadStatus::Error => (!download.by_queue && !screen.is_watched, settings.notify_on_error),
        _ => return News::Nothing,
    };
    match pops_up && settings.complete_window {
        true if screen.has_room => News::Window,
        // Without the window there would be nothing at all.
        true => News::Notification,
        false if notifies => News::Notification,
        false => News::Nothing,
    }
}

fn notify(download: &DownloadSnapshot) {
    let name = &download.name;
    if download.status == DownloadStatus::Completed {
        notifications::show("Download complete", name);
        return;
    }
    let title = if status::is_threat(download) { "Threat found in download" } else { "Download failed" };
    let why = download.failure.as_ref().map_or_default(|failure| failure.message.as_str());
    notifications::show(title, format!("{name}: {why}"));
}

// ---------------------------------------------------------------- the windows

fn count() -> usize {
    OPEN.with_borrow(HashMap::len)
}

/// Show the window about the end of a download, instead of an older one. Returns whether there
/// is one now.
fn show(download: &DownloadSnapshot, entrance: Entrance) -> bool {
    close(download.id);
    let place = window::Place::Centre { after: count() };
    let ending = if download.status == DownloadStatus::Completed {
        completed::show(download, place).map(Ending::Completed)
    } else {
        failed::show(download, place, entrance).map(Ending::Failed)
    };
    let is_shown = ending.is_some();
    if let Some(ending) = ending {
        OPEN.with_borrow_mut(|open| open.insert(download.id, ending));
    }
    is_shown
}

fn close(id: DownloadId) {
    match OPEN.with_borrow_mut(|open| open.remove(&id)) {
        Some(Ending::Completed(window)) => window::close(window),
        Some(Ending::Failed(window)) => window::close(window),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    const ALONE: Screen = Screen { is_watched: false, has_room: true };
    const WATCHED: Screen = Screen { is_watched: true, ..ALONE };
    const NO_ROOM: Screen = Screen { has_room: false, ..ALONE };

    fn by_user(status: DownloadStatus) -> DownloadSnapshot {
        DownloadSnapshot { status, ..download() }
    }

    fn by_queue(status: DownloadStatus) -> DownloadSnapshot {
        DownloadSnapshot { by_queue: true, ..by_user(status) }
    }

    #[test]
    fn finished_downloads_get_a_window() {
        let settings = AppBehavior::default();
        let silent = AppBehavior { notify_on_complete: false, ..AppBehavior::default() };
        let without_window = AppBehavior { complete_window: false, ..AppBehavior::default() };
        let done = by_user(DownloadStatus::Completed);
        for screen in [ALONE, WATCHED] {
            assert_eq!(news_of(&done, &settings, screen), News::Window);
            assert_eq!(news_of(&done, &without_window, screen), News::Notification);
        }
        // Not over a game, and not dozens of them. The user still hears of it.
        assert_eq!(news_of(&done, &settings, NO_ROOM), News::Notification);
        assert_eq!(news_of(&done, &silent, NO_ROOM), News::Notification);
    }

    #[test]
    fn a_queue_works_in_the_background() {
        let settings = AppBehavior::default();
        let silent = AppBehavior { notify_on_complete: false, notify_on_error: false, ..AppBehavior::default() };
        let done = by_queue(DownloadStatus::Completed);
        assert_eq!(news_of(&done, &settings, ALONE), News::Notification);
        assert_eq!(news_of(&done, &settings, WATCHED), News::Window, "the user watches this one");
        assert_eq!(news_of(&done, &silent, ALONE), News::Nothing);
        assert_eq!(news_of(&by_queue(DownloadStatus::Error), &silent, ALONE), News::Nothing);
    }

    #[test]
    fn failures_get_a_window_unless_they_are_seen_already() {
        let settings = AppBehavior::default();
        let failed = by_user(DownloadStatus::Error);
        assert_eq!(news_of(&failed, &settings, ALONE), News::Window);
        assert_eq!(news_of(&failed, &settings, WATCHED), News::Notification);
        assert_eq!(news_of(&by_user(DownloadStatus::Paused), &settings, ALONE), News::Nothing);
    }
}
