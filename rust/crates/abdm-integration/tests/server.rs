//! The API as the extension, scripts and web pages see it.

#![expect(clippy::unwrap_used, reason = "the helpers of a test may fail it, too")]

use abdm_integration::{
    AddDownloadsRequest, ApiQueue, CHALLENGE_HEADER, IntegrationHandler, NewDownloadTask, PROOF_HEADER, RecentRequests, ServerConfig,
    ServerHandle, SourceKind, key_proof, start,
};
use reqwest::{Client, RequestBuilder};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const KEY: &str = "k3y-for-tests-0123456789abcdef";
const BODY: &str = r#"{"items":[{"type":"http","link":"https://example.com/a.zip"}],"requestId":"abc"}"#;
const TASK: &str = r#"{"downloadSource":{"link":"https://example.com/b.iso"},"startDownload":true}"#;

/// The app's side: remembers what it was asked to do.
#[derive(Default)]
struct App {
    added: Mutex<Vec<AddDownloadsRequest>>,
    headless: Mutex<Vec<NewDownloadTask>>,
    /// Refuse the next request, like the app does with a bad link.
    refuse_next: AtomicBool,
}

impl App {
    fn refuse(&self, reason: &str) -> Result<(), String> {
        if self.refuse_next.swap(false, Ordering::SeqCst) { Err(reason.into()) } else { Ok(()) }
    }
}

impl IntegrationHandler for App {
    fn add_by_gui(&self, request: AddDownloadsRequest) -> Result<(), String> {
        self.refuse("refused")?;
        self.added.lock().unwrap().push(request);
        Ok(())
    }

    fn list_queues(&self) -> Vec<ApiQueue> {
        vec![ApiQueue { id: 0, name: "Main".into() }]
    }

    fn add_download(&self, task: NewDownloadTask) -> Result<(), String> {
        self.refuse("queue 9 not found")?;
        self.headless.lock().unwrap().push(task);
        Ok(())
    }
}

/// A running server, its app and a client.
struct Server {
    app: Arc<App>,
    recent: Arc<RecentRequests>,
    client: Client,
    handle: ServerHandle,
}

impl Server {
    async fn start(api_key: &str, api_key_enforced: bool) -> Self {
        let (app, recent) = (Arc::new(App::default()), Arc::new(RecentRequests::default()));
        let config = ServerConfig { port: 0, api_key: api_key.into(), api_key_enforced, recent: recent.clone() };
        let handle = start(config, app.clone()).await.unwrap();
        Self { app, recent, client: Client::new(), handle }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.handle.addr.port())
    }

    fn post(&self, path: &str, body: impl Into<String>) -> RequestBuilder {
        self.client.post(self.url(path)).body(body.into())
    }

    fn added(&self) -> usize {
        self.app.added.lock().unwrap().len()
    }
}

async fn status(request: RequestBuilder) -> u16 {
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn the_extension_can_add_and_ping() {
    let server = Server::start("", false).await;
    let answer = server.post("/ping", "").header("Origin", "chrome-extension://abc").send().await.unwrap();
    assert_eq!(answer.text().await.unwrap(), "pong");
    let answer = server.post("/add", BODY).header("Origin", "moz-extension://x").send().await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.headers().get("access-control-allow-origin"), None, "never send CORS headers");
    assert_eq!(answer.headers()["cache-control"], "no-store");
    assert_eq!(answer.headers()["x-content-type-options"], "nosniff");
    assert_eq!(server.added(), 1);
    let queues = server.client.get(server.url("/queues")).send().await.unwrap();
    assert_eq!(queues.headers()["content-type"], "application/json");
    assert_eq!(queues.text().await.unwrap(), r#"[{"id":0,"name":"Main"}]"#);
    server.handle.stop().await;
}

/// Byte for byte what the `HttpApi` of ab-download-manager-browser-integration sends when the
/// user clicks a download link: a POST to `http://localhost:<port>/add` without a content type
/// (so the browser says text/plain), JSON with `description` and nulls, and an `X-Api-Key`
/// only if one is set.
#[tokio::test]
async fn a_click_in_the_browser() {
    let server = Server::start("", false).await;
    let payload = r#"{"requestId":"6f1c2a9e-1111-4c4c-9f9f-123456789abc","items":[{"link":"https://cdn.example.com/files/setup.exe?token=abc","downloadPage":"https://example.com/download","headers":{"Cookie":"sid=1","User-Agent":"Mozilla/5.0","Referer":"https://example.com/download"},"description":null,"suggestedName":null,"type":"http"}],"options":{"silentAdd":false,"silentStart":false}}"#;
    let by_name = format!("http://localhost:{}", server.handle.addr.port());
    let answer = server
        .client
        .post(format!("{by_name}/add"))
        .header("Origin", "chrome-extension://kjdkfmidmepdnfmbalndiofgbgnmhnfk")
        .header("Content-Type", "text/plain;charset=UTF-8")
        .body(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text().await.unwrap(), "OK");
    let ping = server.client.post(format!("{by_name}/ping")).header("Origin", "moz-extension://abc").body("null");
    assert_eq!(status(ping).await, 200);

    let item = server.app.added.lock().unwrap()[0].items[0].clone();
    assert_eq!(item.kind, SourceKind::Http);
    assert_eq!(item.headers["Cookie"], "sid=1");
    assert_eq!(item.download_page.as_deref(), Some("https://example.com/download"));
    server.handle.stop().await;
}

#[tokio::test]
async fn web_pages_are_refused() {
    let server = Server::start("", false).await;
    for origin in ["https://evil.example", "http://localhost:8080", "null"] {
        assert_eq!(status(server.post("/add", BODY).header("Origin", origin)).await, 403, "{origin}");
    }
    let form = server.post("/add", BODY).header("Sec-Fetch-Mode", "navigate").header("Content-Type", "text/plain");
    assert_eq!(status(form).await, 403, "forms on pages");
    // `<script src="http://localhost:15151/queues">` has no origin, but is marked.
    let script = server.client.get(server.url("/queues")).header("Sec-Fetch-Site", "cross-site");
    assert_eq!(status(script).await, 403, "what pages load");
    assert_eq!(server.added(), 0);
    server.handle.stop().await;
}

#[tokio::test]
async fn dns_rebinding_is_refused() {
    let server = Server::start("", false).await;
    assert_eq!(status(server.post("/ping", "").header("Host", "attacker.example")).await, 403);
    server.handle.stop().await;
}

#[tokio::test]
async fn scripts_need_the_key() {
    const PATH: &str = "/start-headless-download";
    let server = Server::start(KEY, false).await;
    assert_eq!(status(server.post(PATH, TASK)).await, 401);
    assert_eq!(status(server.post(PATH, TASK).header("X-Api-Key", "wrong")).await, 401);
    assert_eq!(server.app.headless.lock().unwrap().len(), 0);
    assert_eq!(status(server.post(PATH, TASK).header("X-Api-Key", KEY)).await, 200);
    assert_eq!(server.app.headless.lock().unwrap().len(), 1);
    // They are told what went wrong.
    server.app.refuse_next.store(true, Ordering::SeqCst);
    let answer = server.post(PATH, TASK).header("X-Api-Key", KEY).send().await.unwrap();
    assert_eq!(answer.status(), 400);
    assert_eq!(answer.text().await.unwrap(), "queue 9 not found");
    server.handle.stop().await;

    let server = Server::start("", false).await;
    assert_eq!(status(server.post(PATH, TASK).header("X-Api-Key", "")).await, 403, "no key is set in the app");
    server.handle.stop().await;
}

/// The official extension has a switch for it. Everybody else needs the key; without it, the
/// links are not refused, but the app asks the user.
#[tokio::test]
async fn only_those_the_user_trusts_add_without_asking() {
    const SILENT: &str = r#"{"items":[{"link":"https://example.com/a.zip"}],"options":{"silentAdd":true,"silentStart":true}}"#;
    for (name, value, is_trusted) in [
        ("Origin", "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj", true),
        ("X-Api-Key", KEY, true),
        ("Origin", "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", false),
        ("Origin", "moz-extension://6f1c2a9e-1111-4c4c-9f9f-123456789abc", false),
        ("X-Api-Key", "wrong", false),
        ("User-Agent", "a program", false),
    ] {
        let server = Server::start(KEY, false).await;
        assert_eq!(status(server.post("/add", SILENT).header(name, value)).await, 200, "{value}");
        let options = server.app.added.lock().unwrap()[0].options.clone();
        assert_eq!((options.silent_add, options.silent_start), (is_trusted, is_trusted), "{value}");
        server.handle.stop().await;
    }
}

/// Browsers look for "localhost" on `[::1]` first. Whoever listens there gets the cookies.
#[tokio::test]
async fn both_addresses_of_this_pc_lead_to_the_app() {
    let server = Server::start("", false).await;
    assert!(!server.handle.ipv6_is_taken);
    let by_ipv6 = server.client.post(format!("http://[::1]:{}/ping", server.handle.addr.port()));
    assert_eq!(status(by_ipv6).await, 200);
    server.handle.stop().await;

    let other_program = TcpListener::bind("[::1]:0").await.unwrap();
    let port = other_program.local_addr().unwrap().port();
    let config = ServerConfig { port, api_key: KEY.into(), api_key_enforced: false, recent: Arc::default() };
    let handle = start(config, Arc::new(App::default())).await.unwrap();
    assert!(handle.ipv6_is_taken, "the app goes on, and can tell the user");
    handle.stop().await;
}

/// The app stops and starts its server when the user changes a setting of it.
#[tokio::test]
async fn a_client_that_hangs_does_not_hold_up_the_app() {
    let server = Server::start("", false).await;
    let addr = server.handle.addr;
    let mut hanging = TcpStream::connect(addr).await.unwrap();
    hanging.write_all(b"POST /add HTTP/1.1\r\nHost: localhost\r\n").await.unwrap();
    assert_eq!(status(server.post("/ping", "")).await, 200);
    timeout(Duration::from_secs(5), server.handle.stop()).await.expect("it stops anyway");
    let again = ServerConfig { port: addr.port(), api_key: KEY.into(), api_key_enforced: false, recent: Arc::default() };
    start(again, Arc::new(App::default())).await.expect("the port is free again").stop().await;
}

#[tokio::test]
async fn only_a_few_requests_are_taken_at_once() {
    let server = Server::start("", false).await;
    let mut visitors = Vec::new();
    for _ in 0..16 {
        visitors.push(TcpStream::connect(server.handle.addr).await.unwrap());
    }
    let mut waiting = tokio::spawn(status(server.post("/ping", "")));
    assert!(timeout(Duration::from_millis(300), &mut waiting).await.is_err(), "there is no place left");
    drop(visitors);
    assert_eq!(waiting.await.unwrap(), 200);
    server.handle.stop().await;
}

#[tokio::test]
async fn the_key_can_be_asked_for_everywhere() {
    let server = Server::start(KEY, true).await;
    assert_eq!(status(server.post("/ping", "")).await, 401);
    assert_eq!(status(server.post("/ping", "").header("X-Api-Key", KEY)).await, 200);
    server.handle.stop().await;
}

/// "Download selected" on a page with many links, of a site with large cookies.
#[tokio::test]
async fn a_selection_of_many_links() {
    let server = Server::start("", false).await;
    let cookie = "c".repeat(3500);
    let links: Vec<String> =
        (0..600).map(|number| format!(r#"{{"link":"https://example.com/{number}.zip","headers":{{"Cookie":"{cookie}"}}}}"#)).collect();
    assert_eq!(status(server.post("/add", format!(r#"{{"items":[{}]}}"#, links.join(",")))).await, 200);
    assert_eq!(server.app.added.lock().unwrap()[0].items.len(), 500, "as many as the window can show");
    server.handle.stop().await;
}

#[tokio::test]
async fn bad_requests_and_repeats() {
    let server = Server::start("", false).await;
    assert_eq!(status(server.post("/add", "{oops")).await, 400);
    assert_eq!(status(server.post("/add", r#"{"items":[]}"#)).await, 400);
    assert_eq!(status(server.post("/add", "x".repeat(4 * 1024 * 1024 + 1))).await, 413);
    // The extension tries again with the same id: handled once.
    assert_eq!(status(server.post("/add", BODY)).await, 200);
    assert_eq!(status(server.post("/add", BODY)).await, 200);
    assert_eq!(server.added(), 1);
    server.handle.stop().await;
}

#[tokio::test]
async fn the_app_proves_that_it_knows_the_key() {
    let server = Server::start(KEY, true).await;
    let challenge = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    // The proof needs no key, even where every request does.
    let answer = server.post("/ping", "").header(CHALLENGE_HEADER, challenge).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    let proof = answer.headers()[PROOF_HEADER].to_str().unwrap().to_owned();
    assert_eq!(proof, key_proof(KEY, challenge));
    assert!(!proof.contains(KEY));
    assert_eq!(answer.text().await.unwrap(), "pong");
    assert_eq!(status(server.post("/ping", "").header(CHALLENGE_HEADER, "short")).await, 400);
    assert_eq!(status(server.post("/ping", "")).await, 401, "without a challenge the key is asked for");
    server.handle.stop().await;
}

/// One click comes over several ways in with the same `requestId`: HTTP, native messaging
/// (which posts to the same server) and an `abdm://` link that the app handles itself, with
/// the server's record. A request that failed is forgotten, so the next try is handled.
#[tokio::test]
async fn repeats_are_recognised_across_all_ways_in() {
    let server = Server::start("", false).await;
    server.app.refuse_next.store(true, Ordering::SeqCst);
    assert_eq!(status(server.post("/add", BODY)).await, 400);
    assert_eq!(status(server.post("/add", BODY)).await, 200);
    assert_eq!(server.added(), 1);

    // The same click as an `abdm://` link afterwards is a repeat, another one is not.
    assert!(!server.recent.first_time(Some("abc")));
    assert!(server.recent.first_time(Some("def")));
    // And the other way round.
    assert_eq!(status(server.post("/add", BODY.replace("abc", "def"))).await, 200);
    assert_eq!(server.added(), 1);
    server.handle.stop().await;
}
