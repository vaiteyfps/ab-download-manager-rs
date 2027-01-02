//! The countdown to what the PC does when all downloads are finished.

use super::generated::PowerWindow;
use super::window::{self, Entrance, Place};
use crate::app::app;
use crate::power::PowerAction;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::time::Duration;

thread_local! {
    static OPEN: RefCell<Option<(PowerWindow, Timer)>> = const { RefCell::new(None) };
}

pub(super) fn show(action: PowerAction, time: Duration) {
    hide();
    let Some(window) = window::create::<PowerWindow>(Entrance::InFront) else { return };
    let seconds = i32::try_from(time.as_secs()).unwrap_or(i32::MAX);
    window.set_heading(action.announcement().into());
    window.set_total(seconds);
    window.set_seconds(seconds);
    window.on_cancel(|| app().power.cancel());
    window.window().on_close_requested(|| {
        app().power.cancel();
        CloseRequestResponse::KeepWindowShown
    });
    let ticking = Timer::default();
    let ticked = window.as_weak();
    ticking.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(window) = ticked.upgrade() {
            window.set_seconds((window.get_seconds() - 1).max(0));
        }
    });
    window::show(&window, Place::Centre { after: 0 }, 420.0, 192.0);
    OPEN.set(Some((window, ticking)));
}

pub(super) fn hide() {
    if let Some((window, ticking)) = OPEN.take() {
        ticking.stop();
        window::close(window);
    }
}
