//! Real video-site download over the internet: installs yt-dlp and FFmpeg (verified) into a
//! temporary folder and downloads a 19-second public video. Run by hand:
//! `cargo test -p abdm-core --features media --test media -- --ignored`.
#![cfg(feature = "media")]

use abdm_core::media::MediaFormat;
use abdm_core::{DownloadKind, DownloadManager, DownloadStatus, NewDownload};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads about 120 MB from GitHub and a video from YouTube"]
async fn installs_tools_and_downloads_a_video() {
    let dir = tempfile::tempdir().unwrap();
    let m = DownloadManager::open(dir.path().join("data")).unwrap();
    m.set_virus_scanner(None);
    let mut s = m.settings();
    s.default_folder = dir.path().join("dl");
    std::fs::create_dir_all(&s.default_folder).unwrap();
    m.update_settings(s).unwrap();

    assert!(m.probe_media("https://www.youtube.com/watch?v=jNQXAC9IVRw").await.is_err(), "not set up yet");
    let status = m.install_media_tools(&|what, got, total| eprintln!("{what}: {got}/{total:?}")).await.unwrap();
    assert!(status.ready(), "{status:?}");

    let info = m.probe_media("https://www.youtube.com/watch?v=jNQXAC9IVRw").await.unwrap();
    assert_eq!(info.title, "Me at the zoo");
    assert!(!info.heights.is_empty());

    let id = m
        .add(NewDownload {
            link: "https://www.youtube.com/watch?v=jNQXAC9IVRw".into(),
            kind: Some(DownloadKind::Media),
            media_format: Some(MediaFormat::P360),
            media_title: Some(info.title.clone()),
            start: true,
            ..Default::default()
        })
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let snap = loop {
        let s = m.get(id).unwrap();
        if matches!(s.status, DownloadStatus::Completed | DownloadStatus::Error) {
            break s;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(snap.status, DownloadStatus::Completed, "{:?}", snap.error);
    assert!(snap.name.starts_with("Me at the zoo."), "{}", snap.name);
    let file = dir.path().join("dl").join(&snap.name);
    assert!(std::fs::metadata(&file).unwrap().len() > 100_000);
    assert!(!dir.path().join("dl").join(format!(".abdm-media-{id}")).exists());

    // A changed program is refused before it runs.
    let exe = dir.path().join("data").join("tools").join("yt-dlp.exe");
    let mut bytes = std::fs::read(&exe).unwrap();
    bytes.push(0);
    std::fs::write(&exe, bytes).unwrap();
    let err = m.probe_media("https://www.youtube.com/watch?v=jNQXAC9IVRw").await.unwrap_err().to_string();
    assert!(err.contains("changed after it was installed"), "{err}");
}
