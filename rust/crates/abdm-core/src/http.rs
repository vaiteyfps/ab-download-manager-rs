//! HTTP client setup, request building and probing.

use crate::model::{ProbeInfo, ProxyMode, ProxySettings};
use crate::{filename, Error, Result};
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use std::collections::BTreeMap;
use std::time::Duration;

pub const DEFAULT_USER_AGENT: &str = concat!("ABDownloadManager-rs/", env!("CARGO_PKG_VERSION"));

/// Headers callers may not set: the engine manages them, or they would break framing.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "range",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "accept-encoding",
    "proxy-authorization",
    "proxy-connection",
    "if-range",
    "expect",
];

pub fn build_client(proxy: &ProxySettings) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        // At most 10 redirects, never from https down to http (that would let anyone on the
        // network swap the file and read cookies). reqwest drops Authorization/Cookie headers
        // when a redirect goes to another host, so credentials are not leaked to third parties.
        .redirect(redirect_policy())
        // HTTP/2 would carry every "connection" of a download over a single real one, so
        // more connections would not make it faster. (The original app does this too.)
        .http1_only()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .https_only(false)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(30));
    match proxy.mode {
        // reqwest reads HTTP(S)_PROXY and the Windows Internet Settings proxy by default.
        ProxyMode::System => {}
        ProxyMode::None => b = b.no_proxy(),
        ProxyMode::Manual => b = b.proxy(manual_proxy(proxy)?),
    }
    Ok(b.build()?)
}

fn manual_proxy(p: &ProxySettings) -> Result<reqwest::Proxy> {
    let url = url::Url::parse(&p.url).map_err(|e| Error::InvalidProxy(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") || url.host_str().is_none() {
        return Err(Error::InvalidProxy("use http://, https://, socks5:// or socks5h:// with a host".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::InvalidProxy("put the user name and password in their own fields".into()));
    }
    let mut proxy = reqwest::Proxy::all(url.as_str()).map_err(|e| Error::InvalidProxy(e.to_string()))?;
    if !p.username.is_empty() {
        proxy = proxy.basic_auth(&p.username, &p.password);
    }
    Ok(proxy)
}

fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let downgrade = attempt.previous().iter().any(|u| u.scheme() == "https") && attempt.url().scheme() == "http";
        if downgrade {
            attempt.error("refused redirect from https to insecure http")
        } else if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

/// Accept only absolute `http`/`https` links with a host.
pub fn validate_link(link: &str) -> Result<url::Url> {
    let url = url::Url::parse(link.trim()).map_err(|e| Error::InvalidLink(format!("{link:?}: {e}")))?;
    match url.scheme() {
        "http" | "https" => {}
        s => return Err(Error::InvalidLink(format!("unsupported scheme {s:?}; only http and https are allowed"))),
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(Error::InvalidLink("link has no host".into()));
    }
    Ok(url)
}

/// Validate user/extension supplied headers and drop ones the engine controls.
pub fn sanitize_headers(headers: &BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes()).map_err(|_| Error::InvalidHeader(k.clone()))?;
        if FORBIDDEN_HEADERS.contains(&name.as_str()) || name.as_str().starts_with("proxy-") {
            continue;
        }
        // HeaderValue rejects CR/LF, which blocks header injection.
        let value = HeaderValue::from_str(v.trim()).map_err(|_| Error::InvalidHeader(k.clone()))?;
        map.append(name, value);
    }
    Ok(map)
}

/// Everything needed to send a request for one download.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub url: url::Url,
    pub headers: HeaderMap,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl RequestSpec {
    pub fn new(
        link: &str,
        headers: &BTreeMap<String, String>,
        username: Option<&str>,
        password: Option<&str>,
        user_agent: Option<&str>,
        referer: Option<&str>,
    ) -> Result<Self> {
        let url = validate_link(link)?;
        let mut headers = sanitize_headers(headers)?;
        if !headers.contains_key(header::USER_AGENT) {
            let ua = user_agent.filter(|s| !s.trim().is_empty()).unwrap_or(DEFAULT_USER_AGENT);
            headers.insert(header::USER_AGENT, HeaderValue::from_str(ua).map_err(|_| Error::InvalidHeader("User-Agent".into()))?);
        }
        if let Some(r) = referer.filter(|r| validate_link(r).is_ok()) {
            if !headers.contains_key(header::REFERER) {
                if let Ok(v) = HeaderValue::from_str(r) {
                    headers.insert(header::REFERER, v);
                }
            }
        }
        // Ranges must refer to the raw bytes, never to a compressed representation.
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        Ok(Self { url, headers, username: username.filter(|u| !u.is_empty()).map(str::to_owned), password: password.map(str::to_owned) })
    }

    /// Ranged GET that only succeeds with 206 if the file is still the same version
    /// (`If-Range` with the strong ETag, else Last-Modified). A changed file yields 200.
    pub fn get_if_range(&self, client: &reqwest::Client, range: (u64, Option<u64>), validator: Option<&str>) -> reqwest::RequestBuilder {
        let req = self.get(client, Some(range));
        match validator.and_then(|v| HeaderValue::from_str(v).ok()) {
            Some(v) => req.header(header::IF_RANGE, v),
            None => req,
        }
    }

    /// GET request; `range` is `(from, Some(to))`, `(from, None)` for open-ended, or `None`.
    pub fn get(&self, client: &reqwest::Client, range: Option<(u64, Option<u64>)>) -> reqwest::RequestBuilder {
        let mut req = client.get(self.url.clone()).headers(self.headers.clone());
        if let Some(user) = &self.username {
            req = req.basic_auth(user, self.password.as_deref());
        }
        if let Some((from, to)) = range {
            let v = match to {
                Some(to) => format!("bytes={from}-{to}"),
                None => format!("bytes={from}-"),
            };
            req = req.header(header::RANGE, v);
        }
        req
    }
}

/// Parsed `Content-Range: bytes a-b/total` (or `bytes */total`).
#[derive(Debug, PartialEq, Eq)]
pub struct ContentRange {
    pub range: Option<(u64, u64)>,
    pub total: Option<u64>,
}

pub fn parse_content_range(v: &str) -> Option<ContentRange> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let range = match range.trim() {
        "*" => None,
        r => {
            let (a, b) = r.split_once('-')?;
            let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
            if b < a {
                return None;
            }
            Some((a, b))
        }
    };
    Some(ContentRange { range, total })
}

/// Headers that carry credentials: encrypted on disk and dropped once a download finishes.
pub fn is_secret_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(n.as_str(), "cookie" | "authorization" | "proxy-authorization")
        || n.contains("token")
        || n.contains("api-key")
        || n.contains("secret")
}

/// The value to send in `If-Range`: a strong ETag, else Last-Modified (weak ETags are not allowed there).
pub fn if_range_validator(etag: Option<&str>, last_modified: Option<&str>) -> Option<String> {
    match etag {
        Some(e) if !e.starts_with("W/") && e.starts_with('"') => Some(e.to_string()),
        _ => last_modified.map(str::to_string),
    }
}

/// `scheme://host[:port]/path` without credentials, query or fragment (they may hold tokens).
pub fn redacted_url(u: &str) -> Option<String> {
    let mut url = url::Url::parse(u).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

fn header_str(h: &HeaderMap, name: header::HeaderName) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Ask the server about a link (size, resumability, name) without downloading the body.
pub async fn probe(client: &reqwest::Client, spec: &RequestSpec) -> Result<ProbeInfo> {
    let resp = spec.get(client, Some((0, None))).send().await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let final_url = resp.url().to_string();
    drop(resp); // closes the body without reading it

    let cr = header_str(&headers, header::CONTENT_RANGE).and_then(|v| parse_content_range(&v));
    let (content_length, resume_support) = match status {
        206 => {
            let cr = cr.ok_or(Error::RangeMismatch)?;
            (cr.total, cr.range.is_some_and(|(a, _)| a == 0) && cr.total.is_some())
        }
        // An empty file cannot satisfy `bytes=0-`.
        416 => match cr {
            Some(ContentRange { total: Some(0), .. }) => (Some(0), true),
            _ => return Err(Error::HttpStatus(416)),
        },
        200..=299 => (header_str(&headers, header::CONTENT_LENGTH).and_then(|v| v.parse().ok()), false),
        _ => return Err(Error::HttpStatus(status)),
    };
    let suggested_name = filename::choose_name(header_str(&headers, header::CONTENT_DISPOSITION).as_deref(), &final_url, spec.url.as_str());
    Ok(ProbeInfo {
        final_url,
        suggested_name,
        content_length,
        resume_support,
        etag: header_str(&headers, header::ETAG),
        last_modified: header_str(&headers, header::LAST_MODIFIED),
        content_type: header_str(&headers, header::CONTENT_TYPE),
        hls: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_settings_are_validated() {
        let mk = |url: &str| ProxySettings { mode: ProxyMode::Manual, url: url.into(), ..Default::default() };
        assert!(build_client(&mk("socks5h://127.0.0.1:9050")).is_ok());
        assert!(build_client(&mk("http://proxy.local:8080")).is_ok());
        assert!(build_client(&mk("ftp://x:1")).is_err());
        assert!(build_client(&mk("http://user:pw@proxy:1")).is_err());
        assert!(build_client(&mk("not a url")).is_err());
        assert!(build_client(&ProxySettings { mode: ProxyMode::None, ..Default::default() }).is_ok());
    }

    #[test]
    fn links() {
        assert!(validate_link("https://example.com/a.zip").is_ok());
        assert!(validate_link("http://127.0.0.1:8080/x").is_ok());
        assert!(validate_link("file:///etc/passwd").is_err());
        assert!(validate_link("javascript:alert(1)").is_err());
        assert!(validate_link("ftp://x/y").is_err());
        assert!(validate_link("not a url").is_err());
    }

    #[test]
    fn headers_are_validated_and_filtered() {
        let mut h = BTreeMap::new();
        h.insert("Cookie".into(), "a=b".into());
        h.insert("Range".into(), "bytes=5-".into());
        h.insert("Host".into(), "evil".into());
        let m = sanitize_headers(&h).unwrap();
        assert_eq!(m.len(), 1);
        assert!(m.contains_key("cookie"));

        let mut bad = BTreeMap::new();
        bad.insert("X-Test".into(), "a\r\nInjected: 1".into());
        assert!(sanitize_headers(&bad).is_err());
        let mut bad_name = BTreeMap::new();
        bad_name.insert("Bad Name".into(), "1".into());
        assert!(sanitize_headers(&bad_name).is_err());
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-99/1000"), Some(ContentRange { range: Some((0, 99)), total: Some(1000) }));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some(ContentRange { range: Some((5, 9)), total: None }));
        assert_eq!(parse_content_range("bytes */0"), Some(ContentRange { range: None, total: Some(0) }));
        assert_eq!(parse_content_range("bytes 9-5/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }
}
