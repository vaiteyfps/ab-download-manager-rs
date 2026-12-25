//! A real video site. Run by hand:
//! `cargo test -p abdm-core --features media --test end_to_end sites -- --ignored`

use crate::app::App;
use abdm_core::media::MediaFormat;
use abdm_core::{DownloadKind, NewDownload};

/// The first video on YouTube, 19 seconds long.
const VIDEO: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";

/// The page is asked for its title when the download starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_video_can_be_added_without_its_title() {
    let app = App::new();
    let request = |name: Option<&str>| NewDownload {
        kind: Some(DownloadKind::Media),
        name: name.map(str::to_owned),
        start: false,
        ..app.request("https://example.com/watch?v=1")
    };
    let name = |request| app.item(app.add(request).unwrap()).unwrap().name;
    assert_eq!(name(request(None)), "video.mp4");
    assert_eq!(name(request(Some("mine.mp4"))), "mine.mp4");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads about 120 MB from GitHub and a video from YouTube"]
async fn the_programs_are_installed_and_a_video_is_downloaded() {
    let app = App::new();
    assert!(app.probe_media(VIDEO).await.is_err(), "the programs are not installed yet");
    let status = app.install_media_tools(&|what, got, total| eprintln!("{what}: {got}/{total:?}")).await.unwrap();
    assert!(status.ready(), "{status:?}");

    let info = app.probe_media(VIDEO).await.unwrap();
    assert_eq!(info.title, "Me at the zoo");
    assert!(!info.heights.is_empty());

    let request = NewDownload {
        kind: Some(DownloadKind::Media),
        media_format: Some(MediaFormat::P360),
        media_title: Some(info.title),
        ..app.request(VIDEO)
    };
    let download = app.finished(app.add(request).unwrap()).await;
    assert!(download.name.starts_with("Me at the zoo."), "{}", download.name);
    assert!(app.read(&download.name).len() > 100_000);
    assert_eq!(app.names(), [download.name], "no temporary folder is left");

    // A program that was changed is not started.
    let program = app.data("tools/yt-dlp.exe");
    let mut content = std::fs::read(&program).unwrap();
    content.push(0);
    std::fs::write(&program, content).unwrap();
    let error = app.probe_media(VIDEO).await.unwrap_err().to_string();
    assert!(error.contains("changed after it was installed"), "{error}");
}
