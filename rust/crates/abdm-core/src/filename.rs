//! File names: taking them from servers and links, and making them safe.
//!
//! Every name that comes from outside (server headers, links, browser extensions,
//! API callers) goes through [`sanitize_file_name`], which guarantees the result is
//! a single path component: it can never contain separators, `..`, drive prefixes,
//! control characters or Windows device names, so a download can never be written
//! outside its folder.

use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};

const MAX_NAME_BYTES: usize = 200;
const FALLBACK_NAME: &str = "download";

/// Extract the file name from a `Content-Disposition` header value.
/// Prefers RFC 6266/5987 `filename*=` over `filename=`.
pub fn from_content_disposition(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    let mut extended: Option<String> = None;
    for param in split_params(value) {
        let Some((key, val)) = param.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "filename*" => {
                // charset'lang'percent-encoded
                let mut it = val.splitn(3, '\'');
                let (charset, _lang, enc) = (it.next()?, it.next(), it.next());
                let Some(enc) = enc else { continue };
                let bytes: Vec<u8> = percent_decode_str(enc.trim_matches('"')).collect();
                let decoded = if charset.eq_ignore_ascii_case("utf-8") {
                    String::from_utf8(bytes).ok()
                } else {
                    // ISO-8859-1 maps byte-for-byte to Unicode code points.
                    Some(bytes.iter().map(|&b| b as char).collect())
                };
                if let Some(d) = decoded.filter(|d| !d.trim().is_empty()) {
                    extended = Some(d);
                }
            }
            "filename" => {
                let unquoted = unquote(val);
                let decoded = decode_rfc2047(&unquoted);
                // Many servers percent-encode plain `filename=` too.
                let decoded = if decoded.contains('%') {
                    percent_decode_str(&decoded).decode_utf8().map(|c| c.into_owned()).unwrap_or(decoded)
                } else {
                    decoded
                };
                if !decoded.trim().is_empty() {
                    plain = Some(decoded);
                }
            }
            _ => {}
        }
    }
    extended.or(plain)
}

/// Split header parameters on `;`, respecting double quotes.
fn split_params(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut in_quotes, mut escaped) = (0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                out.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && (v.starts_with('"') && v.ends_with('"') || v.starts_with('\'') && v.ends_with('\'')) {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        v.to_string()
    }
}

/// Decode RFC 2047 encoded words (`=?UTF-8?B?...?=`), as some mail servers send them.
fn decode_rfc2047(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let decoded = (|| {
            let mut segs = after.splitn(3, '?');
            let charset = segs.next()?;
            let enc = segs.next()?;
            let tail = segs.next()?;
            let end = tail.find("?=")?;
            let text = &tail[..end];
            let bytes = match enc.to_ascii_uppercase().as_str() {
                "B" => base64_decode(text)?,
                "Q" => q_decode(text),
                _ => return None,
            };
            let s = if charset.eq_ignore_ascii_case("utf-8") {
                String::from_utf8(bytes).ok()?
            } else {
                bytes.iter().map(|&b| b as char).collect()
            };
            Some((s, charset.len() + enc.len() + end + 4))
        })();
        match decoded {
            Some((s, consumed)) => {
                out.push_str(&s);
                rest = &after[consumed..];
            }
            None => {
                out.push_str("=?");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn q_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' && i + 3 <= b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'_' { b' ' } else { b[i] });
        i += 1;
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = s.bytes().filter(|&c| c != b'=' && !c.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let n = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        for i in 0..n {
            out.push((acc >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

/// Name from the last non-empty path segment of a URL.
pub fn from_url(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    let seg = url.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_decode_str(seg).decode_utf8_lossy().into_owned();
    (!decoded.trim().is_empty()).then_some(decoded)
}

/// Make any string a safe single-component file name for Windows, macOS and Linux.
pub fn sanitize_file_name(raw: &str) -> String {
    // Keep only the last component if a path was sent.
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name: String = last
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            // Unicode bidi overrides can disguise extensions (e.g. "exe.txt" shown reversed).
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}' => '_',
            c => c,
        })
        .collect();
    // Windows silently strips trailing dots and spaces; leading/trailing whitespace is confusing.
    name = name.trim().trim_end_matches(['.', ' ']).to_string();
    if name.chars().all(|c| c == '.') {
        name.clear();
    }
    if is_windows_reserved(&name) || is_shell_special(&name) {
        name.insert(0, '_');
    }
    if name.len() > MAX_NAME_BYTES {
        name = truncate_keep_extension(&name, MAX_NAME_BYTES);
    }
    if name.is_empty() {
        FALLBACK_NAME.to_string()
    } else {
        name
    }
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    // Windows reads the small ¹ ² ³ as digits here too.
    let number = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).unwrap_or_default();
    let mut chars = number.chars();
    matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// Files Windows Explorer reads by itself when a folder is opened: a downloaded
/// `desktop.ini` can point the folder's icon at a network share and leak your login hash.
fn is_shell_special(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "desktop.ini" | "autorun.inf" | "folder.htt" | "thumbs.db")
}

fn truncate_keep_extension(name: &str, max: usize) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 16 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut budget = max.saturating_sub(ext.len());
    while !stem.is_char_boundary(budget.min(stem.len())) {
        budget -= 1;
    }
    format!("{}{}", &stem[..budget.min(stem.len())], ext)
}

/// Pick the best name for a download from what we know, sanitized.
pub fn choose_name(content_disposition: Option<&str>, final_url: &str, original_url: &str) -> String {
    let raw = content_disposition
        .and_then(from_content_disposition)
        .or_else(|| from_url(final_url))
        .or_else(|| from_url(original_url))
        .unwrap_or_else(|| FALLBACK_NAME.to_string());
    sanitize_file_name(&raw)
}

/// Return `name` or `name (1).ext`, `name (2).ext`, ... so that neither the final file nor
/// its temp file exists in `folder` and `taken` does not already contain it.
pub fn unique_name(folder: &Path, name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let exists = |n: &str| taken(n) || folder.join(n).exists() || folder.join(format!("{n}.abdm-part")).exists();
    if !exists(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000 {
        let candidate = format!("{stem} ({n}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{stem} ({}){ext}", crate::model::now_millis())
}

/// Ensure `folder` is absolute and contains no `..` components.
pub fn validate_folder(folder: &Path) -> crate::Result<PathBuf> {
    if !folder.is_absolute() {
        return Err(crate::Error::InvalidArgument(format!("download folder must be an absolute path: {}", folder.display())));
    }
    if folder.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(crate::Error::InvalidArgument("download folder must not contain '..'".into()));
    }
    Ok(folder.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_variants() {
        assert_eq!(from_content_disposition("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(from_content_disposition("attachment; filename=plain.txt").as_deref(), Some("plain.txt"));
        assert_eq!(
            from_content_disposition("attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E2%82%AC%20rates.txt").as_deref(),
            Some("€ rates.txt")
        );
        assert_eq!(from_content_disposition("attachment; filename*=iso-8859-1'en'%A3%20rates.txt").as_deref(), Some("£ rates.txt"));
        assert_eq!(from_content_disposition("attachment; filename=\"semi;colon.txt\"").as_deref(), Some("semi;colon.txt"));
        assert_eq!(from_content_disposition("attachment; filename=\"=?UTF-8?B?w6TDtsO8LnR4dA==?=\"").as_deref(), Some("äöü.txt"));
        assert_eq!(from_content_disposition("inline").as_deref(), None);
    }

    #[test]
    fn url_names() {
        assert_eq!(from_url("https://x.com/a/b/file%20name.iso?x=1").as_deref(), Some("file name.iso"));
        assert_eq!(from_url("https://x.com/dir/").as_deref(), Some("dir"));
        assert_eq!(from_url("https://x.com/").as_deref(), None);
    }

    #[test]
    fn sanitize_blocks_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("..\\..\\Windows\\win.ini"), "win.ini");
        assert_eq!(sanitize_file_name(".."), "download");
        assert_eq!(sanitize_file_name("..."), "download");
        assert_eq!(sanitize_file_name("C:evil.exe"), "C_evil.exe");
        assert_eq!(sanitize_file_name(""), "download");
        assert_eq!(sanitize_file_name("  spaced.txt.  "), "spaced.txt");
    }

    #[test]
    fn sanitize_windows_rules() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.log"), "_com1.log");
        assert_eq!(sanitize_file_name("COM¹.txt"), "_COM¹.txt");
        assert_eq!(sanitize_file_name("lpt³"), "_lpt³");
        assert_eq!(sanitize_file_name("COM12.txt"), "COM12.txt");
        assert_eq!(sanitize_file_name("a\u{061C}b.txt"), "a_b.txt");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("a<b>c:d\"e|f?g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(sanitize_file_name("tab\there\n.txt"), "tab_here_.txt");
        assert_eq!(sanitize_file_name("photo\u{202E}gpj.exe"), "photo_gpj.exe");
        assert_eq!(sanitize_file_name("Desktop.ini"), "_Desktop.ini");
        assert_eq!(sanitize_file_name("autorun.inf"), "_autorun.inf");
    }

    #[test]
    fn sanitize_truncates_long_names_keeping_extension() {
        let long = format!("{}.mkv", "é".repeat(300));
        let s = sanitize_file_name(&long);
        assert!(s.len() <= 200);
        assert!(s.ends_with(".mkv"));
    }

    #[test]
    fn unique_name_appends_counter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::write(dir.path().join("a (1).txt.abdm-part"), b"x").unwrap();
        assert_eq!(unique_name(dir.path(), "a.txt", &|_| false), "a (2).txt");
        assert_eq!(unique_name(dir.path(), "b.txt", &|n| n == "b.txt"), "b (1).txt");
    }

    #[test]
    fn folder_validation() {
        assert!(validate_folder(Path::new("relative/dir")).is_err());
        let abs = std::env::temp_dir();
        assert!(validate_folder(&abs).is_ok());
        assert!(validate_folder(&abs.join("..").join("x")).is_err());
    }
}
