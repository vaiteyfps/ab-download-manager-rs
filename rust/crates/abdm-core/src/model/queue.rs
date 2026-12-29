//! Queues: downloads that run one after the other, by hand or on a schedule.

use super::DownloadId;
use super::week::{MINUTES_PER_DAY, Weekdays, day_before};
use serde::{Deserialize, Serialize};

/// Identifies a queue.
pub type QueueId = u64;

/// The queue every download belongs to unless another one is chosen.
pub const MAIN_QUEUE_ID: QueueId = 0;

/// The most downloads a queue runs at the same time.
const MAX_CONCURRENT: u32 = 32;

/// A list of downloads that are started in order, a few at a time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Queue {
    /// Never changes.
    pub id: QueueId,
    /// Shown to the user.
    pub name: String,
    /// How many of its downloads run at the same time.
    pub max_concurrent: u32,
    /// Its downloads, in the order they will be started.
    #[serde(default)]
    pub items: Vec<DownloadId>,
    /// Whether it is starting its downloads now.
    #[serde(default)]
    pub active: bool,
    /// When it starts and stops by itself.
    #[serde(default)]
    pub schedule: Schedule,
}

impl Queue {
    /// An empty queue that is not running.
    pub fn new(id: QueueId, name: impl Into<String>, max_concurrent: u32) -> Self {
        let mut queue = Self { id, name: name.into(), max_concurrent: 1, items: Vec::new(), active: false, schedule: Schedule::default() };
        queue.set_max_concurrent(max_concurrent);
        queue
    }

    /// Change how many downloads run at the same time, within the allowed range.
    pub(crate) fn set_max_concurrent(&mut self, count: u32) {
        self.max_concurrent = count.clamp(1, MAX_CONCURRENT);
    }
}

/// When a queue starts and stops by itself (local time). Like in the original app, both times
/// are optional and apply on the selected days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// Whether the queue starts by itself.
    pub start_enabled: bool,
    /// When it starts, in minutes after midnight.
    pub start_minute: u32,
    /// Whether the queue stops by itself.
    pub stop_enabled: bool,
    /// When it stops, in minutes after midnight.
    pub stop_minute: u32,
    /// The days this applies on.
    pub days: Weekdays,
}

impl Default for Schedule {
    fn default() -> Self {
        Self { start_enabled: false, start_minute: 2 * 60 + 30, stop_enabled: false, stop_minute: 7 * 60 + 30, days: Weekdays::ALL }
    }
}

impl Schedule {
    /// The same schedule with every value in its allowed range. No day at all means every day.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.start_minute %= MINUTES_PER_DAY;
        self.stop_minute %= MINUTES_PER_DAY;
        if self.days.is_empty() {
            self.days = Weekdays::ALL;
        }
        self
    }

    /// Whether the queue starts at `minute` (after midnight) on `weekday`.
    pub fn starts_at(&self, weekday: u8, minute: u32) -> bool {
        self.start_enabled && self.start_minute == minute && self.days.contains(weekday)
    }

    /// Whether a queue that was running may still run at this time. Only one that starts and also stops
    /// by itself has hours.
    pub fn is_open_at(&self, weekday: u8, minute: u32) -> bool {
        let (start, stop) = (self.start_minute, self.stop_minute);
        if !self.start_enabled || !self.stop_enabled || start == stop {
            return true;
        }
        let today = self.days.contains(weekday);
        if start < stop {
            today && (start..stop).contains(&minute)
        } else {
            (today && minute >= start) || (self.days.contains(day_before(weekday)) && minute < stop)
        }
    }

    /// Whether the queue stops at `minute` on `weekday`. A stop time earlier than the start
    /// time belongs to the night after a selected day, so it also applies the day after.
    pub fn stops_at(&self, weekday: u8, minute: u32) -> bool {
        let overnight = self.start_enabled && self.stop_minute < self.start_minute;
        self.stop_enabled
            && self.stop_minute == minute
            && (self.days.contains(weekday) || (overnight && self.days.contains(day_before(weekday))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules() {
        let monday = |start_minute, stop_minute| Schedule {
            start_enabled: true,
            start_minute,
            stop_enabled: true,
            stop_minute,
            days: [0].into_iter().collect(),
        };
        let day = monday(9 * 60, 17 * 60);
        assert!(day.starts_at(0, 9 * 60) && !day.starts_at(0, 9 * 60 + 1) && !day.starts_at(1, 9 * 60));
        assert!(day.stops_at(0, 17 * 60) && !day.stops_at(1, 17 * 60));
        let night = monday(23 * 60, 6 * 60);
        assert!(night.stops_at(1, 6 * 60), "the morning after Monday night");
        assert!(!night.stops_at(2, 6 * 60));
        assert!(!Schedule::default().starts_at(0, 150), "off by default");

        assert!(day.is_open_at(0, 9 * 60) && !day.is_open_at(0, 17 * 60) && !day.is_open_at(1, 12 * 60));
        assert!(night.is_open_at(0, 23 * 60) && night.is_open_at(1, 5 * 60));
        assert!(!night.is_open_at(1, 23 * 60) && !night.is_open_at(0, 5 * 60) && !night.is_open_at(1, 6 * 60));
        assert!(Schedule { stop_enabled: false, ..day }.is_open_at(3, 0), "it has no end");
    }

    #[test]
    fn values_are_brought_into_range() {
        let odd = Schedule { start_minute: 1500, days: Weekdays::from_iter([]), ..Schedule::default() }.sanitized();
        assert_eq!((odd.start_minute, odd.days), (60, Weekdays::ALL));
        assert_eq!(Queue::new(1, "Night", 0).max_concurrent, 1);
        assert_eq!(Queue::new(1, "Night", 1000).max_concurrent, MAX_CONCURRENT);
    }
}
