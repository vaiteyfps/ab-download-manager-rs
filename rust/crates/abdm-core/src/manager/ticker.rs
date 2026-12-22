//! What happens regularly: measuring speeds, saving progress, and watching the clock.

use super::{DownloadManager, ManagerEvent};
use crate::model::DownloadId;
use crate::sys::{self, LocalMinute};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::time::MissedTickBehavior;

const INTERVAL: Duration = Duration::from_millis(500);
/// Progress is saved every this many ticks.
const SAVE_EVERY: u64 = 4;
/// Schedules that were missed for this many minutes still apply (a busy system can skip some),
/// but not the ones from hours ago, after the PC slept.
const CATCH_UP_MINUTES: i64 = 5;

/// Runs until the manager is gone.
pub(super) async fn run(manager: Weak<DownloadManager>) {
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_minute = sys::local_now();
    for tick in 1u64.. {
        interval.tick().await;
        let Some(manager) = manager.upgrade() else { return };
        let now = sys::local_now();
        if now != last_minute {
            manager.minute_passed(last_minute, now);
            last_minute = now;
        }
        let running = manager.measure_speeds();
        if tick % SAVE_EVERY == 0 && !running.is_empty() {
            if manager.state().settings.prevent_sleep {
                sys::keep_awake();
            }
            manager.save_progress();
        }
        for id in running {
            manager.emit(ManagerEvent::Changed(id));
        }
    }
}

impl DownloadManager {
    /// The clock went from `last` to `now`.
    fn minute_passed(self: &Arc<Self>, last: LocalMinute, now: LocalMinute) {
        let passed = now.minutes_since(last);
        if (1..=CATCH_UP_MINUTES).contains(&passed) {
            for minute in (0..passed).rev().map(|back| now.minus_minutes(back)) {
                self.apply_schedule(minute.weekday, minute.minute);
            }
        }
        self.apply_speed_limit();
    }

    /// Returns the downloads that are running.
    fn measure_speeds(&self) -> Vec<DownloadId> {
        let now = Instant::now();
        let measure = |(id, running): (&DownloadId, &mut super::state::Running)| {
            running.meter.add(now, running.progress.downloaded());
            *id
        };
        self.state().running.iter_mut().map(measure).collect()
    }
}
