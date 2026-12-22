//! End-to-end tests of the engine against a local HTTP server.

use abdm_core::{DownloadManager, DownloadStatus, ManagerEvent, NewDownload, ProxyMode, ProxySettings};
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Srv {
    data: Vec<u8>,
    requests: AtomicUsize,
    /// Fail every Nth ranged request mid-stream (0 = never).
    flaky_every: usize,
    /// Current file version, exposed as ETag `"v<n>"` when `?versioned` is set.
    version: AtomicUsize,
    /// The byte ranges asked for by requests marked `?resumed`.
    resumed_ranges: std::sync::Mutex<Vec<(u64, u64)>>,
    /// Transfers being sent right now, and how many were refused for `?max=<n>`.
    active: Arc<AtomicUsize>,
    refused: AtomicUsize,
}

/// Counts a transfer for as long as its body is being sent.
struct Sending(Arc<AtomicUsize>);
impl Drop for Sending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn test_data(len: usize) -> Vec<u8> {
    let mut x: u32 = 0x1234_5678;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

async fn serve(State(s): State<Arc<Srv>>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    let n = s.requests.fetch_add(1, Ordering::SeqCst) + 1;
    let total = s.data.len() as u64;
    let no_range = q.contains_key("norange");
    let no_len = q.contains_key("nolen");
    let slow = q.contains_key("slow");
    let mut b = Response::builder();
    if let Some(cd) = q.get("cd") {
        b = b.header(header::CONTENT_DISPOSITION, cd.as_str());
    }
    if let Some(tag) = q.get("etag") {
        b = b.header(header::ETAG, tag.as_str());
    }
    let mut ignore_range = false;
    if q.contains_key("versioned") {
        let etag = format!("\"v{}\"", s.version.load(Ordering::SeqCst));
        if let Some(ir) = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok()) {
            // RFC 9110: serve the whole (new) file when the validator does not match.
            ignore_range = ir != etag;
        }
        b = b.header(header::ETAG, etag);
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .map(|(a, z)| (a.parse::<u64>().unwrap(), z.parse::<u64>().ok()));
    let (status, start, end) = match range {
        Some((a, z)) if !no_range && !ignore_range => {
            let end = z.unwrap_or(total - 1).min(total - 1);
            b = b.header(header::CONTENT_RANGE, format!("bytes {a}-{end}/{total}"));
            (StatusCode::PARTIAL_CONTENT, a, end)
        }
        _ => (StatusCode::OK, 0, total - 1),
    };
    // Like many file hosts: at most `max` connections, the others are refused with `code`.
    let mut sending = None;
    if let (Some(max), Some((_, Some(_)))) = (q.get("max").and_then(|m| m.parse::<usize>().ok()), range) {
        let now = s.active.fetch_add(1, Ordering::SeqCst) + 1;
        sending = Some(Sending(s.active.clone()));
        if now > max {
            s.refused.fetch_add(1, Ordering::SeqCst);
            let code = q.get("code").and_then(|c| c.parse::<u16>().ok()).unwrap_or(503);
            return Response::builder().status(code).body(Body::empty()).unwrap();
        }
    }
    if !no_len {
        b = b.header(header::CONTENT_LENGTH, end - start + 1);
    }
    let body = s.data[start as usize..=end as usize].to_vec();
    // Not the link check: that asks for "0-" and hangs up after the headers.
    if q.contains_key("resumed") && !matches!(range, Some((_, None))) {
        s.resumed_ranges.lock().unwrap().push((start, end));
    }
    let flaky = s.flaky_every > 0 && n % s.flaky_every == 0 && status == StatusCode::PARTIAL_CONTENT && body.len() > 64 * 1024;
    let stream = async_stream(body, slow, flaky, sending);
    b.status(status).body(Body::from_stream(stream)).unwrap()
}

fn async_stream(
    body: Vec<u8>,
    slow: bool,
    flaky: bool,
    sending: Option<Sending>,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    let chunk = 16 * 1024;
    let chunks: Vec<Vec<u8>> = body.chunks(chunk).map(<[u8]>::to_vec).collect();
    let fail_at = if flaky { chunks.len() / 2 } else { usize::MAX };
    futures_util::stream::unfold((chunks.into_iter().enumerate(), slow, fail_at, sending), |(mut it, slow, fail_at, sending)| async move {
        let (i, c) = it.next()?;
        if slow {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if i == fail_at {
            return Some((Err(std::io::Error::other("injected failure")), (it, slow, fail_at, sending)));
        }
        Some((Ok(c), (it, slow, fail_at, sending)))
    })
}

async fn start_server(data: Vec<u8>, flaky_every: usize) -> (String, Arc<Srv>) {
    let srv = Arc::new(Srv {
        data,
        requests: AtomicUsize::new(0),
        flaky_every,
        version: AtomicUsize::new(1),
        resumed_ranges: Default::default(),
        active: Arc::default(),
        refused: AtomicUsize::new(0),
    });
    let app = Router::new().route("/files/{name}", get(serve)).with_state(srv.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), srv)
}

/// A file the app saved. It saves in the background and swaps the new version in, so the
/// file can be missing for an instant (the app itself would use the backup copy then).
async fn saved_file(path: &std::path::Path) -> Vec<u8> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match std::fs::read(path) {
            Ok(b) => return b,
            Err(e) => assert!(tokio::time::Instant::now() < deadline, "{}: {e}", path.display()),
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The entry of a finished download in the saved list, once it is saved as finished.
async fn saved_as_completed(data: &std::path::Path, id: u64) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let list: Vec<serde_json::Value> =
            serde_json::from_slice(&saved_file(&data.join("downloads.json")).await).expect("never half-written");
        if let Some(item) = list.into_iter().find(|i| i["id"] == id && i["status"] == "Completed") {
            return item;
        }
        assert!(tokio::time::Instant::now() < deadline, "the finished state was never saved");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_for(m: &Arc<DownloadManager>, id: u64, want: DownloadStatus) -> abdm_core::DownloadSnapshot {
    let mut rx = m.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let s = m.get(id).unwrap();
        if s.status == want {
            return s;
        }
        if s.status == DownloadStatus::Error && want != DownloadStatus::Error {
            panic!("download failed: {:?}", s.error);
        }
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => panic!("timeout waiting for {want:?}, status {:?}", s.status),
            r = rx.recv() => { let _ = r; }
        }
    }
}

fn new(link: String, folder: &std::path::Path) -> NewDownload {
    NewDownload { link, folder: Some(folder.to_path_buf()), start: true, connections: Some(6), ..Default::default() }
}

async fn manager(dir: &std::path::Path) -> Arc<DownloadManager> {
    let m = DownloadManager::open(dir.join("data")).unwrap();
    // Tests must not depend on the antivirus of the machine they run on.
    m.set_virus_scanner(None);
    let mut s = m.settings();
    s.min_part_size = 64 * 1024;
    s.default_folder = dir.to_path_buf();
    m.update_settings(s).unwrap();
    m
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_connection_download_is_byte_exact() {
    let data = test_data(3 * 1024 * 1024 + 123);
    let (base, srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/big.bin"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(s.name, "big.bin");
    assert_eq!(std::fs::read(dir.path().join("big.bin")).unwrap(), data);
    assert!(!dir.path().join("big.bin.abdm-part").exists());
    assert!(srv.requests.load(Ordering::SeqCst) > 2, "should use several connections");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_across_restart() {
    let data = test_data(4 * 1024 * 1024);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let m = manager(dir.path()).await;
        let mut d = new(format!("{base}/files/r.bin"), dir.path());
        d.speed_limit = 1024 * 1024; // ~4s total, so the pause lands mid-transfer
        id = m.add(d).unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        m.pause(id).unwrap();
        let s = wait_for(&m, id, DownloadStatus::Paused).await;
        assert!(s.downloaded > 0 && s.downloaded < data.len() as u64, "partial: {}", s.downloaded);
        m.shutdown().await;
    }
    // A new manager (like an app restart) picks up where we left off.
    let m = DownloadManager::open(dir.path().join("data")).unwrap();
    let before = m.get(id).unwrap();
    assert_eq!(before.status, DownloadStatus::Paused);
    assert!(before.downloaded > 0, "progress survives restart");
    m.set_speed_limit(id, 0).unwrap();
    m.start(id).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("r.bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_without_range_support() {
    let data = test_data(700_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/n.bin?norange=1"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(s.resume_support, Some(false));
    assert_eq!(std::fs::read(dir.path().join("n.bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_length_stream() {
    let data = test_data(300_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/u.bin?norange=1&nolen=1"), dir.path())).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("u.bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovers_from_dropped_connections() {
    let data = test_data(2 * 1024 * 1024);
    let (base, _srv) = start_server(data.clone(), 3).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/f.bin"), dir.path())).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("f.bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_content_disposition_cannot_escape_folder() {
    let data = test_data(10_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("inbox");
    let m = manager(root.path()).await;
    let cd = "attachment; filename=\"../../evil.exe\"";
    let link = format!("{base}/files/x?cd={}", percent_encode(cd));
    let id = m.add(new(link, &folder)).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(s.name, "evil.exe");
    assert!(folder.join("evil.exe").exists());
    assert!(!root.path().join("evil.exe").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checksum_is_verified() {
    use sha2::Digest;
    let data = test_data(200_000);
    let good = hex::encode(sha2::Sha256::digest(&data));
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;

    let mut ok = new(format!("{base}/files/ok.bin"), dir.path());
    ok.checksum = Some(format!("sha256:{good}"));
    let id = m.add(ok).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;

    let mut bad = new(format!("{base}/files/bad.bin"), dir.path());
    bad.checksum = Some(format!("sha256:{}", "0".repeat(64)));
    let id = m.add(bad).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(s.error.unwrap().contains("checksum"));
    assert!(!dir.path().join("bad.bin").exists(), "a file failing verification is never moved into place");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_dangerous_input() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    for link in ["file:///C:/Windows/win.ini", "javascript:alert(1)", "ftp://x/y", ""] {
        assert!(m.add(NewDownload { link: link.into(), ..Default::default() }).is_err(), "{link}");
    }
    let mut hdr = NewDownload { link: "https://example.com/a".into(), ..Default::default() };
    hdr.headers.insert("X-A".into(), "1\r\nX-Injected: 2".into());
    assert!(m.add(hdr).is_err());
    let rel = NewDownload { link: "https://example.com/a".into(), folder: Some("relative".into()), ..Default::default() };
    assert!(m.add(rel).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_runs_items_with_concurrency_limit() {
    let data = test_data(400_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let q = m.create_queue("Night", 1).unwrap();
    let mut ids = vec![];
    for i in 0..3 {
        let mut d = new(format!("{base}/files/q{i}.bin?slow=1"), dir.path());
        d.start = false;
        d.queue_id = Some(q);
        ids.push(m.add(d).unwrap());
    }
    let mut rx = m.subscribe();
    m.start_queue(q).unwrap();
    let mut max_running = 0;
    loop {
        let running = ids.iter().filter(|i| m.get(**i).unwrap().status == DownloadStatus::Downloading).count();
        max_running = max_running.max(running);
        if ids.iter().all(|i| m.get(*i).unwrap().status == DownloadStatus::Completed) {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("progress");
    }
    assert_eq!(max_running, 1);
    for i in 0..3 {
        assert_eq!(std::fs::read(dir.path().join(format!("q{i}.bin"))).unwrap(), data);
    }
    // The queue switches itself off when everything is done.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!m.queues().iter().find(|x| x.id == q).unwrap().active);
    let _ = ManagerEvent::QueuesChanged;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn speed_limit_is_respected() {
    let data = test_data(600_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/s.bin"), dir.path());
    d.speed_limit = 300_000;
    let t = std::time::Instant::now();
    let id = m.add(d).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    let secs = t.elapsed().as_secs_f64();
    assert!(secs > 1.3, "600 KB at 300 KB/s should take ~2s, took {secs}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_deletes_partial_file() {
    let data = test_data(3 * 1024 * 1024);
    let (base, _srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/del.bin?slow=1"), dir.path())).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(dir.path().join("del.bin.abdm-part").exists());
    m.remove(id, true).await.unwrap();
    assert!(m.get(id).is_none());
    assert!(!dir.path().join("del.bin.abdm-part").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_changing_on_server_mid_download_is_detected() {
    let data = test_data(4 * 1024 * 1024);
    let (base, srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/v.bin?versioned=1"), dir.path());
    d.speed_limit = 1024 * 1024;
    d.connections = Some(4);
    let id = m.add(d).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    srv.version.fetch_add(1, Ordering::SeqCst); // the publisher replaced the file
                                                // Force new requests: pause and resume (resume re-probes, sees the new ETag).
    m.pause(id).unwrap();
    wait_for(&m, id, DownloadStatus::Paused).await;
    m.start(id).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(s.error.unwrap().contains("changed"), "mixed versions must never be stitched together");
    assert!(!dir.path().join("v.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn if_range_mismatch_on_a_connection_fails_download() {
    // The file changes while a connection is waiting to retry; its next request carries
    // If-Range with the old ETag, the server answers 200 with the new file, and we must stop.
    let data = test_data(2 * 1024 * 1024);
    let (base, srv) = start_server(data, 2).await; // every 2nd request drops mid-stream
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/w.bin?versioned=1"), dir.path());
    d.connections = Some(2);
    let id = m.add(d).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await; // retry backoff is >= 1s
    srv.version.fetch_add(1, Ordering::SeqCst);
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(s.error.unwrap().contains("changed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_are_dropped_after_completion_and_file_is_marked() {
    let data = test_data(50_000);
    let (base, _srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/c.bin?token=SECRET123"), dir.path());
    d.headers.insert("Cookie".into(), "session=abc".into());
    d.headers.insert("Accept-Language".into(), "en".into());
    d.username = Some("me".into());
    d.password = Some("hunter2".into());
    d.download_page = Some("https://example.com/page?ref=SECRET456".into());
    let id = m.add(d).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    let item = m.item(id).unwrap();
    assert!(item.password.is_none());
    assert!(!item.headers.contains_key("Cookie"));
    assert!(item.headers.contains_key("Accept-Language"));
    let saved = saved_as_completed(&dir.path().join("data"), id).await;
    assert!(saved["password"].is_null(), "not even encrypted: {}", saved["password"]);
    assert_eq!(saved["headers"], serde_json::json!({"Accept-Language": "en"}), "the cookie is not left on disk");
    if cfg!(windows) {
        let motw = std::fs::read_to_string(dir.path().join("c.bin:Zone.Identifier")).expect("Mark-of-the-Web written");
        assert!(motw.contains("ZoneId=3"));
        assert!(motw.contains("HostUrl=http://127.0.0.1"));
        assert!(!motw.contains("SECRET"), "tokens in URLs are not recorded");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_overwrites_a_file_that_appears_during_download() {
    let data = test_data(1024 * 1024);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/keep.bin"), dir.path());
    d.speed_limit = 1024 * 1024;
    let id = m.add(d).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(dir.path().join("keep.bin"), b"user's own file").unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("keep.bin")).unwrap(), b"user's own file");
    assert_eq!(s.name, "keep (1).bin");
    assert_eq!(std::fs::read(dir.path().join("keep (1).bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_are_encrypted_on_disk_while_pending() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut s = m.settings();
    s.integration.api_key = "APIKEY-0123456789".into();
    s.proxy.password = "PROXYPASS".into();
    m.update_settings(s).unwrap();
    let mut d = new("https://example.invalid/f.bin".into(), dir.path());
    d.start = false;
    d.headers.insert("Cookie".into(), "session=SECRETCOOKIE".into());
    d.password = Some("SECRETPW".into());
    let id = m.add(d).unwrap();
    let raw = std::fs::read_to_string(dir.path().join("data/downloads.json")).unwrap()
        + &std::fs::read_to_string(dir.path().join("data/settings.json")).unwrap();
    if cfg!(windows) {
        for secret in ["SECRETCOOKIE", "SECRETPW", "APIKEY-0123456789", "PROXYPASS"] {
            assert!(!raw.contains(secret), "{secret} stored in plain text");
        }
    }
    drop(m);
    // Reopening decrypts everything again.
    let m = DownloadManager::open(dir.path().join("data")).unwrap();
    let item = m.item(id).unwrap();
    assert_eq!(item.password.as_deref(), Some("SECRETPW"));
    assert_eq!(item.headers["Cookie"], "session=SECRETCOOKIE");
    assert_eq!(m.settings().integration.api_key, "APIKEY-0123456789");
    assert_eq!(m.settings().proxy.password, "PROXYPASS");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_to_fill_the_disk() {
    if !cfg!(windows) {
        return;
    }
    let data = test_data(100_000);
    let (base, _srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut s = m.settings();
    s.min_free_space = u64::MAX / 4; // more than any disk has free
    m.update_settings(s).unwrap();
    let id = m.add(new(format!("{base}/files/big.bin"), dir.path())).unwrap();
    let st = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(st.error.unwrap().contains("disk space"));
    // Unknown size: checked while streaming.
    let id = m.add(new(format!("{base}/files/stream.bin?nolen=1&norange=1"), dir.path())).unwrap();
    let st = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(st.error.unwrap().contains("disk space"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn category_subfolders_follow_the_file_type() {
    let data = test_data(10_000);
    let (base, _srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut s = m.settings();
    s.category_subfolders = true;
    m.update_settings(s).unwrap();
    // No folder given: the default folder plus the category.
    let mut d = new(format!("{base}/files/movie.mkv"), dir.path());
    d.folder = None;
    let id = m.add(d).unwrap();
    let st = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(st.folder, dir.path().join("Video"));
    assert!(dir.path().join("Video").join("movie.mkv").exists());
    // The server's real name decides (link says nothing, Content-Disposition says .zip).
    let mut d = new(format!("{base}/files/get?cd=attachment%3B%20filename%3Darchive.zip"), dir.path());
    d.folder = None;
    let id = m.add(d).unwrap();
    let st = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(st.folder, dir.path().join("Compressed"));
    // An explicit folder is respected.
    let id = m.add(new(format!("{base}/files/song.mp3"), dir.path())).unwrap();
    assert_eq!(wait_for(&m, id, DownloadStatus::Completed).await.folder, dir.path());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_proxy_is_rejected_and_direct_mode_works() {
    let data = test_data(20_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut s = m.settings();
    s.proxy = ProxySettings { mode: ProxyMode::Manual, url: "ftp://nope".into(), ..Default::default() };
    assert!(m.update_settings(s.clone()).is_err());
    s.proxy = ProxySettings { mode: ProxyMode::None, ..Default::default() };
    m.update_settings(s).unwrap();
    let id = m.add(new(format!("{base}/files/p.bin"), dir.path())).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    // A manual proxy that does not exist makes downloads fail (traffic really goes through it).
    let mut s = m.settings();
    s.proxy = ProxySettings { mode: ProxyMode::Manual, url: "http://127.0.0.1:9".into(), ..Default::default() };
    s.max_retries = 0;
    m.update_settings(s).unwrap();
    let id = m.add(new(format!("{base}/files/q.bin"), dir.path())).unwrap();
    wait_for(&m, id, DownloadStatus::Error).await;
}

/// GUI frameworks call into the manager from their own (non-Tokio) UI thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usable_from_a_non_runtime_thread() {
    let data = test_data(100_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let (m2, folder) = (m.clone(), dir.path().to_path_buf());
    let id = std::thread::spawn(move || {
        let mut d = new(format!("{base}/files/t.bin"), &folder);
        d.start = false;
        let id = m2.add(d).unwrap();
        m2.start(id).unwrap();
        id
    })
    .join()
    .expect("calling from a plain thread must not panic");
    wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("t.bin")).unwrap(), data);
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// A stand-in for Microsoft Defender: `cmd.exe /c <script>` with the file appended.
#[cfg(windows)]
fn fake_scanner(script: &[&str]) -> abdm_core::scan::Scanner {
    let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    let mut args: Vec<std::ffi::OsString> = vec!["/d".into(), "/c".into()];
    args.extend(script.iter().map(|s| s.into()));
    abdm_core::scan::Scanner { program: system.join("System32\\cmd.exe"), args }
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn virus_scan_result_decides_completion() {
    use abdm_core::scan::ScanResult;
    let data = test_data(200_000);
    let (base, _srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;

    // Clean: completes, and the result is recorded.
    m.set_virus_scanner(Some(fake_scanner(&["exit", "0"])));
    let id = m.add(new(format!("{base}/files/clean.bin"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(s.scan, Some(ScanResult::Clean));
    assert_eq!(std::fs::read(dir.path().join("clean.bin")).unwrap(), data);

    // Threat: the download fails with the threat's name and the file is not offered as done.
    m.set_virus_scanner(Some(fake_scanner(&["echo", "Threat", ":", "Test/Fake&exit", "2"])));
    let id = m.add(new(format!("{base}/files/bad.bin"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert_eq!(s.scan, Some(ScanResult::Threat("Test/Fake".into())));
    let msg = s.error.unwrap();
    assert!(msg.contains("Test/Fake") && msg.contains("still in the folder"), "{msg}");

    // Scanner broken (e.g. another antivirus is active): completes, marked as not scanned.
    m.set_virus_scanner(Some(fake_scanner(&["exit", "5"])));
    let id = m.add(new(format!("{base}/files/unscanned.bin"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert!(matches!(s.scan, Some(ScanResult::NotScanned(_))));

    // Scanning turned off: no result at all.
    let mut st = m.settings();
    st.scan_downloads = false;
    m.update_settings(st).unwrap();
    let id = m.add(new(format!("{base}/files/off.bin"), dir.path())).unwrap();
    assert_eq!(wait_for(&m, id, DownloadStatus::Completed).await.scan, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_done_fires_once_when_everything_finished() {
    let (base, _srv) = start_server(test_data(3_000_000), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut rx = m.subscribe();
    let a = m.add(new(format!("{base}/files/a.bin"), dir.path())).unwrap();
    let b = m.add(new(format!("{base}/files/b.bin?slow=1"), dir.path())).unwrap();
    wait_for(&m, a, DownloadStatus::Completed).await;
    wait_for(&m, b, DownloadStatus::Completed).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut all_done = 0;
    while let Ok(e) = rx.try_recv() {
        all_done += usize::from(e == ManagerEvent::AllDone);
    }
    assert_eq!(all_done, 1);
    assert!(m.is_idle());

    // Pausing the last running download is not "done".
    let mut slow_one = new(format!("{base}/files/c.bin?slow=1"), dir.path());
    slow_one.connections = Some(1); // about a second to finish
    let c = m.add(slow_one).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    m.pause(c).unwrap();
    wait_for(&m, c, DownloadStatus::Paused).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(e) = rx.try_recv() {
        assert_ne!(e, ManagerEvent::AllDone);
    }
}

/// A crash at any moment keeps the download listed and resumes it where it was: the saved
/// progress never claims more than what is in the partial file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_mid_download_resumes_instead_of_restarting() {
    let data = test_data(3 * 1024 * 1024);
    let total = data.len() as u64;
    let (base, srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/crash.bin"), dir.path());
    d.connections = Some(2);
    // About 15 seconds, so that it is still running when its progress is saved (every two
    // seconds, or later on a busy disk). The test goes on as soon as that has happened.
    d.speed_limit = 200 * 1024;
    let id = m.add(d).unwrap();

    // Wait until progress has been saved at least once while the download is still running.
    let parts_file = dir.path().join("data").join("parts").join(format!("{id}.json"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "progress was never saved");
        assert_eq!(m.get(id).unwrap().status, DownloadStatus::Downloading, "finished before progress was saved");
        // The first save (at the start) records no progress yet; wait for one that does.
        let saved: u64 = std::fs::read(&parts_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<abdm_core::Part>>(&b).ok())
            .map_or(0, |p| p.iter().map(abdm_core::Part::downloaded).sum());
        if saved > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // "Crash": copy what is on disk right now: the saved state first, the partial file last
    // (it only ever gains bytes, like after a real crash).
    let copy = tempfile::tempdir().unwrap();
    let data2 = copy.path().join("data");
    std::fs::create_dir_all(data2.join("parts")).unwrap();
    let saved_parts = saved_file(&parts_file).await;
    std::fs::write(data2.join("parts").join(format!("{id}.json")), &saved_parts).unwrap();
    let mut list: serde_json::Value = serde_json::from_slice(&saved_file(&dir.path().join("data").join("downloads.json")).await).unwrap();
    for item in list.as_array_mut().unwrap() {
        item["folder"] = serde_json::json!(copy.path());
        // Mark the resumed requests so the server can count what they fetch.
        item["link"] = serde_json::json!(format!("{}?resumed=1", item["link"].as_str().unwrap()));
        item["speed_limit"] = serde_json::json!(0);
    }
    std::fs::write(data2.join("downloads.json"), serde_json::to_vec(&list).unwrap()).unwrap();
    std::fs::copy(dir.path().join("crash.bin.abdm-part"), copy.path().join("crash.bin.abdm-part")).unwrap();

    // Restart on the copy: the download is still there, paused, with its progress.
    let m2 = DownloadManager::open(&data2).unwrap();
    m2.set_virus_scanner(None);
    let before = m2.get(id).expect("the download must survive a crash");
    assert_eq!(before.status, DownloadStatus::Paused);
    assert!(before.downloaded > 0 && before.downloaded < total, "progress kept: {}", before.downloaded);

    m2.start(id).unwrap();
    wait_for(&m2, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(copy.path().join("crash.bin")).unwrap(), data);
    // Nothing that had arrived before the crash is asked for again.
    let saved_parts: Vec<abdm_core::Part> = serde_json::from_slice(&saved_parts).unwrap();
    let asked = srv.resumed_ranges.lock().unwrap().clone();
    assert!(!asked.is_empty());
    for (a, z) in asked {
        for p in saved_parts.iter().filter(|p| p.downloaded() > 0) {
            assert!(z < p.from || a >= p.current, "asked for {a}-{z}, but {}-{} was already there", p.from, p.current - 1);
        }
    }
}

/// A running queue of `n` slow downloads, one at a time; returns their ids.
async fn slow_queue(m: &Arc<DownloadManager>, base: &str, dir: &std::path::Path, n: usize) -> Vec<u64> {
    m.update_queue(abdm_core::MAIN_QUEUE_ID, "Main", 1).unwrap();
    let ids: Vec<u64> = (0..n)
        .map(|i| {
            let mut d = new(format!("{base}/files/q{i}.bin"), dir);
            d.start = false;
            d.speed_limit = 100 * 1024;
            m.add(d).unwrap()
        })
        .collect();
    m.start_queue(abdm_core::MAIN_QUEUE_ID).unwrap();
    wait_until(|| m.get(ids[0]).is_some_and(|s| s.downloaded > 0)).await;
    ids
}

async fn wait_until(mut ok: impl FnMut() -> bool) {
    for _ in 0..400 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out");
}

fn status(m: &Arc<DownloadManager>, id: u64) -> DownloadStatus {
    m.get(id).unwrap().status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_in_a_running_queue_moves_on_to_the_next_one() {
    let (base, _srv) = start_server(test_data(2 * 1024 * 1024), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let ids = slow_queue(&m, &base, dir.path(), 3).await;
    m.pause(ids[0]).unwrap();
    wait_until(|| status(&m, ids[1]) == DownloadStatus::Downloading).await;
    assert_eq!(status(&m, ids[0]), DownloadStatus::Paused, "the paused one must stay paused");
    assert!(m.queues()[0].active, "the queue goes on with the others");
    // One that is still waiting can be taken out of the run too.
    m.pause(ids[2]).unwrap();
    m.pause(ids[1]).unwrap();
    wait_until(|| !m.queues()[0].active).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for id in &ids {
        assert_eq!(status(&m, *id), DownloadStatus::Paused);
    }
    // Starting the queue again takes them all back in.
    m.start_queue(abdm_core::MAIN_QUEUE_ID).unwrap();
    wait_until(|| status(&m, ids[0]) == DownloadStatus::Downloading).await;
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_from_a_running_queue_really_stops_it() {
    let (base, srv) = start_server(test_data(2 * 1024 * 1024), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let ids = slow_queue(&m, &base, dir.path(), 1).await;
    m.remove(ids[0], true).await.unwrap();
    assert!(m.get(ids[0]).is_none());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = srv.requests.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(srv.requests.load(Ordering::SeqCst), before, "nothing may go on in the background");
    assert!(!dir.path().join("q0.bin.abdm-part").exists() && !dir.path().join("q0.bin").exists());
    assert!(m.is_idle());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_stops_a_running_queue() {
    let (base, _srv) = start_server(test_data(2 * 1024 * 1024), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let ids = slow_queue(&m, &base, dir.path(), 2).await;
    m.pause_all();
    wait_until(|| m.is_idle()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(m.is_idle());
    assert!(ids.iter().all(|i| status(&m, *i) != DownloadStatus::Downloading));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_stops_a_running_queue() {
    let (base, _srv) = start_server(test_data(2 * 1024 * 1024), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    slow_queue(&m, &base, dir.path(), 2).await;
    m.shutdown().await;
    assert!(m.is_idle(), "nothing may start again while the app closes");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(m.is_idle());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_extra_connections_do_not_fail_the_download() {
    let data = test_data(3 * 1024 * 1024 + 7);
    for code in [403, 429, 503] {
        let (base, srv) = start_server(data.clone(), 0).await;
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path()).await;
        let mut s = m.settings();
        s.max_retries = 0;
        m.update_settings(s).unwrap();
        let id = m.add(new(format!("{base}/files/l.bin?max=2&slow=1&code={code}"), dir.path())).unwrap();
        wait_for(&m, id, DownloadStatus::Completed).await;
        assert!(srv.refused.load(Ordering::SeqCst) > 0, "the server did refuse some ({code})");
        assert_eq!(std::fs::read(dir.path().join("l.bin")).unwrap(), data);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_refuses_every_connection_still_fails() {
    let (base, _srv) = start_server(test_data(1024 * 1024), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let id = m.add(new(format!("{base}/files/f.bin?max=0&code=403"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(s.error.unwrap().contains("403"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_file_can_be_downloaded_again_from_the_start() {
    let data = test_data(2 * 1024 * 1024);
    let (base, srv) = start_server(data.clone(), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut d = new(format!("{base}/files/v.bin?versioned=1"), dir.path());
    d.speed_limit = 400 * 1024;
    let id = m.add(d).unwrap();
    wait_until(|| m.get(id).is_some_and(|s| s.downloaded > 0)).await;
    m.pause(id).unwrap();
    wait_for(&m, id, DownloadStatus::Paused).await;
    srv.version.fetch_add(1, Ordering::SeqCst);
    m.start(id).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert_eq!(s.error_code.as_deref(), Some("changed"));
    // Trying again cannot help...
    m.start(id).unwrap();
    assert_eq!(wait_for(&m, id, DownloadStatus::Error).await.error_code.as_deref(), Some("changed"));
    // ...starting over does.
    m.set_speed_limit(id, 0).unwrap();
    m.restart(id).await.unwrap();
    let s = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!((s.error, s.error_code), (None, None));
    assert_eq!(std::fs::read(dir.path().join("v.bin")).unwrap(), data);
    assert!(m.restart(id).await.is_err(), "a finished file is not thrown away");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_links_are_added_together() {
    let data = test_data(20_000);
    let (base, _srv) = start_server(data, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut rx = m.subscribe();
    let mut reqs: Vec<_> = (0..40).map(|i| new(format!("{base}/files/n{i}.bin"), dir.path())).collect();
    reqs.insert(3, new("ftp://example.com/x".into(), dir.path()));
    let r = m.add_all(reqs);
    assert_eq!(r.iter().filter(|r| r.is_ok()).count(), 40);
    assert!(r[3].is_err(), "a bad link does not stop the others");
    for id in r.into_iter().flatten() {
        wait_for(&m, id, DownloadStatus::Completed).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut all_done = 0;
    while let Ok(e) = rx.try_recv() {
        all_done += usize::from(e == ManagerEvent::AllDone);
    }
    assert_eq!(all_done, 1);
}
