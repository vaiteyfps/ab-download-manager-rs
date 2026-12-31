//! The panel about what is going on: the speed, its graph, and the words around them.

use super::super::text;
use abdm_core::{Activity, DownloadSnapshot, DownloadStatus};
use std::collections::VecDeque;
use std::fmt::Write;

/// The graph shows this many seconds.
const SECONDS: usize = 60;
/// Slower downloads do not fill the graph (in KB/s).
const LOWEST_TOP: f32 = 64.0;

/// The speed of each of the last seconds.
#[derive(Debug, Default)]
pub(super) struct Speeds {
    /// In KB/s, the newest last.
    samples: VecDeque<f32>,
    /// Which second the newest sample is.
    now: u32,
}

/// The curve of the last minute. One step to the right is a second, one step up 1 KB/s.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Graph {
    pub(super) line: String,
    /// The same, down to the bottom and closed.
    pub(super) area: String,
    pub(super) newest: f32,
    pub(super) top: f32,
}

impl Speeds {
    /// Add the speed of this second (in bytes).
    pub(super) fn add(&mut self, speed: u64) {
        self.now += 1;
        self.samples.push_back(speed as f32 / 1024.0);
        // The curve glides out at the left, so there is a little more than is shown.
        while self.samples.len() > SECONDS + 3 {
            self.samples.pop_front();
        }
    }

    pub(super) fn now(&self) -> u32 {
        self.now
    }

    /// The highest speed of the last minute, in bytes.
    pub(super) fn peak(&self) -> u64 {
        (self.samples.iter().copied().fold(0.0, f32::max) * 1024.0) as u64
    }

    pub(super) fn graph(&self) -> Graph {
        let first = self.now + 1 - u32::try_from(self.samples.len()).unwrap_or(0);
        let points: Vec<(f32, f32)> = (first..).map(|second| second as f32).zip(self.samples.iter().copied()).collect();
        let (Some(&(left, _)), Some(&(right, newest))) = (points.first(), points.last()) else { return Graph::default() };
        let line = curve(&points);
        let area = format!("{line} L {right} 0 L {left} 0 Z");
        let top = self.samples.iter().copied().fold(0.0, f32::max).max(LOWEST_TOP) * 1.12;
        Graph { line, area, newest, top }
    }
}

/// A smooth curve through all points, as the commands of an SVG path. Up is negative there.
fn curve(points: &[(f32, f32)]) -> String {
    let mut path = String::new();
    let Some(&(x, y)) = points.first() else { return path };
    // Writing to a string cannot fail.
    let _ = write!(path, "M {x} {:.1}", -y);
    for (index, pair) in points.windows(2).enumerate() {
        let &[(from_x, from_y), (to_x, to_y)] = pair else { continue };
        let before = index.checked_sub(1).and_then(|index| points.get(index)).map_or(from_y, |point| point.1);
        let after = points.get(index + 2).map_or(to_y, |point| point.1);
        // It leaves and reaches each point in the direction of its neighbours, but never goes
        // higher or lower than the two points it connects.
        let (low, high) = (from_y.min(to_y), from_y.max(to_y));
        let leave = (from_y + (to_y - before) / 6.0).clamp(low, high);
        let reach = (to_y - (after - from_y) / 6.0).clamp(low, high);
        let third = (to_x - from_x) / 3.0;
        let _ = write!(path, " C {} {:.1} {} {:.1} {to_x} {:.1}", from_x + third, -leave, to_x - third, -reach, -to_y);
    }
    path
}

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
    fn the_graph_shows_the_last_minute() {
        let mut speeds = Speeds::default();
        assert_eq!(speeds.graph(), Graph::default());
        speeds.add(0);
        speeds.add(1024 * 100);
        let graph = speeds.graph();
        assert_eq!(graph.line, "M 1 -0.0 C 1.3333334 -16.7 1.6666666 -83.3 2 -100.0");
        assert!(graph.area.ends_with(" L 2 0 L 1 0 Z"));
        assert_eq!((graph.newest, speeds.peak(), speeds.now()), (100.0, 102_400, 2));
        for _ in 0..200 {
            speeds.add(10);
        }
        assert_eq!((speeds.samples.len(), speeds.peak(), speeds.now()), (SECONDS + 3, 10, 202));
        assert!(speeds.graph().top > LOWEST_TOP, "a slow download stays at the bottom");
    }

    #[test]
    fn the_curve_stays_between_its_points() {
        let points: Vec<(f32, f32)> = [0.0, 0.0, 100.0, 100.0, 0.0, 50.0].into_iter().enumerate().map(|(x, y)| (x as f32, y)).collect();
        let numbers = curve(&points);
        let heights = numbers.split(['M', 'C', ' ']).filter_map(|number| number.parse::<f32>().ok());
        assert!(heights.skip(1).step_by(2).all(|y| (-100.0..=0.0).contains(&y)), "{numbers}");
    }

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
