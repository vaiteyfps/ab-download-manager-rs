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
    fn new(part: Part, busy: bool) -> Self {
        Self { part, received: part.current, busy, empty: false }
    }

    fn done(&self) -> bool {
        self.empty || self.part.is_complete()
    }

    /// Bytes that have not arrived yet; `None` if the size is unknown.
    fn missing(&self) -> Option<u64> {
        self.part.to.map(|to| to.saturating_add(1).saturating_sub(self.received))
    }
}

impl PartTable {
    /// Begin with these parts.
    pub(crate) fn set(&self, parts: Vec<Part>) {
        *lock(&self.0) = parts.into_iter().map(|part| Slot::new(part, false)).collect();
    }

    /// The parts in the order of the file, and whether a connection is working on each.
    pub(crate) fn list_busy(&self) -> Vec<(Part, bool)> {
        let mut parts: Vec<_> = lock(&self.0).iter().map(|slot| (slot.part, slot.busy && !slot.done())).collect();
        parts.sort_unstable_by_key(|(part, _)| part.from);
        parts
    }

    /// The parts in the order of the file.
    pub(crate) fn list(&self) -> Vec<Part> {
        self.list_busy().into_iter().map(|(part, _)| part).collect()
    }

    /// Bytes on the disk.
    pub(crate) fn downloaded(&self) -> u64 {
        lock(&self.0).iter().map(|slot| slot.part.downloaded()).sum()
    }

    /// Whether every part is there.
    pub(super) fn all_done(&self) -> bool {
        lock(&self.0).iter().all(Slot::done)
    }

    /// Find work for a connection: a part that nobody works on or, if parts may be split (into
    /// pieces of `min_size` or more), the second half of the one with the most left to do.
    pub(super) fn assign(&self, min_size: Option<u64>) -> Option<usize> {
        let mut slots = lock(&self.0);
        if let Some((index, slot)) = slots.iter_mut().enumerate().find(|(_, slot)| !slot.busy && !slot.done()) {
            slot.busy = true;
            return Some(index);
        }
        let min_size = min_size?;
        let (_, middle, slot) = slots
            .iter_mut()
            .filter_map(|slot| Some((slot.missing()?, middle_of(slot.received, slot.part.to?, min_size)?, slot)))
            .max_by_key(|(missing, ..)| *missing)?;
        let end = slot.part.to.replace(middle - 1);
        slots.push(Slot::new(Part::new(middle, end), true));
        Some(slots.len() - 1)
    }

    /// The connection is finished with a part, whether that is complete or not.
    pub(super) fn release(&self, index: usize) {
        self.with(index, |slot| slot.busy = false);
    }

    /// What is missing of a part (first and last byte), for a new connection. `from_start`:
    /// the server cannot continue a part, so it begins again.
    pub(super) fn begin(&self, index: usize, from_start: bool) -> Option<(u64, Option<u64>)> {
        self.with(index, |slot| {
            if from_start {
                slot.part.current = slot.part.from;
            }
            slot.received = slot.part.current;
            (!slot.done()).then_some((slot.part.current, slot.part.to))
        })
    }

    /// Bytes arrived: keep those that still belong to the part (it may have been split).
    pub(super) fn keep(&self, index: usize, arrived: usize) -> Kept {
        self.with(index, |slot| {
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
        assert_eq!((table.assign(None), table.assign(None)), (Some(0), Some(1)));
        assert_eq!(table.assign(None), None, "splitting is off");
        // 200 bytes of the second part have arrived, 100 of them are on the disk.
        assert_eq!(table.begin(1, false), Some((100, Some(1099))));
        assert_eq!(table.keep(1, 200), Kept { bytes: 200, last: false });
        table.written(1, 200);
        assert_eq!(table.assign(Some(10)), Some(2));
        assert_eq!(ranges(&table.list()), [(0, 99), (100, 699), (700, 1099)]);
        // The first connection only keeps what is still its own.
        assert_eq!(table.keep(1, 500), Kept { bytes: 400, last: true });
        table.written(1, 700);
        table.end(1).unwrap();
        assert!(!table.all_done());
        assert_eq!(table.downloaded(), 600);
        assert_eq!(table.list_busy().iter().map(|(_, busy)| *busy).collect::<Vec<_>>(), [true, false, true]);
    }

    #[test]
    fn a_connection_that_ends_too_early_leaves_the_rest() {
        let table = PartTable::default();
        table.set(vec![Part::new(0, Some(99))]);
        assert_eq!(table.assign(None), Some(0));
        table.keep(0, 30);
        table.written(0, 30);
        assert!(table.end(0).unwrap_err().is_transient());
        table.release(0);
        assert_eq!(table.assign(None), Some(0));
        assert_eq!(table.begin(0, false), Some((30, Some(99))));
        assert_eq!(table.begin(0, true), Some((0, Some(99))), "the server cannot continue");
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
