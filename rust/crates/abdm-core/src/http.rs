//! The HTTP client, the requests of a download, and asking a server about a link.

use crate::model::{ProbeInfo, ProxyMode, ProxySettings};
use crate::{Error, Result, filename};
use percent_encoding::percent_decode_str;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, Request, RequestBuilder, Response};
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;
use url::Url;

/// How the app introduces itself, unless a browser's name is to be sent.
const USER_AGENT: &str = concat!("Vaitex/", env!("CARGO_PKG_VERSION"));

const MAX_REDIRECTS: usize = 10;

/// Headers that callers may not set: the engine manages them, or they would break the request.
const MANAGED_HEADERS: [&str; 18] = [
    "accept-encoding",
    "connection",
    "content-length",
    "expect",
    "host",
    // With these, the server only sends what is not in the browser's cache.
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "range",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

// ------------------------------------------------------------------ client

/// The client for all requests, which connects through `proxy`.
pub fn build_client(proxy: &ProxySettings) -> Result<Client> {
    let builder = Client::builder()
        .user_agent(USER_AGENT)
        // `send` follows redirects itself. The client would take API keys and tokens along to other
        // hosts, and tell them the address that led there.
        .redirect(Policy::none())
        // HTTP/2 would carry every "connection" of a download over a single real one, so more
        // connections would not make it faster. (The original app does this too.)
        .http1_only()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(30));
    let builder = match proxy.mode {
        // The client reads the settings of Windows and the environment by itself.
        ProxyMode::System => builder,
        ProxyMode::None => builder.no_proxy(),
        ProxyMode::Manual => builder.proxy(manual_proxy(proxy)?),
    };
    Ok(builder.build()?)
}

fn manual_proxy(settings: &ProxySettings) -> Result<reqwest::Proxy> {
    let url = Url::parse(&settings.url).map_err(|e| Error::InvalidProxy(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") || url.host_str().is_none() {
        return Err(Error::InvalidProxy("use http://, https://, socks5:// or socks5h:// with a host".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::InvalidProxy("put the user name and password in their own fields".into()));
    }
    let proxy = reqwest::Proxy::all(url).map_err(|e| Error::InvalidProxy(e.to_string()))?;
    Ok(if settings.username.is_empty() { proxy } else { proxy.basic_auth(&settings.username, &settings.password) })
}

// ------------------------------------------------------------------ requests

/// Accept only complete `http` and `https` links.
pub(crate) fn validate_link(link: &str) -> Result<Url> {
    let url = Url::parse(link.trim()).map_err(|e| Error::InvalidLink(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::InvalidLink(format!("unsupported scheme {:?}; only http and https are allowed", url.scheme())));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(Error::InvalidLink("link has no host".into()));
    }
    Ok(url)
}

/// Headers that carry credentials: they are encrypted on the disk, only go to the host they
/// are meant for, and are forgotten once a download finishes.
pub fn is_secret_header(name: &str) -> bool {
    const WORDS: [&str; 14] = [
        "cookie",
        "auth",
        "token",
        "secret",
        "session",
        "password",
        "passwd",
        "credential",
        "signature",
        "api-key",
        "apikey",
        "access-key",
        "csrf",
        "xsrf",
    ];
    let name = name.to_ascii_lowercase();
    WORDS.iter().any(|word| name.contains(word))
}

/// Take out what is only meant for one server, as the next request goes to another one (`target`).
/// That one only learns which site the link was on, like in a browser: the full address of a page
/// can hold secrets, too.
fn keep_for_other_server(headers: &mut HeaderMap, target: &Url) {
    if let Some(page) = headers.remove(header::REFERER)
        && let Some(shown) = page.to_str().ok().and_then(|page| referer_for(page, target))
    {
        headers.insert(header::REFERER, shown);
    }

    let secrets: Vec<HeaderName> = headers.keys().filter(|name| is_secret_header(name.as_str())).cloned().collect();
    for name in secrets {
        headers.remove(name);
    }
}

/// Whether two addresses lead to the same server in the same way. (`http://host:443` does not
/// lead to where `https://host` does: everybody on the way could read along.)
fn is_same_server(one: &Url, other: &Url) -> bool {
    one.scheme() == other.scheme() && one.host_str() == other.host_str() && one.port_or_known_default() == other.port_or_known_default()
}

/// A user name, and a password if there is one.
pub(crate) type SignIn = (String, Option<String>);

/// Take the user name and password out of an address like `https://me:secret@host/`. They are
/// kept apart from it, because an address is shown, copied and saved as it is.
pub(crate) fn take_sign_in(url: &mut Url) -> Option<SignIn> {
    let decoded = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
    let (username, password) = (decoded(url.username()), url.password().map(decoded));
    if username.is_empty() && password.is_none() {
        return None;
    }
    // This only fails for addresses that cannot have any.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some((username, password))
}

/// An address as it can be shown: without a user name and password.
pub fn without_sign_in(link: &str) -> String {
    let url = Url::parse(link).ok().and_then(|mut url| take_sign_in(&mut url).map(|_| url));
    url.map_or_else(|| link.to_owned(), String::from)
}

/// The reverse of [`take_sign_in`], for a program that only takes them in the address.
#[cfg(feature = "media")]
pub(crate) fn with_sign_in(link: &str, username: Option<&str>, password: Option<&str>) -> String {
    let Ok(mut url) = Url::parse(link) else { return link.to_owned() };
    // This only fails for addresses that cannot have any.
    // `Url` leaves a `%` as it is, but whoever reads the address takes it for the start of a code.
    let encoded = |text: &str| text.replace('%', "%25");
    let _ = url.set_username(&encoded(username.unwrap_or_default()));
    let _ = url.set_password(password.map(encoded).as_deref());
    url.into()
}

/// Send a request that has no body, and follow a few redirects, but never from https down to http:
/// anyone on the network could then swap the file and read cookies.
///
/// When a redirect leads to another server, that one gets neither the secrets of the request (see
/// [`is_secret_header`]) nor the address that led there, which may contain some as well.
pub(crate) async fn send(client: &Client, request: RequestBuilder) -> Result<Response> {
    let mut request = request.build()?;
    for _ in 0..=MAX_REDIRECTS {
        let again = request.try_clone();
        let response = client.execute(request).await?;
        let (Some(target), Some(again)) = (redirect_target(&response), again) else { return Ok(response) };
        request = redirected(again, target)?;
    }
    Err(Error::Redirect("too many redirects"))
}

/// Where an answer sends the client instead. What makes no sense is no redirect: its status is
/// reported like that of any other answer.
fn redirect_target(response: &Response) -> Option<Url> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = String::from_utf8_lossy(response.headers().get(header::LOCATION)?.as_bytes());
    response.url().join(&location).ok().filter(|url| matches!(url.scheme(), "http" | "https"))
}

/// The same request for the address that a redirect leads to.
fn redirected(mut request: Request, target: Url) -> Result<Request> {
    if request.url().scheme() == "https" && target.scheme() == "http" {
        return Err(Error::Redirect("refused redirect from https to insecure http"));
    }
    if !is_same_server(request.url(), &target) {
        keep_for_other_server(request.headers_mut(), &target);
    }
    *request.url_mut() = target;
    Ok(request)
}

/// What a browser tells a server about the page a link was on: another site only learns which site
/// it was, and a link from https to http leads to nothing (`strict-origin-when-cross-origin`).
fn referer_for(page: &str, link: &Url) -> Option<HeaderValue> {
    let mut page = validate_link(page).ok()?;
    if page.scheme() == "https" && link.scheme() == "http" {
        return None;
    }
    take_sign_in(&mut page);
    page.set_fragment(None);
    if !is_same_server(&page, link) {
        page.set_path("/");
        page.set_query(None);
    }
    HeaderValue::from_str(page.as_str()).ok()
}

/// Everything needed to send the requests of one download.
#[derive(Clone)]
pub(crate) struct RequestSpec {
    /// The address to ask for.
    pub(crate) url: Url,
    headers: HeaderMap,
    /// For the server; never a part of `url`.
    pub(crate) sign_in: Option<SignIn>,
}

impl fmt::Debug for RequestSpec {
    /// Cookies and passwords do not belong in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestSpec").field("host", &self.url.host_str()).finish_non_exhaustive()
    }
}

impl RequestSpec {
    /// Checks the link and the headers; headers that the engine manages itself are left out. A
    /// sign-in in the link is taken out of it, and used.
    pub(crate) fn new(link: &str, headers: &BTreeMap<String, String>) -> Result<Self> {
        let mut url = validate_link(link)?;
        let sign_in = take_sign_in(&mut url);
        let mut checked = HeaderMap::new();
        for (name, value) in headers {
            let invalid = || Error::InvalidHeader(name.clone());
            let name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| invalid())?;
            if MANAGED_HEADERS.contains(&name.as_str()) || name.as_str().starts_with("proxy-") {
                continue;
            }
            // Line breaks, which could smuggle in another header, are not valid in a value. Letters
            // that are not ASCII are: cookies can have them, and browsers send them like this.
            let value = HeaderValue::from_bytes(value.trim().as_bytes()).map_err(|_| invalid())?;
            checked.append(name, value);
        }
        // Byte ranges must mean the file itself, never a compressed form of it.
        checked.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        Ok(Self { url, headers: checked, sign_in })
    }

    /// Sign in to the server with these, if there are any. They count more than those in the link.
    pub(crate) fn sign_in(mut self, username: Option<&str>, password: Option<&str>) -> Self {
        let (username, password) = (username.filter(|name| !name.is_empty()), password.filter(|word| !word.is_empty()));
        if username.is_some() || password.is_some() {
            self.sign_in = Some((username.unwrap_or_default().to_owned(), password.map(str::to_owned)));
        }
        self
    }

    /// The browser's name to send, unless the headers have one already.
    pub(crate) fn user_agent(mut self, name: Option<&str>) -> Result<Self> {
        if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
            let value = HeaderValue::from_str(name).map_err(|_| Error::InvalidHeader("User-Agent".into()))?;
            self.headers.entry(header::USER_AGENT).or_insert(value);
        }
        Ok(self)
    }

    /// The page the link was on, unless the headers have one already.
    pub(crate) fn referer(mut self, page: Option<&str>) -> Self {
        if let Some(value) = page.and_then(|page| referer_for(page, &self.url)) {
            self.headers.entry(header::REFERER).or_insert(value);
        }
        self
    }

    /// The same request for another address. Cookies and the sign-in only go along if it is on
    /// the same server.
    pub(crate) fn for_url(&self, url: &Url) -> Self {
        let mut other = Self { url: url.clone(), ..self.clone() };
        if !is_same_server(&self.url, url) {
            other.sign_in = None;
            keep_for_other_server(&mut other.headers, url);
        }
        other
    }

    /// Ask for the whole file.
    pub(crate) fn get(&self, client: &Client) -> RequestBuilder {
        let request = client.get(self.url.clone()).headers(self.headers.clone());
        match &self.sign_in {
            Some((username, password)) => request.basic_auth(username, password.as_ref()),
            None => request,
        }
    }

    /// Ask for the bytes from `from` to `to` (inclusive), or to the end.
    pub(crate) fn get_range(&self, client: &Client, from: u64, to: Option<u64>) -> RequestBuilder {
        let to = to.map_or_default(|to| to.to_string());
        self.get(client).header(header::RANGE, format!("bytes={from}-{to}"))
    }
}

/// `scheme://host[:port]/path`, without credentials, query and fragment (they may hold
/// secrets).
pub(crate) fn redacted_url(url: &str) -> Option<String> {
    let mut url = Url::parse(url).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

// ------------------------------------------------------------------ answers

/// Which bytes of how many the server sends (`Content-Range`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentRange {
    /// The first and the last byte (inclusive).
    pub(crate) range: Option<(u64, u64)>,
    /// The size of the whole file.
    pub(crate) total: Option<u64>,
}

impl ContentRange {
    /// From the headers of an answer.
    pub(crate) fn of(headers: &HeaderMap) -> Option<Self> {
        Self::parse(text(headers, &header::CONTENT_RANGE)?)
    }

    /// `bytes <from>-<to>/<total>`; `*` stands for what the server does not know.
    fn parse(value: &str) -> Option<Self> {
        let known = |text: &str| -> Option<Option<u64>> { if text == "*" { Some(None) } else { text.parse().ok().map(Some) } };
        let (range, total) = value.strip_prefix("bytes")?.split_once('/')?;
        let range = match range.trim() {
            "*" => None,
            range => {
                let (from, to) = range.split_once('-')?;
                let (from, to) = (from.trim().parse().ok()?, to.trim().parse().ok()?);
                Some((from, to)).filter(|(from, to)| from <= to).map(Some)?
            }
        };
        Some(Self { range, total: known(total.trim())? })
    }
}

/// The text of a header, if it has one.
fn text<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().map(str::trim).filter(|text| !text.is_empty())
}

/// Read a whole answer into memory; `None` if it is larger than `max` bytes.
pub(crate) async fn read_limited(mut response: Response, max: usize) -> Result<Option<Vec<u8>>> {
    if response.content_length().is_some_and(|length| length > max as u64) {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// Ask the server about a link (size, name, whether it can continue a download) without
/// downloading the file.
///
/// Some servers refuse every request for a part of a file. With `or_whole` they are asked for all
/// of it then, as browsers do.
pub(crate) async fn probe(client: &Client, request: &RequestSpec, or_whole: bool) -> Result<ProbeInfo> {
    let mut answer = send(client, request.get_range(client, 0, None)).await;
    if or_whole && may_dislike_ranges(&answer) {
        answer = send(client, request.get(client)).await;
    }
    let response = answer?;
    let status = response.status();
    let headers = response.headers();
    let range = ContentRange::of(headers);
    let (content_length, resume_support) = match status.as_u16() {
        206 => {
            let ContentRange { range, total } = range.ok_or(Error::RangeMismatch)?;
            (total, total.is_some() && range.is_some_and(|(from, _)| from == 0))
        }
        // An empty file has no byte 0 to send.
        416 if range.and_then(|r| r.total) == Some(0) => (Some(0), true),
        _ if status.is_success() => (text(headers, &header::CONTENT_LENGTH).and_then(|length| length.parse().ok()), false),
        other => return Err(Error::HttpStatus(other)),
    };
    let owned = |name| text(headers, &name).map(str::to_owned);
    // Many servers write a name with other letters than those of ASCII as it is: in UTF-8, or else in ISO 8859-1.
    let any_text = |bytes: &[u8]| str::from_utf8(bytes).map_or_else(|_| bytes.iter().copied().map(char::from).collect(), str::to_owned);
    let disposition = headers.get(header::CONTENT_DISPOSITION).map(|value| any_text(value.as_bytes()));
    let final_url = response.url().as_str();
    Ok(ProbeInfo {
        suggested_name: filename::choose_name(disposition.as_deref(), final_url, request.url.as_str()),
        final_url: final_url.to_owned(),
        content_length,
        resume_support,
        etag: owned(header::ETAG),
        last_modified: owned(header::LAST_MODIFIED),
        content_type: owned(header::CONTENT_TYPE),
        hls: None,
    })
}

/// Whether a server may have refused a request only because it was for a part of a file. Some just
/// hang up then.
fn may_dislike_ranges(answer: &Result<Response>) -> bool {
    match answer {
        Ok(response) => match response.status().as_u16() {
            // An empty file has no byte 0 to send.
            416 => ContentRange::of(response.headers()).and_then(|range| range.total) != Some(0),
            status => matches!(status, 400 | 403 | 405 | 406 | 500 | 501),
        },
        Err(Error::Network(e)) => e.is_request() && !e.is_connect() && !e.is_timeout(),
        Err(_) => false,
    }
}

impl ProbeInfo {
    /// What to send in `If-Range`, so that every connection gets the same version of the file:
    /// the version mark, or the time of the last change (weak marks are not allowed there).
    pub(crate) fn validator(&self) -> Option<HeaderValue> {
        let strong = self.etag.as_deref().filter(|etag| etag.starts_with('"'));
        HeaderValue::from_str(strong.or(self.last_modified.as_deref())?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
    }

    #[test]
    fn proxies_are_checked() {
        let manual = |url: &str| ProxySettings { mode: ProxyMode::Manual, url: url.into(), ..ProxySettings::default() };
        assert!(build_client(&manual("socks5h://127.0.0.1:9050")).is_ok());
        assert!(build_client(&manual("http://proxy.local:8080")).is_ok());
        assert!(build_client(&manual("ftp://x:1")).is_err());
        assert!(build_client(&manual("http://user:pw@proxy:1")).is_err());
        assert!(build_client(&manual("not a url")).is_err());
        assert!(build_client(&ProxySettings { mode: ProxyMode::None, ..ProxySettings::default() }).is_ok());
    }

    #[test]
    fn links_are_checked() {
        assert!(validate_link("https://example.com/a.zip").is_ok());
        assert!(validate_link(" http://127.0.0.1:8080/x ").is_ok());
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "ftp://x/y", "not a url", ""] {
            assert!(validate_link(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn headers_are_checked() {
        let own = [("Cookie", "city=Zürich"), ("Range", "bytes=5-"), ("If-None-Match", "\"1\""), ("Host", "evil")];
        let request = RequestSpec::new("https://x.com/", &headers(&own)).unwrap();
        let mut names: Vec<_> = request.headers.keys().map(HeaderName::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept-encoding", "cookie"]);
        assert_eq!(request.headers[header::COOKIE].as_bytes(), "city=Zürich".as_bytes());
        assert!(RequestSpec::new("https://x.com/", &headers(&[("X-Test", "a\r\nInjected: 1")])).is_err());
        assert!(RequestSpec::new("https://x.com/", &headers(&[("Bad Name", "1")])).is_err());
    }

    #[test]
    fn secrets_stay_on_their_server_and_out_of_logs() {
        let request = RequestSpec::new("https://cdn.example.com/v/a.m3u8", &headers(&[("Cookie", "session=1"), ("X-Custom", "ok")]))
            .unwrap()
            .sign_in(Some("user"), Some("hunter2"));
        let same = request.for_url(&Url::parse("https://cdn.example.com:443/v/1.ts").unwrap());
        assert!(same.sign_in.is_some() && same.headers.contains_key("cookie"));
        let other = request.for_url(&Url::parse("https://evil.example.net/1.ts").unwrap());
        assert!(other.sign_in.is_none() && !other.headers.contains_key("cookie") && other.headers.contains_key("x-custom"));
        let readable = request.for_url(&Url::parse("http://cdn.example.com:443/v/1.ts").unwrap());
        assert!(readable.sign_in.is_none() && !readable.headers.contains_key("cookie"), "the same port, but not encrypted");
        let log = format!("{request:?}");
        assert!(!log.contains("hunter2") && !log.contains("session"), "a secret is in the log");
    }

    #[test]
    fn redirects_are_checked() {
        // Nothing is sent here: these are only the rules for the next request.
        let headers_left = |from: &str, to: &str| {
            let mut request = Request::new(reqwest::Method::GET, Url::parse(from).unwrap());
            for (name, value) in [("Cookie", "a"), ("X-Auth-Token", "b"), ("Accept", "c")] {
                request.headers_mut().insert(name, HeaderValue::from_static(value));
            }
            let request = redirected(request, Url::parse(to).unwrap())?;
            assert_eq!(request.url().as_str(), to);
            let mut names: Vec<String> = request.headers().keys().map(ToString::to_string).collect();
            names.sort_unstable();
            Ok(names)
        };
        assert_eq!(headers_left("https://x.com/a?b=c", "https://x.com/b").unwrap(), ["accept", "cookie", "x-auth-token"]);
        for (from, to) in
            [("https://x.com/a", "https://cdn.x.com/a"), ("https://x.com/a", "https://x.com:8443/a"), ("http://x.com/a", "https://x.com/a")]
        {
            assert_eq!(headers_left(from, to).unwrap(), ["accept"], "{from} to {to}");
        }
        assert!(matches!(headers_left("https://x.com/a", "http://x.com/a"), Err(Error::Redirect(_))));
    }

    #[test]
    fn another_server_does_not_learn_the_page() {
        let page = "https://x.com/page?key=5";
        let told = |from: &str, to: &str| {
            let request = Client::new().get(from).header("Referer", page).build().unwrap();
            let request = redirected(request, Url::parse(to).unwrap()).unwrap();
            request.headers().get(header::REFERER).map(|page| page.to_str().unwrap().to_owned())
        };
        assert_eq!(told("https://x.com/a", "https://x.com/b").as_deref(), Some(page));
        assert_eq!(told("https://x.com/a", "https://other.com/b").as_deref(), Some("https://x.com/"));
        assert_eq!(told("https://dl.x.com/a", "https://x.com/b").as_deref(), Some(page), "back to where the page is");
        let request = RequestSpec::new("https://x.com/a", &headers(&[("Referer", page)])).unwrap();
        let shown = |to: &str| request.for_url(&Url::parse(to).unwrap()).headers.get(header::REFERER).cloned();
        assert_eq!(shown("https://other.com/b").unwrap(), "https://x.com/");
        assert_eq!(shown("http://x.com/b"), None, "readable for everybody on the way");
    }

    #[test]
    fn secret_headers_are_known() {
        let secret = ["Cookie", "Authorization", "X-Auth", "X-Session-Id", "x-api-key", "X-ApiKey", "X-CSRF-Token", "X-Amz-Signature"];
        assert_eq!(secret.iter().position(|name| !is_secret_header(name)), None, "taken for an open one");
        let open = ["Accept", "Accept-Language", "User-Agent", "Referer", "Origin", "Sec-Fetch-Mode"];
        assert_eq!(open.iter().position(|name| is_secret_header(name)), None, "taken for a secret one");
    }

    #[test]
    fn a_sign_in_is_taken_out_of_the_link() {
        let sent = |request: RequestSpec| {
            let request = request.get(&Client::new()).build().unwrap();
            let sign_in = request.headers().get(header::AUTHORIZATION).map(|value| value.to_str().unwrap().to_owned());
            (request.url().to_string(), sign_in)
        };
        let request = |link: &str| RequestSpec::new(link, &BTreeMap::new()).unwrap();
        let link = "https://x.com/a".to_owned();
        assert_eq!(sent(request("https://x.com/a")), (link.clone(), None));
        assert_eq!(sent(request("https://me:s%C3%A9cret@x.com/a")), (link.clone(), Some("Basic bWU6c8OpY3JldA==".into())));
        assert_eq!(sent(request("https://me:old@x.com/a").sign_in(Some("you"), Some("new"))), (link, Some("Basic eW91Om5ldw==".into())));
        assert_eq!(without_sign_in("https://me:secret@x.com/a?b=c"), "https://x.com/a?b=c");
        assert_eq!(without_sign_in("https://x.com"), "https://x.com", "nothing else is changed");
        #[cfg(feature = "media")]
        assert_eq!(with_sign_in("https://x.com/v", Some("me"), Some("se/cret")), "https://me:se%2Fcret@x.com/v");
        #[cfg(feature = "media")]
        for secret in ["100%41", "%", "a@b:c/d?e#f", "é"] {
            let link = with_sign_in("https://x.com/v", Some(secret), Some(secret));
            assert_eq!(take_sign_in(&mut Url::parse(&link).unwrap()), Some((secret.into(), Some(secret.into()))), "{link}");
        }
    }

    #[test]
    fn other_sites_only_learn_which_site_a_link_was_on() {
        for (link, referer) in [
            ("https://x.com/a.zip", Some("https://x.com/page?id=5")),
            ("https://cdn.x.com/a.zip", Some("https://x.com/")),
            ("http://x.com/a.zip", None),
        ] {
            let request = RequestSpec::new(link, &BTreeMap::new()).unwrap().referer(Some("https://me:pw@x.com/page?id=5#part"));
            assert_eq!(request.headers.get(header::REFERER).map(HeaderValue::as_bytes), referer.map(str::as_bytes), "{link}");
        }
    }

    #[test]
    fn own_headers_win() {
        let own = headers(&[("User-Agent", "Mine"), ("Referer", "https://mine.example/")]);
        let request =
            RequestSpec::new("https://x.com/", &own).unwrap().user_agent(Some("Other")).unwrap().referer(Some("https://other.example/"));
        assert_eq!(request.headers[header::USER_AGENT], "Mine");
        assert_eq!(request.headers[header::REFERER], "https://mine.example/");
        let request = RequestSpec::new("https://x.com/", &BTreeMap::new()).unwrap().referer(Some("file:///c:/page.html"));
        assert!(!request.headers.contains_key(header::REFERER));
    }

    #[test]
    fn content_ranges() {
        let parse = |value| ContentRange::parse(value).map(|r| (r.range, r.total));
        assert_eq!(parse("bytes 0-99/1000"), Some((Some((0, 99)), Some(1000))));
        assert_eq!(parse("bytes 5-9/*"), Some((Some((5, 9)), None)));
        assert_eq!(parse("bytes */0"), Some((None, Some(0))));
        for bad in ["bytes 9-5/10", "items 0-1/2", "bytes 0-1", "bytes a-b/c", ""] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_strong_marks_guard_a_range() {
        let info = |etag: &str| ProbeInfo {
            final_url: String::new(),
            suggested_name: String::new(),
            content_length: None,
            resume_support: true,
            etag: Some(etag.into()),
            last_modified: Some("Tue, 22 Dec 2026 10:00:00 GMT".into()),
            content_type: None,
            hls: None,
        };
        assert_eq!(info("\"v1\"").validator().unwrap(), "\"v1\"");
        assert_eq!(info("W/\"v1\"").validator().unwrap(), "Tue, 22 Dec 2026 10:00:00 GMT");
    }
}
