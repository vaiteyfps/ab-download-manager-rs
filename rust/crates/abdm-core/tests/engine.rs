//! End-to-end tests of the engine against a local HTTP server.

use abdm_core::{DownloadManager, DownloadStatus, ManagerEvent, NewDownload};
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
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .map(|(a, z)| (a.parse::<u64>().unwrap(), z.parse::<u64>().ok()));
    let (status, start, end) = match range {
        Some((a, z)) if !no_range => {
            let end = z.unwrap_or(total - 1).min(total - 1);
            b = b.header(header::CONTENT_RANGE, format!("bytes {a}-{end}/{total}"));
            (StatusCode::PARTIAL_CONTENT, a, end)
        }
        _ => (StatusCode::OK, 0, total - 1),
    };
    if !no_len {
        b = b.header(header::CONTENT_LENGTH, end - start + 1);
    }
    let body = s.data[start as usize..=end as usize].to_vec();
    let flaky = s.flaky_every > 0 && n % s.flaky_every == 0 && status == StatusCode::PARTIAL_CONTENT && body.len() > 64 * 1024;
    let stream = async_stream(body, slow, flaky);
    b.status(status).body(Body::from_stream(stream)).unwrap()
}

fn async_stream(body: Vec<u8>, slow: bool, flaky: bool) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    let chunk = 16 * 1024;
    let chunks: Vec<Vec<u8>> = body.chunks(chunk).map(<[u8]>::to_vec).collect();
    let fail_at = if flaky { chunks.len() / 2 } else { usize::MAX };
    futures_util::stream::unfold((chunks.into_iter().enumerate(), slow, fail_at), |(mut it, slow, fail_at)| async move {
        let (i, c) = it.next()?;
        if slow {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if i == fail_at {
            return Some((Err(std::io::Error::other("injected failure")), (it, slow, fail_at)));
        }
        Some((Ok(c), (it, slow, fail_at)))
    })
}

async fn start_server(data: Vec<u8>, flaky_every: usize) -> (String, Arc<Srv>) {
    let srv = Arc::new(Srv { data, requests: AtomicUsize::new(0), flaky_every });
    let app = Router::new().route("/files/{name}", get(serve)).with_state(srv.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), srv)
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
