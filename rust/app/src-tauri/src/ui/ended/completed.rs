//! "Download Completed": opening the file, showing it in its folder, or dragging it to another
//! program.

use super::close;
use crate::files::{self, OpenError};
use crate::ui::generated::{CompletedWindow, Tone};
use crate::ui::window::{self, Entrance, Place};
use crate::ui::{blocking, drag, file_kind, later, message, spawn, text};
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{DownloadId, DownloadSnapshot};
use slint::{CloseRequestResponse, ComponentHandle, Weak};
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

const CANNOT_OPEN: &str = "Cannot open the file";
const CANNOT_SHOW: &str = "Cannot open the folder";

pub(super) fn show(download: &DownloadSnapshot, place: Place) -> Option<CompletedWindow> {
    let window = window::create::<CompletedWindow>(Entrance::Quiet)?;
    window.set_caption(format!("100%-{}", download.name).into());
    window.set_kind(file_kind::of_download(download));
    window.set_name(download.name.as_str().into());
    window.set_size(text::size(download.content_length.unwrap_or(download.downloaded)).into());
    let note = Note::about(download);
    window.set_note(note.text.into());
    window.set_note_tone(note.tone);
    window.set_note_opens(note.opens);
    wire(&window, download.id);
    window::show(&window, place, 450.0, 160.0);
    Some(window)
}

fn wire(window: &CompletedWindow, id: DownloadId) {
    let is_busy = Rc::new(Cell::new(false));
    // Do something with the file, once. If that works, the window has done its job.
    let act = move |what: fn(DownloadId) -> Result<(), OpenError>, problem: &'static str| {
        if is_busy.replace(true) {
            return;
        }
        let is_busy = Rc::clone(&is_busy);
        spawn(async move {
            if attempt(id, what, problem).await {
                close(id);
            } else {
                is_busy.set(false);
            }
        });
    };
    window.on_open({
        let act = act.clone();
        move || act(files::open_or_show, CANNOT_OPEN)
    });
    window.on_open_folder({
        let act = act.clone();
        move || act(files::show_in_folder, CANNOT_SHOW)
    });
    window.on_open_extracted(move || act(files::show_extracted, CANNOT_SHOW));
    window.on_open_with(move || {
        spawn(async move {
            attempt(id, files::open_with, CANNOT_OPEN).await;
        });
    });
    window.on_drag_out({
        let window = window.as_weak();
        move || drag_out(id, window.clone())
    });
    window.on_dismiss(move || close(id));
    window.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::KeepWindowShown
    });
}

/// Do something with the file on another thread, because Windows can take its time for that.
/// Returns whether it worked. If not, the user is told.
async fn attempt(id: DownloadId, what: fn(DownloadId) -> Result<(), OpenError>, problem: &'static str) -> bool {
    let result = blocking(move || what(id)).await;
    result.map_err(|e| message::show(problem, e)).is_ok()
}

fn drag_out(id: DownloadId, window: Weak<CompletedWindow>) {
    match files::finished(id) {
        // This lasts until the user drops the file, so the callback has to be over first.
        Ok(file) => later(move || {
            let Some(window) = window.upgrade() else { return };
            drag::out(window.window(), &file);
            if !file.exists() {
                // It was moved: there is nothing left to do here.
                close(id);
            }
        }),
        Err(e) => message::show("Cannot drag the file", e.to_string()),
    }
}

/// The line under the name: what came of extracting the file, or else of the virus scan.
#[derive(Debug, Default, PartialEq)]
struct Note {
    text: String,
    tone: Tone,
    /// Pressing it shows the extracted files.
    opens: bool,
}

impl Note {
    fn about(download: &DownloadSnapshot) -> Self {
        match (&download.extracted, &download.scan) {
            (Some(ExtractResult::Extracted(place)), _) => {
                let text = format!("Extracted to \"{}\" (click to show)", place.file_name().map_or(place.as_path(), Path::new).display());
                Self { text, tone: Tone::Good, opens: true }
            }
            (Some(ExtractResult::Failed(why)), _) => Self { text: format!("Not extracted: {why}"), tone: Tone::Bad, opens: false },
            (None, Some(ScanResult::Clean)) => Self { text: "Virus scan: no threats found".into(), ..Self::default() },
            _ => Self::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    #[test]
    fn the_note_tells_the_last_step() {
        let about = |scan, extracted| Note::about(&DownloadSnapshot { scan, extracted, ..download() });
        assert_eq!(about(None, None), Note::default());
        assert_eq!(about(Some(ScanResult::NotScanned("no scanner".into())), None), Note::default());
        assert_eq!(about(Some(ScanResult::Clean), None).text, "Virus scan: no threats found");

        let extracted = about(Some(ScanResult::Clean), Some(ExtractResult::Extracted(r"C:\Downloads\photos".into())));
        assert_eq!(
            (extracted.text.as_str(), extracted.tone, extracted.opens),
            ("Extracted to \"photos\" (click to show)", Tone::Good, true)
        );
        let failed = about(None, Some(ExtractResult::Failed("it is damaged".into())));
        assert_eq!((failed.text.as_str(), failed.tone, failed.opens), ("Not extracted: it is damaged", Tone::Bad, false));
    }
}
