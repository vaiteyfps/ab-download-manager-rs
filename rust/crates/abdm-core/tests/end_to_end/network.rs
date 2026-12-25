//! Bad networks, and servers with bad manners.

use crate::app::{App, wait_until};
use crate::raw::Raw;
use crate::server::bytes;
use abdm_core::{DownloadId, DownloadStatus, FailureKind, NewDownload, Part};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::time::sleep;

const EMPTY: &str = "Content-Length: 0\n";

/// A good server with one file.
async fn good(file: &Arc<Vec<u8>>) -> Raw {
    let file = Arc::clone(file);
    Raw::start(move |asked, mut reply| {
        let file = Arc::clone(&file);
        async move { reply.good(&asked, &file, "").await }
    })
    .await
}

/// A download that has more than this many bytes, and is paused then.
async fn begun(app: &App, link: String, bytes: u64) -> DownloadId {
    let id = app.add(NewDownload { speed_limit: 4 * 1024 * 1024, ..app.request(link) }).unwrap();
    wait_until("a part of it arrives", || app.get(id).unwrap().downloaded > bytes).await;
    app.paused(id).await;
    app.set_speed_limit(id, 0).unwrap();
    id
}

// ------------------------------------------------------------------ the first request

#[tokio::test(flavor = "multi_thread")]
async fn a_hiccup_at_the_very_start() {
    let file = Arc::new(bytes(300_000));
    let content = Arc::clone(&file);
    let server = Raw::start(move |asked, mut reply| {
        let file = Arc::clone(&content);
        async move {
            match (asked.number, asked.path.as_str()) {
                (0 | 1, _) => reply.head("503 Service Unavailable", EMPTY).await,
                (_, "v.m3u8") => reply.good(&asked, b"#EXTM3U\n0.ts\n#EXT-X-ENDLIST\n", "").await,
                _ => reply.good(&asked, &file, "").await,
            }
        }
    })
    .await;
    let app = App::new();
    let (first, stream) = (app.begin(server.link("a.bin")), app.begin(server.link("v.m3u8")));
    app.finished(first).await;
    app.finished(stream).await;
    assert!(app.read("a.bin") == *file && app.read("v.ts") == *file);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queue_survives_a_short_loss_of_the_network() {
    let file = Arc::new(bytes(100_000));
    let (app, server) = (App::new(), good(&file).await);
    let add = |i| app.add(NewDownload { start: false, ..app.request(server.link(&format!("{i}.bin"))) }).unwrap();
    let ids: Vec<_> = (0..6).map(add).collect();
    server.unplug();
    app.start_queue(0).unwrap();
    sleep(Duration::from_millis(1500)).await;
    assert!(ids.iter().all(|id| app.status(*id) != DownloadStatus::Error));
    server.plug_in();
    for id in ids {
        app.finished(id).await;
    }
}

/// When a queue is started again, by hand or by its schedule, what failed for the moment gets
/// another chance. What needs the user does not.
#[tokio::test(flavor = "multi_thread")]
async fn failed_downloads_get_another_chance() {
    let (file, is_busy) = (Arc::new(bytes(1000)), Arc::new(AtomicBool::new(true)));
    let (content, busy) = (Arc::clone(&file), Arc::clone(&is_busy));
    let server = Raw::start(move |asked, mut reply| {
        let (file, busy) = (Arc::clone(&content), busy.load(Ordering::SeqCst));
        async move {
            match asked.path.as_str() {
                "gone.bin" => reply.head("404 Not Found", EMPTY).await,
                _ if busy => reply.head("503 Service Unavailable", EMPTY).await,
                _ => reply.good(&asked, &file, "").await,
            }
        }
    })
    .await;
    let app = App::new();
    app.set(|settings| settings.max_retries = 0);
    let add = |name| app.add(NewDownload { start: false, ..app.request(server.link(name)) }).unwrap();
    let ids = [add("busy.bin"), add("gone.bin")];
    app.start_queue(0).unwrap();
    for id in ids {
        app.failed(id).await;
    }
    is_busy.store(false, Ordering::SeqCst);
    let requests = server.asked().iter().filter(|asked| asked.path == "gone.bin").count();
    app.start_queue(0).unwrap();
    assert_eq!(app.finished(ids[0]).await.failure, None);
    assert_eq!(app.failed(ids[1]).await.kind, FailureKind::NotFound);
    assert_eq!(server.asked().iter().filter(|asked| asked.path == "gone.bin").count(), requests);
}

// ------------------------------------------------------------------ other versions, and mirrors

/// Many servers send no `ETag`, only a date. The file is replaced by one of the same size.
#[tokio::test(flavor = "multi_thread")]
async fn another_version_of_the_same_size_is_noticed() {
    let version = Arc::new(AtomicUsize::new(1));
    let current = Arc::clone(&version);
    let server = Raw::start(move |mut asked, mut reply| {
        let number = current.load(Ordering::SeqCst);
        async move {
            let date = format!("Tue, 2{number} Dec 2026 10:00:00 GMT");
            if asked.header("if-range").is_some_and(|known| known != date) {
                asked.headers.remove("range");
            }
            reply.good(&asked, &vec![b'0' + number as u8; 3_000_000], &format!("Last-Modified: {date}\n")).await
        }
    })
    .await;
    let app = App::new();
    let id = begun(&app, server.link("image.bin"), 500_000).await;
    version.store(2, Ordering::SeqCst);
    app.start(id).unwrap();
    assert_eq!(app.failed(id).await.kind, FailureKind::FileChanged);
    app.restart(id).await.unwrap();
    app.finished(id).await;
    assert!(app.read("image.bin").iter().all(|byte| *byte == b'2'));
}

/// `mirror.example/file` leads to another mirror for each request. All of them have the same file,
/// but each kind of server marks it in its own way.
#[tokio::test(flavor = "multi_thread")]
async fn mirrors_with_marks_of_their_own() {
    let file = Arc::new(bytes(4_000_000));
    let mirror = |etag: &'static str| {
        let file = Arc::clone(&file);
        Raw::start(move |mut asked, mut reply| {
            let file = Arc::clone(&file);
            async move {
                if asked.header("if-range").is_some_and(|known| known != etag) {
                    asked.headers.remove("range");
                }
                reply.good(&asked, &file, &format!("ETag: {etag}\n")).await
            }
        })
    };
    let addresses = [mirror("\"nginx\"").await.link("file.iso"), mirror("\"apache\"").await.link("file.iso")];
    let redirector = Raw::start(move |asked, mut reply| {
        let location = format!("Location: {}\n{EMPTY}", addresses[asked.number % 2]);
        async move { reply.head("302 Found", &location).await }
    })
    .await;
    let app = App::new();
    app.download(redirector.link("file.iso")).await;
    assert!(app.read("file.iso") == *file);
}

/// The address behind the link is valid for a second, and every connection breaks off again and
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_address_that_expires_during_the_download() {
    let (file, start) = (Arc::new(bytes(3_000_000)), Instant::now());
    let content = Arc::clone(&file);
    let server = Raw::start(move |asked, mut reply| {
        let file = Arc::clone(&content);
        async move {
            let now = start.elapsed().as_secs();
            match asked.path.strip_prefix("cdn/") {
                Some(until) if until.parse::<u64>().unwrap() < now => reply.head("403 Forbidden", EMPTY).await,
                Some(_) => {
                    let (from, to) = reply.good_head(&asked, &file, "").await?;
                    reply.body_slowly(&file[from..to.min(from + 200_000)], 16 * 1024, Duration::from_millis(50)).await
                }
                None => reply.head("302 Found", &format!("Location: /cdn/{}\n{EMPTY}", now + 1)).await,
            }
        }
    })
    .await;
    let app = App::new();
    let id = app.add(NewDownload { name: Some("a.bin".into()), ..app.request(server.link("get")) }).unwrap();
    app.finished(id).await;
    assert!(app.read("a.bin") == *file);
}

// ------------------------------------------------------------------ ranges and sizes

/// A server without ranges that makes the file anew for each request, like an export.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_made_anew_for_each_request() {
    for change in [-10, 10] {
        let server = Raw::start(move |asked, mut reply| async move {
            let file = "a line of the export\n".repeat((1000 + change * asked.number as i32) as usize);
            reply.head("200 OK", &format!("Content-Type: text/csv\nContent-Length: {}\n", file.len())).await?;
            reply.body(file.as_bytes()).await
        })
        .await;
        let app = App::new();
        let download = app.download(server.link("export.csv")).await;
        let length = app.read("export.csv").len();
        assert_eq!((length, download.content_length), ((1000 + change) as usize * 21, Some(length as u64)));
    }
}

/// The first request gets a proper answer, but no other range works. Browsers have no problem.
#[tokio::test(flavor = "multi_thread")]
async fn ranges_that_do_not_work_after_all() {
    let file = Arc::new(bytes(2_000_000));
    for (mark, is_partial) in [("", false), ("ETag: \"v1\"\n", false), ("", true)] {
        let content = Arc::clone(&file);
        let server = Raw::start(move |mut asked, mut reply| {
            let file = Arc::clone(&content);
            async move {
                if is_partial && !asked.is_check() && asked.range().is_some() {
                    let size = file.len();
                    reply
                        .head("206 Partial Content", &format!("Content-Range: bytes 0-{}/{size}\nContent-Length: {size}\n", size - 1))
                        .await?;
                    return reply.body(&file).await;
                }
                if !asked.is_check() {
                    asked.headers.remove("range");
                }
                reply.good(&asked, &file, mark).await
            }
        })
        .await;
        let app = App::new();
        assert_eq!(app.download(server.link("a.bin")).await.resume_support, Some(false));
        assert!(app.read("a.bin") == *file);
    }
}

/// When a download goes on, the server has no ranges this time. What is there is not thrown away.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_forgets_its_ranges_for_once() {
    let (file, forgets) = (Arc::new(bytes(3_000_000)), Arc::new(AtomicBool::new(false)));
    let (content, flag) = (Arc::clone(&file), Arc::clone(&forgets));
    let server = Raw::start(move |mut asked, mut reply| {
        let file = Arc::clone(&content);
        if flag.swap(false, Ordering::SeqCst) {
            asked.headers.remove("range");
        }
        async move { reply.good(&asked, &file, "ETag: \"v1\"\n").await }
    })
    .await;
    let app = App::new();
    let id = begun(&app, server.link("a.bin"), 1_000_000).await;
    let before = app.get(id).unwrap().downloaded;
    forgets.store(true, Ordering::SeqCst);
    app.start(id).unwrap();
    assert_eq!(app.failed(id).await.kind, FailureKind::ResumeNotSupported);
    assert_eq!(app.get(id).unwrap().downloaded, before);
    app.start(id).unwrap();
    app.finished(id).await;
    assert!(app.read("a.bin") == *file);
}

/// The server sends at most 256 KB for each request and says so, which it may do.
#[tokio::test(flavor = "multi_thread")]
async fn answers_that_are_shorter_than_asked() {
    let file = Arc::new(bytes(6_000_000));
    let content = Arc::clone(&file);
    let server = Raw::start(move |asked, mut reply| {
        let file = Arc::clone(&content);
        async move {
            let Some((from, to)) = asked.range() else {
                let list = "#EXTM3U\n#EXT-X-BYTERANGE:200000@0\na.ts\n#EXT-X-BYTERANGE:200000\na.ts\n#EXT-X-ENDLIST\n";
                return reply.good(&asked, list.as_bytes(), "").await;
            };
            // Of a segment, only half comes the first time.
            let most = if asked.path == "a.ts" && asked.number < 3 { 100_000 } else { 256 * 1024 };
            let (from, last) = (from as usize, file.len() - 1);
            let to = to.map_or(last, |to| to as usize).min(from + most - 1).min(last);
            let headers = format!("Content-Range: bytes {from}-{to}/{}\nContent-Length: {}\n", file.len(), to - from + 1);
            reply.head("206 Partial Content", &headers).await?;
            reply.body(&file[from..=to]).await
        }
    })
    .await;
    let app = App::new();
    app.download(server.link("v.m3u8")).await;
    assert!(app.read("v.ts") == file[..400_000], "no hole in the video");
    let start = Instant::now();
    app.download(server.link("a.bin")).await;
    assert!(app.read("a.bin") == *file);
    assert!(start.elapsed() < Duration::from_secs(5), "it does not wait before it asks for the rest");
}

/// The server cannot go on where it stopped, and breaks off each time a little later.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_cannot_finish_gives_up() {
    let server = Raw::start(move |asked, mut reply| async move {
        let file = bytes(100_000);
        reply.head("200 OK", &format!("Content-Length: {}\n", file.len())).await?;
        reply.body(&file[..10_000 * asked.number.min(9)]).await?;
        sleep(Duration::from_millis(50)).await;
        reply.reset();
        Ok(())
    })
    .await;
    let app = App::new();
    app.set(|settings| settings.max_retries = 1);
    app.failed(app.begin(server.link("a.bin"))).await;
    assert!(server.asked().len() <= 5, "{} requests", server.asked().len());
}

// ------------------------------------------------------------------ names and pages

/// The link has expired when it is its turn: it leads to a page to sign in.
#[tokio::test(flavor = "multi_thread")]
async fn a_web_page_instead_of_the_file() {
    let server = Raw::start(|asked, mut reply| async move {
        if asked.path == "film.mkv" {
            return reply.head("302 Found", &format!("Location: /login\n{EMPTY}")).await;
        }
        let page: &[u8] = if asked.path == "real.zip" { b"PK\x05\x06 or so" } else { b"<!DOCTYPE html>\n<html>Please sign in.</html>" };
        // Scripts often forget to say what they send, and then it is called a page.
        reply.head("200 OK", &format!("Content-Type: text/html\nContent-Length: {}\n", page.len())).await?;
        reply.body(page).await
    })
    .await;
    let app = App::new();
    app.set(|settings| settings.extract.enabled = false);
    let failure = app.failed(app.begin(server.link("film.mkv"))).await;
    assert_eq!(failure.kind, FailureKind::WebPage);
    assert!(!app.path("film.mkv").exists() && !app.path("film.mkv.abdm-part").exists());
    app.download(server.link("real.zip")).await;
    app.download(server.link("article")).await;
    assert_eq!(app.names(), ["article", "real.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn names_that_are_not_plain_ascii() {
    for (header, name) in [
        ("attachment; filename=\"Übung 1.pdf\"".as_bytes(), "Übung 1.pdf"),
        (b"attachment; filename=\"\xDCbung 2.pdf\"", "Übung 2.pdf"),
        ("attachment; filename=\"Übung 3.pdf\"; filename*=UTF-8''%C3%9Cbung%203.pdf".as_bytes(), "Übung 3.pdf"),
        ("attachment; filename=\"راهنما.pdf\"".as_bytes(), "راهنما.pdf"),
    ] {
        let server = Raw::start(move |_, mut reply| async move {
            reply.head_bytes("200 OK", &[b"Content-Length: 5\nContent-Disposition: ", header].concat()).await?;
            reply.body(b"hello").await
        })
        .await;
        let app = App::new();
        assert_eq!(app.download(server.link("download.php?id=7")).await.name, name);
    }
}

// ------------------------------------------------------------------ the last megabyte, and the disk

/// One of six connections is bad, the others are fast.
async fn with_one_bad_connection(is_silent: bool) {
    const SIZE: usize = 12_000_000;
    let (file, bad) = (Arc::new(bytes(SIZE)), Arc::new(AtomicBool::new(true)));
    let content = Arc::clone(&file);
    let server = Raw::start(move |asked, mut reply| {
        let (file, bad) = (Arc::clone(&content), Arc::clone(&bad));
        async move {
            let (from, to) = reply.good_head(&asked, &file, "").await?;
            if from == SIZE / 6 && bad.swap(false, Ordering::SeqCst) {
                reply.body(&file[from..from + 100_000]).await?;
                if is_silent {
                    return reply.hang().await;
                }
                return reply.body_slowly(&file[from + 100_000..to], 2048, Duration::from_millis(100)).await;
            }
            reply.body_slowly(&file[from..to], 128 * 1024, Duration::from_millis(15)).await
        }
    })
    .await;
    let app = App::new();
    app.set(|settings| settings.min_part_size = 512 * 1024); // as in the app
    let (start, id) = (Instant::now(), app.begin(server.link("a.bin")));
    app.finished(id).await;
    assert!(app.read("a.bin") == *file);
    assert!(start.elapsed() < Duration::from_secs(9), "it waited {:?} for the bad one (silent: {is_silent})", start.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_does_not_wait_for_a_bad_connection() {
    tokio::join!(with_one_bad_connection(false), with_one_bad_connection(true));
}

/// A drive is pulled out, and what Windows had not written to it yet is lost. Then it is put back.
/// (The folder is a link that is taken away. The way back leads to what had been flushed before.)
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_is_pulled_out_and_put_back() {
    let file = Arc::new(bytes(12_000_000));
    let (app, server) = (App::new(), good(&file).await);
    let (drive, inside, later) = (app.path("drive"), app.path("inside"), app.path("later"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&later).unwrap();
    let put_in = |target: &std::path::Path| {
        let link = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&drive).arg(target).output().unwrap();
        assert!(link.status.success(), "{link:?}");
    };
    put_in(&inside);
    let request =
        NewDownload { folder: Some(drive.clone()), connections: Some(2), speed_limit: 1_500_000, ..app.request(server.link("a.bin")) };
    let id = app.add(request).unwrap();
    let saved = || {
        let parts = std::fs::read(app.data(&format!("parts/{id}.json"))).unwrap_or_default();
        serde_json::from_slice::<Vec<Part>>(&parts).unwrap_or_default().iter().map(Part::downloaded).sum::<u64>()
    };
    wait_until("the progress is saved", || saved() > 0).await;
    let flushed = saved();
    std::fs::copy(inside.join("a.bin.abdm-part"), later.join("a.bin.abdm-part")).unwrap();
    sleep(Duration::from_millis(800)).await;
    std::fs::remove_dir(&drive).unwrap();
    app.paused(id).await;
    assert_eq!((saved(), app.get(id).unwrap().downloaded), (flushed, flushed), "no more than what is certain");
    put_in(&later);
    app.set_speed_limit(id, 0).unwrap();
    app.start(id).unwrap();
    app.finished(id).await;
    assert!(std::fs::read(later.join("a.bin")).unwrap() == *file);
}
