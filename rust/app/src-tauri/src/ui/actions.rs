//! What several windows can do with downloads.

use super::failures::needs_restart;
use super::generated::Glyph;
use super::message::{self, Question};
use super::{background, blocking, progress, spawn, status, text};
use crate::app::app;
use crate::files::{self, OpenError};
use abdm_core::{DownloadId, DownloadSnapshot, DownloadStatus};

/// Only so many progress windows open when many downloads are started at once.
const PROGRESS_WINDOWS: usize = 4;

/// Start downloads, or go on with them. Each gets its progress window, if the user wants that.
pub(super) fn start(ids: &[DownloadId]) {
    let manager = &app().manager;
    let show_progress = manager.settings().app.progress_window;
    let mut failed = None;
    let mut opened = 0;
    for &id in ids {
        match manager.start(id) {
            Ok(()) if show_progress && opened < PROGRESS_WINDOWS => {
                progress::open(id);
                opened += 1;
            }
            Ok(()) => {}
            Err(e) => failed = Some(e),
        }
    }
    if let Some(e) = failed {
        message::show("The download did not start", e.to_string());
    }
}

pub(super) fn pause(ids: &[DownloadId]) {
    for &id in ids {
        if let Err(e) = app().manager.pause(id) {
            tracing::warn!("download {id} was not paused: {e}");
        }
    }
}

/// Start downloads again from the beginning. Asks first if something would be lost by that.
pub(super) fn restart(ids: Vec<DownloadId>) {
    spawn(async move {
        let downloads: Vec<DownloadSnapshot> = ids.into_iter().filter_map(|id| app().manager.get(id)).filter(status::can_restart).collect();
        let lost: u64 = downloads.iter().filter(|download| !needs_restart(download)).map(|download| download.downloaded).sum();
        if lost > 0 {
            let question = Question {
                glyph: Glyph::Refresh,
                title: "Start over?".into(),
                text: format!("The {} downloaded so far are deleted, and the download starts again from the beginning.", text::size(lost)),
                yes: "Start over".into(),
                no: "Cancel".into(),
                danger: true,
                ..Question::default()
            };
            if message::ask(question).await.is_none() {
                return;
            }
        }
        let mut ready = Vec::new();
        for id in downloads.iter().map(|download| download.id) {
            match background(app().manager.restart(id)).await {
                Ok(()) => ready.push(id),
                Err(e) => message::show("The download could not start over", e),
            }
        }
        start(&ready);
    });
}

/// Ask, and take downloads off the list.
pub(super) fn delete(ids: Vec<DownloadId>) {
    if ids.is_empty() {
        return;
    }
    spawn(async move {
        let downloads: Vec<DownloadSnapshot> = ids.iter().filter_map(|id| app().manager.get(*id)).collect();
        let Some(agreed) = message::ask(delete_question(&downloads)).await else { return };
        for id in ids {
            if let Err(e) = background(app().manager.remove(id, agreed.option)).await {
                message::show("The download could not be deleted", e);
            }
        }
    });
}

fn delete_question(downloads: &[DownloadSnapshot]) -> Question {
    let finished = downloads.iter().filter(|download| download.status == DownloadStatus::Completed).count();
    let title = match downloads {
        [one] => format!("Delete \"{}\"?", text::middle(&one.name, 60)),
        many => format!("Delete {}?", text::count(many.len(), "download")),
    };
    let text = match (finished, downloads.len()) {
        (0, _) => "What was downloaded so far is deleted too.",
        (1, 1) => "The file stays on the disk unless you tick the box.",
        (finished, all) if finished == all => "The files stay on the disk unless you tick the box.",
        _ => "Unfinished downloads are deleted with what there is of them. Finished files stay on the disk unless you tick the box.",
    };
    let option = match finished {
        0 => String::new(),
        1 => "Also delete the file from the disk".into(),
        many => format!("Also delete the {many} files from the disk"),
    };
    let (yes, no) = ("Delete".into(), "Cancel".into());
    Question { glyph: Glyph::Trash, title, text: text.into(), yes, no, danger: true, option }
}

/// Do something with the file of a download on another thread, because Windows can take its time
/// for that. Says so if it does not work.
pub(super) fn with_file(id: DownloadId, what: fn(DownloadId) -> Result<(), OpenError>) {
    spawn(async move {
        if let Err(e) = blocking(move || what(id)).await {
            message::show("That did not work", e);
        }
    });
}

/// Open a finished file.
pub(super) fn open(id: DownloadId) {
    with_file(id, files::open_or_show);
}

pub(super) fn show_in_folder(id: DownloadId) {
    with_file(id, files::show_in_folder);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    #[test]
    fn deleting_only_offers_what_there_is_to_delete() {
        let finished = DownloadSnapshot { status: DownloadStatus::Completed, ..download() };
        let unfinished = delete_question(&[download()]);
        assert_eq!(unfinished.title, "Delete \"setup.exe\"?");
        assert!(unfinished.option.is_empty());
        assert_eq!(delete_question(std::slice::from_ref(&finished)).option, "Also delete the file from the disk");
        let both = delete_question(&[download(), finished]);
        assert_eq!(both.title, "Delete 2 downloads?");
        assert!(!both.option.is_empty() && both.text.contains("Unfinished"));
    }
}
