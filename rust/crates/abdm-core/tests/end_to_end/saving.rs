//! Saving the lists and the settings, and what is shown after that.

use crate::app::{App, wait_until};
use crate::server::{Server, bytes};
use abdm_core::NewDownload;
use std::time::{Duration, Instant};

/// Another program reads a file of the app, like a backup or a virus scanner. As long as it does,
/// Windows does not let anybody replace the file.
#[cfg(windows)]
fn read_by_another_program(path: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn the_app_opens_while_its_files_are_read() {
    let app = App::new();
    let readers: Vec<_> = ["settings.json", "downloads.json", "queues.json"].map(|name| read_by_another_program(&app.data(name))).into();
    let app = app.reopen().await;
    app.set(|settings| settings.default_connections = 3);
    drop(readers);
    let saved = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(app.data("settings.json")).unwrap()).unwrap();
    wait_until("the settings are saved after all", || saved()["default_connections"] == 3).await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn what_could_not_be_saved_is_saved_later() {
    let (app, server) = (App::new(), Server::start(&bytes(400_000)).await);
    let id = app.begin_slowly(server.link("a.zip"));
    app.receiving(id).await;
    let reader = read_by_another_program(&app.data("downloads.json"));
    app.finished(id).await;
    drop(reader);
    app.saved_as_finished(id).await;
    let reader = read_by_another_program(&app.data("downloads.json"));
    app.remove(id, true).await.unwrap();
    assert!(app.get(id).is_none() && app.names().is_empty());
    drop(reader);
    wait_until("the list is saved without it", || std::fs::read(app.data("downloads.json")).unwrap() == b"[]").await;
}

/// The window waits for functions like these.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_waits_for_the_disk() {
    let app = App::new();
    let night = app.create_queue("Night", 1).unwrap();
    let request = |i| NewDownload {
        start: false,
        headers: [("Cookie".to_owned(), format!("session={i}"))].into(),
        ..app.request(format!("https://example.invalid/{i}.bin"))
    };
    let ids: Vec<_> = app.add_all((0..200).map(request).collect()).into_iter().map(Result::unwrap).collect();
    let start = Instant::now();
    for id in &ids {
        app.move_to_queue(*id, night).unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(2), "moving them took {:?}", start.elapsed());
    let app = app.reopen().await;
    let queues = app.queues();
    assert_eq!(queues.iter().find(|queue| queue.id == night).unwrap().items, ids, "closing the app saves everything");
}

/// What was there before must not look as if it had just arrived.
#[tokio::test(flavor = "multi_thread")]
async fn going_on_shows_what_is_there() {
    let (app, server) = (App::new(), Server::start(&bytes(8_000_000)).await);
    let id = app.add(NewDownload { speed_limit: 8_000_000, ..app.request(server.link("a.bin")) }).unwrap();
    wait_until("half of it arrives", || app.get(id).unwrap().downloaded > 4_000_000).await;
    let before = app.paused(id).await.downloaded;
    app.set_speed_limit(id, 200_000).unwrap();
    app.start(id).unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(2500) {
        let now = app.get(id).unwrap();
        assert!(now.downloaded >= before && now.speed < 2_000_000, "{} bytes, {} per second", now.downloaded, now.speed);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    app.shutdown().await;
}
