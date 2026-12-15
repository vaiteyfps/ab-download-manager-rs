use abdm_integration::*;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Fake {
    added: Mutex<Vec<AddDownloadsRequest>>,
    headless: Mutex<Vec<NewDownloadTask>>,
}

impl IntegrationHandler for Fake {
    fn add_by_gui(&self, req: AddDownloadsRequest) -> BoxFuture<'_, Result<(), String>> {
        self.added.lock().unwrap().push(req);
        Box::pin(async { Ok(()) })
    }
    fn list_queues(&self) -> Vec<ApiQueue> {
        vec![ApiQueue { id: 0, name: "Main".into() }]
    }
    fn add_download(&self, task: NewDownloadTask) -> BoxFuture<'_, Result<u64, String>> {
        self.headless.lock().unwrap().push(task);
        Box::pin(async { Ok(7) })
    }
}

const KEY: &str = "k3y-for-tests-0123456789abcdef";
const BODY: &str = r#"{"items":[{"type":"http","link":"https://example.com/a.zip"}],"requestId":"abc"}"#;

async fn setup(enforced: bool, key: &str) -> (String, Arc<Fake>, ServerHandle) {
    let fake = Arc::new(Fake::default());
    let h = start(ServerConfig { port: 0, api_key: key.into(), api_key_enforced: enforced }, fake.clone()).await.unwrap();
    (format!("http://127.0.0.1:{}", h.addr.port()), fake, h)
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

#[tokio::test]
async fn extension_can_add_and_ping() {
    let (base, fake, h) = setup(false, "").await;
    let c = client();
    let r = c.post(format!("{base}/ping")).header("Origin", "chrome-extension://abc").send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), "pong");
    let r = c.post(format!("{base}/add")).header("Origin", "moz-extension://x").body(BODY).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers().get("access-control-allow-origin"), None, "never send CORS headers");
    let q: Vec<ApiQueue> = c.get(format!("{base}/queues")).send().await.unwrap().json().await.unwrap();
    assert_eq!(q[0].name, "Main");
    assert_eq!(fake.added.lock().unwrap().len(), 1);
    h.stop().await;
}

/// Byte-for-byte what ab-download-manager-browser-integration's HttpApi sends when the user
/// clicks a download link: POST to http://localhost:<port>/add, no Content-Type (so the
/// browser uses text/plain), JSON with `description` and nulls, `X-Api-Key` only if configured.
#[tokio::test]
async fn real_extension_click_to_download_request() {
    let (base, fake, h) = setup(false, "").await;
    let port = h.addr.port();
    let payload = r#"{"requestId":"6f1c2a9e-1111-4c4c-9f9f-123456789abc","items":[{"link":"https://cdn.example.com/files/setup.exe?token=abc","downloadPage":"https://example.com/download","headers":{"Cookie":"sid=1","User-Agent":"Mozilla/5.0","Referer":"https://example.com/download"},"description":null,"suggestedName":null,"type":"http"}],"options":{"silentAdd":false,"silentStart":false}}"#;
    let c = client();
    let r = c
        .post(format!("http://localhost:{port}/add"))
        .header("Origin", "chrome-extension://kjdkfmidmepdnfmbalndiofgbgnmhnfk")
        .header("Content-Type", "text/plain;charset=UTF-8")
        .body(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "OK");
    let ping = c.post(format!("http://localhost:{port}/ping")).header("Origin", "moz-extension://abc").body("null").send().await.unwrap();
    assert_eq!(ping.status(), 200);
    {
        let added = fake.added.lock().unwrap();
        assert_eq!(added[0].items[0].headers.as_ref().unwrap()["Cookie"], "sid=1");
        assert_eq!(added[0].items[0].download_page.as_deref(), Some("https://example.com/download"));
    }
    let _ = base;
    h.stop().await;
}

#[tokio::test]
async fn web_pages_are_rejected() {
    let (base, fake, h) = setup(false, "").await;
    let c = client();
    for origin in ["https://evil.example", "http://localhost:8080", "null"] {
        let r = c.post(format!("{base}/add")).header("Origin", origin).body(BODY).send().await.unwrap();
        assert_eq!(r.status(), 403, "{origin}");
    }
    let r = c
        .post(format!("{base}/add"))
        .header("Sec-Fetch-Mode", "navigate")
        .header("Content-Type", "text/plain")
        .body(BODY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "form posts from pages are rejected");
    // e.g. <script src="http://localhost:15151/queues"> sends no Origin but is marked cross-site.
    let r = c.get(format!("{base}/queues")).header("Sec-Fetch-Site", "cross-site").send().await.unwrap();
    assert_eq!(r.status(), 403, "page subresource requests are rejected");
    assert!(fake.added.lock().unwrap().is_empty());
    h.stop().await;
}

#[tokio::test]
async fn dns_rebinding_is_rejected() {
    let (base, _fake, h) = setup(false, "").await;
    let r = client().post(format!("{base}/ping")).header("Host", "attacker.example").send().await.unwrap();
    assert_eq!(r.status(), 403);
    h.stop().await;
}

#[tokio::test]
async fn headless_requires_key() {
    let (base, fake, h) = setup(false, KEY).await;
    let c = client();
    let task = r#"{"downloadSource":{"link":"https://example.com/b.iso"},"startDownload":true}"#;
    let r = c.post(format!("{base}/start-headless-download")).body(task).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = c.post(format!("{base}/start-headless-download")).header("X-Api-Key", "wrong").body(task).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = c.post(format!("{base}/start-headless-download")).header("X-Api-Key", KEY).body(task).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(fake.headless.lock().unwrap().len(), 1);
    h.stop().await;
}

#[tokio::test]
async fn headless_refused_without_configured_key() {
    let (base, _fake, h) = setup(false, "").await;
    let task = r#"{"downloadSource":{"link":"https://example.com/b.iso"}}"#;
    let r = client().post(format!("{base}/start-headless-download")).header("X-Api-Key", "").body(task).send().await.unwrap();
    assert_eq!(r.status(), 403);
    h.stop().await;
}

#[tokio::test]
async fn enforced_key_applies_everywhere() {
    let (base, _fake, h) = setup(true, KEY).await;
    let c = client();
    assert_eq!(c.post(format!("{base}/ping")).send().await.unwrap().status(), 401);
    assert_eq!(c.post(format!("{base}/ping")).header("X-Api-Key", KEY).send().await.unwrap().status(), 200);
    h.stop().await;
}

#[tokio::test]
async fn bad_input_and_duplicates() {
    let (base, fake, h) = setup(false, "").await;
    let c = client();
    assert_eq!(c.post(format!("{base}/add")).body("{oops").send().await.unwrap().status(), 400);
    assert_eq!(c.post(format!("{base}/add")).body(r#"{"items":[]}"#).send().await.unwrap().status(), 400);
    let huge = "x".repeat(2 * 1024 * 1024);
    assert_eq!(c.post(format!("{base}/add")).body(huge).send().await.unwrap().status(), 413);
    // The same requestId sent twice (extension retry) is only handled once.
    c.post(format!("{base}/add")).body(BODY).send().await.unwrap();
    c.post(format!("{base}/add")).body(BODY).send().await.unwrap();
    assert_eq!(fake.added.lock().unwrap().len(), 1);
    h.stop().await;
}

#[tokio::test]
async fn ping_proves_key_without_revealing_it() {
    let (base, _fake, h) = setup(true, KEY).await;
    let c = client();
    let challenge = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    // No key needed for the proof, even when the key is enforced.
    let r = c.post(format!("{base}/ping")).header(CHALLENGE_HEADER, challenge).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let proof = r.headers()[PROOF_HEADER].to_str().unwrap().to_string();
    assert_eq!(proof, key_proof(KEY, challenge));
    assert!(!proof.contains(KEY));
    let r = c.post(format!("{base}/ping")).header(CHALLENGE_HEADER, "short").send().await.unwrap();
    assert_eq!(r.status(), 400);
    // Without a challenge the enforced key still applies.
    let r = c.post(format!("{base}/ping")).send().await.unwrap();
    assert_eq!(r.status(), 401);
    h.stop().await;
}
