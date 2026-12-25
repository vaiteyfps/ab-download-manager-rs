//! RAR archives that come in several files ("volumes": `.part1.rar`, or `.rar` and `.r00`).
//!
//! `tar.exe` reads one file only. Of a film that goes on in the next volume it writes the
//! beginning, fills up the rest with zeros, and reports success. So these are not extracted.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Why such an archive is not extracted.
pub(super) const IN_PARTS: &str =
    "it comes in several parts, which Windows' tar.exe cannot put together; when all of them are there, use a program like 7-Zip";

/// The first header of an archive is shorter than this.
const HEADER: u64 = 64;

/// Whether a file is only one part of a RAR archive.
pub(super) fn is_in_parts(archive: &Path) -> Result<bool, String> {
    let mut start = Vec::new();
    let read = File::open(archive).and_then(|file| file.take(HEADER).read_to_end(&mut start));
    read.map_err(|e| format!("the archive could not be read: {e}"))?;
    Ok(begins_a_volume(&start))
}

/// The same, by the first bytes of the file.
fn begins_a_volume(start: &[u8]) -> bool {
    if let Some(header) = start.strip_prefix(b"Rar!\x1a\x07\x00") {
        // RAR 4: a checksum (2 bytes), what it is, and flags. The lowest one means "volume".
        return matches!(header, [_, _, 0x73, flags, ..] if flags & 1 != 0);
    }
    let Some(header) = start.strip_prefix(b"Rar!\x1a\x07\x01\x00") else { return false };
    // RAR 5: a checksum (4 bytes), and numbers: the size, what it is (1), flags, the size of
    // extra data if the lowest flag is set, and the flags of the archive.
    let mut numbers = numbers(header.get(4..).unwrap_or_default()).skip(1);
    let (kind, flags) = (numbers.next(), numbers.next().unwrap_or(0));
    let archive = numbers.nth(usize::from(flags & 1 != 0)).unwrap_or(0);
    kind == Some(1) && archive & 1 != 0
}

/// The numbers in `data`: 7 bits in each byte, the lowest first, up to a byte without the
/// highest bit.
fn numbers(mut data: &[u8]) -> impl Iterator<Item = u64> {
    std::iter::from_fn(move || {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let (byte, rest) = data.split_first()?;
            data = rest;
            number |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(number);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_are_told_from_whole_archives() {
        let begins = |signature: &[u8], header: &[u8]| begins_a_volume(&[signature, header].concat());
        let (four, five) = (b"Rar!\x1a\x07\x00", b"Rar!\x1a\x07\x01\x00");
        assert!(begins(four, &[0xF1, 0xFB, 0x73, 0x01, 0x01, 13, 0]));
        assert!(!begins(four, &[0xCF, 0x90, 0x73, 0x00, 0x00, 13, 0]));
        assert!(begins(five, &[1, 2, 3, 4, 3, 1, 0, 1]), "the first volume");
        assert!(begins(five, &[1, 2, 3, 4, 4, 1, 0, 3, 1]), "the second one, with its number");
        assert!(begins(five, &[1, 2, 3, 4, 0x8a, 0, 1, 5, 6, 1]), "with extra data, and a size of two bytes");
        assert!(!begins(five, &[1, 2, 3, 4, 3, 1, 0, 0]) && !begins(five, &[1, 2, 3, 4, 10, 1, 5, 6, 0]));
        assert!(!begins(five, &[1, 2, 3, 4, 3, 4, 0, 1]), "the names are encrypted: tar.exe says that");
        for cut_off in [&b""[..], b"Rar!", b"Rar!\x1a\x07\x01\x00\x01\x02", b"PK\x03\x04"] {
            assert!(!begins_a_volume(cut_off));
        }
    }
}
