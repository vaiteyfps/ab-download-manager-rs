//! Downloading video streams (HLS).

use crate::app::{App, wait_until};
use crate::server::{bytes, listen};
use abdm_core::{DownloadKind, FailureKind, NewDownload, SegmentProgress};
use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::json;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FIRST_NUMBER: usize = 5;
const SEGMENTS: usize = 24;
/// From this segment on, its number is the IV; before, the playlist names one.
const NUMBERED: usize = 12;
/// From this segment on, nothing is encrypted.
const PLAIN: usize = 22;

const MASTER: &str = "#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080
high.m3u8
";
const LOW: &str = "#EXTM3U
#EXT-X-TARGETDURATION:4
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:4,
seg/100.m4s
#EXTINF:4,
seg/101.m4s
#EXT-X-ENDLIST
";
const LIVE: &str = "#EXTM3U\n#EXTINF:4,\nseg/0.ts\n";
const DRM: &str = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:4,\nseg/0.ts\n#EXT-X-ENDLIST\n";

#[derive(Default)]
struct Shared {
    /// What the segments of this server are encrypted with.
    key: [u8; 16],
    iv: [u8; 16],
    /// Milliseconds before a segment is sent.
    delay: AtomicU64,
    segment_requests: AtomicUsize,
    /// How often the playlist was read whose addresses change every time.
    tokens: AtomicUsize,
    /// The hosts that were sent a cookie.
    cookie_hosts: Mutex<Vec<String>>,
}

async fn start_server() -> (String, Arc<Shared>) {
    let shared = Arc::new(Shared { key: rand::random(), iv: rand::random(), ..Shared::default() });
    let app = Router::new().route("/{name}", get(playlist)).route("/seg/{name}", get(segment)).with_state(Arc::clone(&shared));
    (listen(app).await, shared)
}

/// The best quality. Every second segment is on "another server", which is this one under
/// another name.
fn high(port: &str, iv: [u8; 16]) -> String {
    let iv = hex::encode(iv);
    let mut list = format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:{FIRST_NUMBER}\n");
    for index in 0..SEGMENTS {
        match index {
            0 => writeln!(list, "#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\",IV=0x{iv}").unwrap(),
            NUMBERED => writeln!(list, "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"").unwrap(),
            PLAIN => writeln!(list, "#EXT-X-KEY:METHOD=NONE").unwrap(),
            _ => {}
        }
        let server = if index % 2 == 0 { String::new() } else { format!("http://localhost:{port}/") };
        writeln!(list, "#EXTINF:4.0,\n{server}seg/{index}.ts").unwrap();
    }
    list + "#EXT-X-ENDLIST\n"
}

fn plain_segment(index: usize) -> Vec<u8> {
    bytes(40_000 + index * 997).into_iter().map(|byte| byte ^ index as u8).collect()
}

fn encrypted_segment(index: usize, shared: &Shared) -> Vec<u8> {
    let iv = if index < NUMBERED { shared.iv } else { ((FIRST_NUMBER + index) as u128).to_be_bytes() };
    cbc::Encryptor::<aes::Aes128>::new(&shared.key.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&plain_segment(index))
}

fn whole_video() -> Vec<u8> {
    (0..SEGMENTS).flat_map(plain_segment).collect()
}

/// Remembers who was sent a cookie. Returns the server's port.
fn note_cookie(shared: &Shared, headers: &HeaderMap) -> String {
    let (host, port) = headers[header::HOST].to_str().unwrap().split_once(':').unwrap();
    if headers.contains_key(header::COOKIE) {
        shared.cookie_hosts.lock().unwrap().push(host.to_owned());
    }
    port.to_owned()
}

async fn playlist(State(shared): State<Arc<Shared>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    let port = note_cookie(&shared, &headers);
    let list = |text: &str| ([(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")], text.to_owned()).into_response();
    match name.as_str() {
        // The second one can only be recognised by its content type.
        "master.m3u8" | "watch" => list(MASTER),
        "tokens.m3u8" => list(&MASTER.replace(".m3u8", &format!(".m3u8?token={}", shared.tokens.fetch_add(1, Ordering::SeqCst)))),
        "high.m3u8" => list(&high(&port, shared.iv)),
        "low.m3u8" => list(LOW),
        "live.m3u8" => list(LIVE),
        "drm.m3u8" => list(DRM),
        "key.bin" => shared.key.into_response(),
        "init.mp4" => "INIT".into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn segment(State(shared): State<Arc<Shared>>, Path(name): Path<String>, headers: HeaderMap) -> Vec<u8> {
    note_cookie(&shared, &headers);
    shared.segment_requests.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(shared.delay.load(Ordering::SeqCst))).await;
    let index = name.split_once('.').unwrap().0.parse().unwrap();
    if index < PLAIN { encrypted_segment(index, &shared) } else { plain_segment(index) }
}

/// A request with a cookie.
fn request(app: &App, link: String) -> NewDownload {
    let headers = BTreeMap::from([("Cookie".to_owned(), "session=secret".to_owned())]);
    NewDownload { headers, connections: Some(4), ..app.request(link) }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_stream_in_the_best_quality() {
    let (app, (base, shared)) = (App::new(), start_server().await);
    let info = app.probe(&request(&app, format!("{base}/master.m3u8"))).await.unwrap();
    assert_eq!(info.suggested_name, "master.ts");
    let stream = info.hls.unwrap();
    assert_eq!(stream.variants.iter().map(|v| v.label.as_str()).collect::<Vec<_>>(), ["1080p (3000 kbps)", "360p (400 kbps)"]);
    assert_eq!((stream.encrypted, stream.duration_secs), (true, Some(4.0 * SEGMENTS as f64)));

    let id = app.add(request(&app, format!("{base}/master.m3u8"))).unwrap();
    assert_eq!(app.get(id).unwrap().kind, DownloadKind::Hls, "recognised by the link");
    let download = app.finished(id).await;
    let video = app.read("master.ts");
    assert!(video == whole_video(), "{} bytes", video.len());
    assert_eq!((download.name.as_str(), download.content_length), ("master.ts", Some(video.len() as u64)));
    assert_eq!(app.names(), ["master.ts"], "no temporary folder is left");

    let hosts = shared.cookie_hosts.lock().unwrap().clone();
    assert!(!hosts.is_empty() && hosts.iter().all(|host| host == "127.0.0.1"), "only the playlist's server gets the cookie: {hosts:?}");
    assert_eq!(app.saved_as_finished(id).await["headers"], json!({}), "and it does not stay on the disk");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_quality() {
    let (app, (base, _)) = (App::new(), start_server().await);
    let chosen = NewDownload { hls_variant: Some(format!("{base}/low.m3u8")), ..request(&app, format!("{base}/master.m3u8")) };
    assert_eq!(app.finished(app.add(chosen).unwrap()).await.name, "master.mp4");
    let expected = [b"INIT".to_vec(), plain_segment(100), plain_segment(101)].concat();
    assert_eq!(app.read("master.mp4"), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_quality_whose_address_changes() {
    let (app, (base, _)) = (App::new(), start_server().await);
    let request = request(&app, format!("{base}/tokens.m3u8"));
    let low = app.probe(&request).await.unwrap().hls.unwrap().variants.pop().unwrap();
    assert!(low.uri.contains("/low.m3u8?token=0"), "{}", low.uri);
    let chosen = NewDownload { hls_variant: Some(low.uri), name: Some("Dr. Strange".into()), ..request };
    assert_eq!(app.finished(app.add(chosen).unwrap()).await.name, "Dr. Strange.mp4");
    assert_eq!(app.read("Dr. Strange.mp4"), [b"INIT".to_vec(), plain_segment(100), plain_segment(101)].concat());
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_go_to_the_folder_for_videos() {
    let (app, (base, _)) = (App::new(), start_server().await);
    let automatic = NewDownload { folder: None, ..request(&app, format!("{base}/master.m3u8")) };
    assert_eq!(app.finished(app.add(automatic).unwrap()).await.folder, app.path("Video"));
    assert!(app.path("Video/master.ts").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn playlists_without_the_usual_name() {
    let (app, (base, _)) = (App::new(), start_server().await);
    let info = app.probe(&request(&app, format!("{base}/watch"))).await.unwrap();
    assert_eq!((info.suggested_name.as_str(), info.hls.unwrap().variants.len()), ("watch.ts", 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_segments_are_kept() {
    let (app, (base, shared)) = (App::new(), start_server().await);
    shared.delay.store(150, Ordering::SeqCst);
    let id = app.add(request(&app, format!("{base}/high.m3u8"))).unwrap();
    wait_until("six segments are there", || app.get(id).unwrap().segments.is_some_and(|segments| segments.done >= 6)).await;
    let paused = app.paused(id).await;
    let SegmentProgress { done, total } = paused.segments.unwrap();
    assert!(done >= 6 && total == SEGMENTS as u32 && paused.downloaded > 0, "{paused:?}");

    let before = shared.segment_requests.load(Ordering::SeqCst);
    shared.delay.store(0, Ordering::SeqCst);
    app.start(id).unwrap();
    app.finished(id).await;
    let again = shared.segment_requests.load(Ordering::SeqCst) - before;
    assert!(again <= SEGMENTS - done as usize + 4, "{again} segments were asked for");
    assert_eq!(app.read("high.ts"), whole_video());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_downloaded() {
    let (app, (base, _)) = (App::new(), start_server().await);
    let failure = app.failed(app.add(request(&app, format!("{base}/live.m3u8"))).unwrap()).await;
    assert!(failure.message.contains("live") && failure.kind == FailureKind::Other, "{failure:?}");
    let error = app.probe(&request(&app, format!("{base}/drm.m3u8"))).await.unwrap_err().to_string();
    assert!(error.contains("DRM"), "{error}");
    // The publisher's checksum is never that of the joined video.
    let checksum = Some(format!("sha256:{}", "0".repeat(64)));
    assert!(app.add(NewDownload { checksum, ..request(&app, format!("{base}/high.m3u8")) }).is_err());
}
