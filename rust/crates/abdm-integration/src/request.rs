//! What the extension and scripts send: the JSON of the original app.
//!
//! It is read straight into the types below, and what is over a limit is skipped on the way
//! instead of being collected first.

use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

/// Hundreds of links, each with the cookies of its site. The native-messaging host takes as much.
pub(crate) const MAX_BODY: usize = 4 * 1024 * 1024;

/// So many links fit into the window that shows them.
const MAX_ITEMS: usize = 500;
const MAX_LINK_LENGTH: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;

/// Only for distinguishing duplicates from excess links in the summary. Remember at
/// most one more list and 64 KiB of its text, even if the body has many tiny links.
const MAX_OVERFLOW_BYTES: usize = 64 * 1024;

/// What a link leads to. In JSON it is a text; upper and lower case are the same.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub enum SourceKind {
    /// A file (`http`, also when nothing is said).
    #[default]
    Http,
    /// A video stream (`hls`).
    Hls,
    /// Something this app does not know.
    Unsupported,
}

impl From<String> for SourceKind {
    fn from(name: String) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "http" => Self::Http,
            "hls" => Self::Hls,
            _ => Self::Unsupported,
        }
    }
}

/// One link.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSource {
    /// What it leads to.
    #[serde(rename = "type", default)]
    pub kind: SourceKind,
    /// The address. Empty if it was too long.
    #[serde(deserialize_with = "link")]
    pub link: String,
    /// The headers the browser would send, with its cookies.
    #[serde(default, deserialize_with = "headers")]
    pub headers: BTreeMap<String, String>,
    /// The page the link was on.
    #[serde(default)]
    pub download_page: Option<String>,
    /// The file name the browser would use.
    #[serde(default)]
    pub suggested_name: Option<String>,
}

/// A link. One that is too long is not kept (see [`DownloadSource::is_within_limits`]).
fn link<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    struct Link;

    impl Visitor<'_> for Link {
        type Value = String;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a link")
        }

        fn visit_str<E: Error>(self, link: &str) -> Result<String, E> {
            Ok(if link.len() <= MAX_LINK_LENGTH { link.to_owned() } else { String::new() })
        }
    }

    deserializer.deserialize_str(Link)
}

/// Headers, where `null` is none at all. Of too many, one more than allowed is kept (see
/// [`DownloadSource::is_within_limits`]).
fn headers<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error> {
    struct Headers;

    impl<'de> Visitor<'de> for Headers {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("headers or null")
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_map(self)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut headers = BTreeMap::new();
            while headers.len() <= MAX_HEADERS
                && let Some((name, value)) = map.next_entry()?
            {
                headers.insert(name, value);
            }
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(headers)
        }
    }

    deserializer.deserialize_option(Headers)
}

impl fmt::Debug for DownloadSource {
    /// Without the link and the headers: tokens and cookies do not belong in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadSource").field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl DownloadSource {
    fn is_within_limits(&self) -> bool {
        (1..=MAX_LINK_LENGTH).contains(&self.link.len()) && self.headers.len() <= MAX_HEADERS
    }
}

/// How the links of an [`AddDownloadsRequest`] are to be added.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AddOptions {
    /// Add them without showing them to the user first.
    pub silent_add: bool,
    /// Start them right away (only with `silent_add`).
    pub silent_start: bool,
}

/// How many links of a request are missing among its [`items`](AddDownloadsRequest::items).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// They cannot be used, or were there twice.
    pub unusable: usize,
    /// There were too many. This includes repeats of excess links we stopped tracking.
    pub too_many: usize,
}

/// Links from the browser.
#[derive(Debug, Clone)]
pub struct AddDownloadsRequest {
    /// The links.
    pub items: Vec<DownloadSource>,
    /// How they are to be added.
    pub options: AddOptions,
    /// The same for every try to send this request (see
    /// [`RecentRequests`](crate::RecentRequests)).
    pub request_id: Option<String>,
    /// What was left out of the links.
    pub left_out: LeftOut,
}

/// The JSON of an [`AddDownloadsRequest`].
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FullBody {
    items: Links,
    #[serde(default)]
    options: AddOptions,
    #[serde(default)]
    request_id: Option<String>,
}

/// The same, or the older form: only the list of links.
struct AddBody(FullBody);

impl<'de> Deserialize<'de> for AddBody {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Body;

        impl<'de> Visitor<'de> for Body {
            type Value = AddBody;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a request or a list of links")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<AddBody, A::Error> {
                FullBody::deserialize(MapAccessDeserializer::new(map)).map(AddBody)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, list: A) -> Result<AddBody, A::Error> {
                Ok(AddBody(FullBody { items: Links::read(list)?, options: AddOptions::default(), request_id: None }))
            }
        }

        deserializer.deserialize_any(Body)
    }
}

/// The first links that can be used, and how many others there were.
#[derive(Default)]
struct Links {
    items: Vec<DownloadSource>,
    left_out: LeftOut,
}

impl Links {
    fn read<'de, A: SeqAccess<'de>>(mut list: A) -> Result<Self, A::Error> {
        let (mut links, mut seen) = (Self::default(), HashSet::new());
        let mut remaining = MAX_OVERFLOW_BYTES;
        while let Some(item) = list.next_element::<DownloadSource>()? {
            if !item.is_within_limits() || seen.contains(&item.link) {
                links.left_out.unusable += 1;
            } else if links.items.len() < MAX_ITEMS {
                seen.insert(item.link.clone());
                links.items.push(item);
            } else {
                // The first MAX_ITEMS entries in seen belong to accepted downloads.
                // Never evict those or let a long tail grow the set without a bound.
                if seen.len() < 2 * MAX_ITEMS && item.link.len() <= remaining {
                    remaining -= item.link.len();
                    seen.insert(item.link);
                }
                links.left_out.too_many += 1;
            }
        }
        Ok(links)
    }
}

impl<'de> Deserialize<'de> for Links {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct List;

        impl<'de> Visitor<'de> for List {
            type Value = Links;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of links")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, list: A) -> Result<Links, A::Error> {
                Links::read(list)
            }
        }

        deserializer.deserialize_seq(List)
    }
}

const TOO_LARGE: &str = "the request is too large";
const INVALID: &str = "invalid request body";

/// Read JSON that somebody sent. The errors never say what was in it.
fn read<'a, T: Deserialize<'a>>(json: &'a str) -> Result<T, &'static str> {
    if json.len() > MAX_BODY {
        return Err(TOO_LARGE);
    }
    serde_json::from_str(json).map_err(|_| INVALID)
}

/// Read and check the JSON of an [`AddDownloadsRequest`]: the body of `/add`, which is also
/// what an `abdm://add` link carries. A link that cannot be used, one that is there twice and what
/// is too much are left out, because the user wants the others.
pub fn parse_add_request(json: &str) -> Result<AddDownloadsRequest, &'static str> {
    let body = match read(json) {
        // Only this can be repaired, and only if there is something to repair.
        Err(INVALID) => read(&without_half_characters(json).ok_or(INVALID)?),
        body => body,
    };
    let AddBody(FullBody { items: Links { items, left_out }, options, request_id }) = body?;
    let missing = left_out.unusable + left_out.too_many;
    if missing > 0 {
        tracing::warn!("left out {missing} of {} links", items.len() + missing);
    }
    if items.is_empty() { Err("no usable links") } else { Ok(AddDownloadsRequest { items, options, request_id, left_out }) }
}

/// The same JSON with `\ufffd` in place of every half of a character, if there is one. Pages cut
/// off long titles, also in the middle of an emoji, and browsers then write its first half
/// (`\ud83d`). The result is as long as before.
fn without_half_characters(json: &str) -> Option<String> {
    // Malformed input usually has nothing to repair. Copy only on the first replacement.
    let mut out = String::new();
    let mut uncopied = json;
    let mut rest = json;
    while let Some((_, escape)) = rest.split_once('\\') {
        let after = escape.get(5..).unwrap_or_default();
        let kept = match (utf16_unit(escape), after.strip_prefix('\\').and_then(utf16_unit)) {
            (Some(0xD800..=0xDBFF), Some(0xDC00..=0xDFFF)) => 11,
            (Some(0xD800..=0xDFFF), _) => {
                if out.is_empty() {
                    out.reserve(json.len());
                }
                // 'escape' is the suffix just after the backslash.
                out.push_str(uncopied.get(..uncopied.len() - escape.len() - 1)?);
                out.push_str("\\ufffd");
                uncopied = after;
                rest = after;
                continue;
            }
            // What follows the backslash belongs to it, also another backslash.
            _ => escape.chars().next().map_or(0, char::len_utf8),
        };
        rest = escape.get(kept..)?;
    }
    (!out.is_empty()).then(|| out + uncopied)
}

/// The number in `uXXXX`.
fn utf16_unit(escape: &str) -> Option<u32> {
    u32::from_str_radix(escape.strip_prefix('u')?.get(..4)?, 16).ok()
}

/// A complete download from a script, which is added without asking.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDownloadTask {
    /// The link.
    pub download_source: DownloadSource,
    /// Where the file goes.
    #[serde(default)]
    pub folder: Option<String>,
    /// The name of the file.
    #[serde(default)]
    pub name: Option<String>,
    /// The queue it belongs to.
    #[serde(default)]
    pub queue_id: Option<u64>,
    /// A category of the original app; this one goes by the kind of file.
    #[serde(default)]
    pub category_id: Option<u64>,
    /// Start the download right away.
    #[serde(default)]
    pub start_download: bool,
    /// Start its queue instead.
    #[serde(default)]
    pub start_queue: bool,
}

/// Read and check the JSON of a [`NewDownloadTask`].
pub(crate) fn parse_task(json: &str) -> Result<NewDownloadTask, &'static str> {
    let task: NewDownloadTask = read(json)?;
    if task.download_source.is_within_limits() { Ok(task) } else { Err("invalid item") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_of_the_extension() {
        let request = parse_add_request(
            r#"{"items":[{"type":"http","link":"https://x/a.zip","headers":{"Cookie":"a"},"downloadPage":"https://x/","suggestedName":"a.zip"}],
                "options":{"silentAdd":true},"requestId":"r1"}"#,
        )
        .unwrap();
        let item = &request.items[0];
        assert_eq!((item.kind, item.link.as_str()), (SourceKind::Http, "https://x/a.zip"));
        assert_eq!(item.headers["Cookie"], "a");
        assert_eq!((item.download_page.as_deref(), item.suggested_name.as_deref()), (Some("https://x/"), Some("a.zip")));
        assert!(request.options.silent_add && !request.options.silent_start);
        assert_eq!(request.request_id.as_deref(), Some("r1"));
    }

    #[test]
    fn a_bare_list_of_links_is_enough() {
        let request = parse_add_request(r#"[{"link":"https://x/a.zip","headers":null}]"#).unwrap();
        assert_eq!(request.items[0].kind, SourceKind::Http);
        assert!(request.items[0].headers.is_empty() && !request.options.silent_add && request.request_id.is_none());
    }

    #[test]
    fn kinds() {
        let kind = |name: &str| parse_add_request(&format!(r#"[{{"type":"{name}","link":"https://x/a"}}]"#)).unwrap().items[0].kind;
        assert_eq!((kind("http"), kind("HLS"), kind("magnet")), (SourceKind::Http, SourceKind::Hls, SourceKind::Unsupported));
        for wrong in ["1", "null"] {
            assert!(parse_add_request(&format!(r#"[{{"type":{wrong},"link":"https://x/a"}}]"#)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn limits() {
        let usable = |json: &str| parse_add_request(json).map(|request| request.items.len());
        let links = |count: usize| {
            let list: Vec<String> = (0..count).map(|number| format!(r#"{{"link":"https://x/{number}"}}"#)).collect();
            format!("[{}]", list.join(","))
        };
        assert_eq!((usable(&links(MAX_ITEMS)), usable(&links(MAX_ITEMS + 1))), (Ok(MAX_ITEMS), Ok(MAX_ITEMS)));
        assert_eq!(parse_add_request(&links(MAX_ITEMS + 7)).unwrap().left_out, LeftOut { unusable: 0, too_many: 7 });
        assert_eq!(usable("[]"), Err("no usable links"));
        assert_eq!(usable("{oops"), Err("invalid request body"));

        let link = |length: usize| format!(r#"[{{"link":"{}"}}]"#, "x".repeat(length));
        assert_eq!(usable(&link(MAX_LINK_LENGTH)), Ok(1));
        assert_eq!(usable(&link(MAX_LINK_LENGTH + 1)), Err("no usable links"));
        assert_eq!(usable(&link(0)), Err("no usable links"));

        let headers = |count: usize| {
            let list: Vec<String> = (0..count).map(|number| format!(r#""X-{number}":"1""#)).collect();
            format!(r#"[{{"link":"https://x/a","headers":{{{}}}}}]"#, list.join(","))
        };
        assert_eq!(usable(&headers(MAX_HEADERS)), Ok(1));
        assert_eq!(usable(&headers(MAX_HEADERS + 1)), Err("no usable links"));
    }

    /// What is too much is counted, but not kept.
    #[test]
    fn what_is_left_out_is_counted() {
        let list = |numbers: &[usize]| {
            let list: Vec<String> = numbers.iter().map(|number| format!(r#"{{"link":"https://x/{number}"}}"#)).collect();
            format!(r#"[{{"link":""}},{}]"#, list.join(","))
        };
        // One link is there twice among those that are kept, one among the others, and one in both.
        let mut numbers: Vec<usize> = (0..MAX_ITEMS + 7).collect();
        numbers.insert(3, 1);
        numbers.extend([MAX_ITEMS + 2, 5]);
        for json in [list(&numbers), format!(r#"{{"requestId":"r1","items":{}}}"#, list(&numbers))] {
            let request = parse_add_request(&json).unwrap();
            assert_eq!(request.left_out, LeftOut { unusable: 4, too_many: 7 });
            let kept = request.items.into_iter().map(|item| item.link);
            assert!(kept.eq((0..MAX_ITEMS).map(|number| format!("https://x/{number}"))), "the first ones, in their order");
        }
    }

    #[test]
    fn overflow_tracking_stops_after_one_extra_page() {
        let links = (0..20_000).map(|i| format!(r#"{{"link":"https://x/{i}"}}"#)).collect::<Vec<_>>().join(",");
        // Repeat an accepted link, the last remembered overflow, and one past that budget.
        let more = [0, MAX_ITEMS * 2 - 1, MAX_ITEMS * 2].map(|i| format!(r#"{{"link":"https://x/{i}"}}"#)).join(",");
        for json in [format!("[{links},{more}]"), format!(r#"{{"items":[{links},{more}],"requestId":"batch"}}"#)] {
            let request = parse_add_request(&json).unwrap();
            assert_eq!(request.items.len(), MAX_ITEMS);
            assert!(request.items.iter().enumerate().all(|(i, item)| item.link == format!("https://x/{i}")));
            assert_eq!(request.left_out, LeftOut { unusable: 2, too_many: 20_000 - MAX_ITEMS + 1 });
        }
    }

    #[test]
    fn overflow_tracking_also_has_a_byte_limit() {
        let kept = (0..MAX_ITEMS).map(|i| format!(r#"{{"link":"{i}"}}"#)).collect::<Vec<_>>().join(",");
        // Four links of 16 KiB each take up the whole 64 KiB budget. Each character is two bytes.
        let extra = ["é", "ü", "ñ", "ø"].map(|c| format!(r#"{{"link":"{}"}}"#, c.repeat(MAX_LINK_LENGTH / 2)));
        let last = extra.last().unwrap();
        let json = format!(r#"[{kept},{},{last},{{"link":"z"}},{{"link":"z"}}]"#, extra.join(","));
        let request = parse_add_request(&json).unwrap();
        assert_eq!(request.left_out, LeftOut { unusable: 1, too_many: 6 });
    }

    #[test]
    fn too_many_headers_do_not_spoil_the_other_links() {
        let headers = |names: &mut dyn Iterator<Item = usize>| {
            let list: Vec<String> = names.map(|number| format!(r#""X-{number}":"{number}""#)).collect();
            format!("{{{}}}", list.join(","))
        };
        let (many, same) = (headers(&mut (0..5000)), headers(&mut (0..5000).map(|number| number % MAX_HEADERS)));
        let json = format!(
            r#"[{{"link":"https://x/a","headers":{many},"suggestedName":"a"}},{{"link":"https://x/b","headers":{same}}},{{"link":"https://x/c","headers":null}}]"#
        );
        let request = parse_add_request(&json).unwrap();
        let kept: Vec<_> = request.items.iter().map(|item| (item.link.as_str(), item.headers.len())).collect();
        assert_eq!(kept, [("https://x/b", MAX_HEADERS), ("https://x/c", 0)]);
        assert_eq!(request.left_out, LeftOut { unusable: 1, too_many: 0 });
        assert_eq!(parse_task(&format!(r#"{{"downloadSource":{{"link":"https://x/a","headers":{many}}}}}"#)).unwrap_err(), "invalid item");
    }

    #[test]
    fn lengths_are_counted_in_bytes() {
        let link = |text: &str| format!(r#"{{"link":"{text}"}}"#);
        let fits = "é".repeat(MAX_LINK_LENGTH / 2);
        assert_eq!(parse_add_request(&format!("[{}]", link(&fits))).unwrap().items[0].link, fits);
        assert_eq!(parse_add_request(&format!("[{}]", link(&format!("{fits}x")))).unwrap_err(), "no usable links");
        assert!(parse_task(&format!(r#"{{"downloadSource":{}}}"#, link(&fits))).is_ok());
        assert_eq!(parse_task(&format!(r#"{{"downloadSource":{}}}"#, link(&format!("{fits}x")))).unwrap_err(), "invalid item");

        // The second one has to be repaired first.
        for name in ["a", r"a \ud83d"] {
            let json = |title: &str| format!(r#"[{{"link":"https://x/a","suggestedName":"{name}","description":"{title}"}}]"#);
            let space = MAX_BODY - json("").len();
            let title = format!("{}{}", "é".repeat(space / 2), "x".repeat(space % 2));
            for (title, result) in [(&title[2..], Ok(1)), (&title, Ok(1)), (&format!("{title}x"), Err(TOO_LARGE))] {
                assert_eq!(parse_add_request(&json(title)).map(|request| request.items.len()), result);
            }
        }
        let task = r#"{"downloadSource":{"link":"https://x/b"}}"#;
        let spaces = " ".repeat(MAX_BODY - task.len());
        assert!(parse_task(&format!("{task}{spaces}")).is_ok());
        assert_eq!(parse_task(&format!("{task}{spaces} ")).unwrap_err(), TOO_LARGE);
    }

    #[test]
    fn only_whole_requests_are_read() {
        let item = r#"{"link":"https://x/a"}"#;
        for json in [
            &format!("[{item}] []"),
            &format!("[{item}"),
            &format!("[{item},]"),
            &format!(r#"{{"items":[{item}]}}x"#),
            &format!(r#"{{"items":{item}}}"#),
            &format!(r#"{{"items":[{item}],"items":[]}}"#),
            r#"{"options":{}}"#,
            r#"[{"headers":{}}]"#,
            r#"[{"link":"https://x/a","headers":[]}]"#,
            r#"[{"link":"https://x/a","headers":{"A":1}}]"#,
            r#""https://x/a""#,
            "null",
            "",
        ] {
            assert_eq!(parse_add_request(json).unwrap_err(), INVALID, "{json}");
        }
        assert_eq!(parse_task(&format!(r#"{{"downloadSource":{item}}} {{}}"#)).unwrap_err(), INVALID);
        // Only what the browser sends is repaired.
        assert_eq!(parse_task(r#"{"downloadSource":{"link":"https://x/a"},"name":"\ud83d"}"#).unwrap_err(), INVALID);
    }

    /// In a selection, a picture and its title lead to the same file, and a `data:` link is far too long.
    #[test]
    fn one_odd_link_does_not_spoil_the_others() {
        let data = format!("data:text/csv;base64,{}", "QUJD".repeat(MAX_LINK_LENGTH));
        let list = ["https://x/a.zip", &data, "https://x/a.zip", "https://x/b.zip"].map(|link| format!(r#"{{"link":"{link}"}}"#));
        let request = parse_add_request(&format!("[{}]", list.join(","))).unwrap();
        let links: Vec<&str> = request.items.iter().map(|item| item.link.as_str()).collect();
        assert_eq!(links, ["https://x/a.zip", "https://x/b.zip"]);
        assert_eq!(request.left_out, LeftOut { unusable: 2, too_many: 0 });
    }

    #[test]
    fn repair_preserves_the_text_between_unpaired_surrogates() {
        assert_eq!(without_half_characters(r#"{"broken":"\\ud800 \ud83d\ude00"} trailing"#), None);
        let mixed = r#"{"name":"é\\ud800\ud800\n\ud83d\ude00中\udfff!"}"#;
        let repaired = r#"{"name":"é\\ud800\ufffd\n\ud83d\ude00中\ufffd!"}"#;
        assert_eq!(without_half_characters(mixed).as_deref(), Some(repaired));
    }

    #[test]
    fn half_an_emoji_is_replaced() {
        for (json, text) in [
            (r"cats \ud83d", "cats \u{fffd}"),
            (r"\ud83d\ud83d\ude00 \ude00!", "\u{fffd}\u{1f600} \u{fffd}!"),
            (r"\\ud83d \ud83dx", "\\ud83d \u{fffd}x"),
        ] {
            let request = format!(r#"[{{"link":"https://x/a","description":"{json}","suggestedName":"{json}"}}]"#);
            assert_eq!(parse_add_request(&request).unwrap().items[0].suggested_name.as_deref(), Some(text), "{json}");
        }
    }

    #[test]
    fn downloads_from_scripts() {
        let task = parse_task(r#"{"downloadSource":{"type":"http","link":"https://x/b"},"folder":"C:/D","startDownload":true}"#).unwrap();
        assert!(task.start_download && !task.start_queue);
        assert_eq!((task.folder.as_deref(), task.queue_id), (Some("C:/D"), None));
        assert_eq!(parse_task(r#"{"downloadSource":{"link":""}}"#).unwrap_err(), "invalid item");
        assert_eq!(parse_task(r#"{"link":"https://x/b"}"#).unwrap_err(), "invalid request body");
    }

    #[test]
    fn secrets_stay_out_of_logs() {
        let request = parse_add_request(r#"[{"link":"https://x/a?token=hunter2","headers":{"Cookie":"session"}}]"#).unwrap();
        let log = format!("{request:?}");
        assert!(!log.contains("hunter2") && !log.contains("session"), "a secret is in the log");
    }
}
