//! `abdm://` links, compatible with the original app:
//!
//! `abdm://add?data=<JSON>` or `abdm://add?b64=true&data=<base64 JSON>`, where the JSON is
//! the browser extension's "add downloads" request (`{"items":[{"link":...}],...}` or a bare
//! list of items).
//!
//! Any web page can open such a link, so it is treated as untrusted: the links are always
//! shown in the confirmation dialog (never added or started silently, whatever the request
//! asks), cookies and credentials in it are dropped, and sizes are bounded.

use abdm_integration::AddDownloadsRequest;
use base64::Engine;

pub const SCHEME: &str = "abdm";
const MAX_LEN: usize = 256 * 1024;

/// Is this command-line argument one of our links?
pub fn is_deep_link(arg: &str) -> bool {
    arg.len() > SCHEME.len() + 1 && arg[..SCHEME.len() + 1].eq_ignore_ascii_case("abdm:")
}

/// The deep link in a command line, if any. It must be the first argument (Windows starts us
/// as `abdm-app.exe "<link>"`); everything after it is ignored, so a crafted link cannot
/// smuggle in extra options.
#[cfg(test)]
pub fn from_args<S: AsRef<str>>(args: &[S]) -> Option<String> {
    args.get(1).map(|a| a.as_ref()).filter(|a| is_deep_link(a)).map(str::to_string)
}

pub fn parse(link: &str) -> Result<AddDownloadsRequest, String> {
    if link.len() > MAX_LEN {
        return Err("link too long".into());
    }
    let url = url::Url::parse(link).map_err(|_| "malformed link".to_string())?;
    if !url.scheme().eq_ignore_ascii_case(SCHEME) {
        return Err("not an abdm:// link".into());
    }
    // `abdm://add?...` (host) and `abdm:add?...` (path) both name the action.
    let action = url.host_str().map(str::to_string).unwrap_or_else(|| url.path().trim_matches('/').to_string());
    if !action.eq_ignore_ascii_case("add") {
        return Err(format!("unsupported action {action:?}"));
    }
    let mut data = None;
    let mut b64 = false;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "data" => data = Some(v.into_owned()),
            "b64" => b64 = matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
            _ => {}
        }
    }
    let data = data.ok_or("the link has no data")?;
    let json = if b64 {
        let compact: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&compact)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&compact))
            .map_err(|_| "invalid base64 data".to_string())?;
        String::from_utf8(bytes).map_err(|_| "invalid text in data".to_string())?
    } else {
        data
    };
    let mut req = abdm_integration::parse_add_request(&json).map_err(str::to_string)?;
    req.options.silent_add = false;
    req.options.silent_start = false;
    for item in &mut req.items {
        if let Some(h) = item.headers.as_mut() {
            h.retain(|k, _| !abdm_core::http::is_secret_header(k));
        }
    }
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &str) -> String {
        url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
    }

    #[test]
    fn plain_and_base64_links() {
        let json = r#"{"items":[{"link":"https://example.com/a.zip","headers":{"Cookie":"sid=1","Referer":"https://example.com/"}}],"options":{"silentAdd":true,"silentStart":true}}"#;
        let r = parse(&format!("abdm://add?data={}", enc(json))).unwrap();
        assert_eq!(r.items[0].link, "https://example.com/a.zip");
        assert!(!r.options.silent_add && !r.options.silent_start, "deep links always ask");
        let h = r.items[0].headers.as_ref().unwrap();
        assert!(!h.contains_key("Cookie") && h.contains_key("Referer"), "cookies from web pages are dropped");

        let b = base64::engine::general_purpose::STANDARD.encode(r#"[{"link":"https://example.com/b.iso"}]"#);
        let r = parse(&format!("ABDM://add?b64=true&data={}", enc(&b))).unwrap();
        assert_eq!(r.items[0].link, "https://example.com/b.iso");
        let r = parse(&format!("abdm:add?data={}&b64=1", enc(&b))).unwrap();
        assert_eq!(r.items.len(), 1);
    }

    /// What the extension (Dec 2026, DeeplinkUrl.ts) opens when it cannot reach the app directly:
    /// `abdm://add?data=<encodeURIComponent(JSON.stringify(request))>`.
    #[test]
    fn extension_fallback_link_keeps_its_request_id() {
        let json = r#"{"requestId":"6f1c2a9e-1111-4c4c-9f9f-123456789abc","items":[{"link":"https://cdn.example.com/setup.exe","downloadPage":"https://example.com/","headers":null,"description":null,"suggestedName":null,"type":"http"}],"options":{"silentAdd":false,"silentStart":false}}"#;
        let r = parse(&format!("abdm://add?data={}", enc(json))).unwrap();
        assert_eq!(r.request_id.as_deref(), Some("6f1c2a9e-1111-4c4c-9f9f-123456789abc"));
        assert_eq!(r.items[0].link, "https://cdn.example.com/setup.exe");
    }

    #[test]
    fn rejects_bad_links() {
        assert!(parse("abdm://delete?data=x").is_err());
        assert!(parse("abdm://add").is_err());
        assert!(parse("abdm://add?data=notjson").is_err());
        assert!(parse("abdm://add?data=%7B%22items%22%3A%5B%5D%7D").is_err(), "empty item list");
        assert!(parse("https://add?data=x").is_err());
        assert!(parse(&format!("abdm://add?data={}", "a".repeat(MAX_LEN))).is_err());
    }

    #[test]
    fn only_the_first_argument_counts() {
        let args = ["app.exe", "abdm://add?data=x", "--background"];
        assert_eq!(from_args(&args).as_deref(), Some("abdm://add?data=x"));
        assert_eq!(from_args(&["app.exe", "--background", "abdm://add?data=x"]), None);
        assert!(!is_deep_link("abdm"));
        assert!(is_deep_link("AbDm://x"));
    }
}
