//! File names: taking them from servers and links, making them safe, and finding free ones.
//!
//! Every name that comes from outside (servers, links, the browser extension) goes through
//! [`sanitize_file_name`], which makes sure that it is the name of one file and nothing else:
//! it never contains a separator, a drive, `..`, a control character or the name of a Windows
//! device. So a download can never be written outside its folder.

mod free;
mod safe;
mod server;

pub use free::unique_name;
pub(crate) use safe::{HARMLESS, is_shown_by_explorer};
pub use safe::{sanitize_file_name, validate_folder};
pub use server::{from_content_disposition, from_url};

/// The name of a file when nothing better is known.
const FALLBACK_NAME: &str = "download";

/// The best name for a download, made safe: what the server says (`Content-Disposition`), or
/// the end of the address after redirects, or the end of the link.
pub fn choose_name(content_disposition: Option<&str>, final_url: &str, original_url: &str) -> String {
    let name = content_disposition
        .and_then(from_content_disposition)
        .or_else(|| from_url(final_url))
        .or_else(|| from_url(original_url))
        .unwrap_or_else(|| FALLBACK_NAME.to_owned());
    sanitize_file_name(&name)
}

/// The name with a number behind its stem: `a.txt` becomes `a (2).txt`.
pub(crate) fn numbered(name: &str, number: i64) -> String {
    let (stem, extension) = split_extension(name);
    format!("{stem} ({number}){extension}")
}

/// The stem and the extension with its dot: `a.txt` is `a` and `.txt`. A dot at the very start
/// does not begin an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_name_wins() {
        let (redirected, link) = ("https://cdn.example.com/x/real.zip?sig=1", "https://example.com/get/42");
        assert_eq!(choose_name(Some("attachment; filename=\"given.zip\""), redirected, link), "given.zip");
        assert_eq!(choose_name(Some("inline"), redirected, link), "real.zip");
        assert_eq!(choose_name(None, "https://cdn.example.com/", link), "42");
        assert_eq!(choose_name(None, "https://a.example/", "https://b.example/"), "download");
        assert_eq!(choose_name(Some("attachment; filename=\"..\\\\..\\\\evil.exe\""), redirected, link), "evil.exe");
    }

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("a.txt", 2), "a (2).txt");
        assert_eq!(numbered("a.tar.gz", 3), "a.tar (3).gz");
        assert_eq!(numbered(".profile", 1), ".profile (1)");
        assert_eq!(numbered("README", 1), "README (1)");
    }
}
