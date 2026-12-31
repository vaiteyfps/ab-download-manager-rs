//! "Download Error": why a download failed, and what to do about it.

use super::close;
use crate::app::app;
use crate::ui::failures::{self, Explanation, WayOut};
use crate::ui::generated::FailedWindow;
use crate::ui::window::{self, Entrance, Place};
use crate::ui::{actions, renew, text};
use abdm_core::DownloadSnapshot;
use slint::{CloseRequestResponse, ComponentHandle};

/// So many characters of the link fit into the window.
const LINK_LENGTH: usize = 54;

pub(super) fn show(download: &DownloadSnapshot, place: Place, entrance: Entrance) -> Option<FailedWindow> {
    let window = window::create::<FailedWindow>(entrance)?;
    let DownloadSnapshot { id, name, link, .. } = download;
    let id = *id;
    let Explanation { title, what_happened, what_to_do, way_out } = failures::explain(download);
    window.set_heading(title.into());
    window.set_link(text::middle(link, LINK_LENGTH).into());
    window.set_what_happened(format!("{name}\n\n{what_happened}").into());
    window.set_what_to_do(what_to_do.into());
    window.set_way_out(name_of(way_out).into());

    let report = format!("{title}\n{name}\n{link}\n\n{what_happened}\n\nSuggestion: {what_to_do}");
    window.on_copy(move || app().clipboard.copy(&report));
    window.on_act(move || {
        close(id);
        match way_out {
            WayOut::None => {}
            WayOut::Retry => actions::start(&[id]),
            WayOut::Restart => actions::restart(vec![id]),
            WayOut::Renew => renew::ask(id),
        }
    });
    window.on_dismiss(move || close(id));
    window.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::KeepWindowShown
    });
    window::show(&window, place, 400.0, 300.0);
    Some(window)
}

/// What the button is called that leads out of a failure.
fn name_of(way_out: WayOut) -> &'static str {
    match way_out {
        WayOut::None => "",
        WayOut::Retry => "Try Again",
        WayOut::Restart => "Restart Download",
        WayOut::Renew => "Get New Address",
    }
}
