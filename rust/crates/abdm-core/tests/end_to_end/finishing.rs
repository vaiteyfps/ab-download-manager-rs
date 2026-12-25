//! The last steps of a download: crashes, viruses, and other programs that are in the way.

#![cfg(windows)]

use crate::app::{App, all_done, names_in, wait_until};
use crate::safety::fake_scanner;
use crate::server::{Server, bytes, listen};
use abdm_core::extract::ExtractResult;
use abdm_core::{Activity, DownloadStatus, FailureKind, NewDownload};
use axum::Router;
use axum::extract::{Path, State};
use axum::routing::get;
use serde_json::json;
use std::fs::OpenOptions;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// Others may read the file, but not write, rename or delete it.
const SHARE_READ: u32 = 1;

/// What is saved right after everything has arrived.
fn arrived_as(place: &str) -> serde_json::Value {
    json!({ "status": "Downloading", "received": true, "arrived_as": place })
}

/// A crash right before a finished file gets its name, right after that, and when it had to take
/// another name because somebody else had put a file there.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_does_not_make_a_second_copy() {
    let file = bytes(300_000);
    for (is_moved, is_taken) in [(false, false), (true, false), (false, true), (true, true)] {
        let (app, server) = (App::new(), Server::start(&file).await);
        let id = app.download(server.link("a.bin")).await.id;
        let requests = server.requests();
        let (name, temp) = (if is_taken { "a (1).bin" } else { "a.bin" }, "a.bin.abdm-part");
        std::fs::rename(app.path("a.bin"), app.path(if is_moved { name } else { temp })).unwrap();
        if is_taken {
            app.write("a.bin", b"the user's own file");
        }
        let mut saved = arrived_as(temp);
        saved["name"] = json!(name);
        let app = app.reopen_with(saved).await;
        let found = app.get(id).unwrap();
        assert_eq!((found.status, found.downloaded), (DownloadStatus::Paused, file.len() as u64));
        app.start(id).unwrap();
        assert_eq!(app.finished(id).await.name, name);
        assert!(app.read(name) == file && app.names().len() == 1 + usize::from(is_taken), "{:?}", app.names());
        assert_eq!(server.requests(), requests, "nothing is downloaded again (moved: {is_moved}, taken: {is_taken})");
    }
}

/// The same moment, but the user removes the download. The file with its name is not its own.
#[tokio::test(flavor = "multi_thread")]
async fn removing_does_not_touch_the_files_of_others() {
    let server = Server::start(&bytes(1000)).await;
    for is_moved in [false, true] {
        let app = App::new();
        let id = app.download(server.link("a.bin")).await.id;
        if !is_moved {
            std::fs::rename(app.path("a.bin"), app.path("a.bin.abdm-part")).unwrap();
            app.write("a.bin", b"the user's own file");
        }
        let app = app.reopen_with(arrived_as("a.bin.abdm-part")).await;
        app.remove(id, true).await.unwrap();
        assert_eq!(app.names(), if is_moved { vec![] } else { vec!["a.bin"] });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_file_is_like_any_other() {
    const SPARSE: u32 = 0x200;
    let (app, server) = (App::new(), Server::start(&bytes(3_000_000)).await);
    let id = app.begin_slowly(server.link("a.bin"));
    app.receiving(id).await;
    let attributes = |name| app.path(name).metadata().unwrap().file_attributes();
    // Not on every disk.
    let was_sparse = attributes("a.bin.abdm-part") & SPARSE != 0;
    app.finished(id).await;
    assert!(!was_sparse || attributes("a.bin") & SPARSE == 0);
}

/// The app is closed while a video with separate sound is checked for viruses.
#[tokio::test(flavor = "multi_thread")]
async fn a_video_with_its_own_sound_is_downloaded_once() {
    const LIST: &str = "#EXTM3U\n0.ts\n1.ts\n2.ts\n#EXT-X-ENDLIST\n";
    const MASTER: &str = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"sound.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000,AUDIO=\"a\"\nvideo.m3u8\n";
    async fn answer(State(count): State<Arc<AtomicUsize>>, Path(name): Path<String>) -> Vec<u8> {
        count.fetch_add(1, Ordering::SeqCst);
        match name.as_str() {
            "film.m3u8" => MASTER.into(),
            "video.m3u8" | "sound.m3u8" => LIST.into(),
            _ => bytes(40_000),
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let base = listen(Router::new().route("/{name}", get(answer)).with_state(Arc::clone(&count))).await;
    let app = App::new();
    app.set_virus_scanner(Some(fake_scanner("ping -n 60 127.0.0.1 > nul")));
    let id = app.begin(format!("{base}/film.m3u8"));
    wait_until("the scan runs", || app.get(id).unwrap().activity == Activity::Scanning).await;
    let (start, requests) = (Instant::now(), count.load(Ordering::SeqCst));
    let app = app.reopen().await;
    assert!(start.elapsed() < Duration::from_secs(8), "closing took {:?}", start.elapsed());
    app.start(id).unwrap();
    app.finished(id).await;
    assert_eq!(count.load(Ordering::SeqCst), requests, "nothing is downloaded again");
    assert_eq!(app.names(), ["film (audio).ts", "film.ts"]);
    assert_eq!((app.read("film.ts").len(), app.read("film (audio).ts").len()), (120_000, 120_000));
    app.remove(id, true).await.unwrap();
    assert!(app.names().is_empty(), "the sound belongs to it");
}

/// A crash after the contents of an archive got their place, and one after the archive was deleted.
#[tokio::test(flavor = "multi_thread")]
async fn an_archive_is_extracted_once() {
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    app.set(|settings| settings.extract.enabled = false);
    let id = app.download(server.link("pack.zip")).await.id;
    app.set(|settings| (settings.extract.enabled, settings.extract.delete_archive) = (true, true));
    app.write("pack/readme.txt", b"hello");
    app.write(&format!(".abdm-extract-{id}/placed"), b"pack");
    let requests = server.requests();
    let app = app.reopen_with(arrived_as("pack.zip.abdm-part")).await;
    app.start(id).unwrap();
    let extracted = Some(ExtractResult::Extracted(app.path("pack")));
    assert_eq!(app.finished(id).await.extracted, extracted);
    assert_eq!(app.names(), ["pack"], "the archive is deleted, as set");

    let app = app.reopen_with(arrived_as("pack.zip.abdm-part")).await;
    app.start(id).unwrap();
    assert_eq!(app.finished(id).await.extracted, extracted);
    assert_eq!((app.names(), server.requests()), (vec!["pack".to_owned()], requests), "nothing is downloaded again");
}

/// The user, or a program that cleans up, deletes the unfinished file while it is downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_deleted_is_not_complete() {
    let file = bytes(2_000_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    let id = app.begin_slowly(server.link("a.bin"));
    app.receiving(id).await;
    std::fs::remove_file(app.path("a.bin.abdm-part")).unwrap();
    app.failed(id).await;
    assert!(app.names().is_empty(), "no empty file with its name: {:?}", app.names());
    app.set_speed_limit(id, 0).unwrap();
    app.start(id).unwrap();
    app.finished(id).await;
    assert!(app.read("a.bin") == file);
}

/// A virus scanner or a backup reads the file when it is to get its final name.
#[tokio::test(flavor = "multi_thread")]
async fn another_program_holds_the_file_at_the_end() {
    let (app, server) = (App::new(), Server::start(&bytes(1_000_000)).await);
    let id = app.begin_slowly(server.link("a.bin"));
    app.receiving(id).await;
    let held = OpenOptions::new().read(true).share_mode(SHARE_READ | 2).open(app.path("a.bin.abdm-part")).unwrap();
    wait_until("everything has arrived", || app.item(id).unwrap().received).await;
    sleep(Duration::from_secs(1)).await;
    assert_eq!(app.status(id), DownloadStatus::Downloading);
    drop(held);
    app.finished(id).await;
    assert_eq!(app.names(), ["a.bin"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_a_threat_is_really_deleted() {
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    app.set_virus_scanner(Some(fake_scanner("echo Threat : Test/Fake&exit 2")));
    let id = app.begin(server.link("bad.exe"));
    app.failed(id).await;
    // Starting over does not leave it beside the new one.
    app.restart(id).await.unwrap();
    app.failed(id).await;
    assert_eq!(app.names(), ["bad.exe"]);
    // If it cannot be deleted, the user hears of it, and can try again.
    let in_use = OpenOptions::new().read(true).share_mode(SHARE_READ).open(app.path("bad.exe")).unwrap();
    let error = app.remove(id, false).await.unwrap_err().to_string();
    assert!(error.contains("\"bad.exe\" could not be deleted"), "{error}");
    assert_eq!(app.status(id), DownloadStatus::Error);
    drop(in_use);
    app.remove(id, false).await.unwrap();
    assert!(app.get(id).is_none() && app.names().is_empty());
}

/// Two files are checked at the same time. A third one waits for its turn.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_a_scan_can_be_stopped() {
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    app.set_virus_scanner(Some(fake_scanner("ping -n 60 127.0.0.1 > nul")));
    let ids = ["0.bin", "1.bin", "2.bin"].map(|name| app.begin(server.link(name)));
    wait_until("all are checked, or wait for it", || ids.iter().all(|id| app.get(*id).unwrap().activity == Activity::Scanning)).await;
    let start = Instant::now();
    for id in ids {
        app.remove(id, false).await.unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(8), "it took {:?}", start.elapsed());
    assert!(app.names().is_empty(), "files that were not checked do not stay");
}

/// Two downloads with the same name, into one folder that is written in two ways, and into one that
/// a download only goes to when it starts.
#[tokio::test(flavor = "multi_thread")]
async fn two_downloads_never_share_a_file() {
    let files = [bytes(1_000_000), bytes(1_000_000).into_iter().rev().collect()];
    let servers = [Server::start(&files[0]).await, Server::start(&files[1]).await];
    let app = App::new();
    app.set(|settings| settings.category_subfolders = false);
    let add = |server: usize, folder: Option<&str>| {
        let request = NewDownload { name: Some("setup.exe".into()), start: false, ..app.request(servers[server].link("x")) };
        app.add(NewDownload { folder: folder.map(|name| app.path(name)), ..request }).unwrap()
    };
    let same_folder = [add(0, Some("Films")), add(1, Some("films"))];
    let first = add(0, None);
    app.set(|settings| settings.default_folder = app.path("New"));
    let same_later = [first, add(1, None)];
    for ids in [same_folder, same_later] {
        for id in ids {
            app.set_speed_limit(id, 1_000_000).unwrap();
            app.start(id).unwrap();
        }
        for (id, file) in ids.into_iter().zip(&files) {
            let download = app.finished(id).await;
            assert!(std::fs::read(download.folder.join(&download.name)).unwrap() == *file, "{}", download.name);
        }
    }
    for folder in ["Films", "New"] {
        assert_eq!(names_in(&app.path(folder)), ["setup (1).exe", "setup.exe"]);
    }
}

/// A bug in the work for one download (here, a damaged file, which only a debug build stops at) does
/// not leave it running for ever.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn a_bug_ends_only_one_download() {
    let (app, server) = (App::new(), Server::start(&bytes(50_000)).await);
    let mut events = app.subscribe();
    let id = app.add(NewDownload { start: false, ..app.request(server.link("a.bin")) }).unwrap();
    app.write("a.bin.abdm-part", b"x");
    std::fs::write(app.data(&format!("parts/{id}.json")), r#"[{"from":10,"to":20,"current":5}]"#).unwrap();
    app.start(id).unwrap();
    assert_eq!(app.failed(id).await.kind, FailureKind::Other);
    app.download(server.link("b.bin")).await;
    assert_eq!(all_done(&mut events).await, 1);
}
