//! Passes on what the engine reports: to the windows, the tray icon and the power action.
//!
//! Many things can change at once, and running downloads report all the time. So news are
//! collected for a moment, and the windows get them together.

use crate::app::app;
use crate::{tray, ui};
use abdm_core::{DownloadId, DownloadSnapshot, DownloadStatus, ManagerEvent};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, sleep_until};

/// News wait this long for others that belong to them.
const COLLECT: Duration = Duration::from_millis(40);
/// The windows are not bothered more often than this.
const AT_MOST_EVERY: Duration = Duration::from_millis(200);

/// Runs as long as the app.
pub(crate) async fn forward() {
    let app = app();
    let mut events = app.manager.subscribe();
    let mut known = Known::new(&app.manager.list());
    let mut news = News::default();
    let mut last = Instant::now();
    let mut next = None;
    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => news.add(&event),
                    Err(RecvError::Lagged(_)) => news.everything = true,
                    Err(RecvError::Closed) => return,
                }
                next.get_or_insert_with(|| (Instant::now() + COLLECT).max(last + AT_MOST_EVERY));
            }
            () = sleep_until(next.unwrap_or(last)), if next.is_some() => {
                std::mem::take(&mut news).tell(&mut known);
                (last, next) = (Instant::now(), None);
            }
        }
    }
}

/// What happened since the windows were last told.
#[derive(Default)]
struct News {
    changed: BTreeSet<DownloadId>,
    removed: BTreeSet<DownloadId>,
    queues: bool,
    settings: bool,
    speed_limit: bool,
    all_done: bool,
    /// Some events were missed: look at everything again.
    everything: bool,
}

impl News {
    fn add(&mut self, event: &ManagerEvent) {
        match *event {
            ManagerEvent::Changed(id) => {
                self.changed.insert(id);
            }
            ManagerEvent::Removed(id) => {
                self.removed.insert(id);
            }
            ManagerEvent::QueuesChanged => self.queues = true,
            ManagerEvent::SettingsChanged => self.settings = true,
            ManagerEvent::SpeedLimitChanged => self.speed_limit = true,
            ManagerEvent::AllDone => self.all_done = true,
        }
    }

    fn tell(mut self, known: &mut Known) {
        let manager = &app().manager;
        let changed: Vec<DownloadSnapshot> = if self.everything {
            let all = manager.list();
            self.removed.extend(known.missing_in(&all));
            all
        } else {
            self.changed.iter().filter_map(|id| manager.get(*id)).collect()
        };
        if !changed.is_empty() || !self.removed.is_empty() {
            let ended = known.update(&changed, &self.removed);
            tray::show_activity(known.running());
            ui::downloads_changed(changed, self.removed.into_iter().collect());
            ui::downloads_ended(ended);
        }
        if self.queues || self.everything {
            ui::queues_changed(manager.queues());
        }
        if self.settings || self.everything {
            ui::settings_changed(manager.settings());
        }
        if self.speed_limit || self.everything {
            ui::speed_limit_changed(manager.speed_limit_now());
        }
        if self.all_done {
            app().power.all_done();
        }
    }
}

/// How the downloads were when the windows were last told.
struct Known(HashMap<DownloadId, Last>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Last {
    status: DownloadStatus,
    /// When it was last started. A small file can end again between two looks, but then this is
    /// another time.
    started: i64,
    speed: u64,
}

impl Last {
    fn of(download: &DownloadSnapshot) -> Self {
        Self { status: download.status, started: download.last_try, speed: download.speed }
    }

    /// Whether the same try is over in both.
    fn has_ended_like(self, other: Self) -> bool {
        self.status == other.status && self.started == other.started
    }
}

impl Known {
    fn new(downloads: &[DownloadSnapshot]) -> Self {
        Self(downloads.iter().map(|download| (download.id, Last::of(download))).collect())
    }

    /// Take in what changed. Returns the downloads that finished or failed since the last time.
    fn update(&mut self, changed: &[DownloadSnapshot], removed: &BTreeSet<DownloadId>) -> Vec<DownloadSnapshot> {
        let mut ended = Vec::new();
        for download in changed {
            let now = Last::of(download);
            let before = self.0.insert(download.id, now);
            let is_over = matches!(now.status, DownloadStatus::Completed | DownloadStatus::Error);
            if is_over && !before.is_some_and(|before| before.has_ended_like(now)) {
                ended.push(download.clone());
            }
        }
        for id in removed {
            self.0.remove(id);
        }
        ended
    }

    fn missing_in(&self, downloads: &[DownloadSnapshot]) -> Vec<DownloadId> {
        let ids: BTreeSet<DownloadId> = downloads.iter().map(|download| download.id).collect();
        self.0.keys().copied().filter(|id| !ids.contains(id)).collect()
    }

    /// How many downloads run, and their speed together.
    fn running(&self) -> (usize, u64) {
        let running = self.0.values().filter(|last| last.status == DownloadStatus::Downloading);
        running.fold((0, 0), |(count, speed), last| (count + 1, speed + last.speed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    #[test]
    fn every_ending_is_noticed_once() {
        let nothing = BTreeSet::new();
        let mut one = download();
        one.status = DownloadStatus::Completed;
        // It was finished before the app started.
        let mut known = Known::new(std::slice::from_ref(&one));
        let mut ended = |download: &DownloadSnapshot| known.update(std::slice::from_ref(download), &nothing).len();
        assert_eq!(ended(&one), 0);
        // A small file, added and finished between two looks.
        one.id = 2;
        assert_eq!((ended(&one), ended(&one)), (1, 0));
        // One that runs, and then fails.
        one.id = 3;
        one.status = DownloadStatus::Downloading;
        assert_eq!(ended(&one), 0);
        one.status = DownloadStatus::Error;
        assert_eq!((ended(&one), ended(&one)), (1, 0));
        // It is tried again, and fails again before the next look.
        one.last_try += 5;
        assert_eq!((ended(&one), ended(&one)), (1, 0));
        one.status = DownloadStatus::Paused;
        assert_eq!(ended(&one), 0);
    }

    #[test]
    fn running_downloads_are_added_up() {
        let running = |id, speed| DownloadSnapshot { id, speed, status: DownloadStatus::Downloading, ..download() };
        let mut known = Known::new(&[running(1, 10), running(2, 5), download()]);
        assert_eq!(known.running(), (1, 5), "the last one has the id of the first");
        known.update(&[running(3, 7)], &BTreeSet::from([2]));
        assert_eq!(known.running(), (1, 7));
        assert_eq!(known.missing_in(&[running(1, 0)]), [3]);
    }
}
