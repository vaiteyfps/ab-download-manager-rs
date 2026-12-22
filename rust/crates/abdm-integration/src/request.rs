//! What the extension and scripts send: the JSON of the original app.

use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::fmt;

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
/// what an `abdm://add` link carries.
pub fn parse_add_request(json: &str) -> Result<AddDownloadsRequest, &'static str> {
    let request = match serde_json::from_str(json).map_err(|_| "invalid request body")? {
        AddBody::Full(request) => request,
        AddBody::Links(items) => AddDownloadsRequest { items, options: AddOptions::default(), request_id: None },
    };
    if !(1..=MAX_ITEMS).contains(&request.items.len()) {
        return Err("invalid number of items");
    }
    if !request.items.iter().all(DownloadSource::is_within_limits) {
        return Err("invalid item");
    }
    Ok(request)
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
        let links = |count: usize| format!("[{}]", vec![r#"{"link":"https://x/a"}"#; count].join(","));
        assert!(parse_add_request(&links(MAX_ITEMS)).is_ok());
        assert_eq!(parse_add_request(&links(MAX_ITEMS + 1)).unwrap_err(), "invalid number of items");
        assert_eq!(parse_add_request("[]").unwrap_err(), "invalid number of items");
        assert_eq!(parse_add_request("{oops").unwrap_err(), "invalid request body");

        let link = |length: usize| format!(r#"[{{"link":"{}"}}]"#, "x".repeat(length));
        assert!(parse_add_request(&link(MAX_LINK_LENGTH)).is_ok());
        assert_eq!(parse_add_request(&link(MAX_LINK_LENGTH + 1)).unwrap_err(), "invalid item");
        assert_eq!(parse_add_request(&link(0)).unwrap_err(), "invalid item");

        let headers = |count: usize| {
            let list: Vec<String> = (0..count).map(|number| format!(r#""X-{number}":"1""#)).collect();
            format!(r#"[{{"link":"https://x/a","headers":{{{}}}}}]"#, list.join(","))
        };
        assert!(parse_add_request(&headers(MAX_HEADERS)).is_ok());
        assert_eq!(parse_add_request(&headers(MAX_HEADERS + 1)).unwrap_err(), "invalid item");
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
