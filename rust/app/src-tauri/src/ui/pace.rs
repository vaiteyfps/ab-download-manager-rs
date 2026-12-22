//! How often a window is drawn.
//!
//! Slint draws as often as the screen can show something new, on a fast one up to 240 times a
//! second. That makes everything the user does look smooth. But for what only moves by itself, as
//! a progress bar does, most of it is wasted. So a window is drawn less often while nobody uses it.

use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::window::Window as NativeWindow;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::Cell;
use std::time::{Duration, Instant};

/// A window is in use for this long after the last thing the user did with it. That is enough for
/// every animation to end.
const IN_USE: Duration = Duration::from_millis(1200);
/// The time from one picture to the next while it is not.
const CALM: Duration = Duration::from_millis(28);

#[derive(Default)]
struct Pace {
    drawn: Cell<Option<Instant>>,
    used: Cell<Option<Instant>>,
    /// Brings back a picture that came too early.
    later: Timer,
}

/// Hear about everything that happens to the native window, and keep its pace.
pub(super) fn listen(window: &(impl ComponentHandle + 'static), heard: impl Fn(&WindowEvent) + 'static) {
    let pace = Pace::default();
    let component = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        heard(event);
        if !matches!(event, WindowEvent::RedrawRequested) {
            if is_use(event) {
                pace.used.set(Some(Instant::now()));
            }
            return EventResult::Propagate;
        }
        let now = Instant::now();
        let Some(wait) = pace.wait(now) else {
            pace.drawn.set(Some(now));
            return EventResult::Propagate;
        };
        if !pace.later.running() {
            let component = component.clone();
            pace.later.start(TimerMode::SingleShot, wait, move || {
                if let Some(component) = component.upgrade() {
                    component.window().with_winit_window(NativeWindow::request_redraw);
                }
            });
        }
        EventResult::PreventDefault
    });
}

impl Pace {
    /// How long the next picture still has to wait, if it has to.
    fn wait(&self, now: Instant) -> Option<Duration> {
        if self.used.get().is_some_and(|used| now.duration_since(used) < IN_USE) {
            return None;
        }
        let since = now.duration_since(self.drawn.get()?);
        CALM.checked_sub(since).filter(|wait| !wait.is_zero())
    }
}

/// Whether an event means that the user does something with the window.
fn is_use(event: &WindowEvent) -> bool {
    !matches!(event, WindowEvent::RedrawRequested | WindowEvent::Occluded(_) | WindowEvent::AxisMotion { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_nobody_uses_is_drawn_less_often() {
        let pace = Pace::default();
        let start = Instant::now();
        let after = |millis| start + Duration::from_millis(millis);
        assert_eq!(pace.wait(start), None, "the first picture");
        pace.drawn.set(Some(start));
        assert_eq!(pace.wait(after(8)), Some(Duration::from_millis(20)));
        assert_eq!(pace.wait(after(28)), None);
        pace.used.set(Some(start));
        assert_eq!(pace.wait(after(4)), None, "the user is there");
        pace.drawn.set(Some(after(1300)));
        assert_eq!(pace.wait(after(1301)), Some(Duration::from_millis(27)), "the user is gone");
    }
}
