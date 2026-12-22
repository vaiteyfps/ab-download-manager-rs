//! End-to-end tests of HLS downloads and queue schedules.

use abdm_core::{DownloadKind, DownloadManager, DownloadStatus, NewDownload, Schedule};
use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KEY: [u8; 16] = [9; 16];
const SEQ: u64 = 5;
const SEGMENTS: usize = 24;

struct Srv {
    port: u16,
    delay_ms: AtomicU64,
    segment_requests: AtomicUsize,
    /// Hosts that received our Cookie header.
    cookie_hosts: Mutex<Vec<String>>,
}

fn segment(i: usize) -> Vec<u8> {
    let mut x: u32 = 0x9e37_79b9 ^ (i as u32).wrapping_mul(0x85eb_ca6b);
    (0..40_000 + i * 997)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn explicit_iv() -> [u8; 16] {
    *b"0123456789abcdef"
}

/// Segments 0..12 use an explicit IV, 12.. the media sequence number; the
/// last two are not encrypted.
fn encrypted(i: usize) -> Vec<u8> {
    let plain = segment(i);
    if i >= SEGMENTS - 2 {
        return plain;
    }
    let iv = if i < 12 { explicit_iv() } else { (SEQ as u128 + i as u128).to_be_bytes() };
    cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&plain)
}

fn expected_high() -> Vec<u8> {
    (0..SEGMENTS).flat_map(segment).collect()
}

fn expected_low() -> Vec<u8> {
    let mut out = b"INIT-SEGMENT".to_vec();
    for i in 0..4 {
        out.extend(segment(100 + i));
    }
    out
}

fn high_playlist(port: u16) -> String {
    let mut p = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:{SEQ}\n");
    p += &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\",IV=0x{}\n", hex(&explicit_iv()));
    for i in 0..SEGMENTS {
        if i == 12 {
            p += "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n";
        }
        if i == SEGMENTS - 2 {
            p += "#EXT-X-KEY:METHOD=NONE\n";
        }
        // Half the segments live on another host name (same server): cookies must not go there.
        if i % 2 == 0 {
            p += &format!("#EXTINF:4.0,\nseg/h{i}.ts\n");
        } else {
            p += &format!("#EXTINF:4.0,\nhttp://localhost:{port}/seg/h{i}.ts\n");
        }
    }
    p + "#EXT-X-ENDLIST\n"
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

async fn route(State(s): State<Arc<Srv>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    if headers.contains_key(header::COOKIE) {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").split(':').next().unwrap_or("").to_string();
        s.cookie_hosts.lock().unwrap().push(host);
    }
    let ok = |ct: &str, body: Vec<u8>| {
        Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, ct).body(Body::from(body)).unwrap()
    };
    match name.as_str() {
        "master.m3u8" => ok(
            "application/vnd.apple.mpegurl",
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080\nhigh.m3u8\n".to_vec(),
        ),
        "high.m3u8" => ok("application/vnd.apple.mpegurl", high_playlist(s.port).into_bytes()),
        "low.m3u8" => {
            let mut p = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"init.mp4\"\n".to_string();
            for i in 0..4 {
                p += &format!("#EXTINF:4,\nseg/l{}.m4s\n", 100 + i);
            }
            ok("application/x-mpegurl", (p + "#EXT-X-ENDLIST\n").into_bytes())
        }
        "live.m3u8" => ok("application/x-mpegurl", b"#EXTM3U\n#EXTINF:4,\nseg/h0.ts\n".to_vec()),
        "drm.m3u8" => ok("application/x-mpegurl", b"#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:4,\nseg/h0.ts\n#EXT-X-ENDLIST\n".to_vec()),
        "key.bin" => ok("application/octet-stream", KEY.to_vec()),
        "init.mp4" => ok("video/mp4", b"INIT-SEGMENT".to_vec()),
        _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
    }
}

async fn seg(State(s): State<Arc<Srv>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    s.segment_requests.fetch_add(1, Ordering::SeqCst);
    if headers.contains_key(header::COOKIE) {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").split(':').next().unwrap_or("").to_string();
        s.cookie_hosts.lock().unwrap().push(host);
    }
    let d = s.delay_ms.load(Ordering::SeqCst);
    if d > 0 {
        tokio::time::sleep(Duration::from_millis(d)).await;
    }
    let body = if let Some(n) = name.strip_prefix('h').and_then(|n| n.strip_suffix(".ts")) {
        encrypted(n.parse().unwrap())
    } else if let Some(n) = name.strip_prefix('l').and_then(|n| n.strip_suffix(".m4s")) {
        segment(n.parse().unwrap())
    } else {
        return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
    };
    Response::builder().status(StatusCode::OK).body(Body::from(body)).unwrap()
}

async fn start_server() -> (String, Arc<Srv>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = Arc::new(Srv { port, delay_ms: AtomicU64::new(0), segment_requests: AtomicUsize::new(0), cookie_hosts: Mutex::default() });
    let app = Router::new().route("/seg/{name}", get(seg)).route("/{name}", get(route)).with_state(srv.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://127.0.0.1:{port}"), srv)
}

async fn manager(dir: &std::path::Path) -> Arc<DownloadManager> {
    let m = DownloadManager::open(dir.join("data")).unwrap();
    // Tests must not depend on the antivirus of the machine they run on.
    m.set_virus_scanner(None);
    let mut s = m.settings();
    s.default_folder = dir.to_path_buf();
    s.mark_of_the_web = false;
    m.update_settings(s).unwrap();
    m
}

async fn wait_for(m: &Arc<DownloadManager>, id: u64, want: DownloadStatus) -> abdm_core::DownloadSnapshot {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let s = m.get(id).unwrap();
        if s.status == want {
            return s;
        }
        if s.status == DownloadStatus::Error && want != DownloadStatus::Error {
            panic!("download failed: {:?}", s.error);
        }
        assert!(tokio::time::Instant::now() < deadline, "timeout waiting for {want:?}, status {:?}", s.status);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn hls_request(link: String, dir: &std::path::Path) -> NewDownload {
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("Cookie".to_string(), "session=secret".to_string());
    NewDownload { link, folder: Some(dir.to_path_buf()), start: true, connections: Some(4), headers, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_stream_from_master_playlist_is_byte_exact() {
    let dir = tempfile::tempdir().unwrap();
    let (base, srv) = start_server().await;
    let m = manager(dir.path()).await;

    let info = m.probe(&hls_request(format!("{base}/master.m3u8"), dir.path())).await.unwrap();
    let hls = info.hls.expect("detected as HLS");
    assert_eq!(hls.variants.len(), 2);
    assert_eq!(hls.variants[0].label, "1080p (3000 kbps)");
    assert!(hls.encrypted);
    assert_eq!(hls.duration_secs, Some(4.0 * SEGMENTS as f64));
    assert_eq!(info.suggested_name, "master.ts");

    let id = m.add(hls_request(format!("{base}/master.m3u8"), dir.path())).unwrap();
    assert_eq!(m.get(id).unwrap().kind, DownloadKind::Hls, ".m3u8 links are detected");
    let snap = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(snap.name, "master.ts");
    let got = std::fs::read(dir.path().join("master.ts")).unwrap();
    assert!(got == expected_high(), "joined output differs ({} vs {} bytes)", got.len(), expected_high().len());
    assert_eq!(snap.content_length, Some(got.len() as u64));
    // The working folder is gone and secrets are dropped.
    assert!(std::fs::read_dir(dir.path()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".abdm-hls")));
    let hosts = srv.cookie_hosts.lock().unwrap().clone();
    assert!(hosts.iter().any(|h| h == "127.0.0.1"), "cookie sent to the playlist's host");
    assert!(!hosts.iter().any(|h| h == "localhost"), "cookie leaked to another host: {hosts:?}");
    // Saved in the background: wait until the finished state is on the disk.
    let path = dir.path().join("data").join("downloads.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let stored = loop {
        let list: Vec<serde_json::Value> = std::fs::read(&path).map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
        if let Some(item) = list.into_iter().find(|i| i["status"] == "Completed") {
            break item;
        }
        assert!(tokio::time::Instant::now() < deadline, "the finished state was never saved");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(stored["headers"], serde_json::json!({}), "the cookie is not left on disk");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chosen_quality_and_fmp4_init_segment() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _srv) = start_server().await;
    let m = manager(dir.path()).await;
    let mut req = hls_request(format!("{base}/master.m3u8"), dir.path());
    req.hls_variant = Some(format!("{base}/low.m3u8"));
    let id = m.add(req).unwrap();
    let snap = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(snap.name, "master.mp4");
    assert_eq!(std::fs::read(dir.path().join("master.mp4")).unwrap(), expected_low());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_keeps_finished_segments() {
    let dir = tempfile::tempdir().unwrap();
    let (base, srv) = start_server().await;
    srv.delay_ms.store(150, Ordering::SeqCst);
    let m = manager(dir.path()).await;
    let id = m.add(hls_request(format!("{base}/high.m3u8"), dir.path())).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let s = m.get(id).unwrap();
        if s.segments.is_some_and(|(d, _)| d >= 6) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    m.pause(id).unwrap();
    let paused = wait_for(&m, id, DownloadStatus::Paused).await;
    let (done, total) = paused.segments.expect("progress kept while paused");
    assert!(done >= 6 && total == SEGMENTS as u32);
    assert!(paused.downloaded > 0);
    let before = srv.segment_requests.load(Ordering::SeqCst);

    srv.delay_ms.store(0, Ordering::SeqCst);
    m.start(id).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    let refetched = srv.segment_requests.load(Ordering::SeqCst) - before;
    assert!(refetched <= SEGMENTS - done as usize + 4, "finished segments were downloaded again ({refetched})");
    assert_eq!(std::fs::read(dir.path().join("high.ts")).unwrap(), expected_high());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_and_drm_streams_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _srv) = start_server().await;
    let m = manager(dir.path()).await;
    let id = m.add(hls_request(format!("{base}/live.m3u8"), dir.path())).unwrap();
    let s = wait_for(&m, id, DownloadStatus::Error).await;
    assert!(s.error.unwrap().contains("live"));
    let err = m.probe(&hls_request(format!("{base}/drm.m3u8"), dir.path())).await.unwrap_err();
    assert!(err.to_string().contains("DRM"));
    // Checksums make no sense for a re-muxed stream.
    let mut req = hls_request(format!("{base}/high.m3u8"), dir.path());
    req.checksum = Some(format!("sha256:{}", "0".repeat(64)));
    assert!(m.add(req).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_schedule_starts_and_stops_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let q = m.create_queue("Night", 2).unwrap();
    let (base, srv) = start_server().await;
    srv.delay_ms.store(3_000, Ordering::SeqCst);
    let mut req = hls_request(format!("{base}/high.m3u8"), dir.path());
    req.start = false;
    req.queue_id = Some(q);
    let item = m.add(req).unwrap();
    // Start 23:00 on Monday and Friday, stop 06:30 (the next morning).
    let schedule =
        Schedule { start_enabled: true, start_minute: 23 * 60, stop_enabled: true, stop_minute: 6 * 60 + 30, days: vec![4, 0, 0, 9] };
    m.set_queue_schedule(q, schedule).unwrap();
    let saved = m.queues().into_iter().find(|x| x.id == q).unwrap().schedule;
    assert_eq!(saved.days, vec![0, 4], "sorted, deduplicated, invalid days dropped");
    let active = |m: &Arc<DownloadManager>| m.queues().into_iter().find(|x| x.id == q).unwrap().active;

    m.apply_schedule(1, 23 * 60); // Tuesday: not a selected day
    assert!(!active(&m));
    m.apply_schedule(0, 22 * 60 + 59);
    assert!(!active(&m));
    m.apply_schedule(0, 23 * 60); // Monday 23:00
    assert!(active(&m));
    assert_eq!(m.get(item).unwrap().status, DownloadStatus::Downloading, "the queue started its download");
    m.apply_schedule(0, 6 * 60 + 30); // stop time on a selected day also applies
    assert!(!active(&m));
    wait_for(&m, item, DownloadStatus::Paused).await;
    m.apply_schedule(4, 23 * 60); // Friday 23:00
    assert!(active(&m));
    m.apply_schedule(5, 6 * 60 + 30); // Saturday morning: the night that began Friday
    assert!(!active(&m));

    // Survives a restart.
    m.shutdown().await;
    drop(m);
    let m = DownloadManager::open(dir.path().join("data")).unwrap();
    assert!(m.queues().into_iter().find(|x| x.id == q).unwrap().schedule.start_enabled);
}

#[test]
fn schedule_rules() {
    let s = Schedule { start_enabled: true, start_minute: 600, stop_enabled: true, stop_minute: 900, days: vec![2] };
    assert!(s.starts_at(2, 600) && !s.starts_at(3, 600) && !s.starts_at(2, 601));
    assert!(s.stops_at(2, 900) && !s.stops_at(3, 900), "same-day window does not spill over");
    let off = Schedule::default();
    assert!(!off.starts_at(0, off.start_minute) && !off.stops_at(0, off.stop_minute));
    assert_eq!((off.start_minute, off.stop_minute, off.days.len()), (150, 450, 7));
}
