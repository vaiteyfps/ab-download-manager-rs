//! How often a window is drawn.
//!
//! Slint draws as often as the screen can show something new, on a fast one up to 240 times a
//! second. That makes everything the user does look smooth. But for what only moves by itself, as
//! a progress bar does, most of it is wasted. So a window is drawn less often while nobody uses it.

use slint::winit_030::winit::event::WindowEvent;
use slint::{Timer, TimerMode};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// A window is in use for this long after the last thing the user did with it. That is enough for
/// every animation to end.
const IN_USE: Duration = Duration::from_millis(1200);
/// The time from one picture to the next while it is not.
const CALM: Duration = Duration::from_millis(28);

/// The pace of one window.
pub(super) struct Pace {
    drawn: Cell<Option<Instant>>,
    used: Cell<Option<Instant>>,
    /// Asks for a picture again that came too early.
    redraw: Rc<dyn Fn()>,
    later: Timer,
}

impl Pace {
    /// `redraw` asks for a new picture of the window.
    pub(super) fn new(redraw: impl Fn() + 'static) -> Self {
        Self { drawn: Cell::default(), used: Cell::default(), redraw: Rc::new(redraw), later: Timer::default() }
    }

    /// Something happened to the window. Returns whether it goes on, which it does unless it is
    /// a picture that comes too early.
    pub(super) fn lets(&self, event: &WindowEvent) -> bool {
        let now = Instant::now();
        if !matches!(event, WindowEvent::RedrawRequested) {
            if is_use(event) {
                self.used.set(Some(now));
            }
            return true;
        }
        let Some(wait) = self.wait(now) else {
            self.drawn.set(Some(now));
            return true;
        };
        if !self.later.running() {
            let redraw = Rc::clone(&self.redraw);
            self.later.start(TimerMode::SingleShot, wait, move || redraw());
        }
        false
    }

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
        let pace = Pace::new(|| {});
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

    #[test]
    fn everything_but_pictures_goes_on() {
        let pace = Pace::new(|| {});
        assert!(pace.lets(&WindowEvent::RedrawRequested), "the first picture");
        assert!(!pace.lets(&WindowEvent::RedrawRequested), "the next one comes too early");
        assert!(pace.lets(&WindowEvent::Focused(true)));
        assert!(pace.lets(&WindowEvent::RedrawRequested), "now the window is in use");
    }
}
