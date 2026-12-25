//! Who may use the API: the checks every request goes through first.

use crate::extension::CHROME_EXTENSION;
use crate::key::{API_KEY_HEADER, CHALLENGE_HEADER, PROOF_HEADER, key_proof, secrets_match};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::borrow::Cow;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// Proves on request that this is the app.
pub(crate) const PING: &str = "/ping";
/// Adds downloads without asking, so it always needs the API key.
pub(crate) const HEADLESS: &str = "/start-headless-download";

/// The names this PC has for itself.
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
/// What the `Origin` of a browser extension begins with.
const EXTENSION_SCHEMES: [&str; 5] = ["chrome-extension", "moz-extension", "safari-web-extension", "ms-browser-extension", "extension"];
const CHALLENGE_LENGTH: RangeInclusive<usize> = 32..=128;

const PAGES_REFUSED: &str = "web pages may not use this API";
const NO_KEY_YET: &str = "set an API key in the app settings first";

/// The answer to a request that is turned down.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    status: StatusCode,
    reason: Cow<'static, str>,
}

impl Refusal {
    fn new(status: StatusCode, reason: &'static str) -> Self {
        Self { status, reason: reason.into() }
    }

    pub(crate) fn bad_request(reason: impl Into<Cow<'static, str>>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, reason: reason.into() }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status, self.reason).into_response()
    }
}

/// What happens with a request that may pass.
#[derive(Debug, PartialEq, Eq)]
enum Admission {
    /// It goes on to the API.
    Pass,
    /// It asks for a proof that the app knows the API key, which is this.
    Prove(String),
}

/// Who has sent a request that may pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sender {
    /// Somebody the user trusts: downloads may be added without asking.
    Trusted,
    /// Any program or extension. The user is asked.
    Anyone,
}

/// Checks requests on behalf of the server.
#[derive(Debug)]
pub(crate) struct Guard {
    pub(crate) port: u16,
    pub(crate) api_key: String,
    /// Ask for the API key on every request.
    pub(crate) api_key_enforced: bool,
}

/// Let only the requests through that [`Guard`] admits, and say who has sent them. The connection
/// ends with the answer: the time for it is that of one request.
pub(crate) async fn guard(State(guard): State<Arc<Guard>>, mut request: Request, next: Next) -> Response {
    let mut response = match guard.admit(request.uri().path(), request.headers()) {
        Err(refusal) => refusal.into_response(),
        Ok(Admission::Prove(proof)) => ([(PROOF_HEADER, proof)], "pong").into_response(),
        Ok(Admission::Pass) => {
            let sender = guard.sender(request.headers());
            request.extensions_mut().insert(sender);
            let mut response = next.run(request).await;
            response.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            response
        }
    };
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

impl Guard {
    fn admit(&self, path: &str, headers: &HeaderMap) -> Result<Admission, Refusal> {
        self.check_sender(headers)?;
        // A program (like the native-messaging host) can ask the app to prove that it knows the
        // API key before it sends anything that matters. Another program that took the port
        // while the app was closed then gets nothing. The proof does not give the key away, so
        // it needs none itself.
        if path == PING
            && let Some(challenge) = text(headers, CHALLENGE_HEADER)
        {
            return self.prove(challenge).map(Admission::Prove);
        }
        if path == HEADLESS || self.api_key_enforced {
            self.check_key(headers)?;
        }
        Ok(Admission::Pass)
    }

    /// The user trusts those who have the API key, and the official extension. (Firefox gives it
    /// another origin in every profile, so there it needs the key.)
    fn sender(&self, headers: &HeaderMap) -> Sender {
        let is_official = text(headers, header::ORIGIN.as_str()).is_some_and(|origin| origin == CHROME_EXTENSION.trim_end_matches('/'));
        if is_official || self.check_key(headers).is_ok() { Sender::Trusted } else { Sender::Anyone }
    }

    /// Browser extensions and local programs may send requests, web pages may not.
    fn check_sender(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        let refuse = |reason| Err(Refusal::new(StatusCode::FORBIDDEN, reason));
        if !text(headers, header::HOST.as_str()).is_some_and(|host| is_this_pc(host, self.port)) {
            return refuse("forbidden host");
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let Ok(origin) = origin.to_str() else { return refuse("forbidden origin") };
            if !is_extension(origin) {
                return refuse(PAGES_REFUSED);
            }
        } else if matches!(text(headers, "sec-fetch-site"), Some("cross-site" | "same-site" | "same-origin")) {
            // What a page loads without an `Origin` (images, scripts) is marked like this;
            // extensions and local programs never are.
            return refuse(PAGES_REFUSED);
        }
        // Forms and links that lead here are marked like this; what an extension sends is not.
        if matches!(text(headers, "sec-fetch-mode"), Some("navigate" | "nested-navigate")) {
            return refuse("navigation requests are not allowed");
        }
        Ok(())
    }

    fn check_key(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        self.require_key()?;
        let given = text(headers, API_KEY_HEADER).unwrap_or_default();
        if secrets_match(given, &self.api_key) { Ok(()) } else { Err(Refusal::new(StatusCode::UNAUTHORIZED, "invalid API key")) }
    }

    fn prove(&self, challenge: &str) -> Result<String, Refusal> {
        if !CHALLENGE_LENGTH.contains(&challenge.len()) || !challenge.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Refusal::bad_request("invalid challenge"));
        }
        self.require_key()?;
        Ok(key_proof(&self.api_key, challenge))
    }

    /// An empty key would let everybody in.
    fn require_key(&self) -> Result<(), Refusal> {
        if self.api_key.is_empty() { Err(Refusal::new(StatusCode::FORBIDDEN, NO_KEY_YET)) } else { Ok(()) }
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// Whether a `Host` header names this PC (and this port, if it names one). A page that points
/// its own domain at 127.0.0.1 (DNS rebinding) still sends the name of that domain.
fn is_this_pc(host: &str, port: u16) -> bool {
    let (name, given_port) = match host.rsplit_once(':') {
        // Not a colon inside the brackets of an IPv6 address.
        Some((name, given_port)) if !given_port.contains(']') => (name, given_port.parse().ok()),
        _ => (host, None),
    };
    LOOPBACK.iter().any(|known| name.eq_ignore_ascii_case(known)) && given_port.is_none_or(|given: u16| given == port)
}

fn is_extension(origin: &str) -> bool {
    origin.split_once("://").is_some_and(|(scheme, _)| EXTENSION_SCHEMES.iter().any(|known| scheme.eq_ignore_ascii_case(known)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderName;

    #[test]
    fn origins() {
        assert!(is_extension("chrome-extension://abcdef"));
        assert!(is_extension("moz-extension://1234-5678"));
        for page in ["https://evil.example", "http://localhost:3000", "null", "file://", ""] {
            assert!(!is_extension(page), "{page}");
        }
    }

    #[test]
    fn hosts() {
        for host in ["127.0.0.1:15151", "localhost:15151", "LocalHost:15151", "[::1]:15151", "localhost", "[::1]"] {
            assert!(is_this_pc(host, 15151), "{host}");
        }
        for host in ["127.0.0.1:9999", "evil.example:15151", "127.0.0.1.evil.example:15151", "localhost::15151", "::1", ""] {
            assert!(!is_this_pc(host, 15151), "{host}");
        }
    }

    fn admit(path: &str, api_key_enforced: bool, list: &[(&'static str, &str)]) -> Result<Admission, u16> {
        let guard = Guard { port: 15151, api_key: "the key".into(), api_key_enforced };
        let headers =
            list.iter().map(|(name, value)| (HeaderName::from_static(name), HeaderValue::from_bytes(value.as_bytes()).unwrap())).collect();
        guard.admit(path, &headers).map_err(|refusal| refusal.status.as_u16())
    }

    #[test]
    fn a_request_without_a_host_is_refused() {
        assert_eq!(admit(PING, false, &[]), Err(403));
        assert_eq!(admit(PING, false, &[("host", "localhost")]), Ok(Admission::Pass));
    }

    #[test]
    fn unreadable_headers_are_not_trusted() {
        assert_eq!(admit(PING, false, &[("host", "localhost"), ("origin", "chrome-extension://\u{e9}")]), Err(403));
        assert_eq!(admit(HEADLESS, false, &[("host", "localhost"), (API_KEY_HEADER, "\u{e9}")]), Err(401));
    }

    #[test]
    fn the_key_is_asked_for_where_it_matters() {
        let host = ("host", "localhost");
        assert_eq!(admit("/add", false, &[host]), Ok(Admission::Pass));
        assert_eq!(admit("/add", true, &[host]), Err(401));
        assert_eq!(admit(HEADLESS, false, &[host]), Err(401));
        assert_eq!(admit(HEADLESS, false, &[host, (API_KEY_HEADER, "the key")]), Ok(Admission::Pass));
    }

    #[test]
    fn only_a_ping_gets_a_proof() {
        let challenge = "0".repeat(32);
        let headers = [("host", "localhost"), (CHALLENGE_HEADER, challenge.as_str())];
        assert_eq!(admit(PING, true, &headers), Ok(Admission::Prove(key_proof("the key", &challenge))));
        assert_eq!(admit("/add", true, &headers), Err(401));
        for bad in [&challenge[1..], &"0".repeat(129), &"x".repeat(32)] {
            assert_eq!(admit(PING, true, &[("host", "localhost"), (CHALLENGE_HEADER, bad)]), Err(400), "{bad}");
        }
    }
}
