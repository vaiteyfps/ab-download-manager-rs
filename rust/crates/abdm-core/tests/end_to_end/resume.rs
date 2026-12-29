//! Going on after a pause, a restart of the app, or a crash.

use crate::app::{App, wait_until};
use crate::safety::fake_scanner;
use crate::server::{Server, bytes};
use abdm_core::scan::ScanResult;
use abdm_core::{Activity, DownloadManager, DownloadStatus, FailureKind, MAIN_QUEUE_ID, NewAddress, NewDownload, Part, Schedule};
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

#[tokio::test(flavor = "multi_thread")]
async fn what_was_under_way_goes_on_when_the_app_starts_again() {
    let file = bytes(3 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    let slow = |name: &str, start| NewDownload { speed_limit: 100 * 1024, start, ..app.request(server.link(name)) };
    let add = |name: &str, start| app.add(slow(name, start)).unwrap();
    let night = app.create_queue("Night", 1).unwrap();
    let (first, second) = (add("first.bin", false), add("second.bin", false));
    let (runs, stopped, never) = (add("runs.bin", true), add("stopped.bin", true), add("never.bin", false));
    for id in [first, second] {
        app.move_to_queue(id, night).unwrap();
    }
    app.start_queue(night).unwrap();
    for id in [first, runs, stopped] {
        app.receiving(id).await;
    }
    app.paused(stopped).await;

    let app = app.reopen().await;
    assert!([first, second, runs].iter().all(|id| app.status(*id) != DownloadStatus::Downloading), "only when the app says so");
    assert_eq!(app.go_on(), 3);
    for id in [first, runs] {
        assert_eq!(app.status(id), DownloadStatus::Downloading);
    }
    assert!(app.get(second).unwrap().queued, "it waits for its turn");
    assert_eq!((app.status(stopped), app.status(never)), (DownloadStatus::Paused, DownloadStatus::Added));
    assert_eq!(app.go_on(), 0, "only once");
    assert!(!app.get(never).unwrap().queued);

    // Closed again at once, nothing is forgotten. A queue outside of its hours waits for them.
    let now = abdm_core::sys::local_now();
    let hours = Schedule {
        start_enabled: true,
        start_minute: (now.minute + 120) % 1440,
        stop_enabled: true,
        stop_minute: (now.minute + 180) % 1440,
        ..Schedule::default()
    };
    app.set_queue_schedule(night, hours).unwrap();
    let app = app.reopen().await;
    assert_eq!(app.go_on(), 1);
    assert_eq!((app.status(runs), app.status(first)), (DownloadStatus::Downloading, DownloadStatus::Paused));
    app.set_speed_limit(runs, 0).unwrap();
    app.finished(runs).await;
    assert_eq!(app.read("runs.bin"), file);
    // What the user stops with everything else does not go on.
    app.start_queue(MAIN_QUEUE_ID).unwrap();
    app.pause_all();
    assert_eq!(app.reopen().await.go_on(), 0);
}

/// Other marks and dates, another name, another server: only the content has to be the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_at_a_new_address() {
    let file = bytes(3 * 1024 * 1024);
    let (app, old, new) = (App::new(), Server::start(&file).await, Server::start(&file).await);
    new.change_file();
    let request = NewDownload {
        username: Some("me".into()),
        password: Some("secret".into()),
        speed_limit: 1024 * 1024,
        ..app.request(old.link("a.bin?versioned=true"))
    };
    let id = app.add(request).unwrap();
    wait_until("a megabyte arrives", || app.get(id).unwrap().downloaded > 1024 * 1024).await;
    let before = app.paused(id).await.downloaded;
    app.set_speed_limit(id, 0).unwrap();
    app.renew(id, NewAddress { link: new.link("other-name?versioned=true&record=true"), ..NewAddress::default() }).await.unwrap();
    let done = app.finished(id).await;
    assert_eq!((app.read("a.bin"), done.name.as_str()), (file.clone(), "a.bin"));
    let asked: u64 = new.recorded_ranges().iter().map(|(from, to)| to - from + 1).sum();
    let missing = file.len() as u64 - before;
    assert!((missing..missing + 1024 * 1024).contains(&asked), "{asked} bytes for {missing}");
    assert_eq!(app.item(id).unwrap().username, None, "another server does not hear it");
    assert!(app.renew(id, NewAddress { link: new.link("x"), ..NewAddress::default() }).await.is_err(), "it is finished");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_file_at_a_new_address_is_not_mixed_in() {
    let file = bytes(2 * 1024 * 1024);
    let mut other = file.clone();
    other[10] ^= 1;
    let (app, old) = (App::new(), Server::start(&file).await);
    for (name, other) in [("same-size.bin", other), ("shorter.bin", file[..file.len() - 1].to_vec())] {
        let new = Server::start(&other).await;
        let id = app.begin_slowly(old.link(name));
        app.receiving(id).await;
        let before = app.paused(id).await.downloaded;
        app.renew(id, NewAddress { link: new.link(name), ..NewAddress::default() }).await.unwrap();
        assert_eq!(app.failed(id).await.kind, FailureKind::FileChanged, "{name}");
        assert_eq!(app.get(id).unwrap().downloaded, before, "nothing is thrown away");
        // The right address still helps.
        app.set_speed_limit(id, 0).unwrap();
        app.renew(id, NewAddress { link: old.link(name), ..NewAddress::default() }).await.unwrap();
        app.finished(id).await;
        assert_eq!(app.read(name), file);
    }
    let id = app.begin_slowly(old.link("invalid.bin"));
    assert!(app.renew(id, NewAddress { link: "file:///C:/x".into(), ..NewAddress::default() }).await.is_err());
    assert_eq!(app.status(id), DownloadStatus::Downloading, "it is left alone");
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
