//! Going on after a pause, a restart of the app, or a crash.

use crate::app::{App, wait_until};
use crate::safety::fake_scanner;
use crate::server::{Server, bytes};
use abdm_core::scan::ScanResult;
use abdm_core::{Activity, DownloadManager, DownloadStatus, FailureKind, NewDownload, Part};
use std::path::Path;

#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_after_a_restart_of_the_app() {
    let file = bytes(4 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    let id = app.begin_slowly(server.link("r.bin"));
    wait_until("half a megabyte arrives", || app.get(id).unwrap().downloaded > 512 * 1024).await;
    let before = app.paused(id).await.downloaded;
    assert!(before < file.len() as u64);

    let app = app.reopen().await;
    let after = app.get(id).unwrap();
    assert_eq!((after.status, after.downloaded), (DownloadStatus::Paused, before));
    app.set_speed_limit(id, 0).unwrap();
    app.start(id).unwrap();
    app.finished(id).await;
    assert_eq!(app.read("r.bin"), file);
}

/// Whatever was on the disk at the moment of a crash is enough to go on, because the saved
/// progress never claims more than what is in the unfinished file.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_after_a_crash() {
    let file = bytes(3 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    // It takes about 15 seconds, so that its progress is saved before it is finished.
    let request = NewDownload { connections: Some(2), speed_limit: 200 * 1024, ..app.request(server.link("crash.bin")) };
    let id = app.add(request).unwrap();
    let parts_file = app.data(&format!("parts/{id}.json"));
    wait_until("progress is saved", || {
        assert_eq!(app.status(id), DownloadStatus::Downloading);
        let parts: Vec<Part> = serde_json::from_slice(&std::fs::read(&parts_file).unwrap_or_default()).unwrap_or_default();
        parts.iter().any(|part| part.downloaded() > 0)
    })
    .await;

    // A copy of what is on the disk now stands for the crash. The unfinished file comes last:
    // it only ever gains bytes.
    let crashed = tempfile::tempdir().unwrap();
    let data = crashed.path().join("data");
    std::fs::create_dir_all(data.join("parts")).unwrap();
    let saved_parts = std::fs::read(&parts_file).unwrap();
    std::fs::write(data.join("parts").join(format!("{id}.json")), &saved_parts).unwrap();
    std::fs::copy(app.data("settings.json"), data.join("settings.json")).unwrap();
    copy_list(&app.data("downloads.json"), &data.join("downloads.json"), crashed.path());
    std::fs::copy(app.path("crash.bin.abdm-part"), crashed.path().join("crash.bin.abdm-part")).unwrap();

    let manager = DownloadManager::open(&data).unwrap();
    manager.set_virus_scanner(None);
    let found = manager.get(id).unwrap();
    assert_eq!(found.status, DownloadStatus::Paused);
    assert!((1..file.len() as u64).contains(&found.downloaded), "{} bytes", found.downloaded);
    manager.start(id).unwrap();
    wait_until("it is finished", || manager.get(id).unwrap().status == DownloadStatus::Completed).await;
    assert_eq!(std::fs::read(crashed.path().join("crash.bin")).unwrap(), file);

    // Nothing that had arrived before is asked for again.
    let saved: Vec<Part> = serde_json::from_slice(&saved_parts).unwrap();
    let asked = server.recorded_ranges();
    assert!(!asked.is_empty());
    for (from, to) in asked {
        let again = saved.iter().find(|part| part.downloaded() > 0 && from < part.current && to >= part.from);
        assert_eq!(again, None, "{from}-{to} was asked for");
    }
}

/// Copy the list of downloads for the same app in another folder. The server records what is
/// asked for from there, and the speed is not limited any more.
fn copy_list(from: &Path, to: &Path, folder: &Path) {
    let mut list: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(from).unwrap()).unwrap();
    for item in &mut list {
        item["folder"] = serde_json::json!(folder);
        item["link"] = serde_json::json!(format!("{}?record=true", item["link"].as_str().unwrap()));
        item["speed_limit"] = serde_json::json!(0);
    }
    std::fs::write(to, serde_json::to_vec(&list).unwrap()).unwrap();
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn only_the_checks_are_left_when_everything_had_arrived() {
    let file = bytes(200_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    // A scan that takes a minute.
    app.set_virus_scanner(Some(fake_scanner("ping -n 60 127.0.0.1 > nul")));
    let id = app.begin(server.link("a.bin"));
    wait_until("the scan runs", || app.get(id).unwrap().activity == Activity::Scanning).await;
    let app = app.reopen().await;
    assert_eq!(app.status(id), DownloadStatus::Paused);
    let requests = server.requests();
    app.set_virus_scanner(Some(fake_scanner("exit 0")));
    app.start(id).unwrap();
    let download = app.finished(id).await;
    assert_eq!((download.scan, download.name.as_str()), (Some(ScanResult::Clean), "a.bin"));
    assert_eq!(server.requests(), requests, "nothing was downloaded again");
    assert_eq!(app.read("a.bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changed_meanwhile_is_not_mixed_up() {
    let file = bytes(2 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    let id = app.begin_slowly(server.link("v.bin?versioned=true"));
    app.receiving(id).await;
    app.paused(id).await;
    server.change_file();
    // Trying again cannot help...
    for _ in 0..2 {
        app.start(id).unwrap();
        let failure = app.failed(id).await;
        assert_eq!(failure.kind, FailureKind::FileChanged);
        assert!(failure.message.contains("changed"));
    }
    assert!(!app.path("v.bin").exists());
    // ...but starting over does.
    app.set_speed_limit(id, 0).unwrap();
    app.restart(id).await.unwrap();
    assert_eq!(app.finished(id).await.failure, None);
    assert_eq!(app.read("v.bin"), file);
    assert!(app.restart(id).await.is_err(), "a finished file is not thrown away");
}

/// The file changes while a connection waits before it tries again. The server then answers
/// with the new file, from its beginning.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_during_the_download_is_noticed() {
    let (app, server) = (App::new(), Server::start(&bytes(2 * 1024 * 1024)).await);
    let request = NewDownload { connections: Some(2), ..app.request(server.link("w.bin?versioned=true&flaky=2")) };
    let id = app.add(request).unwrap();
    app.receiving(id).await;
    // Less than the shortest wait, which is a second.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    server.change_file();
    assert_eq!(app.failed(id).await.kind, FailureKind::FileChanged);
    assert!(!app.path("w.bin").exists());
}
