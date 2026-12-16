//! The local HTTP API that browser extensions and scripts use to hand downloads to the app.
//!
//! It is wire-compatible with AB Download Manager's integration server (same port, paths
//! and JSON), and adds protections the original does not have:
//!
//! * listens on 127.0.0.1 only;
//! * **web pages cannot use it**: any request with an `http(s)://` or `null` `Origin`
//!   is refused, which stops a malicious site from silently pushing downloads
//!   (browsers always send `Origin` on cross-site POSTs); no CORS headers are ever sent,
//!   so pages cannot read responses either;
//! * **DNS-rebinding protection**: the `Host` header must be the loopback address;
//! * API key (`X-Api-Key`) compared in constant time; always required for headless
//!   downloads, and the key can be enforced for every endpoint;
//! * 1 MiB body limit, bounded item counts and link lengths, request-id de-duplication.

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub const DEFAULT_PORT: u16 = 15151;
pub const API_KEY_HEADER: &str = "x-api-key";
const MAX_BODY: usize = 1024 * 1024;
const MAX_ITEMS: usize = 500;
const MAX_LINK_LEN: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;

// ----------------------------------------------------------------- wire models

/// A link sent by the extension. `type` is `"http"` (default) or `"hls"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSource {
    #[serde(rename = "type", default = "default_kind")]
    pub kind: String,
    pub link: String,
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub download_page: Option<String>,
    #[serde(default)]
    pub suggested_name: Option<String>,
}

fn default_kind() -> String {
    "http".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AddOptions {
    pub silent_add: bool,
    pub silent_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AddDownloadsRequest {
    pub items: Vec<DownloadSource>,
    #[serde(default)]
    pub options: AddOptions,
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AddBody {
    Full(AddDownloadsRequest),
    /// The older documented form: a bare array of sources.
    Legacy(Vec<DownloadSource>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NewDownloadTask {
    pub download_source: DownloadSource,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub queue_id: Option<u64>,
    #[serde(default)]
    pub category_id: Option<u64>,
    #[serde(default)]
    pub start_download: bool,
    #[serde(default)]
    pub start_queue: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApiQueue {
    pub id: u64,
    pub name: String,
}

// ----------------------------------------------------------------- handler

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the app does with requests. Errors are short user-facing messages.
pub trait IntegrationHandler: Send + Sync + 'static {
    /// From the browser: show the app's "new download" UI (or add silently if asked).
    fn add_by_gui(&self, req: AddDownloadsRequest) -> BoxFuture<'_, Result<(), String>>;
    fn list_queues(&self) -> Vec<ApiQueue>;
    /// Fully specified download from a script; no UI.
    fn add_download(&self, task: NewDownloadTask) -> BoxFuture<'_, Result<u64, String>>;
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub api_key: String,
    pub api_key_enforced: bool,
    /// Requests already received, shared with the app's other ways in (`abdm://` links), so
    /// one click that the extension sends over several of them is handled once.
    pub recent: Arc<RecentRequests>,
}

/// The extension gives each click a `requestId` and sends it again, with the same id, over
/// its next way in (HTTP, native messaging, `abdm://` link) when one fails or times out.
/// This remembers the last few ids so such repeats are ignored.
#[derive(Debug, Default)]
pub struct RecentRequests {
    ids: Mutex<VecDeque<String>>,
}

impl RecentRequests {
    const KEEP: usize = 256;

    /// Record a request's `requestId`. False if it was seen before (a repeat to ignore).
    /// Requests without a usable id are always new.
    pub fn first_time(&self, request_id: Option<&str>) -> bool {
        let Some(id) = usable_id(request_id) else { return true };
        let mut ids = self.ids.lock().unwrap_or_else(|p| p.into_inner());
        if ids.iter().any(|s| s == id) {
            return false;
        }
        ids.push_back(id.to_string());
        if ids.len() > Self::KEEP {
            ids.pop_front();
        }
        true
    }

    /// Forget an id again: adding that request failed, so a retry must be handled.
    pub fn forget(&self, request_id: Option<&str>) {
        if let Some(id) = usable_id(request_id) {
            self.ids.lock().unwrap_or_else(|p| p.into_inner()).retain(|s| s != id);
        }
    }
}

fn usable_id(request_id: Option<&str>) -> Option<&str> {
    request_id.filter(|r| !r.is_empty() && r.len() <= 128)
}

/// Generate a random 256-bit API key.
pub fn generate_api_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

struct AppState {
    handler: Arc<dyn IntegrationHandler>,
    config: ServerConfig,
    port: u16,
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.task).await;
    }
}

/// Bind to 127.0.0.1:`port` (0 = any free port) and serve until stopped.
pub async fn start(config: ServerConfig, handler: Arc<dyn IntegrationHandler>) -> std::io::Result<ServerHandle> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).await?;
    let addr = listener.local_addr()?;
    let state = Arc::new(AppState { handler, port: addr.port(), config });
    let app = router(state);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let r = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = rx.await;
        });
        if let Err(e) = r.await {
            tracing::error!("integration server stopped: {e}");
        }
    });
    tracing::info!("integration server listening on {addr}");
    Ok(ServerHandle { addr, shutdown: Some(tx), task })
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/ping", post(ping))
        .route("/queues", get(queues))
        .route("/add", post(add))
        .route("/start-headless-download", post(headless))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

fn reject(status: StatusCode, msg: &'static str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], msg).into_response()
}

/// Origin, Host and API-key checks applied to every request.
async fn guard(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    if !host_is_loopback(h, st.port) {
        return reject(StatusCode::FORBIDDEN, "forbidden host");
    }
    let from_extension = match h.get(header::ORIGIN) {
        Some(origin) => {
            let Ok(origin) = origin.to_str() else {
                return reject(StatusCode::FORBIDDEN, "forbidden origin");
            };
            if !origin_is_extension(origin) {
                return reject(StatusCode::FORBIDDEN, "web pages may not use this API");
            }
            true
        }
        None => false,
    };
    // Browsers mark requests a page makes (images, scripts, GETs without Origin) as
    // cross-site/same-site; extensions and local programs never look like that.
    if !from_extension && matches!(h.get("sec-fetch-site").and_then(|v| v.to_str().ok()), Some("cross-site" | "same-site" | "same-origin"))
    {
        return reject(StatusCode::FORBIDDEN, "web pages may not use this API");
    }
    // Requests a page makes through a form/navigation carry this; extensions' fetches do not.
    if matches!(h.get("sec-fetch-mode").and_then(|v| v.to_str().ok()), Some("navigate" | "nested-navigate")) {
        return reject(StatusCode::FORBIDDEN, "navigation requests are not allowed");
    }
    // Programs (our native-messaging host) can ask the app to prove it knows the API key
    // before they send it anything sensitive, so a program squatting on the port while the
    // app is closed gets nothing. The proof is a keyed hash of a random challenge; it does
    // not reveal the key, so it needs no key itself.
    if req.uri().path() == "/ping" {
        if let Some(challenge) = h.get(CHALLENGE_HEADER).and_then(|v| v.to_str().ok()) {
            if challenge.len() < 32 || challenge.len() > 128 || !challenge.bytes().all(|b| b.is_ascii_hexdigit()) {
                return reject(StatusCode::BAD_REQUEST, "invalid challenge");
            }
            if st.config.api_key.is_empty() {
                return reject(StatusCode::FORBIDDEN, "set an API key in the app settings first");
            }
            let mut resp = (StatusCode::OK, "pong").into_response();
            if let Ok(v) = key_proof(&st.config.api_key, challenge).parse() {
                resp.headers_mut().insert(PROOF_HEADER, v);
            }
            resp.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().expect("static"));
            return resp;
        }
    }
    let headless = req.uri().path() == "/start-headless-download";
    let needs_key = headless || st.config.api_key_enforced;
    if needs_key {
        if st.config.api_key.is_empty() {
            return reject(StatusCode::FORBIDDEN, "set an API key in the app settings first");
        }
        let given = h.get(API_KEY_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !constant_time_eq(given.as_bytes(), st.config.api_key.as_bytes()) {
            return reject(StatusCode::UNAUTHORIZED, "invalid API key");
        }
    }
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert("x-content-type-options", "nosniff".parse().expect("static"));
    headers.insert(header::CACHE_CONTROL, "no-store".parse().expect("static"));
    resp
}

pub const CHALLENGE_HEADER: &str = "x-abdm-challenge";
pub const PROOF_HEADER: &str = "x-abdm-proof";

/// `hex(SHA-256(key || 0 || challenge || 0 || key))`: proves knowledge of the API key.
pub fn key_proof(key: &str, challenge: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    h.update([0]);
    h.update(challenge.as_bytes());
    h.update([0]);
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

fn host_is_loopback(h: &HeaderMap, port: u16) -> bool {
    let Some(host) = h.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let (name, p) = match host.rsplit_once(':') {
        Some((n, p)) if !n.ends_with(':') && !p.contains(']') => (n.to_string(), p.parse::<u16>().ok()),
        _ => (host.clone(), None),
    };
    let name_ok = matches!(name.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    let port_ok = p.is_none_or(|p| p == port);
    name_ok && port_ok
}

fn origin_is_extension(origin: &str) -> bool {
    let scheme = origin.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("chrome-extension" | "moz-extension" | "safari-web-extension" | "ms-browser-extension" | "extension"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn validate_source(s: &DownloadSource) -> Result<(), &'static str> {
    if s.link.is_empty() || s.link.len() > MAX_LINK_LEN {
        return Err("invalid link");
    }
    if s.headers.as_ref().is_some_and(|h| h.len() > MAX_HEADERS) {
        return Err("too many headers");
    }
    Ok(())
}

async fn ping() -> &'static str {
    "pong"
}

async fn queues(State(st): State<Arc<AppState>>) -> Response {
    let body = serde_json::to_string(&st.handler.list_queues()).unwrap_or_else(|_| "[]".into());
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// Parse and validate an "add downloads" request (the `/add` body, also used by `abdm://add`).
pub fn parse_add_request(body: &str) -> Result<AddDownloadsRequest, &'static str> {
    let req = match serde_json::from_str::<AddBody>(body) {
        Ok(AddBody::Full(r)) => r,
        Ok(AddBody::Legacy(items)) => AddDownloadsRequest { items, options: AddOptions::default(), request_id: None },
        Err(_) => return Err("invalid request body"),
    };
    if req.items.is_empty() || req.items.len() > MAX_ITEMS {
        return Err("invalid number of items");
    }
    if req.items.iter().any(|s| validate_source(s).is_err()) {
        return Err("invalid item");
    }
    Ok(req)
}

async fn add(State(st): State<Arc<AppState>>, body: String) -> Response {
    let req = match parse_add_request(&body) {
        Ok(r) => r,
        Err(e) => return reject(StatusCode::BAD_REQUEST, e),
    };
    let request_id = req.request_id.clone();
    if !st.config.recent.first_time(request_id.as_deref()) {
        return "OK".into_response();
    }
    match st.handler.add_by_gui(req).await {
        Ok(()) => "OK".into_response(),
        Err(e) => {
            st.config.recent.forget(request_id.as_deref());
            tracing::warn!("add from integration failed: {e}");
            reject(StatusCode::BAD_REQUEST, "could not add download")
        }
    }
}

async fn headless(State(st): State<Arc<AppState>>, body: String) -> Response {
    let Ok(task) = serde_json::from_str::<NewDownloadTask>(&body) else {
        return reject(StatusCode::BAD_REQUEST, "invalid request body");
    };
    if validate_source(&task.download_source).is_err() {
        return reject(StatusCode::BAD_REQUEST, "invalid item");
    }
    match st.handler.add_download(task).await {
        Ok(_) => "OK".into_response(),
        Err(e) => {
            tracing::warn!("headless download failed: {e}");
            (StatusCode::BAD_REQUEST, e).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert!(origin_is_extension("chrome-extension://abcdef"));
        assert!(origin_is_extension("moz-extension://1234-5678"));
        assert!(!origin_is_extension("https://evil.example"));
        assert!(!origin_is_extension("http://localhost:3000"));
        assert!(!origin_is_extension("null"));
        assert!(!origin_is_extension("file://"));
    }

    #[test]
    fn hosts() {
        let mk = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, v.parse().unwrap());
            h
        };
        assert!(host_is_loopback(&mk("127.0.0.1:15151"), 15151));
        assert!(host_is_loopback(&mk("localhost:15151"), 15151));
        assert!(host_is_loopback(&mk("[::1]:15151"), 15151));
        assert!(host_is_loopback(&mk("localhost"), 15151));
        assert!(!host_is_loopback(&mk("127.0.0.1:9999"), 15151));
        assert!(!host_is_loopback(&mk("evil.example:15151"), 15151));
        assert!(!host_is_loopback(&mk("127.0.0.1.evil.example:15151"), 15151));
        assert!(!host_is_loopback(&HeaderMap::new(), 15151));
    }

    #[test]
    fn ct_eq() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn parses_extension_payloads() {
        let full = r#"{"items":[{"type":"http","link":"https://x/a.zip","headers":{"Cookie":"a"},"downloadPage":"https://x/","suggestedName":"a.zip"}],"options":{"silentAdd":true},"requestId":"r1"}"#;
        match serde_json::from_str::<AddBody>(full).unwrap() {
            AddBody::Full(r) => {
                assert_eq!(r.items[0].suggested_name.as_deref(), Some("a.zip"));
                assert!(r.options.silent_add);
            }
            _ => panic!("expected full form"),
        }
        let legacy = r#"[{"link":"https://x/a.zip"}]"#;
        match serde_json::from_str::<AddBody>(legacy).unwrap() {
            AddBody::Legacy(v) => assert_eq!(v[0].kind, "http"),
            _ => panic!("expected legacy form"),
        }
        let headless = r#"{"downloadSource":{"type":"http","link":"https://x/b"},"folder":"C:/D","startDownload":true}"#;
        let t: NewDownloadTask = serde_json::from_str(headless).unwrap();
        assert!(t.start_download);
    }

    #[test]
    fn api_keys_are_random_and_long() {
        let (a, b) = (generate_api_key(), generate_api_key());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
