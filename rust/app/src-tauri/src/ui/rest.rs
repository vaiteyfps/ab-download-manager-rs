//! While the app only waits in the notification area, it gives its memory back to Windows.

use super::window;
use crate::app::app;
use abdm_core::sys;
use slint::{Timer, TimerMode};
use std::time::Duration;

/// Something else may still happen this long after the last thing that did.
const SETTLING: Duration = Duration::from_secs(5);
/// Now and then something small happens in the background. This is so seldom that it costs nothing.
const AGAIN_EVERY: Duration = Duration::from_secs(20);

thread_local! {
    static SOON: Timer = Timer::default();
    static AGAIN: Timer = Timer::default();
}

/// Something has happened. If the app has nothing to do after that, it rests.
///
/// Whether a window is open is only asked then: one that closes is still there for a moment.
pub(super) fn soon() {
    AGAIN.with(Timer::stop);
    SOON.with(|timer| {
        timer.start(TimerMode::SingleShot, SETTLING, || {
            if rest(true) {
                AGAIN.with(|timer| {
                    timer.start(TimerMode::Repeated, AGAIN_EVERY, || {
                        rest(false);
                    });
                });
            }
        });
    });
}

/// Give the memory back, unless a window or a download needs it.
fn rest(heaps: bool) -> bool {
    let can_rest = !window::is_any_open() && app().manager.is_idle();
    if can_rest {
        sys::give_back_memory(heaps);
    }
    can_rest
}
