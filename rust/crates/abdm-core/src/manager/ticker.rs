//! What happens regularly: measuring speeds, saving progress, looking after the queues, and watching
//! the clock.

use super::{DownloadManager, ManagerEvent};
use crate::model::DownloadId;
use crate::sys::{self, LocalMinute};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::time::MissedTickBehavior;

const INTERVAL: Duration = Duration::from_millis(500);
/// Progress is saved every this many ticks.
const SAVE_EVERY: u64 = 4;
/// Schedules that were missed for this many minutes still apply (a busy system can skip some). After
/// a longer time, because the PC slept, only those of the present minute do.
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
        manager.advance_queues();
        let running = manager.measure_speeds();
        if tick % SAVE_EVERY == 0 {
            manager.save_what_failed();
            if !running.is_empty() {
                if manager.state().settings.prevent_sleep {
                    sys::keep_awake();
                }
                manager.save_progress();
            }
        }
        for id in running {
            manager.emit(ManagerEvent::Changed(id));
        }
    }
}

impl DownloadManager {
    /// The clock went from `last` to `now`.
    fn minute_passed(self: &Arc<Self>, last: LocalMinute, now: LocalMinute) {
        // Backwards it can go, too: when summer time ends. What was done is not done again then.
        let passed = now.minutes_since(last).max(0);
        let missed = if passed > CATCH_UP_MINUTES { 1 } else { passed };
        for minute in (0..missed).rev().map(|back| now.minus_minutes(back)) {
            self.apply_schedule(minute.weekday, minute.minute);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MAIN_QUEUE_ID, NewDownload, Schedule};

    /// The main queue is to run from 2:30 to 7:30.
    #[tokio::test(flavor = "multi_thread")]
    async fn schedules_apply_when_the_clock_jumps() {
        const DAY: i64 = 20_000;
        let at = |day, hour: u32, minute: u32| LocalMinute::from_day_minute(day, hour * 60 + minute);
        let dir = tempfile::tempdir().unwrap();
        // A server that never answers, so that the queue has something to do.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let manager = DownloadManager::open(dir.path().join("data")).unwrap();
        let link = format!("http://{}/a.bin", silent.local_addr().unwrap());
        manager.add(NewDownload { link, folder: Some(dir.path().join("d")), ..NewDownload::default() }).unwrap();
        let schedule = Schedule { start_enabled: true, start_minute: 150, stop_enabled: true, stop_minute: 450, ..Schedule::default() };
        manager.set_queue_schedule(MAIN_QUEUE_ID, schedule).unwrap();
        for (what, last, now, runs) in [
            ("an ordinary night", at(DAY, 2, 29), at(DAY, 2, 30), true),
            ("the morning after it", at(DAY, 7, 29), at(DAY, 7, 30), false),
            ("some minutes were skipped", at(DAY, 2, 28), at(DAY, 2, 32), true),
            ("nothing is due", at(DAY, 7, 0), at(DAY, 7, 20), true),
            ("it slept until the end", at(DAY, 5, 0), at(DAY, 7, 30), false),
            ("it was woken for the start", at(DAY - 1, 23, 0), at(DAY, 2, 30), true),
            ("summer time ends", at(DAY, 7, 30), at(DAY, 6, 31), true),
        ] {
            manager.minute_passed(last, now);
            assert_eq!(manager.state().is_active(MAIN_QUEUE_ID), runs, "{what}");
        }
        manager.shutdown().await;
    }
}
