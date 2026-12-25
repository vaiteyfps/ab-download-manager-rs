//! Downloading files.

use crate::app::{App, all_done};
use crate::server::{Server, bytes};
use abdm_core::{NewDownload, ProxyMode, ProxySettings};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread")]
async fn many_connections_make_an_exact_copy() {
    let file = bytes(3 * 1024 * 1024 + 123);
    let (app, server) = (App::new(), Server::start(&file).await);
    let download = app.download(server.link("big.bin")).await;
    assert_eq!(download.name, "big.bin");
    assert_eq!(app.read("big.bin"), file);
    assert_eq!(app.names(), ["big.bin"], "nothing else is left");
    assert!(server.requests() > 2, "several connections were used");
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_without_ranges() {
    let file = bytes(700_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    let download = app.download(server.link("n.bin?no_ranges=true")).await;
    assert_eq!(download.resume_support, Some(false));
    assert_eq!(app.read("n.bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_unknown_size() {
    let file = bytes(300_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    app.download(server.link("u.bin?no_ranges=true&no_length=true")).await;
    assert_eq!(app.read("u.bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn broken_connections_are_made_again() {
    let file = bytes(2 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    app.download(server.link("f.bin?flaky=3")).await;
    assert_eq!(app.read("f.bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_may_refuse_some_connections() {
    let file = bytes(3 * 1024 * 1024 + 7);
    for status in [403, 429, 503] {
        let (app, server) = (App::new(), Server::start(&file).await);
        app.set(|settings| settings.max_retries = 0);
        app.download(server.link(&format!("l.bin?max=2&slow=true&refuse_with={status}"))).await;
        assert!(server.refused() > 0, "some were refused with {status}");
        assert_eq!(app.read("l.bin"), file);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_refuses_every_connection() {
    let (app, server) = (App::new(), Server::start(&bytes(1024 * 1024)).await);
    let failure = app.failed(app.begin(server.link("f.bin?max=0&refuse_with=403"))).await;
    assert!(failure.message.contains("403"));
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_limits_are_kept() {
    let (app, server) = (App::new(), Server::start(&bytes(600_000)).await);
    let start = Instant::now();
    let request = NewDownload { speed_limit: 300_000, ..app.request(server.link("s.bin")) };
    app.finished(app.add(request).unwrap()).await;
    let seconds = start.elapsed().as_secs_f64();
    assert!(seconds > 1.3, "600 KB at 300 KB/s take about 2 seconds, not {seconds}");
}

#[tokio::test(flavor = "multi_thread")]
async fn many_links_at_once() {
    let (app, server) = (App::new(), Server::start(&bytes(20_000)).await);
    let mut events = app.subscribe();
    let mut requests: Vec<_> = (0..40).map(|i| app.request(server.link(&format!("n{i}.bin")))).collect();
    requests.insert(3, app.request("ftp://example.com/x"));
    let added = app.add_all(requests);
    assert_eq!(added.iter().filter(|id| id.is_ok()).count(), 40);
    assert!(added[3].is_err(), "a bad link does not stop the others");
    for id in added.into_iter().flatten() {
        app.finished(id).await;
    }
    assert_eq!(all_done(&mut events).await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_everything_is_announced_once() {
    let (app, server) = (App::new(), Server::start(&bytes(3_000_000)).await);
    let mut events = app.subscribe();
    let (fast, slow) = (app.begin(server.link("a.bin")), app.begin(server.link("b.bin?slow=true")));
    app.finished(fast).await;
    app.finished(slow).await;
    assert_eq!(all_done(&mut events).await, 1);
    assert!(app.is_idle());

    // Pausing the last one is not the end.
    let id = app.begin_slowly(server.link("c.bin"));
    app.receiving(id).await;
    app.paused(id).await;
    assert_eq!(all_done(&mut events).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_deletes_what_is_unfinished() {
    let (app, server) = (App::new(), Server::start(&bytes(3 * 1024 * 1024)).await);
    let id = app.begin_slowly(server.link("del.bin"));
    app.receiving(id).await;
    assert_eq!(app.names(), ["del.bin.abdm-part"]);
    app.remove(id, true).await.unwrap();
    assert!(app.get(id).is_none());
    assert!(app.names().is_empty());
}

/// It is started, paused, started over and removed at the same time. Whatever comes first, nothing
/// is left of it.
#[tokio::test(flavor = "multi_thread")]
async fn removing_wins() {
    let (app, server) = (App::new(), Server::start(&bytes(1024 * 1024)).await);
    for round in 0..40 {
        let id = app.begin_slowly(server.link(&format!("{round}.bin")));
        tokio::time::sleep(Duration::from_millis(round % 8 * 5)).await;
        app.pause(id).unwrap();
        let start = async {
            for _ in 0..20 {
                let _ = app.start(id);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let (_, removed, ()) = tokio::join!(app.restart(id), app.remove(id, true), start);
        removed.unwrap();
    }
    assert!(app.list().is_empty() && app.is_idle());
    assert!(app.names().is_empty(), "{:?}", app.names());
    assert_eq!(std::fs::read_dir(app.data("parts")).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_files_are_deleted_only_on_request() {
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    let (keep, delete) = (app.download(server.link("keep.bin")).await, app.download(server.link("delete.bin")).await);
    app.remove(keep.id, false).await.unwrap();
    app.remove(delete.id, true).await.unwrap();
    assert_eq!(app.names(), ["keep.bin"]);
    assert!(app.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn earlier_downloads_of_a_link_are_found() {
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    let link = server.link("file.bin");
    assert!(app.find_duplicates(&link).is_empty());
    let download = app.download(&link).await;
    let same = app.find_duplicates(&format!("{link}#section"));
    assert_eq!(same.iter().map(|same| (same.id, same.file_exists)).collect::<Vec<_>>(), [(download.id, true)]);
    assert!(app.find_duplicates(&server.link("other.bin")).is_empty());
    std::fs::remove_file(app.path("file.bin")).unwrap();
    assert!(!app.find_duplicates(&link)[0].file_exists);
}

#[tokio::test(flavor = "multi_thread")]
async fn proxies() {
    let (app, server) = (App::new(), Server::start(&bytes(20_000)).await);
    let mut settings = app.settings();
    settings.proxy = ProxySettings { mode: ProxyMode::Manual, url: "ftp://nope".into(), ..ProxySettings::default() };
    assert!(app.update_settings(settings).is_err());
    app.set(|settings| settings.proxy = ProxySettings { mode: ProxyMode::None, ..ProxySettings::default() });
    app.download(server.link("p.bin")).await;
    // Everything really goes through the proxy: with one that does not exist, nothing arrives.
    app.set(|settings| {
        settings.proxy = ProxySettings { mode: ProxyMode::Manual, url: "http://127.0.0.1:9".into(), ..ProxySettings::default() };
        settings.max_retries = 0;
    });
    app.failed(app.begin(server.link("q.bin"))).await;
}

/// The windows call the manager from a thread that Tokio knows nothing about.
#[tokio::test(flavor = "multi_thread")]
async fn every_thread_can_use_the_manager() {
    let file = bytes(100_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    let (manager, request) = (Arc::clone(&app), NewDownload { start: false, ..app.request(server.link("t.bin")) });
    let thread = std::thread::spawn(move || {
        let id = manager.add(request).unwrap();
        manager.start(id).unwrap();
        id
    });
    app.finished(thread.join().unwrap()).await;
    assert_eq!(app.read("t.bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_stays_paused_until_it_is_started() {
    let (app, server) = (App::new(), Server::start(&bytes(1024 * 1024)).await);
    let id = app.begin_slowly(server.link("p.bin"));
    app.receiving(id).await;
    let paused = app.paused(id).await;
    assert_eq!((paused.speed, paused.active_connections, paused.queued), (0, 0, false));
    let requests = server.requests();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(server.requests(), requests);
    app.start(id).unwrap();
    app.finished(id).await;
}

/// Browsers get the file from such a server, because they do not ask for a part of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_refuses_to_send_parts() {
    let file = bytes(100_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    for status in [400, 403, 416, 501] {
        let done = app.download(server.link(&format!("{status}.bin?no_parts={status}"))).await;
        assert_eq!(done.resume_support, Some(false), "{status}");
        assert!(app.read(&format!("{status}.bin")) == file, "{status}");
    }
}
