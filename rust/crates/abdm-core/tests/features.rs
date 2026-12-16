//! Archive extraction (with Windows' real tar.exe), duplicate detection, the speed schedule
//! and upgrading from versions with torrents, end to end through the download manager.

use abdm_core::extract::ExtractResult;
use abdm_core::{DownloadManager, DownloadStatus, NewDownload, SpeedRule};
use axum::routing::get;
use axum::Router;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A minimal "stored" (uncompressed) zip with the given entries, written byte by byte so the
/// test can put names into it that a normal zip tool would refuse.
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let n = name.as_bytes();
        let mut local = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(n.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(n);
        out.extend_from_slice(&local);
        out.extend_from_slice(data);
        let mut c = vec![0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        c.extend_from_slice(&crc.to_le_bytes());
        c.extend_from_slice(&(data.len() as u32).to_le_bytes());
        c.extend_from_slice(&(data.len() as u32).to_le_bytes());
        c.extend_from_slice(&(n.len() as u16).to_le_bytes());
        c.extend_from_slice(&[0; 12]);
        c.extend_from_slice(&offset.to_le_bytes());
        c.extend_from_slice(n);
        central.extend_from_slice(&c);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    let mut end = vec![0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0];
    end.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    end.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    end.extend_from_slice(&(central.len() as u32).to_le_bytes());
    end.extend_from_slice(&cd_offset.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&end);
    out
}

/// Serve `files` (path -> body) over HTTP.
async fn server(files: Vec<(&'static str, Vec<u8>)>) -> String {
    let mut app = Router::new();
    for (path, body) in files {
        let body = Arc::new(body);
        app = app.route(path, get(move || async move { body.as_ref().clone() }));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn manager(dir: &Path) -> Arc<DownloadManager> {
    let m = DownloadManager::open(dir.join("data")).unwrap();
    m.set_virus_scanner(None);
    let mut s = m.settings();
    s.default_folder = dir.join("dl");
    std::fs::create_dir_all(&s.default_folder).unwrap();
    m.update_settings(s).unwrap();
    m
}

async fn download(m: &Arc<DownloadManager>, link: String) -> abdm_core::DownloadSnapshot {
    let id = m.add(NewDownload { link, start: true, ..Default::default() }).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let s = m.get(id).unwrap();
        if matches!(s.status, DownloadStatus::Completed | DownloadStatus::Error) {
            return s;
        }
        assert!(tokio::time::Instant::now() < deadline, "timeout");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn tar_available() -> bool {
    abdm_core::sys::system_dir().is_some_and(|d| d.join("tar.exe").is_file())
}

#[tokio::test(flavor = "multi_thread")]
async fn archives_are_extracted_into_a_new_folder_without_overwriting() {
    if !tar_available() {
        return;
    }
    let base = server(vec![
        ("/pack.zip", zip(&[("readme.txt", b"hello"), ("sub/data.bin", b"12345")])),
        ("/single.zip", zip(&[("Tool/", b""), ("Tool/run.txt", b"x")])),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = dir.path().join("dl");
    let m = manager(dir.path()).await;
    // Something already named like the target folder must survive untouched.
    std::fs::create_dir_all(dl.join("pack")).unwrap();
    std::fs::write(dl.join("pack").join("readme.txt"), b"mine").unwrap();

    let s = download(&m, format!("{base}/pack.zip")).await;
    assert_eq!(s.status, DownloadStatus::Completed, "{:?}", s.error);
    let Some(ExtractResult::Extracted(to)) = &s.extracted else { panic!("{:?}", s.extracted) };
    assert_eq!(to, &dl.join("pack (2)"));
    assert_eq!(std::fs::read(to.join("readme.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(to.join("sub").join("data.bin")).unwrap(), b"12345");
    assert_eq!(std::fs::read(dl.join("pack").join("readme.txt")).unwrap(), b"mine");
    assert!(dl.join("pack.zip").exists(), "the archive is kept by default");
    // No work folder is left behind.
    assert!(!std::fs::read_dir(&dl).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".abdm")));

    // A single top-level folder is moved up instead of being wrapped in another one.
    let mut st = m.settings();
    st.extract.delete_archive = true;
    m.update_settings(st).unwrap();
    let s = download(&m, format!("{base}/single.zip")).await;
    assert_eq!(s.extracted, Some(ExtractResult::Extracted(dl.join("Tool"))));
    assert!(dl.join("Tool").join("run.txt").is_file());
    assert!(!dl.join("single.zip").exists(), "deleted after extracting, as set");
}

#[tokio::test(flavor = "multi_thread")]
async fn archives_that_escape_their_folder_are_refused() {
    if !tar_available() {
        return;
    }
    let base = server(vec![
        ("/evil.zip", zip(&[("ok.txt", b"fine"), ("../escaped.txt", b"bad")])),
        ("/drive.zip", zip(&[("C:/Windows/evil.txt", b"bad")])),
        ("/broken.zip", b"PK\x03\x04 this is not really a zip".to_vec()),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = dir.path().join("dl");
    let m = manager(dir.path()).await;
    for name in ["evil", "drive", "broken"] {
        let s = download(&m, format!("{base}/{name}.zip")).await;
        // The download itself completes; only extraction is refused.
        assert_eq!(s.status, DownloadStatus::Completed, "{name}: {:?}", s.error);
        match &s.extracted {
            Some(ExtractResult::Failed(why)) => {
                if name != "broken" {
                    assert!(why.contains("unsafe path"), "{name}: {why}");
                }
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(!dir.path().join("escaped.txt").exists());
    let names: Vec<String> = std::fs::read_dir(&dl).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 3, "only the three archives: {names:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn earlier_downloads_of_a_link_are_found() {
    let base = server(vec![("/file.bin", vec![7u8; 1000])]).await;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    assert!(m.find_duplicates(&format!("{base}/file.bin")).is_empty());
    let s = download(&m, format!("{base}/file.bin")).await;
    assert_eq!(s.status, DownloadStatus::Completed);
    let d = m.find_duplicates(&format!("{base}/file.bin#section"));
    assert_eq!(d.len(), 1);
    assert!(d[0].file_exists);
    assert_eq!(d[0].id, s.id);
    assert!(m.find_duplicates(&format!("{base}/other.bin")).is_empty());
    std::fs::remove_file(dir.path().join("dl").join("file.bin")).unwrap();
    assert!(!m.find_duplicates(&format!("{base}/file.bin"))[0].file_exists);
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_schedule_sets_the_limit_in_force() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path()).await;
    let mut s = m.settings();
    s.global_speed_limit = 5000;
    m.update_settings(s.clone()).unwrap();
    assert_eq!(m.speed_limit_now(), abdm_core::SpeedLimitNow { limit: 5000, scheduled: false });
    // A rule covering every minute of every day.
    s.speed_schedule = vec![SpeedRule { days: (0..7).collect(), start_minute: 0, end_minute: 0, limit: 1234 }];
    m.update_settings(s).unwrap();
    assert_eq!(m.speed_limit_now(), abdm_core::SpeedLimitNow { limit: 1234, scheduled: true });
}

/// Data from 0.6.x, which had torrents: the torrent download, its queue slot, its settings and
/// the engine's files are dropped on start; every other download is kept, and so are the
/// files the torrent downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn upgrading_from_a_version_with_torrents_keeps_everything_else() {
    let base = server(vec![("/file.bin", vec![7u8; 1000])]).await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let kept = {
        let m = manager(dir.path()).await;
        let s = download(&m, format!("{base}/file.bin")).await;
        m.shutdown().await;
        s.id
    };
    // Add a torrent entry the way 0.6.1 saved it, plus its leftovers.
    let path = data.join("downloads.json");
    let mut items: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut t = items[0].clone();
    t["id"] = 99.into();
    t["kind"] = "Torrent".into();
    t["name"] = "Debian Live".into();
    t["link"] = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into();
    t["torrent"] = serde_json::json!({"info_hash": "0123456789abcdef0123456789abcdef01234567", "uploaded": 5});
    items.push(t);
    std::fs::write(&path, serde_json::to_vec(&items).unwrap()).unwrap();
    let qpath = data.join("queues.json");
    let mut queues: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&qpath).unwrap()).unwrap();
    queues[0]["items"].as_array_mut().unwrap().push(99.into());
    std::fs::write(&qpath, serde_json::to_vec(&queues).unwrap()).unwrap();
    let spath = data.join("settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&spath).unwrap()).unwrap();
    settings["torrent"] = serde_json::json!({"magnet_links": true, "dht": true, "seed_ratio": 1.0});
    std::fs::write(&spath, serde_json::to_vec(&settings).unwrap()).unwrap();
    std::fs::create_dir_all(data.join("torrents")).unwrap();
    std::fs::write(data.join("torrents").join("0123456789abcdef0123456789abcdef01234567.torrent"), b"d4:infodee").unwrap();
    std::fs::create_dir_all(data.join("torrent-tmp")).unwrap();
    std::fs::write(data.join("torrent-dht.json"), b"{}").unwrap();
    let torrent_file = dir.path().join("dl").join("debian-live.iso");
    std::fs::write(&torrent_file, b"downloaded by the torrent").unwrap();

    let m = manager(dir.path()).await;
    let list = m.list();
    assert_eq!(list.iter().map(|s| s.id).collect::<Vec<_>>(), vec![kept], "only the torrent is dropped");
    assert_eq!(list[0].status, DownloadStatus::Completed);
    assert!(!m.queues().iter().any(|q| q.items.contains(&99)), "and its queue slot");
    assert!(!data.join("torrents").exists() && !data.join("torrent-tmp").exists() && !data.join("torrent-dht.json").exists());
    assert!(torrent_file.exists(), "files the torrent downloaded are not touched");
    // Not set aside as damaged: the next start reads the same list.
    assert!(!std::fs::read_dir(&data).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("corrupt")));
    m.shutdown().await;
    assert_eq!(manager(dir.path()).await.list().len(), 1);
}
