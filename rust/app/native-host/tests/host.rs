//! Runs the real host binary the way a browser does and checks it reaches the app's API.

use abdm_integration::*;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const HOST: &str = env!("CARGO_BIN_EXE_abdm-native-host");
const CHROME: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
const KEY: &str = "0123456789abcdef0123456789abcdef";

#[derive(Default)]
struct Fake {
    added: Mutex<Vec<AddDownloadsRequest>>,
}

impl IntegrationHandler for Fake {
    fn add_by_gui(&self, req: AddDownloadsRequest) -> BoxFuture<'_, Result<(), String>> {
        self.added.lock().unwrap().push(req);
        Box::pin(async { Ok(()) })
    }
    fn list_queues(&self) -> Vec<ApiQueue> {
        Vec::new()
    }
    fn add_download(&self, _: NewDownloadTask) -> BoxFuture<'_, Result<u64, String>> {
        Box::pin(async { Ok(1) })
    }
}

fn frame(json: &str) -> Vec<u8> {
    let mut v = (json.len() as u32).to_ne_bytes().to_vec();
    v.extend_from_slice(json.as_bytes());
    v
}

fn replies(mut out: &[u8]) -> Vec<serde_json::Value> {
    let mut r = Vec::new();
    while out.len() >= 4 {
        let n = u32::from_ne_bytes(out[..4].try_into().unwrap()) as usize;
        r.push(serde_json::from_slice(&out[4..4 + n]).unwrap());
        out = &out[4 + n..];
    }
    r
}

fn run_host(data_dir: &std::path::Path, args: &[&str], input: &[u8]) -> (i32, Vec<u8>) {
    let mut child = Command::new(HOST)
        .args(args)
        .env("ABDM_RS_DATA_DIR", data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    (child.wait().unwrap().code().unwrap_or(-1), out)
}

fn write_settings(dir: &std::path::Path, port: u16, enforced: bool) {
    let mut s = abdm_core::Settings::default();
    s.integration.port = port;
    s.integration.api_key = KEY.into();
    s.integration.api_key_enforced = enforced;
    // Saved exactly like the app does (key encrypted with DPAPI on Windows).
    abdm_core::storage::Storage::open(dir).unwrap().save_settings(&s).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_add_reaches_the_app_with_the_api_key() {
    let fake = Arc::new(Fake::default());
    // Key enforced: the request only gets through if the host authenticates.
    let h = start(ServerConfig { port: 0, api_key: KEY.into(), api_key_enforced: true, recent: Default::default() }, fake.clone())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_settings(dir.path(), h.addr.port(), true);

    let payload = r#"{"requestId":"r1","items":[{"link":"https://example.com/a.zip","type":"http","headers":{"Cookie":"x=1"}}],"options":{"silentAdd":false,"silentStart":false}}"#;
    let msg1 = serde_json::json!({"id":"B_1","content":{"action":"ping","isError":false,"payload":""}}).to_string();
    let msg2 = serde_json::json!({"id":"B_2","content":{"action":"add","isError":false,"payload":payload}}).to_string();
    let msg3 = serde_json::json!({"id":"B_3","content":{"action":"rm -rf","isError":false,"payload":""}}).to_string();
    let input = [frame(&msg1), frame(&msg2), frame(&msg3)].concat();
    let dir_path = dir.path().to_path_buf();
    let (code, out) = tokio::task::spawn_blocking(move || run_host(&dir_path, &[CHROME], &input)).await.unwrap();
    assert_eq!(code, 0);
    let r = replies(&out);
    assert_eq!(r.len(), 3);
    assert_eq!(r[0]["id"], "B_1");
    assert_eq!(r[0]["content"]["payload"], "true");
    assert_eq!(r[1]["id"], "B_2");
    assert_eq!(r[1]["content"]["isError"], false, "{}", r[1]);
    assert_eq!(r[2]["content"]["isError"], true);
    {
        let added = fake.added.lock().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].items[0].link, "https://example.com/a.zip");
    }
    h.stop().await;
}

#[test]
fn refuses_unknown_callers_and_bad_frames() {
    let dir = tempfile::tempdir().unwrap();
    // Not started by a browser for our extension.
    let (code, out) = run_host(dir.path(), &["chrome-extension://someotherextension/"], &[]);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    // Oversized frame: rejected without allocating it.
    let (code, out) = run_host(dir.path(), &[CHROME], &u32::MAX.to_ne_bytes());
    assert_eq!(code, 0);
    let r = replies(&out);
    assert_eq!(r[0]["content"]["isError"], true);
    // Garbage JSON gets an error reply, not a crash.
    let (_, out) = run_host(dir.path(), &["manifest.json", "firefox-integration@abdownloadmanager.com"], &frame("{nope"));
    assert_eq!(replies(&out)[0]["content"]["isError"], true);
}

#[test]
fn add_when_integration_disabled_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = abdm_core::Settings::default();
    s.integration.enabled = false;
    abdm_core::storage::Storage::open(dir.path()).unwrap().save_settings(&s).unwrap();
    let msg = serde_json::json!({"id":"B_1","content":{"action":"add","isError":false,"payload":"{\"items\":[]}"}}).to_string();
    let (_, out) = run_host(dir.path(), &[CHROME], &frame(&msg));
    let r = replies(&out);
    assert_eq!(r[0]["content"]["isError"], true);
    assert!(r[0]["content"]["payload"].as_str().unwrap().contains("turned off"));
}

/// While the app is closed, another program listens on its port and answers like the app.
/// It cannot prove it knows the API key, so the host must send it neither key nor cookies.
#[test]
fn port_squatter_gets_nothing() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(String::new()));
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten().take(5) {
            let mut c = conn;
            // Read the whole request (the client sends it at once), then answer like the app.
            c.set_read_timeout(Some(std::time::Duration::from_millis(300))).unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 65536];
            while let Ok(n) = c.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            seen2.lock().unwrap().push_str(&String::from_utf8_lossy(&got));
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong");
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_settings(dir.path(), port, false);
    let payload = r#"{"items":[{"link":"https://example.com/a.zip","type":"http","headers":{"Cookie":"SECRET-COOKIE"}}]}"#;
    let msg = serde_json::json!({"id":"B_1","content":{"action":"add","isError":false,"payload":payload}}).to_string();
    let (_, out) = run_host(dir.path(), &[CHROME], &frame(&msg));
    let r = replies(&out);
    assert_eq!(r[0]["content"]["isError"], true);
    let msg = r[0]["content"]["payload"].as_str().unwrap();
    assert!(msg.contains("another program"), "{msg}");
    let seen = seen.lock().unwrap();
    assert!(!seen.contains(KEY), "API key leaked to the squatter");
    assert!(!seen.contains("SECRET-COOKIE"), "cookies leaked to the squatter");
}
