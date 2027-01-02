//! The offer to download a link that was copied, in the corner of the screen.

use super::generated::{ClipWindow, FileKind};
use super::window::{self, Entrance, Place};
use super::{add, file_kind, spawn};
use crate::clipboard::{Offer, Offered};
use crate::prefs;
use slint::winit_030::winit::event::WindowEvent;
use slint::{Timer, TimerMode};
use std::cell::RefCell;
use std::time::Duration;

/// It goes away by itself after this time.
const LASTS: Duration = Duration::from_secs(12);

struct Open {
    window: ClipWindow,
    link: String,
    closing: Timer,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// Offer a link, instead of the one that is offered already.
pub(super) fn show(offer: Offer) {
    let (heading, kind) = match offer.what {
        Offered::File { name } => (name.clone(), file_kind::of_name(&name)),
        Offered::Video => ("Download the video of this page?".into(), FileKind::Video),
    };
    OPEN.with_borrow_mut(|open| {
        if open.is_none() {
            *open = create();
        }
        let Some(open) = open else { return };
        open.link = offer.link;
        open.window.set_heading(heading.into());
        open.window.set_kind(kind);
        open.window.set_host(offer.host.into());
        open.window.set_number(open.window.get_number().wrapping_add(1));
        open.closing.start(TimerMode::SingleShot, LASTS, hide);
    });
}

fn create() -> Option<Open> {
    let window = window::create::<ClipWindow>(Entrance::Offer)?;
    window.on_download(|| {
        if let Some(link) = take() {
            add::offered(link);
        }
    });
    window.on_dismiss(hide);
    window.on_never(|| {
        hide();
        spawn(async {
            if let Err(e) = super::background(prefs::change(|settings| settings.app.clipboard_watch = false)).await {
                tracing::warn!("copied links are still offered: {e}");
            }
        });
    });
    window.set_lasts(i64::try_from(LASTS.as_millis()).unwrap_or(i64::MAX));
    // It waits while the mouse is on it.
    window::listen(&window, |event| {
        OPEN.with_borrow(|open| match (event, open) {
            (WindowEvent::CursorEntered { .. }, Some(open)) => open.closing.stop(),
            (WindowEvent::CursorLeft { .. }, Some(open)) => open.closing.start(TimerMode::SingleShot, LASTS, hide),
            _ => {}
        });
    });
    window::show(&window, Place::Corner, 404.0, 128.0);
    Some(Open { window, link: String::new(), closing: Timer::default() })
}

pub(super) fn hide() {
    take();
}

/// Close the window. Returns the link it offered.
fn take() -> Option<String> {
    let open = OPEN.take()?;
    open.closing.stop();
    window::close(open.window);
    Some(open.link)
}
