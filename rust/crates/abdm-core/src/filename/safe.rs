//! Making names and folders from outside safe.

use super::{FALLBACK_NAME, split_extension};
use crate::{Error, Result};
use std::path::{Component, Path, PathBuf};

const MAX_NAME_BYTES: usize = 200;
/// Longer "extensions" (with their dot) are part of the name.
const MAX_EXTENSION_BYTES: usize = 16;
/// With this at its end, a file means nothing to Windows Explorer. Whoever wants it can take it off.
pub(crate) const HARMLESS: &str = ".download";

/// Turn any text into the name of one file that is safe on Windows, macOS and Linux.
pub fn sanitize_file_name(raw: &str) -> String {
    // Of a path, only the last part is the name.
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last.chars().map(|c| if is_unsafe(c) { '_' } else { c }).collect();
    // Only what is left after cutting counts: it could be a special name that was not one before.
    let name = shortened(without_loose_ends(cleaned.trim()));
    if name.is_empty() {
        FALLBACK_NAME.to_owned()
    } else if is_windows_device(&name) || is_read_by_explorer(&name) || is_work_folder(&name) {
        format!("_{name}")
    } else if is_shown_by_explorer(&name) {
        format!("{name}{HARMLESS}")
    } else {
        name
    }
}

/// Accept only a complete path without `..`.
pub fn validate_folder(folder: &Path) -> Result<PathBuf> {
    if !folder.is_absolute() {
        return Err(Error::InvalidArgument(format!("download folder must be an absolute path: {}", folder.display())));
    }
    if folder.components().any(|part| part == Component::ParentDir) {
        return Err(Error::InvalidArgument("download folder must not contain '..'".into()));
    }
    Ok(folder.to_path_buf())
}

fn is_unsafe(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
        || c.is_control()
        // These change the direction of writing: "photo<202E>gpj.exe" would look like "photoexe.jpg".
        || matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        // These begin a new line: of "photo.jpg<2028>.exe", a window only shows "photo.jpg".
        || matches!(c, '\u{2028}' | '\u{2029}')
        // Nobody can see these. (Neither U+200C and U+200D, but Persian and Hindi words and many
        // emoji are wrong without them, and they hide nothing.)
        || matches!(c, '\u{00AD}' | '\u{180E}' | '\u{200B}' | '\u{2060}'..='\u{2064}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}')
}

/// The app puts downloads together in folders like `.abdm-media-7`. One that comes out of an
/// archive must not be taken for the app's own: a program in it could be started by yt-dlp.
fn is_work_folder(name: &str) -> bool {
    name.get(..".abdm-".len()).is_some_and(|start| start.eq_ignore_ascii_case(".abdm-"))
}

/// Without the dots and spaces at the end, which Windows drops without a word.
fn without_loose_ends(name: &str) -> &str {
    name.trim_end_matches(['.', ' '])
}

/// Names of devices, which Windows opens instead of a file, with any extension.
fn is_windows_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    // Windows reads the small ¹ ² ³ as digits here too.
    let number = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).unwrap_or_default();
    let mut chars = number.chars();
    matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// Files that Windows Explorer reads by itself when a folder is opened. A downloaded
/// `desktop.ini`, for example, can point the folder's icon at a network share, which then gets
/// the user's login hash.
fn is_read_by_explorer(name: &str) -> bool {
    ["desktop.ini", "autorun.inf", "folder.htt", "thumbs.db"].iter().any(|special| name.eq_ignore_ascii_case(special))
}

/// Files whose picture or contents Windows Explorer looks up as soon as it shows their folder. They
/// can name a server for that, which then gets the user's login hash, although nobody opened them.
/// Browsers do not save them under their own name either.
pub(crate) fn is_shown_by_explorer(name: &str) -> bool {
    const EXTENSIONS: [&str; 7] = ["lnk", "url", "scf", "library-ms", "searchconnector-ms", "search-ms", "local"];
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known))
}

/// Cut off the end of a name that is too long, but keep its extension.
fn shortened(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_owned();
    }
    let (stem, extension) = match split_extension(name) {
        (_, extension) if extension.len() > MAX_EXTENSION_BYTES => (name, ""),
        parts => parts,
    };
    let (kept, _) = stem.split_at(stem.floor_char_boundary(MAX_NAME_BYTES - extension.len()));
    without_loose_ends(&format!("{kept}{extension}")).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(names: &[(&str, &str)]) {
        for (raw, safe) in names {
            assert_eq!(sanitize_file_name(raw), *safe, "{raw}");
        }
    }

    #[test]
    fn a_name_never_leads_to_another_folder() {
        check(&[
            ("../../etc/passwd", "passwd"),
            ("..\\..\\Windows\\win.ini", "win.ini"),
            ("..", "download"),
            ("...", "download"),
            (" . . ", "download"),
            ("folder/", "download"),
            ("C:evil.exe", "C_evil.exe"),
            ("", "download"),
            ("  spaced.txt.  ", "spaced.txt"),
        ]);
    }

    #[test]
    fn windows_rules() {
        check(&[
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("nul .txt", "_nul .txt"),
            ("com1.log", "_com1.log"),
            ("COM¹.txt", "_COM¹.txt"),
            ("lpt³", "_lpt³"),
            ("conin$", "_conin$"),
            ("COM12.txt", "COM12.txt"),
            ("console.txt", "console.txt"),
            ("a<b>c:d\"e|f?g*h", "a_b_c_d_e_f_g_h"),
            ("tab\there\n.txt", "tab_here_.txt"),
            ("Desktop.ini", "_Desktop.ini"),
            ("autorun.inf", "_autorun.inf"),
            (".abdm-media-7", "_.abdm-media-7"),
            (".ABDM-hls-7.zip", "_.ABDM-hls-7.zip"),
            (".abd", ".abd"),
        ]);
    }

    #[test]
    fn files_that_explorer_looks_into_become_harmless() {
        check(&[
            ("report.lnk", "report.lnk.download"),
            ("Report.pdf.URL", "Report.pdf.URL.download"),
            ("x.scf. ", "x.scf.download"),
            ("Documents.library-ms", "Documents.library-ms.download"),
            ("a.searchConnector-ms", "a.searchConnector-ms.download"),
            ("app.exe.local", "app.exe.local.download"),
            ("report.lnk.download", "report.lnk.download"),
            ("lnk", "lnk"),
            ("my.url.txt", "my.url.txt"),
        ]);
        let long = sanitize_file_name(&format!("{}.lnk", "a".repeat(300)));
        assert_eq!(long, format!("{}.lnk.download", "a".repeat(196)));
    }

    #[test]
    fn extensions_cannot_be_disguised() {
        check(&[("photo\u{202E}gpj.exe", "photo_gpj.exe"), ("a\u{061C}b.txt", "a_b.txt"), ("a\u{2067}b\u{200F}.txt", "a_b_.txt")]);
        check(&[
            ("photo.jpg\u{2028}.exe", "photo.jpg_.exe"),
            ("photo.jpg\u{2029}.exe", "photo.jpg_.exe"),
            ("a\u{200B}b\u{FEFF}.txt", "a_b_.txt"),
        ]);
        check(&[("می\u{200C}خواهم.mp4", "می\u{200C}خواهم.mp4")]);
    }

    #[test]
    fn long_names_keep_their_extension() {
        let name = sanitize_file_name(&format!("{}.mkv", "é".repeat(300)));
        assert_eq!(name, format!("{}.mkv", "é".repeat(98)));
        let name = sanitize_file_name(&format!("{}.{}", "a".repeat(150), "b".repeat(150)));
        assert_eq!(name.len(), MAX_NAME_BYTES);
        // The cut leaves no space or dot at the end, and no special name either.
        assert_eq!(sanitize_file_name(&format!("{} {}", "a".repeat(199), "b".repeat(50))), "a".repeat(199));
        let name = sanitize_file_name(&format!("CON{}x.txt", " ".repeat(300)));
        assert!(name.starts_with("_CON ") && name.ends_with(" .txt"), "{name}");
    }

    #[test]
    fn folder_validation() {
        assert!(validate_folder(Path::new("relative/dir")).is_err());
        let folder = std::env::temp_dir();
        assert_eq!(validate_folder(&folder).unwrap(), folder);
        assert!(validate_folder(&folder.join("..").join("x")).is_err());
    }
}
