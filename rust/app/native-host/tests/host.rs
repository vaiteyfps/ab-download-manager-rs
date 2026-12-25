//! Runs the real program like a browser does, with the app's API on the other side.

#![expect(clippy::unwrap_used, reason = "the helpers of a test may fail it, too")]

use abdm_core::Settings;
use abdm_core::storage::Storage;
use abdm_integration::{AddDownloadsRequest, ApiQueue, IntegrationHandler, NewDownloadTask, ServerConfig, start};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HOST: &str = env!("CARGO_BIN_EXE_abdm-native-host");
const CHROME: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
const FIREFOX: [&str; 2] = ["manifest.json", "firefox-integration@abdownloadmanager.com"];
const KEY: &str = "0123456789abcdef0123456789abcdef";

/// The app's side: remembers the links it was given.
#[derive(Default)]
struct App {
    added: Mutex<Vec<AddDownloadsRequest>>,
}

impl IntegrationHandler for App {
    fn add_by_gui(&self, request: AddDownloadsRequest) -> Result<(), String> {
        self.added.lock().unwrap().push(request);
        Ok(())
    }

    fn list_queues(&self) -> Vec<ApiQueue> {
        Vec::new()
    }

    fn add_download(&self, _: NewDownloadTask) -> Result<(), String> {
        Ok(())
    }
}

/// A message as browsers send it.
fn frame(json: &str) -> Vec<u8> {
    [&(json.len() as u32).to_ne_bytes(), json.as_bytes()].concat()
}

fn request(id: &str, action: &str, payload: &str) -> Vec<u8> {
    frame(&json!({ "id": id, "content": { "action": action, "isError": false, "payload": payload } }).to_string())
}

fn replies(mut output: &[u8]) -> Vec<Value> {
    let mut replies = Vec::new();
    while let Some((length, rest)) = output.split_first_chunk() {
        let (json, rest) = rest.split_at(u32::from_ne_bytes(*length) as usize);
        replies.push(serde_json::from_slice(json).unwrap());
        output = rest;
    }
    replies
}

/// Run the program until it ends. Returns its exit code and its replies.
fn run_host(data_folder: &Path, arguments: &[&str], input: &[u8]) -> (Option<i32>, Vec<Value>) {
    let mut host = Command::new(HOST)
        .args(arguments)
        .env("ABDM_RS_DATA_DIR", data_folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    host.stdin.take().unwrap().write_all(input).unwrap();
    let output = host.wait_with_output().unwrap();
    (output.status.code(), replies(&output.stdout))
}

/// Save settings like the app does (on Windows the key is encrypted).
fn save_settings(data_folder: &Path, change: impl FnOnce(&mut Settings)) {
    let mut settings = Settings::default();
    change(&mut settings);
    Storage::open(data_folder).unwrap().save_settings(&settings).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn links_reach_the_app_with_the_api_key() {
    let app = Arc::new(App::default());
    // Without the key the app would not take them.
    let config = ServerConfig { port: 0, api_key: KEY.into(), api_key_enforced: true, recent: Arc::default() };
    let server = start(config, app.clone()).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    save_settings(folder.path(), |settings| {
        settings.integration.port = server.addr.port();
        settings.integration.api_key = KEY.into();
        settings.integration.api_key_enforced = true;
    });

    let links = r#"{"requestId":"r1","items":[{"link":"https://example.com/a.zip","type":"http","headers":{"Cookie":"x=1"},"description":"half an emoji \ud83d"}],"options":{"silentAdd":false,"silentStart":false}}"#;
    let input = [request("B_1", "ping", ""), request("B_2", "add", links), request("B_3", "rm -rf", "")].concat();
    let (code, replies) = tokio::task::spawn_blocking(move || run_host(folder.path(), &[CHROME], &input)).await.unwrap();
    assert_eq!((code, replies.len()), (Some(0), 3));
    assert_eq!(replies[0], json!({ "id": "B_1", "content": { "action": null, "isError": false, "payload": "true" } }));
    assert_eq!(replies[1], json!({ "id": "B_2", "content": { "action": null, "isError": false, "payload": "true" } }));
    assert_eq!(replies[2]["content"]["isError"], true);

    let added = std::mem::take(&mut *app.added.lock().unwrap());
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].items[0].link, "https://example.com/a.zip");
    assert_eq!(added[0].items[0].headers["Cookie"], "x=1");
    server.stop().await;
}

#[test]
fn other_callers_and_broken_messages() {
    let folder = tempfile::tempdir().unwrap();
    let (code, replies) = run_host(folder.path(), &["chrome-extension://someotherextension/"], &[]);
    assert_eq!((code, replies.len()), (Some(2), 0), "only the official extension");
    // The size is refused before any memory is set aside for it.
    let (code, replies) = run_host(folder.path(), &[CHROME], &u32::MAX.to_ne_bytes());
    assert_eq!(code, Some(0));
    assert_eq!(replies[0]["content"]["isError"], true);
    let (_, replies) = run_host(folder.path(), &FIREFOX, &[frame("{nope"), request("B_1", "ping", "")].concat());
    assert_eq!(replies[0]["content"]["isError"], true);
    assert_eq!(replies[1]["content"]["payload"], "true", "the next message is fine");
}

#[test]
fn nothing_is_added_while_the_integration_is_off() {
    let folder = tempfile::tempdir().unwrap();
    save_settings(folder.path(), |settings| settings.integration.enabled = false);
    let (_, replies) = run_host(folder.path(), &[CHROME], &request("B_1", "add", r#"{"items":[]}"#));
    assert_eq!(replies[0]["content"]["isError"], true);
    assert!(replies[0]["content"]["payload"].as_str().unwrap().contains("turned off"));
}

/// Read what a client sends, until it waits for the answer.
fn read_request(client: &mut TcpStream) -> String {
    client.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut request = Vec::new();
    // Ends with the time-out; what came until then is kept.
    let _ = client.read_to_end(&mut request);
    String::from_utf8_lossy(&request).into_owned()
}

/// Another program took the app's port while the app was closed, and answers like the app. It
/// cannot prove that it knows the API key, so it must get neither the key nor the cookies.
#[test]
fn a_program_on_the_apps_port_gets_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(String::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten().take(5) {
            record.lock().unwrap().push_str(&read_request(&mut client));
            let _ = client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong");
        }
    });
    let folder = tempfile::tempdir().unwrap();
    save_settings(folder.path(), |settings| {
        settings.integration.port = port;
        settings.integration.api_key = KEY.into();
    });

    let links = r#"{"items":[{"link":"https://example.com/a.zip","type":"http","headers":{"Cookie":"SECRET-COOKIE"}}]}"#;
    let (_, replies) = run_host(folder.path(), &[CHROME], &request("B_1", "add", links));
    assert_eq!(replies[0]["content"]["isError"], true);
    let message = replies[0]["content"]["payload"].as_str().unwrap();
    assert!(message.contains("another program"), "{message}");
    let seen = seen.lock().unwrap();
    assert!(seen.contains("/ping"), "it was asked for a proof");
    assert!(!seen.contains(KEY) && !seen.contains("SECRET-COOKIE"), "{seen}");
}
