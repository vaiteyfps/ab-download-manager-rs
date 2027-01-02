//! The panel about what is going on: the words around the speed and its graph.

use super::super::text;
use abdm_core::{Activity, DownloadSnapshot, DownloadStatus};

/// The numbers about all downloads together.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub(super) all: usize,
    pub(super) running: usize,
    /// So many of the running ones have arrived: they are checked, converted or extracted.
    finishing: usize,
    pub(super) queued: usize,
    pub(super) done: usize,
    pub(super) failed: usize,
    /// Of the running ones, in bytes per second.
    pub(super) speed: u64,
    /// Of the running ones with a known size. Only their speed says how long they still take.
    received: u64,
    size: u64,
    sized_speed: u64,
}

impl Totals {
    pub(super) fn of<'a>(downloads: impl Iterator<Item = &'a DownloadSnapshot>) -> Self {
        let mut totals = Self::default();
        for download in downloads {
            totals.all += 1;
            totals.queued += usize::from(download.queued);
            match download.status {
                DownloadStatus::Downloading => {
                    totals.running += 1;
                    totals.finishing += usize::from(download.activity != Activity::Receiving);
                    // A server can claim any size.
                    totals.speed = totals.speed.saturating_add(download.speed);
                    if let Some(size) = download.content_length {
                        totals.sized_speed = totals.sized_speed.saturating_add(download.speed);
                        totals.size = totals.size.saturating_add(size);
                        totals.received = totals.received.saturating_add(download.downloaded.min(size));
                    }
                }
                DownloadStatus::Completed => totals.done += 1,
                DownloadStatus::Error => totals.failed += 1,
                DownloadStatus::Added | DownloadStatus::Paused => {}
            }
        }
        totals
    }

    /// Whether something is going on.
    pub(super) fn is_active(&self) -> bool {
        self.running > 0 || self.queued > 0
    }

    /// How much of the running downloads is there, from 0 to 1. `None` while nobody knows how much
    /// there will be.
    pub(super) fn progress(&self) -> Option<f64> {
        (self.size > 0).then_some(self.received as f64 / self.size as f64)
    }

    /// Whether there is nothing left to do.
    pub(super) fn all_done(&self) -> bool {
        self.all > 0 && self.done == self.all
    }

    pub(super) fn headline(&self) -> String {
        match (self.running, self.queued) {
            (0, 0) if self.all == 0 => "Ready when you are".into(),
            (0, 0) if self.all_done() => "All done".into(),
            (0, 0) => "Nothing downloading".into(),
            (0, waiting) => format!("{waiting} WAITING IN QUEUE"),
            (running, _) => {
                let what = if self.finishing == running { "FINISHING" } else { "DOWNLOADING" };
                format!("{what} {}", text::count(running, "FILE").to_uppercase())
            }
        }
    }

    pub(super) fn summary(&self) -> String {
        if self.all == 0 {
            return "Click a download in your browser, copy a link, or add one here".into();
        }
        let parts = [(self.running, "running"), (self.queued, "queued"), (self.done, "finished"), (self.failed, "failed")];
        let parts = parts.into_iter().filter(|(count, _)| *count > 0).map(|(count, what)| format!("{count} {what}"));
        [text::count(self.all, "download")].into_iter().chain(parts).collect::<Vec<_>>().join("  ·  ")
    }

    /// How much of the running downloads is there, and how long the rest takes.
    pub(super) fn left(&self) -> String {
        if self.size == 0 {
            return self.summary();
        }
        let amount = format!("{} of {}", text::size(self.received), text::size(self.size));
        match (self.size - self.received).checked_div(self.sized_speed) {
            Some(seconds) => format!("{amount}  ·  {}", text::left(seconds)),
            None => amount,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    #[test]
    fn an_impossible_size_does_no_harm() {
        let running = DownloadSnapshot {
            status: DownloadStatus::Downloading,
            content_length: Some(u64::MAX),
            downloaded: u64::MAX,
            speed: u64::MAX,
            ..download()
        };
        let totals = Totals::of([&running, &running, &running].into_iter());
        assert_eq!((totals.size, totals.speed, totals.progress()), (u64::MAX, u64::MAX, Some(1.0)));
        assert!(totals.left().contains(" of "));
    }

    #[test]
    fn totals_in_words() {
        assert_eq!(Totals::of([].into_iter()).headline(), "Ready when you are");
        let done = DownloadSnapshot { status: DownloadStatus::Completed, ..download() };
        assert_eq!(Totals::of([&done].into_iter()).headline(), "All done");
        let running = DownloadSnapshot {
            status: DownloadStatus::Downloading,
            content_length: Some(3 * 1024 * 1024),
            downloaded: 1024 * 1024,
            speed: 1024 * 1024,
            ..download()
        };
        let totals = Totals::of([&running, &done, &download()].into_iter());
        assert_eq!((totals.headline().as_str(), totals.is_active()), ("DOWNLOADING 1 FILE", true));
        assert_eq!(totals.summary(), "3 downloads  ·  1 running  ·  1 finished");
        assert_eq!(totals.left(), "1 MB of 3 MB  ·  2 s left");
        assert!(totals.progress().is_some_and(|progress| (0.33..0.34).contains(&progress)));
        assert_eq!(Totals::of([&done].into_iter()).progress(), None);
        let stuck = DownloadSnapshot { speed: 0, ..running.clone() };
        assert_eq!(Totals::of([&stuck].into_iter()).left(), "1 MB of 3 MB");
        let endless = DownloadSnapshot { content_length: None, speed: 99 * 1024 * 1024, ..running.clone() };
        assert_eq!(
            Totals::of([&running, &endless].into_iter()).left(),
            "1 MB of 3 MB  ·  2 s left",
            "its speed does not help the other one"
        );
    }

    #[test]
    fn a_file_that_has_arrived_is_not_downloaded_any_more() {
        let running = DownloadSnapshot { status: DownloadStatus::Downloading, ..download() };
        let scanned = DownloadSnapshot { activity: Activity::Scanning, ..running.clone() };
        assert_eq!(Totals::of([&scanned].into_iter()).headline(), "FINISHING 1 FILE");
        assert_eq!(Totals::of([&scanned, &scanned].into_iter()).headline(), "FINISHING 2 FILES");
        assert_eq!(Totals::of([&scanned, &running].into_iter()).headline(), "DOWNLOADING 2 FILES");
    }
}
