//! The names of archives.

use crate::filename::sanitize_file_name;

const EXTENSIONS: [&str; 13] =
    [".zip", ".7z", ".rar", ".tar", ".tgz", ".tbz", ".tbz2", ".txz", ".tzst", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"];

/// Whether a file with this name is an archive to extract. Of a RAR archive in several files
/// (`.part1.rar`) only the first one counts, so that the user is told once, and not for every
/// file, that Windows cannot put them together.
pub fn is_archive(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let first_or_only = name.strip_suffix(".rar").and_then(volume).is_none_or(|(_, number)| number == 1);
    first_or_only && EXTENSIONS.iter().any(|extension| name.ends_with(extension))
}

/// The name of the folder for an archive's contents: its own name without the extension
/// (`photos.tar.gz` becomes `photos`).
pub(super) fn folder_name(archive: &str) -> String {
    let lower = archive.to_ascii_lowercase();
    let stem = EXTENSIONS.iter().filter_map(|extension| lower.strip_suffix(extension)).min_by_key(|stem| stem.len()).unwrap_or(&lower);
    let stem = volume(stem).map_or(stem, |(stem, _)| stem);
    // The same letters as they were written: lower case has the same length here.
    let stem = archive.get(..stem.len()).unwrap_or(archive).trim();
    if stem.is_empty() { "archive".to_owned() } else { sanitize_file_name(stem) }
}

/// Split `name.part03` into `name` and 3.
fn volume(stem: &str) -> Option<(&str, u32)> {
    let (stem, number) = stem.rsplit_once(".part")?;
    let plausible = number.len() <= 4 && number.bytes().all(|b| b.is_ascii_digit());
    Some((stem, number.parse().ok().filter(|_| plausible)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_are_known_by_their_name() {
        for name in ["a.zip", "B.7Z", "c.rar", "d.tar.gz", "e.tgz", "f.part1.rar", "g.part01.rar", "h.tar", "i.part2.zip"] {
            assert!(is_archive(name), "{name}");
        }
        for name in ["a.exe", "b.part2.rar", "c.part02.rar", "d.gz", "e.zip.001", "f.r00", "zip"] {
            assert!(!is_archive(name), "{name}");
        }
    }

    #[test]
    fn folders_are_named_after_the_archive() {
        for (archive, folder) in [
            ("photos.tar.gz", "photos"),
            ("Photos 2026.TAR.GZ", "Photos 2026"),
            ("Game.part1.rar", "Game"),
            ("Übung.zip", "Übung"),
            ("x.zip", "x"),
            ("a.b.zip", "a.b"),
            (".zip", "archive"),
            ("nul.zip", "_nul"),
            (".abdm-media-7.zip", "_.abdm-media-7"),
        ] {
            assert_eq!(folder_name(archive), folder, "{archive}");
        }
    }
}
