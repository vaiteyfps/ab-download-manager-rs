//! The parts of a file, and which connection works on which.
//!
//! What always holds, for every part:
//! * `from <= current <= received <= to + 1`;
//! * the bytes `from..current` are on the disk, `current..received` are in the memory of the
//!   connection that works on the part;
//! * a part is never cut before `received`, so no byte is lost or written twice.

use crate::model::Part;
use crate::sync::lock;
use crate::{Error, Result};
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// A free connection takes over what is left of a part that would need longer than this.
const TOO_LONG: Duration = Duration::from_secs(5);
/// A connection has this long to show how fast it is, and counts as silent after this long.
const GRACE: Duration = Duration::from_secs(3);
/// A part that was taken over gets twice the time of the one before, but not more than this.
const MOST_GRACE: Duration = Duration::from_mins(1);
/// The speed of a connection is that of the last few seconds, looked at in stretches of this length.
const STRETCH: Duration = Duration::from_secs(2);

/// The parts of one file while it is being downloaded.
#[derive(Debug, Default)]
pub(crate) struct PartTable(Mutex<Vec<Slot>>);

#[derive(Debug)]
struct Slot {
    part: Part,
    /// The next byte its connection is waiting for.
    received: u64,
    /// A connection works on it.
    busy: bool,
    /// The size was unknown and the server sent nothing: an empty file.
    empty: bool,
    /// Another connection has taken over the whole part, of which nothing had arrived.
    taken: bool,
    /// Cancelled to cut off the connection that works on it.
    cut: CancellationToken,
    /// How fast it is.
    pace: Pace,
    /// It is not slow: it waits for the speed limit, or before it tries again.
    waits: bool,
    /// How long its connection may take to show how fast it is.
    grace: Duration,
}

/// What there is to do for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// This part.
    Part(usize),
    /// Nothing right now. But if another connection turns out to be too slow, there will be.
    Later,
    /// Nothing any more.
    Nothing,
}

/// What a connection keeps of the bytes that arrived.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Kept {
    /// How many belong to its part.
    pub(super) bytes: usize,
    /// They are the last ones of the part.
    pub(super) last: bool,
}

impl Slot {
    fn new(part: Part) -> Self {
        Self {
            part,
            received: part.current,
            busy: false,
            empty: false,
            taken: false,
            cut: CancellationToken::new(),
            pace: Pace::new(Instant::now()),
            waits: false,
            grace: GRACE,
        }
    }

    /// Give it to a connection, which stops when `cut` is cancelled.
    fn hand_to(&mut self, cut: &CancellationToken, now: Instant) {
        (self.busy, self.cut) = (true, cut.clone());
        self.begin(now);
    }

    fn begin(&mut self, now: Instant) {
        (self.pace, self.waits) = (Pace::new(now), false);
    }

    fn done(&self) -> bool {
        self.empty || self.taken || self.part.is_complete()
    }

    /// Bytes that have not arrived yet; `None` if the size is unknown.
    fn missing(&self) -> Option<u64> {
        if self.taken {
            return Some(0);
        }
        self.part.to.map(|to| to.saturating_add(1).saturating_sub(self.received))
    }

    /// Whether another connection, which gets `other` bytes per second, should do the rest.
    fn is_too_slow(&self, other: f64, now: Instant) -> bool {
        let Some(missing) = self.missing().filter(|missing| *missing > 0) else { return false };
        if !self.busy || self.waits || now.duration_since(self.pace.begun) < self.grace {
            return false;
        }
        let pace = self.pace.newest(now);
        pace < 1.0 || (missing as f64 / pace > TOO_LONG.as_secs_f64() && pace * 2.0 < other)
    }
}

/// How fast the bytes of a part arrive.
#[derive(Debug, Clone, Copy)]
struct Pace {
    /// Since when its connection works on it, and what arrived since.
    begun: Instant,
    total: u64,
    /// When something arrived the last time.
    last: Instant,
    /// The stretch of time that is not over yet: since when, and what arrived.
    since: Instant,
    fresh: u64,
    /// Bytes per second in the stretch before.
    before: Option<f64>,
}

impl Pace {
    fn new(now: Instant) -> Self {
        Self { begun: now, total: 0, last: now, since: now, fresh: 0, before: None }
    }

    fn add(&mut self, bytes: u64, now: Instant) {
        let passed = now.duration_since(self.since);
        if passed >= STRETCH {
            self.before = Some(per_second(self.fresh, passed));
            (self.since, self.fresh) = (now, 0);
        }
        self.fresh += bytes;
        self.total += bytes;
        self.last = now;
    }

    /// Bytes per second in the last few seconds.
    fn newest(&self, now: Instant) -> f64 {
        if now.duration_since(self.last) >= GRACE {
            return 0.0;
        }
        let passed = now.duration_since(self.since);
        self.before.filter(|_| passed < STRETCH).unwrap_or_else(|| per_second(self.fresh, passed))
    }

    /// Bytes per second from the beginning to the last byte.
    fn average(&self) -> f64 {
        per_second(self.total, self.last.duration_since(self.begun))
    }
}

fn per_second(bytes: u64, time: Duration) -> f64 {
    bytes as f64 / time.as_secs_f64().max(0.001)
}

impl PartTable {
    /// Begin with these parts.
    pub(crate) fn set(&self, parts: Vec<Part>) {
        *lock(&self.0) = parts.into_iter().map(Slot::new).collect();
    }

    /// The parts in the order of the file, and its activity and recent bytes per second.
    pub(crate) fn list_busy(&self) -> Vec<(Part, bool, u64)> {
        let slots = lock(&self.0);
        let now = Instant::now();
        let mut parts: Vec<_> = slots
            .iter()
            .filter(|slot| !slot.taken)
            .map(|slot| {
                let busy = slot.busy && !slot.done();
                let rate = if busy && now.duration_since(slot.pace.begun) >= Duration::from_millis(250) {
                    slot.pace.newest(now) as u64
                } else {
                    0
                };
                (slot.part, busy, rate)
            })
            .collect();
        drop(slots);
        parts.sort_unstable_by_key(|(part, ..)| part.from);
        parts
    }

    /// The parts in the order of the file.
    pub(crate) fn list(&self) -> Vec<Part> {
        self.list_busy().into_iter().map(|(part, ..)| part).collect()
    }

    /// Bytes on the disk.
    pub(crate) fn downloaded(&self) -> u64 {
        lock(&self.0).iter().map(|slot| slot.part.downloaded()).sum()
    }

    /// Count buffered data as well as completed writes when sampling throughput.
    pub(super) fn received(&self) -> u64 {
        lock(&self.0).iter().map(|slot| slot.received - slot.part.from).sum()
    }

    /// Whether every part is there.
    pub(super) fn all_done(&self) -> bool {
        lock(&self.0).iter().all(Slot::done)
    }

    /// Find work for a connection, which stops when `cut` is cancelled: a part that nobody works
    /// on or, if parts may be split (into pieces of `min_size` or more), a share of the one
    /// with the most left to do. When there is nothing left to split, it is the whole rest of a part
    /// whose connection is too slow. `pace`: how fast this one was before, in bytes per second.
    pub(super) fn assign(&self, min_size: Option<u64>, pace: f64, cut: &CancellationToken, now: Instant) -> Work {
        let mut slots = lock(&self.0);
        if let Some((index, slot)) = slots.iter_mut().enumerate().find(|(_, slot)| !slot.busy && !slot.done()) {
            slot.hand_to(cut, now);
            return Work::Part(index);
        }
        let Some(min_size) = min_size else { return Work::Nothing };
        let Some(mut new) = split_longest(&mut slots, min_size, pace, now).or_else(|| take_over(&mut slots, pace, now)) else {
            return if slots.iter().all(Slot::done) { Work::Nothing } else { Work::Later };
        };
        new.hand_to(cut, now);
        slots.push(new);
        Work::Part(slots.len() - 1)
    }

    /// The connection is finished with a part, whether that is complete or not. Returns how many
    /// bytes per second it got.
    pub(super) fn release(&self, index: usize) -> f64 {
        self.with(index, |slot| {
            slot.busy = false;
            slot.pace.average()
        })
    }

    /// The connection failed, and waits before it tries again.
    pub(super) fn rest(&self, index: usize) {
        self.with(index, |slot| slot.waits = true);
    }

    /// What is missing of a part (first and last byte), for a new connection. `from_start`:
    /// the server cannot continue a part, so it begins again.
    pub(super) fn begin(&self, index: usize, from_start: bool, now: Instant) -> Option<(u64, Option<u64>)> {
        self.with(index, |slot| {
            slot.begin(now);
            if from_start {
                slot.part.current = slot.part.from;
            }
            slot.received = slot.part.current;
            (!slot.done()).then_some((slot.part.current, slot.part.to))
        })
    }

    /// Bytes arrived. They may have to wait for the speed limit now, until they are kept.
    pub(super) fn heard(&self, index: usize, bytes: usize, now: Instant) {
        self.with(index, |slot| {
            slot.pace.add(bytes as u64, now);
            slot.waits = true;
        });
    }

    /// Keep those of the bytes that still belong to the part (it may have been split).
    pub(super) fn keep(&self, index: usize, arrived: usize) -> Kept {
        self.with(index, |slot| {
            slot.waits = false;
            let bytes = slot.missing().map_or(arrived, |missing| missing.min(arrived as u64) as usize);
            slot.received += bytes as u64;
            Kept { bytes, last: slot.missing() == Some(0) }
        })
    }

    /// Everything before `position` is on the disk.
    pub(super) fn written(&self, index: usize, position: u64) {
        self.with(index, |slot| slot.part.current = position);
    }

    /// How far a part is.
    pub(super) fn position(&self, index: usize) -> u64 {
        self.with(index, |slot| slot.part.current)
    }

    /// The server has nothing more to send for a part.
    pub(super) fn end(&self, index: usize) -> Result<()> {
        self.with(index, |slot| match slot.part.to {
            _ if slot.taken => Ok(()),
            // It ended the connection too early; the rest can be asked for again.
            Some(to) if slot.part.current <= to => Err(Error::Io(io::ErrorKind::UnexpectedEof.into())),
            Some(_) => Ok(()),
            // Of a file of unknown size, this is the end.
            None if slot.part.downloaded() == 0 => {
                slot.empty = true;
                Ok(())
            }
            None => {
                slot.part.to = Some(slot.part.current - 1);
                Ok(())
            }
        })
    }

    #[expect(clippy::indexing_slicing, reason = "an index comes from `assign`, and parts are only ever added after that")]
    fn with<R>(&self, index: usize, work: impl FnOnce(&mut Slot) -> R) -> R {
        work(&mut lock(&self.0)[index])
    }
}

/// Share the longest range in proportion to the two observed rates.
fn split_longest(slots: &mut [Slot], min_size: u64, helper: f64, now: Instant) -> Option<Slot> {
    let (missing, mut middle, slot) = slots
        .iter_mut()
        .filter_map(|slot| Some((slot.missing()?, middle_of(slot.received, slot.part.to?, min_size)?, slot)))
        .max_by_key(|(missing, ..)| *missing)?;
    let rate = slot.pace.newest(now);
    if helper > 0.0 && rate > 0.0 && !slot.waits && now.duration_since(slot.pace.begun) >= Duration::from_millis(250) {
        // Bound noisy samples and respect both minimum sizes, even for very large files.
        let share = (rate / (rate + helper)).clamp(0.25, 0.75);
        let least = min_size.max(1);
        middle = slot.received + ((missing as f64 * share) as u64).clamp(least, missing - least);
    }
    let end = slot.part.to.replace(middle - 1);
    Some(Slot::new(Part::new(middle, end)))
}

/// Cut off a connection that is too slow. Returns what has not arrived yet of its part; what has, it
/// still writes to the disk itself.
fn take_over(slots: &mut [Slot], pace: f64, now: Instant) -> Option<Slot> {
    let slot = slots.iter_mut().filter(|slot| slot.is_too_slow(pace, now)).max_by_key(|slot| slot.missing())?;
    slot.cut.cancel();
    // More time for the next one: perhaps the server needs that long for every answer.
    let grace = (slot.grace * 2).min(MOST_GRACE);
    let rest = Part::new(slot.received, slot.part.to);
    if slot.received == slot.part.from {
        slot.taken = true;
    } else {
        slot.part.to = Some(slot.received - 1);
    }
    Some(Slot { grace, ..Slot::new(rest) })
}

/// The parts a new download begins with: one per connection, none smaller than `min_size`
/// (unless the whole file is). Without its size, or on a server that cannot continue a
/// download, a file is a single part.
pub(crate) fn initial_parts(size: Option<u64>, resumable: bool, connections: u32, min_size: u64) -> Vec<Part> {
    match size {
        None => vec![Part::new(0, None)],
        Some(0) => Vec::new(),
        Some(size) => {
            let most = size.div_ceil(min_size.max(1));
            let count = if resumable { u64::from(connections.max(1)).min(most) } else { 1 };
            // The first few parts take one byte more each, so that they add up to the size.
            let (length, longer) = (size / count, size % count);
            (0..count)
                .map(|i| {
                    let from = i * length + i.min(longer);
                    Part::new(from, Some(from + length + u64::from(i < longer) - 1))
                })
                .collect()
        }
    }
}

/// Whether saved parts cover a file of `size` bytes without gaps, each with a position that
/// makes sense.
pub(crate) fn cover(parts: &[Part], size: u64) -> bool {
    let mut parts = parts.to_vec();
    parts.sort_unstable_by_key(|part| part.from);
    let end = parts.iter().try_fold(0, |expected, part| {
        let end = part.to?.checked_add(1)?;
        (part.from == expected && end > part.from && (part.from..=end).contains(&part.current)).then_some(end)
    });
    size > 0 && end == Some(size)
}

/// Where to cut what is left of a part (`next..=to`) in two, or `None` if the halves would be
/// smaller than `min_size`.
fn middle_of(next: u64, to: u64, min_size: u64) -> Option<u64> {
    let left = to.checked_add(1)?.checked_sub(next)?;
    (left >= min_size.max(1).saturating_mul(2)).then_some(next + left / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(from: u64, to: u64, current: u64) -> Part {
        Part { from, to: Some(to), current }
    }

    fn ranges(parts: &[Part]) -> Vec<(u64, u64)> {
        parts.iter().map(|p| (p.from, p.to.unwrap())).collect()
    }

    #[test]
    fn faster_helper_takes_a_larger_tail_after_buffered_bytes() {
        let table = PartTable::default();
        table.set(vec![Part::new(0, Some(1099))]);
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        let stop = CancellationToken::new();
        assert_eq!(table.assign(None, 0.0, &stop, start), Work::Part(0));
        table.heard(0, 100, now);
        table.keep(0, 100);
        assert_eq!(table.assign(Some(300), 400.0, &stop, now), Work::Part(1));
        assert_eq!(table.list()[1].from, 400);
        assert_eq!(table.received(), 100);
        assert!(cover(&table.list(), 1100));
    }

    #[test]
    fn files_are_split_evenly() {
        assert_eq!(ranges(&initial_parts(Some(100), true, 4, 1)), [(0, 24), (25, 49), (50, 74), (75, 99)]);
        assert_eq!(ranges(&initial_parts(Some(10), true, 3, 1)), [(0, 3), (4, 6), (7, 9)]);
        assert_eq!(initial_parts(Some(1000), true, 8, 400).len(), 3, "no part below the smallest size");
        assert_eq!(ranges(&initial_parts(Some(1), true, 8, 512)), [(0, 0)]);
        assert_eq!(initial_parts(Some(1000), false, 8, 1), [Part::new(0, Some(999))]);
        assert_eq!(initial_parts(None, true, 8, 1), [Part::new(0, None)]);
        assert!(initial_parts(Some(0), true, 8, 1).is_empty());
        for size in [1, 2, 7, 511, 512, 513, 1 << 20, 123_456_789] {
            for connections in [1, 2, 3, 8, 32] {
                let parts = initial_parts(Some(size), true, connections, 1024);
                assert!(cover(&parts, size) && parts.len() <= connections as usize, "{size} bytes, {connections} connections");
            }
        }
    }

    #[test]
    fn saved_parts_are_checked() {
        let good = [part(10, 19, 20), part(0, 9, 5)];
        assert!(cover(&good, 20));
        assert!(!cover(&good, 21));
        assert!(!cover(&[part(0, 9, 0), part(11, 19, 11)], 20), "a gap");
        assert!(!cover(&[part(0, 9, 11)], 10), "a position behind the end");
        assert!(!cover(&[Part::new(0, None)], 10));
        assert!(!cover(&[part(0, u64::MAX, 0)], 10));
        assert!(!cover(&[], 0));
    }

    #[test]
    fn the_rest_is_halved() {
        assert_eq!(middle_of(0, 99, 10), Some(50));
        assert_eq!(middle_of(90, 99, 10), None);
        assert_eq!(middle_of(100, 99, 1), None, "nothing left");
        assert_eq!(middle_of(99, 99, 0), None, "a single byte cannot be halved");
    }

    #[test]
    fn a_free_connection_takes_over_half_of_the_longest_part() {
        let table = PartTable::default();
        table.set(vec![Part::new(0, Some(99)), Part::new(100, Some(1099))]);
        let (now, cut) = (Instant::now(), CancellationToken::new());
        let assign = |min_size| table.assign(min_size, 0.0, &cut, now);
        assert_eq!((assign(None), assign(None)), (Work::Part(0), Work::Part(1)));
        assert_eq!(assign(None), Work::Nothing, "splitting is off");
        // 200 bytes of the second part have arrived, 100 of them are on the disk.
        assert_eq!(table.begin(1, false, now), Some((100, Some(1099))));
        assert_eq!(table.keep(1, 200), Kept { bytes: 200, last: false });
        table.written(1, 200);
        assert_eq!(assign(Some(10)), Work::Part(2));
        assert_eq!(ranges(&table.list()), [(0, 99), (100, 699), (700, 1099)]);
        // The first connection only keeps what is still its own.
        assert_eq!(table.keep(1, 500), Kept { bytes: 400, last: true });
        table.written(1, 700);
        table.end(1).unwrap();
        assert!(!table.all_done());
        assert_eq!(table.downloaded(), 600);
        assert_eq!(table.list_busy().iter().map(|(_, busy, _)| *busy).collect::<Vec<_>>(), [true, false, true]);
    }

    #[test]
    fn a_connection_that_ends_too_early_leaves_the_rest() {
        let table = PartTable::default();
        table.set(vec![Part::new(0, Some(99))]);
        let (now, cut) = (Instant::now(), CancellationToken::new());
        assert_eq!(table.assign(None, 0.0, &cut, now), Work::Part(0));
        table.keep(0, 30);
        table.written(0, 30);
        assert!(table.end(0).unwrap_err().is_transient());
        table.release(0);
        assert_eq!(table.assign(None, 0.0, &cut, now), Work::Part(0));
        assert_eq!(table.begin(0, false, now), Some((30, Some(99))));
        assert_eq!(table.begin(0, true, now), Some((0, Some(99))), "the server cannot continue");
    }

    /// The last part belongs to a connection that gets 20 bytes per second, or nothing any more.
    #[test]
    fn a_free_connection_takes_over_from_a_slow_one() {
        const FAST: f64 = 1000.0;
        let seconds = |count| Instant::now() + Duration::from_secs(count);
        let (table, slow, free) = (PartTable::default(), CancellationToken::new(), CancellationToken::new());
        table.set(vec![Part::new(0, Some(999))]);
        assert_eq!(table.assign(Some(600), 0.0, &slow, seconds(0)), Work::Part(0));
        for second in 1..=4 {
            table.heard(0, 20, seconds(second));
            assert_eq!(table.assign(Some(600), FAST, &free, seconds(9)), Work::Later, "it waits for the speed limit");
            table.keep(0, 20);
        }
        table.written(0, 60);
        assert_eq!(table.assign(Some(600), 30.0, &free, seconds(4)), Work::Later, "not much faster");
        assert_eq!(table.assign(Some(600), FAST, &free, seconds(4)), Work::Part(1));
        assert!(slow.is_cancelled() && !free.is_cancelled());
        assert_eq!(ranges(&table.list()), [(0, 79), (80, 999)], "what had arrived stays with the slow one");
        assert_eq!(table.keep(0, 20), Kept { bytes: 0, last: true });
        table.written(0, 80);
        table.release(0);
        // The new one is silent. It gets twice the time, then the whole part goes to the next one.
        assert_eq!(table.begin(1, false, seconds(4)), Some((80, Some(999))));
        let next = CancellationToken::new();
        assert_eq!(table.assign(Some(600), 0.0, &next, seconds(9)), Work::Later);
        assert_eq!(table.assign(Some(600), 0.0, &next, seconds(11)), Work::Part(2));
        assert!(free.is_cancelled());
        assert_eq!(ranges(&table.list()), [(0, 79), (80, 999)]);
        assert_eq!(table.keep(1, 500), Kept { bytes: 0, last: true }, "its answer comes too late");
        table.end(1).unwrap();
        table.release(1);
        // One that failed and waits is left alone.
        table.rest(2);
        assert_eq!(table.assign(Some(600), FAST, &next, seconds(100)), Work::Later);
    }

    /// Connections begin, receive, write, break off, fall silent and take over parts in any order.
    #[test]
    fn every_byte_is_written_exactly_once() {
        struct Connection {
            part: usize,
            written: u64,
            buffer: u64,
            cut: CancellationToken,
        }
        let mut seed = 88_172_645_463_325_252u64;
        let mut random = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let (mut splits, mut cuts) = (0, 0);
        for round in 0..2000 {
            let (size, min) = (1 + random(5000), 1 + random(300));
            let table = PartTable::default();
            table.set(initial_parts(Some(size), true, 1 + random(8) as u32, min));
            let before = table.list().len();
            let mut writes = vec![0u8; size as usize];
            let mut connections: Vec<Option<Connection>> = (0..6).map(|_| None).collect();
            let (mut now, silent) = (Instant::now(), random(7));
            while !table.all_done() {
                now += Duration::from_millis(random(500));
                let who = random(6);
                let slot = &mut connections[who as usize];
                let Some(c) = slot else {
                    let cut = CancellationToken::new();
                    let Work::Part(part) = table.assign(Some(min), 1e9, &cut, now) else { continue };
                    let (from, _) = table.begin(part, false, now).unwrap();
                    *slot = Some(Connection { part, written: from, buffer: 0, cut });
                    continue;
                };
                let was_cut = c.cut.is_cancelled();
                let mut over = was_cut || random(20) == 0;
                if !over && who != silent {
                    let arrived = 1 + random(400) as usize;
                    table.heard(c.part, arrived, now);
                    let kept = table.keep(c.part, arrived);
                    c.buffer += kept.bytes as u64;
                    over = kept.last;
                }
                if over || random(3) == 0 {
                    (c.written..c.written + c.buffer).for_each(|byte| writes[byte as usize] += 1);
                    (c.written, c.buffer) = (c.written + c.buffer, 0);
                    table.written(c.part, c.written);
                }
                if over {
                    cuts += usize::from(was_cut);
                    let _ = table.end(c.part);
                    table.release(c.part);
                    *slot = None;
                }
                assert!(cover(&table.list(), size), "round {round}");
            }
            splits += table.list().len() - before;
            assert!(writes.iter().all(|count| *count == 1), "round {round}");
        }
        assert!(splits > 1000 && cuts > 500, "{splits} parts were added, {cuts} connections cut off");
    }

    #[test]
    fn a_file_of_unknown_size_ends_with_the_connection() {
        let table = PartTable::default();
        table.set(vec![Part::new(0, None)]);
        assert_eq!(table.keep(0, 7), Kept { bytes: 7, last: false });
        table.written(0, 7);
        table.end(0).unwrap();
        assert_eq!(table.list(), [part(0, 6, 7)]);
        table.set(vec![Part::new(0, None)]);
        table.end(0).unwrap();
        assert!(table.all_done(), "an empty file");
    }
}
