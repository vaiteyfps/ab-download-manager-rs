//! `abdm://` links, as the original app has them:
//!
//! `abdm://add?data=<JSON>` or `abdm://add?b64=true&data=<base64 of the JSON>`, where the JSON is
//! what the browser extension would send to the API (see [`parse_add_request`]).
//!
//! Any web page can open such a link, so nothing in it is trusted: its downloads are always shown
//! to the user first, whatever it asks for, cookies and passwords in it are dropped, and its size
//! is limited.

use abdm_core::http::is_secret_header;
use abdm_integration::{AddDownloadsRequest, AddOptions, parse_add_request};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use url::Url;

pub(crate) const SCHEME: &str = "abdm";
const MAX_LENGTH: usize = 256 * 1024;

/// Whether a command-line argument is one of our links.
pub(crate) fn is_deep_link(argument: &str) -> bool {
    argument.split_once(':').is_some_and(|(scheme, rest)| scheme.eq_ignore_ascii_case(SCHEME) && !rest.is_empty())
}

/// Read a link. The error is for the user.
pub(crate) fn parse(link: &str) -> Result<AddDownloadsRequest, String> {
    if link.len() > MAX_LENGTH {
        return Err("it is too long".into());
    }
    let url = Url::parse(link).map_err(|_| "it is malformed")?;
    if url.scheme() != SCHEME {
        return Err("it is not an abdm:// link".into());
    }
    // The action is the host in `abdm://add?...` and the path in `abdm:add?...`.
    let action = url.host_str().unwrap_or_else(|| url.path().trim_matches('/'));
    if !action.eq_ignore_ascii_case("add") {
        // Not which one: it goes into the log, and any page can write something there.
        return Err("it asks for something this app cannot do".into());
    }
    let value = |name: &str| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned());
    let data = value("data").ok_or("it has no data")?;
    let is_base64 = value("b64").is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"));
    let json = if is_base64 { decode(&data)? } else { data };

    let mut request = parse_add_request(&json)?;
    request.options = AddOptions { silent_add: false, silent_start: false };
    for item in &mut request.items {
        item.headers.retain(|name, _| !is_secret_header(name));
    }
    Ok(request)
}

/// Text in any of the usual kinds of base64.
fn decode(data: &str) -> Result<String, &'static str> {
    let data: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = [STANDARD, URL_SAFE, STANDARD_NO_PAD, URL_SAFE_NO_PAD].iter().find_map(|kind| kind.decode(&data).ok());
    String::from_utf8(bytes.ok_or("its base64 data is invalid")?).map_err(|_| "its text is invalid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(text: &str) -> String {
        url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
    }

    #[test]
    fn plain_links_lose_their_secrets_and_always_ask() {
        let json = r#"{"items":[{"link":"https://example.com/a.zip","headers":{"Cookie":"sid=1","Referer":"https://example.com/"}}],"options":{"silentAdd":true,"silentStart":true}}"#;
        let request = parse(&format!("abdm://add?data={}", encoded(json))).unwrap();
        assert_eq!(request.items[0].link, "https://example.com/a.zip");
        assert!(!request.options.silent_add && !request.options.silent_start);
        assert_eq!(request.items[0].headers.keys().collect::<Vec<_>>(), ["Referer"]);
    }

    #[test]
    fn base64_links() {
        let json = r#"[{"link":"https://example.com/b.iso?a=~~~"}]"#;
        for data in [STANDARD.encode(json), URL_SAFE_NO_PAD.encode(json)] {
            for link in [format!("ABDM://add?b64=true&data={}", encoded(&data)), format!("abdm:add?data={}&b64=1", encoded(&data))] {
                assert_eq!(parse(&link).unwrap().items[0].link, "https://example.com/b.iso?a=~~~", "{link}");
            }
        }
    }

    /// What the extension opens when it cannot reach the app
    /// (`abdm://add?data=<encodeURIComponent(JSON.stringify(request))>`).
    #[test]
    fn the_extensions_link_keeps_its_request_id() {
        let json = r#"{"requestId":"6f1c2a9e-1111-4c4c-9f9f-123456789abc","items":[{"link":"https://cdn.example.com/setup.exe","downloadPage":"https://example.com/","headers":null,"description":null,"suggestedName":null,"type":"http"}],"options":{"silentAdd":false,"silentStart":false}}"#;
        let request = parse(&format!("abdm://add?data={}", encoded(json))).unwrap();
        assert_eq!(request.request_id.as_deref(), Some("6f1c2a9e-1111-4c4c-9f9f-123456789abc"));
        assert_eq!(request.items[0].link, "https://cdn.example.com/setup.exe");
    }

    #[test]
    fn bad_links_are_refused() {
        let too_long = format!("abdm://add?data={}", "a".repeat(MAX_LENGTH));
        let no_links = "abdm://add?data=%7B%22items%22%3A%5B%5D%7D";
        for link in ["abdm://delete?data=x", "abdm://add", "abdm://add?data=notjson", no_links, "https://add?data=x", &too_long] {
            assert!(parse(link).is_err(), "{link:.60}");
        }
        assert!(!parse("abdm://SECRET?data=x").unwrap_err().to_ascii_uppercase().contains("SECRET"));
        assert!(is_deep_link("AbDm://x"));
        assert!(!is_deep_link("abdm") && !is_deep_link("abdm:") && !is_deep_link("é"));
    }
}
