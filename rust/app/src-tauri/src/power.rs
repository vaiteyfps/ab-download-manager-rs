//! What the PC does when all downloads are finished: sleep, hibernate or shut down.
//!
//! The choice is good for one time only. It is gone once it was carried out or cancelled, so that
//! the PC never shuts down by surprise days later.

use crate::app::app;
use crate::{notifications, sandbox, ui};
use abdm_core::sys;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tauri::async_runtime::{spawn, spawn_blocking};

/// How long the user can still say no.
const COUNTDOWN: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PowerAction {
    #[default]
    Nothing,
    Sleep,
    Hibernate,
    ShutDown,
}

impl PowerAction {
    /// What is about to happen.
    pub(crate) fn announcement(self) -> &'static str {
        match self {
            Self::Nothing => "",
            Self::Sleep => "The PC will go to sleep",
            Self::Hibernate => "The PC will hibernate",
            Self::ShutDown => "The PC will shut down",
        }
    }

    fn carry_out(self) -> io::Result<()> {
        match self {
            // Trying the countdown out does not turn the PC off.
            _ if sandbox::is_test_copy() => Ok(()),
            Self::Nothing => Ok(()),
            Self::Sleep => sys::suspend(false),
            Self::Hibernate => sys::suspend(true),
            Self::ShutDown => sys::shut_down(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Power {
    when_done: Mutex<PowerAction>,
    /// The number of the countdown that may run to its end. Cancelling one goes on to the next
    /// number.
    countdown: AtomicU64,
}

impl Power {
    /// What the PC will do when all downloads are finished.
    pub(crate) fn when_done(&self) -> PowerAction {
        *self.when_done.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_when_done(&self, action: PowerAction) {
        *self.when_done.lock().unwrap_or_else(PoisonError::into_inner) = action;
        ui::when_done_changed(action);
    }

    /// Stop the countdown. Nothing happens then.
    pub(crate) fn cancel(&self) {
        self.countdown.fetch_add(1, Ordering::SeqCst);
        ui::hide_countdown();
    }

    /// All downloads are finished: play the sound, and begin the countdown to what the user chose.
    pub(crate) fn all_done(&'static self) {
        if app().manager.settings().app.sound_when_done {
            sys::notification_sound();
        }
        let action = self.when_done();
        if action == PowerAction::Nothing {
            return;
        }
        self.set_when_done(PowerAction::Nothing);
        let countdown = self.countdown.fetch_add(1, Ordering::SeqCst) + 1;
        let seconds = COUNTDOWN.as_secs();
        notifications::show("All downloads are finished", format!("{} in {seconds} seconds unless you cancel.", action.announcement()));
        ui::show_countdown(action, COUNTDOWN);
        spawn(async move {
            tokio::time::sleep(COUNTDOWN).await;
            self.time_is_up(action, countdown).await;
        });
    }

    async fn time_is_up(&self, action: PowerAction, countdown: u64) {
        if self.countdown.load(Ordering::SeqCst) != countdown {
            // It was cancelled. What is on the screen by now belongs to a newer one.
            return;
        }
        ui::hide_countdown();
        let manager = &app().manager;
        if !manager.is_idle() {
            // A new download is running by now.
            return;
        }
        tracing::info!("all downloads are finished: {action:?}");
        manager.shutdown().await;
        let result = spawn_blocking(move || action.carry_out()).await;
        if let Ok(Err(e)) = result {
            tracing::warn!("{action:?} failed: {e}");
            notifications::show("Windows did not do it", format!("{}: {e}", action.announcement()));
        }
    }
}
