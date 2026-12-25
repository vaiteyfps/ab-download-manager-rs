//! What the extension and scripts send: the JSON of the original app.

use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

/// So many links fit into the window that shows them.
const MAX_ITEMS: usize = 500;
const MAX_LINK_LENGTH: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;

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
    /// The address.
    pub link: String,
    /// The headers the browser would send, with its cookies.
    #[serde(default, deserialize_with = "null_is_empty")]
    pub headers: BTreeMap<String, String>,
    /// The page the link was on.
    #[serde(default)]
    pub download_page: Option<String>,
    /// The file name the browser would use.
    #[serde(default)]
    pub suggested_name: Option<String>,
}

fn null_is_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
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
    /// There were too many.
    pub too_many: usize,
}

/// Links from the browser.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddDownloadsRequest {
    /// The links.
    pub items: Vec<DownloadSource>,
    /// How they are to be added.
    #[serde(default)]
    pub options: AddOptions,
    /// The same for every try to send this request (see
    /// [`RecentRequests`](crate::RecentRequests)).
    #[serde(default)]
    pub request_id: Option<String>,
    /// What was left out of the links.
    #[serde(skip)]
    pub left_out: LeftOut,
}

/// The two forms of an [`AddDownloadsRequest`].
#[derive(Deserialize)]
#[serde(untagged)]
enum AddBody {
    Full(AddDownloadsRequest),
    /// The older one: only the list of links.
    Links(Vec<DownloadSource>),
}

/// Read and check the JSON of an [`AddDownloadsRequest`]: the body of `/add`, which is also
/// what an `abdm://add` link carries. A link that cannot be used, one that is there twice and what
/// is too much are left out, because the user wants the others.
pub fn parse_add_request(json: &str) -> Result<AddDownloadsRequest, &'static str> {
    let body = serde_json::from_str(json).or_else(|_| serde_json::from_str(&without_half_characters(json)));
    let mut request = match body.map_err(|_| "invalid request body")? {
        AddBody::Full(request) => request,
        AddBody::Links(items) => {
            AddDownloadsRequest { items, options: AddOptions::default(), request_id: None, left_out: LeftOut::default() }
        }
    };
    let count = request.items.len();
    let mut seen = HashSet::new();
    request.items.retain(|item| item.is_within_limits() && seen.insert(item.link.clone()));
    let usable = request.items.len();
    request.items.truncate(MAX_ITEMS);
    request.left_out = LeftOut { unusable: count - usable, too_many: usable - request.items.len() };
    if request.items.len() < count {
        tracing::warn!("left out {} of {count} links", count - request.items.len());
    }
    if request.items.is_empty() { Err("no usable links") } else { Ok(request) }
}

/// The same JSON with `\ufffd` in place of every half of a character. Pages cut off long titles,
/// also in the middle of an emoji, and browsers then write its first half (`\ud83d`).
fn without_half_characters(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some((before, escape)) = rest.split_once('\\') {
        out.push_str(before);
        let after = escape.get(5..).unwrap_or_default();
        let kept = match (utf16_unit(escape), after.strip_prefix('\\').and_then(utf16_unit)) {
            (Some(0xD800..=0xDBFF), Some(0xDC00..=0xDFFF)) => 11,
            (Some(0xD800..=0xDFFF), _) => {
                out.push_str("\\ufffd");
                rest = after;
                continue;
            }
            // What follows the backslash belongs to it, also another backslash.
            _ => escape.chars().next().map_or(0, char::len_utf8),
        };
        let (kept, after) = escape.split_at(kept);
        out.push('\\');
        out.push_str(kept);
        rest = after;
    }
    out + rest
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
    let task: NewDownloadTask = serde_json::from_str(json).map_err(|_| "invalid request body")?;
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
        assert!(!log.contains("hunter2") && !log.contains("session"), "{log}");
    }
}
