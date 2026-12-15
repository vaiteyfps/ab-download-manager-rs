//! Splitting a file into byte ranges for parallel connections.

use crate::model::Part;

/// Split `size` bytes into at most `max_parts` contiguous inclusive ranges, none smaller
/// than `min_part_size` (except when the whole file is smaller). Port of `splitToRange`.
pub fn split_to_ranges(size: u64, min_part_size: u64, max_parts: u64) -> Vec<(u64, u64)> {
    if size == 0 {
        return Vec::new();
    }
    let min_part_size = min_part_size.max(1);
    let max_parts = max_parts.max(1);
    let parts_by_size = size.div_ceil(min_part_size);
    let count = max_parts.min(parts_by_size);
    let ideal = size / count;
    let extra = size % count;
    let mut out = Vec::with_capacity(count as usize);
    let mut start = 0u64;
    for i in 0..count {
        let mut end = start + ideal - 1;
        if i < extra {
            end += 1;
        }
        out.push((start, end));
        start = end + 1;
    }
    out
}

/// Initial parts for a download.
pub fn initial_parts(
    content_length: Option<u64>,
    resumable: bool,
    connections: u32,
    min_part_size: u64,
) -> Vec<Part> {
    match content_length {
        Some(0) => Vec::new(),
        Some(len) if resumable => split_to_ranges(len, min_part_size, connections as u64)
            .into_iter()
            .map(|(a, b)| Part::new(a, Some(b)))
            .collect(),
        Some(len) => vec![Part::new(0, Some(len - 1))],
        None => vec![Part::new(0, None)],
    }
}

/// Where to cut a part so that a new connection can take over its tail.
/// `fetched` is the first byte not yet claimed by the part's current connection.
/// Returns the first byte of the new part, or `None` if the remainder is too small.
pub fn split_point(fetched: u64, to: u64, min_part_size: u64) -> Option<u64> {
    let remaining = (to + 1).checked_sub(fetched)?;
    if remaining < min_part_size.saturating_mul(2).max(2) {
        return None;
    }
    Some(fetched + remaining / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_cover(ranges: &[(u64, u64)], size: u64) {
        assert_eq!(ranges.first().unwrap().0, 0);
        assert_eq!(ranges.last().unwrap().1, size - 1);
        for w in ranges.windows(2) {
            assert_eq!(w[0].1 + 1, w[1].0, "ranges must be contiguous");
        }
    }

    #[test]
    fn splits_evenly() {
        let r = split_to_ranges(100, 1, 4);
        assert_eq!(r, vec![(0, 24), (25, 49), (50, 74), (75, 99)]);
    }

    #[test]
    fn distributes_remainder() {
        let r = split_to_ranges(10, 1, 3);
        assert_eq!(r, vec![(0, 3), (4, 6), (7, 9)]);
        check_cover(&r, 10);
    }

    #[test]
    fn respects_min_part_size() {
        let r = split_to_ranges(1000, 400, 8);
        assert_eq!(r.len(), 3);
        check_cover(&r, 1000);
    }

    #[test]
    fn tiny_file_single_part() {
        assert_eq!(split_to_ranges(1, 512, 8), vec![(0, 0)]);
        assert!(split_to_ranges(0, 512, 8).is_empty());
    }

    #[test]
    fn many_sizes_cover_exactly() {
        for size in [1u64, 2, 7, 511, 512, 513, 1 << 20, 123_456_789] {
            for parts in [1u64, 2, 3, 8, 32] {
                let r = split_to_ranges(size, 1024, parts);
                check_cover(&r, size);
                assert!(r.len() as u64 <= parts);
            }
        }
    }

    #[test]
    fn split_point_halves_remaining() {
        assert_eq!(split_point(0, 99, 10), Some(50));
        assert_eq!(split_point(90, 99, 10), None);
        assert_eq!(split_point(100, 99, 1), None);
    }

    #[test]
    fn non_resumable_is_one_part() {
        let p = initial_parts(Some(1000), false, 8, 1);
        assert_eq!(p, vec![Part::new(0, Some(999))]);
        assert_eq!(initial_parts(None, true, 8, 1), vec![Part::new(0, None)]);
    }
}
