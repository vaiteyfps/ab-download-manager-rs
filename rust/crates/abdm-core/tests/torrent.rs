//! End-to-end torrent tests, entirely on this machine: a local tracker, a seeding librqbit
//! session and the download manager as the downloader. Run with `--features torrent`.
#![cfg(feature = "torrent")]

use abdm_core::torrent::TorrentSource;
use abdm_core::{DownloadKind, DownloadManager, DownloadStatus, NewDownload};
use axum::routing::get;
use axum::Router;
use std::sync::Arc;
use std::time::Duration;

fn test_data(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// An HTTP tracker that always answers with one peer (the seeder).
async fn start_tracker(peer_port: u16) -> String {
    let app = Router::new().route(
        "/announce",
        get(move || async move {
            let mut body = b"d8:intervali30e5:peers6:".to_vec();
            body.extend_from_slice(&[127, 0, 0, 1]);
            body.extend_from_slice(&peer_port.to_be_bytes());
            body.push(b'e');
            body
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/announce")
}

/// Create a torrent for `content` (a file or folder) and seed it from a separate session.
async fn seed(content: &std::path::Path) -> (Vec<u8>, Arc<librqbit::Session>) {
    let port = free_port();
    let tracker = start_tracker(port).await;
    let created = librqbit::create_torrent(
        content,
        librqbit::CreateTorrentOptions { name: None, trackers: vec![tracker], piece_length: Some(32 * 1024) },
        &librqbit::spawn_utils::BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let bytes = created.as_bytes().unwrap().to_vec();
    let opts = librqbit::SessionOptions {
        dht: None,
        disable_local_service_discovery: true,
        listen: Some(librqbit::ListenerOptions { listen_addr: ([127, 0, 0, 1], port).into(), ..Default::default() }),
        ..Default::default()
    };
    let seeder = librqbit::Session::new_with_opts(content.parent().unwrap().to_path_buf(), opts).await.unwrap();
    let out = if content.is_file() { content.parent().unwrap() } else { content };
    let add =
        librqbit::AddTorrentOptions { overwrite: true, output_folder: Some(out.to_string_lossy().into_owned()), ..Default::default() };
    let handle =
        seeder.add_torrent(librqbit::AddTorrent::TorrentFileBytes(bytes.clone().into()), Some(add)).await.unwrap().into_handle().unwrap();
    tokio::time::timeout(Duration::from_secs(30), handle.wait_until_completed()).await.unwrap().unwrap();
    (bytes, seeder)
}

async fn manager(dir: &std::path::Path) -> Arc<DownloadManager> {
    let m = DownloadManager::open(dir.join("data")).unwrap();
    m.set_virus_scanner(None);
    let mut s = m.settings();
    s.default_folder = dir.to_path_buf();
    s.torrent.dht = false;
    s.torrent.listen_port = 0;
    s.torrent.seed_ratio = 0.0;
    m.update_settings(s).unwrap();
    m
}

async fn wait_for(m: &DownloadManager, id: u64, want: DownloadStatus) -> abdm_core::DownloadSnapshot {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let s = m.get(id).unwrap();
        if s.status == want {
            return s;
        }
        assert!(s.status != DownloadStatus::Error || want == DownloadStatus::Error, "failed: {:?}", s.error);
        assert!(tokio::time::Instant::now() < deadline, "timeout, status {:?}", s.status);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_a_multi_file_torrent_and_selected_files_only() {
    let src = tempfile::tempdir().unwrap();
    let content = src.path().join("Pack");
    std::fs::create_dir_all(content.join("sub")).unwrap();
    let a = test_data(700_000, 1);
    let b = test_data(300_000, 2);
    std::fs::write(content.join("a.bin"), &a).unwrap();
    std::fs::write(content.join("sub").join("b.bin"), &b).unwrap();
    let (bytes, _seeder) = seed(&content).await;

    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let info = m.inspect_torrent(TorrentSource::File(bytes)).await.unwrap();
    assert_eq!(info.name, "Pack");
    assert_eq!(info.total_length, 1_000_000);
    let a_index = info.files.iter().find(|f| f.path == "a.bin").unwrap().index;

    // Only a.bin.
    let id = m
        .add(NewDownload {
            kind: Some(DownloadKind::Torrent),
            torrent: Some(info.info_hash.clone()),
            torrent_files: Some(vec![a_index]),
            start: true,
            ..Default::default()
        })
        .unwrap();
    let done = wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(done.name, "Pack");
    assert_eq!(std::fs::read(dir.path().join("Pack").join("a.bin")).unwrap(), a);
    assert!(
        !dir.path().join("Pack").join("sub").join("b.bin").exists()
            || std::fs::metadata(dir.path().join("Pack/sub/b.bin")).unwrap().len() < b.len() as u64
    );

    // The same torrent twice is refused.
    assert!(m.add(NewDownload { kind: Some(DownloadKind::Torrent), torrent: Some(info.info_hash.clone()), ..Default::default() }).is_err());

    // Removing with "delete files" deletes the torrent's own (selected) files.
    m.remove(id, true).await.unwrap();
    assert!(!dir.path().join("Pack").join("a.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_file_torrent_resumes_after_restart() {
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("movie.bin");
    let data = test_data(1_500_000, 3);
    std::fs::write(&file, &data).unwrap();
    let (bytes, _seeder) = seed(&file).await;

    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let info = m.inspect_torrent(TorrentSource::File(bytes)).await.unwrap();
    let id = m
        .add(NewDownload { kind: Some(DownloadKind::Torrent), torrent: Some(info.info_hash.clone()), start: false, ..Default::default() })
        .unwrap();
    assert_eq!(m.get(id).unwrap().name, "movie.bin");

    // As if the app had crashed after writing part of the file: the right bytes for the first
    // half are already there; a restart verifies them and fetches only the rest.
    let target = dir.path().join("movie.bin");
    let mut partial = data[..750_000].to_vec();
    partial.resize(data.len(), 0);
    std::fs::write(&target, &partial).unwrap();
    // Mark it as this torrent's own file (it was handed to the session before the "crash").
    drop(m);
    let list_path = dir.path().join("data").join("downloads.json");
    let mut list: serde_json::Value = serde_json::from_slice(&std::fs::read(&list_path).unwrap()).unwrap();
    list[0]["torrent"]["begun"] = serde_json::json!(true);
    std::fs::write(&list_path, serde_json::to_vec(&list).unwrap()).unwrap();

    let m = manager(dir.path()).await;
    m.start(id).unwrap();
    wait_for(&m, id, DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(&target).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsafe_torrents_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    // A single-file torrent whose name is a drive-relative path ("C:evil").
    let mut t = b"d4:infod6:lengthi5e4:name6:C:evil12:piece lengthi16384e6:pieces20:".to_vec();
    t.extend_from_slice(&[0u8; 20]);
    t.extend_from_slice(b"ee");
    let err = m.inspect_torrent(TorrentSource::File(t)).await.unwrap_err().to_string();
    assert!(err.contains("unsafe file name"), "{err}");
    // Not a torrent at all.
    assert!(m.inspect_torrent(TorrentSource::File(b"hello".to_vec())).await.is_err());
    // Adding something that was never opened is refused.
    assert!(m.add(NewDownload { kind: Some(DownloadKind::Torrent), torrent: Some("0".repeat(40)), ..Default::default() }).is_err());
}
