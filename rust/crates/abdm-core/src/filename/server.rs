//! The names servers and links give a file.

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use percent_encoding::percent_decode_str;
use url::Url;

/// A longer `Content-Disposition` is not read: no name needs that much, and reading it could take
/// seconds.
const MAX_HEADER: usize = 4 * 1024;

/// The file name in a `Content-Disposition` header. The extended form (`filename*=`, RFC 5987)
/// wins over the plain one (`filename=`).
pub fn from_content_disposition(value: &str) -> Option<String> {
    if value.len() > MAX_HEADER {
        return None;
    }
    let (mut plain, mut extended) = (None, None);
    for (key, value) in parameters(value).filter_map(|parameter| parameter.split_once('=')) {
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "filename" => plain = not_blank(plain_name(value)).or(plain),
            "filename*" => extended = extended_name(value).and_then(not_blank).or(extended),
            _ => {}
        }
    }
    extended.or(plain)
}

/// The name at the end of a link's path.
pub fn from_url(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    let segment = url.path_segments()?.rfind(|segment| !segment.is_empty())?;
    not_blank(percent_decode_str(segment).decode_utf8_lossy().into_owned())
}

fn not_blank(name: String) -> Option<String> {
    (!name.trim().is_empty()).then_some(name)
}

/// The parameters of a header: what is between the `;` that are not inside double quotes.
fn parameters(value: &str) -> impl Iterator<Item = &str> {
    let (mut quoted, mut escaped) = (false, false);
    value.split(move |c| {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' => return !quoted,
            _ => {}
        }
        false
    })
}

/// `"name"`, as it is or in one of the encodings that servers use although they should not.
fn plain_name(value: &str) -> String {
    let name = decode_words(&unquote(value));
    match percent_decode_str(&name).decode_utf8() {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => name,
    }
}

/// `charset'language'percent-encoded%20name`.
fn extended_name(value: &str) -> Option<String> {
    let (charset, value) = value.split_once('\'')?;
    let (_language, name) = value.split_once('\'')?;
    decode_charset(charset, percent_decode_str(name.trim_matches('"')).collect())
}

/// Take off the quotes, and the backslashes that make the character after them plain text.
fn unquote(value: &str) -> String {
    let Some(inner) = ['"', '\''].into_iter().find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote)) else {
        return value.to_owned();
    };
    let mut chars = inner.chars();
    std::iter::from_fn(|| chars.next().and_then(|c| if c == '\\' { chars.next() } else { Some(c) })).collect()
}

/// Decode "encoded words" (`=?UTF-8?B?...?=`, RFC 2047), as mail programs write them.
fn decode_words(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, word)) = rest.split_once("=?") {
        out.push_str(before);
        if let Some((decoded, after)) = decode_word(word) {
            out.push_str(&decoded);
            rest = after;
        } else {
            out.push_str("=?");
            rest = word;
        }
    }
    out + rest
}

/// The text of the encoded word that `text` begins with (after its `=?`), and what follows it.
fn decode_word(text: &str) -> Option<(String, &str)> {
    let (charset, text) = text.split_once('?')?;
    let (encoding, text) = text.split_once('?')?;
    let (encoded, after) = text.split_once("?=")?;
    let bytes = match encoding {
        "B" | "b" => decode_base64(encoded)?,
        "Q" | "q" => decode_quoted(encoded),
        _ => return None,
    };
    Some((decode_charset(charset, bytes)?, after))
}

/// Base64 in either alphabet, with or without padding.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::RequireNone).with_decode_allow_trailing_bits(true),
    );
    let plain: String = text
        .chars()
        .filter(|c| *c != '=' && !c.is_ascii_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    LENIENT.decode(plain).ok()
}

/// The "Q" encoding: `=E4` is the byte E4, and `_` is a space.
fn decode_quoted(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        rest = after;
        out.push(match first {
            b'_' => b' ',
            b'=' => match after.split_first_chunk().and_then(|(digits, after)| Some((hex_byte(*digits)?, after))) {
                Some((byte, after)) => {
                    rest = after;
                    byte
                }
                None => first,
            },
            _ => first,
        });
    }
    out
}

fn hex_byte(digits: [u8; 2]) -> Option<u8> {
    u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()
}

/// UTF-8, or else ISO-8859-1, whose bytes are the first 256 characters of Unicode.
fn decode_charset(charset: &str, bytes: Vec<u8>) -> Option<String> {
    if charset.eq_ignore_ascii_case("utf-8") { String::from_utf8(bytes).ok() } else { Some(bytes.into_iter().map(char::from).collect()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_variants() {
        for (header, name) in [
            ("attachment; filename=\"a b.zip\"", Some("a b.zip")),
            ("attachment; filename=plain.txt", Some("plain.txt")),
            ("attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E2%82%AC%20rates.txt", Some("€ rates.txt")),
            ("attachment; filename*=iso-8859-1'en'%A3%20rates.txt", Some("£ rates.txt")),
            ("attachment; filename=\"semi;colon.txt\"", Some("semi;colon.txt")),
            ("attachment; filename=\"say \\\"hi\\\"; bye.txt\"", Some("say \"hi\"; bye.txt")),
            ("attachment; filename='single.txt'", Some("single.txt")),
            ("attachment; filename=\"percent%20encoded.txt\"", Some("percent encoded.txt")),
            ("attachment; filename=\"100%.txt\"", Some("100%.txt")),
            ("attachment; filename=\"=?UTF-8?B?w6TDtsO8LnR4dA==?=\"", Some("äöü.txt")),
            ("attachment; FILENAME = \"case.txt\"", Some("case.txt")),
            ("attachment; filename=\"\"", None),
            ("attachment; filename*=UTF-8''%FF%FE", None),
            ("inline", None),
            ("", None),
        ] {
            assert_eq!(from_content_disposition(header).as_deref(), name, "{header}");
        }
    }

    #[test]
    fn a_header_has_a_reasonable_length() {
        let header = |length: usize| format!("attachment; filename=\"{}\"", "a".repeat(length));
        assert_eq!(from_content_disposition(&header(4000)).unwrap().len(), 4000);
        assert_eq!(from_content_disposition(&header(MAX_HEADER)), None);
    }

    #[test]
    fn encoded_words() {
        for (text, decoded) in [
            ("=?utf-8?q?a_b=C3=A4.txt?=", "a bä.txt"),
            ("=?ISO-8859-1?Q?=A3.txt?=", "£.txt"),
            ("=?UTF-8?B?w6Q?= and =?UTF-8?B?w6Q=?=", "ä and ä"),
            ("=?UTF-8?B?_-8?=", "=?UTF-8?B?_-8?="),
            ("=?UTF-8?X?abc?=", "=?UTF-8?X?abc?="),
            ("=?UTF-8?Q?50=?=", "50="),
            ("=?unfinished", "=?unfinished"),
        ] {
            assert_eq!(decode_words(text), decoded, "{text}");
        }
        assert_eq!(decode_base64("_-8"), Some(vec![0xFF, 0xEF]), "the alphabet for links");
        assert_eq!(decode_base64("w6Q="), decode_base64("w6Q"));
        assert_eq!(decode_base64("w"), None);
        assert_eq!(decode_base64("a*b="), None);
    }

    #[test]
    fn url_names() {
        assert_eq!(from_url("https://x.com/a/b/file%20name.iso?x=1").as_deref(), Some("file name.iso"));
        assert_eq!(from_url("https://x.com/dir/").as_deref(), Some("dir"));
        assert_eq!(from_url("https://x.com/").as_deref(), None);
        assert_eq!(from_url("not a link"), None);
    }
}
