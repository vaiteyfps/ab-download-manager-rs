//! Queues and schedules.

use crate::app::{App, all_done, wait_until};
use crate::server::{Server, bytes};
use abdm_core::{DownloadId, DownloadStatus, MAIN_QUEUE_ID, NewDownload, QueueId, Schedule, SpeedLimitNow, SpeedRule, Weekdays};
use std::time::Duration;
use tokio::time::sleep;

const FILE_SIZE: usize = 2 * 1024 * 1024;

fn is_active(app: &App, queue: QueueId) -> bool {
    app.queues().iter().find(|q| q.id == queue).unwrap().active
}

/// Add downloads that take 20 seconds each to a queue.
fn fill(app: &App, server: &Server, queue: QueueId, count: usize) -> Vec<DownloadId> {
    let request =
        |i| NewDownload { start: false, queue_id: Some(queue), speed_limit: 100 * 1024, ..app.request(server.link(&format!("q{i}.bin"))) };
    (0..count).map(|i| app.add(request(i)).unwrap()).collect()
}

/// The main queue with long downloads, one at a time, the first of which is under way.
async fn busy_queue(server: &Server, count: usize) -> (App, Vec<DownloadId>) {
    let app = App::new();
    app.update_queue(MAIN_QUEUE_ID, "Main", 1).unwrap();
    let ids = fill(&app, server, MAIN_QUEUE_ID, count);
    app.start_queue(MAIN_QUEUE_ID).unwrap();
    app.receiving(ids[0]).await;
    (app, ids)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_so_many_run_at_the_same_time() {
    let file = bytes(400_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    let queue = app.create_queue("Night", 1).unwrap();
    let request = |i| NewDownload { start: false, queue_id: Some(queue), ..app.request(server.link(&format!("q{i}.bin?slow=true"))) };
    let ids: Vec<_> = (0..3).map(|i| app.add(request(i)).unwrap()).collect();
    app.start_queue(queue).unwrap();
    let mut most = 0;
    wait_until("all are finished", || {
        let count = |status| ids.iter().filter(|id| app.status(**id) == status).count();
        most = most.max(count(DownloadStatus::Downloading));
        count(DownloadStatus::Completed) == ids.len()
    })
    .await;
    assert_eq!(most, 1);
    assert!((0..3).all(|i| app.read(&format!("q{i}.bin")) == file));
    wait_until("the queue stops by itself", || !is_active(&app, queue)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_one_lets_the_next_begin() {
    let server = Server::start(&bytes(FILE_SIZE)).await;
    let (app, ids) = busy_queue(&server, 3).await;
    assert!(app.get(ids[0]).unwrap().by_queue && app.get(ids[1]).unwrap().queued);
    app.pause(ids[0]).unwrap();
    wait_until("the next one begins", || app.status(ids[1]) == DownloadStatus::Downloading).await;
    assert_eq!(app.status(ids[0]), DownloadStatus::Paused, "it stays paused");
    assert!(is_active(&app, MAIN_QUEUE_ID));
    // One that still waits can be taken out, too. With nothing left to do, the queue stops.
    app.pause(ids[2]).unwrap();
    app.pause(ids[1]).unwrap();
    wait_until("the queue stops", || !is_active(&app, MAIN_QUEUE_ID)).await;
    sleep(Duration::from_millis(300)).await;
    assert!(ids.iter().all(|id| app.status(*id) == DownloadStatus::Paused));
    // Starting the queue again takes all of them back in.
    app.start_queue(MAIN_QUEUE_ID).unwrap();
    wait_until("the first one goes on", || app.status(ids[0]) == DownloadStatus::Downloading).await;
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_removed_does_not_go_on() {
    let server = Server::start(&bytes(FILE_SIZE)).await;
    let (app, ids) = busy_queue(&server, 1).await;
    app.remove(ids[0], true).await.unwrap();
    assert!(app.get(ids[0]).is_none() && app.is_idle());
    sleep(Duration::from_millis(300)).await;
    let requests = server.requests();
    sleep(Duration::from_millis(700)).await;
    assert_eq!(server.requests(), requests);
    assert!(app.names().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_everything_stops_the_queue() {
    let server = Server::start(&bytes(FILE_SIZE)).await;
    let (app, ids) = busy_queue(&server, 2).await;
    app.pause_all();
    wait_until("everything has stopped", || app.is_idle()).await;
    sleep(Duration::from_millis(300)).await;
    assert!(app.is_idle());
    assert!(ids.iter().all(|id| app.status(*id) != DownloadStatus::Downloading));
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_app_stops_the_queue() {
    let server = Server::start(&bytes(FILE_SIZE)).await;
    let (app, _) = busy_queue(&server, 2).await;
    app.shutdown().await;
    assert!(app.is_idle());
    sleep(Duration::from_millis(300)).await;
    assert!(app.is_idle(), "nothing starts again while the app closes");
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_queue_keeps_its_downloads() {
    let (app, server) = (App::new(), Server::start(&bytes(100)).await);
    let queue = app.create_queue("Night", 1).unwrap();
    let ids = fill(&app, &server, queue, 2);
    app.delete_queue(queue).unwrap();
    assert!(app.delete_queue(queue).is_err() && app.delete_queue(MAIN_QUEUE_ID).is_err());
    assert_eq!(app.queues().iter().map(|q| (q.id, q.items.clone())).collect::<Vec<_>>(), [(MAIN_QUEUE_ID, ids.clone())]);
    assert!(ids.iter().all(|id| app.get(*id).unwrap().queue_id == MAIN_QUEUE_ID));
    assert!(app.move_to_queue(ids[0], queue).is_err(), "it does not exist any more");
    assert!(app.create_queue("  ", 1).is_err(), "a queue needs a name");
}

/// A download is added to a running queue, another one is moved to it, and more may run at once.
/// "Download" in the window with several links.
#[tokio::test(flavor = "multi_thread")]
async fn several_links_take_turns() {
    let (app, server) = (App::new(), Server::start(&bytes(300_000)).await);
    let night = app.create_queue("Night", 2).unwrap();
    let old = fill(&app, &server, night, 1)[0];
    let mut events = app.subscribe();
    let link = |i| NewDownload { queue_id: Some(night), ..app.request(server.link(&format!("new{i}.bin?slow=true"))) };
    let ids: Vec<_> = app.add_all((0..6).map(link).collect()).into_iter().map(Result::unwrap).collect();
    assert!(is_active(&app, night) && app.get(ids[5]).unwrap().queued && !app.get(old).unwrap().queued);
    let mut most = 0;
    wait_until("all are finished", || {
        let count = |status| ids.iter().filter(|id| app.status(**id) == status).count();
        most = most.max(count(DownloadStatus::Downloading));
        count(DownloadStatus::Completed) == ids.len()
    })
    .await;
    assert_eq!(most, 2);
    wait_until("the queue stops by itself", || !is_active(&app, night)).await;
    assert_eq!(all_done(&mut events).await, 1);
    assert_eq!(app.status(old), DownloadStatus::Added, "nobody has started this one");
    app.start_queue(night).unwrap();
    wait_until("it begins with its queue", || app.status(old) == DownloadStatus::Downloading).await;
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn links_that_take_turns_can_be_stopped() {
    let (app, server) = (App::new(), Server::start(&bytes(FILE_SIZE)).await);
    let night = app.create_queue("Night", 1).unwrap();
    let old = fill(&app, &server, night, 1)[0];
    app.set_queue_schedule(night, Schedule { start_enabled: true, start_minute: 23 * 60, ..Schedule::default() }).unwrap();
    let link = |i| NewDownload { queue_id: Some(night), speed_limit: 100 * 1024, ..app.request(server.link(&format!("new{i}.bin"))) };
    let ids: Vec<_> = app.add_all((0..3).map(link).collect()).into_iter().map(Result::unwrap).collect();
    app.receiving(ids[0]).await;
    app.pause(ids[0]).unwrap();
    wait_until("the next one begins", || app.status(ids[1]) == DownloadStatus::Downloading).await;
    // The old one and what was paused come along when it is the time of the queue, and with new links.
    assert!(!app.get(old).unwrap().queued);
    app.apply_schedule(0, 23 * 60);
    let last = app.add_all(vec![link(3)]).remove(0).unwrap();
    wait_until("all of them wait", || [old, ids[0], ids[2], last].iter().all(|id| app.get(*id).unwrap().queued)).await;
    app.stop_queue(night).unwrap();
    wait_until("everything has stopped", || app.is_idle()).await;
    sleep(Duration::from_millis(700)).await;
    assert!(app.is_idle() && app.list().iter().all(|download| download.status != DownloadStatus::Downloading));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_queue_notices_changes() {
    let server = Server::start(&bytes(FILE_SIZE)).await;
    let (app, ids) = busy_queue(&server, 2).await;
    app.update_queue(MAIN_QUEUE_ID, "Main", 2).unwrap();
    wait_until("the second one begins", || app.status(ids[1]) == DownloadStatus::Downloading).await;
    app.update_queue(MAIN_QUEUE_ID, "Main", 4).unwrap();
    let night = app.create_queue("Night", 1).unwrap();
    let new = [fill(&app, &server, MAIN_QUEUE_ID, 1)[0], fill(&app, &server, night, 1)[0]];
    app.move_to_queue(new[1], MAIN_QUEUE_ID).unwrap();
    wait_until("the new ones begin", || new.iter().all(|id| app.status(*id) == DownloadStatus::Downloading)).await;
    app.shutdown().await;
}

/// The only running download of a queue is moved to another one.
#[tokio::test(flavor = "multi_thread")]
async fn a_queue_ends_without_its_last_download() {
    let (app, server) = (App::new(), Server::start(&bytes(400_000)).await);
    let night = app.create_queue("Night", 1).unwrap();
    let request = NewDownload { start: false, queue_id: Some(night), speed_limit: 400_000, ..app.request(server.link("a.bin")) };
    let id = app.add(request).unwrap();
    let mut events = app.subscribe();
    app.start_queue(night).unwrap();
    app.receiving(id).await;
    app.move_to_queue(id, MAIN_QUEUE_ID).unwrap();
    wait_until("the queue stops", || !is_active(&app, night)).await;
    app.finished(id).await;
    assert_eq!(all_done(&mut events).await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn schedules_start_and_stop_a_queue() {
    const MONDAY: u8 = 0;
    const FRIDAY: u8 = 4;
    let (app, server) = (App::new(), Server::start(&bytes(FILE_SIZE)).await);
    let queue = app.create_queue("Night", 2).unwrap();
    let id = fill(&app, &server, queue, 1)[0];
    let (start, stop) = (23 * 60, 6 * 60 + 30);
    let schedule = Schedule {
        start_enabled: true,
        start_minute: start,
        stop_enabled: true,
        stop_minute: stop,
        days: Weekdays::from_iter([MONDAY, FRIDAY]),
    };
    app.set_queue_schedule(queue, schedule).unwrap();

    app.apply_schedule(MONDAY + 1, start);
    assert!(!is_active(&app, queue), "not on a Tuesday");
    app.apply_schedule(MONDAY, start - 1);
    assert!(!is_active(&app, queue), "not a minute early");
    app.apply_schedule(MONDAY, start);
    assert!(is_active(&app, queue));
    assert_eq!(app.status(id), DownloadStatus::Downloading);
    app.apply_schedule(MONDAY + 1, stop);
    assert!(!is_active(&app, queue), "stops the next morning");
    wait_until("its download has stopped", || app.status(id) == DownloadStatus::Paused).await;
    app.apply_schedule(FRIDAY, start);
    assert!(is_active(&app, queue));
    app.apply_schedule(FRIDAY + 1, stop);
    assert!(!is_active(&app, queue));

    let app = app.reopen().await;
    assert!(app.queues().iter().find(|q| q.id == queue).unwrap().schedule.start_enabled);
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_rules_replace_the_limit() {
    let app = App::new();
    app.set(|settings| settings.global_speed_limit = 5000);
    assert_eq!(app.speed_limit_now(), SpeedLimitNow { limit: 5000, scheduled: false });
    // From midnight to midnight, every day.
    app.set(|s| s.speed_schedule = vec![SpeedRule { days: Weekdays::ALL, start_minute: 0, end_minute: 0, limit: 1234 }]);
    assert_eq!(app.speed_limit_now(), SpeedLimitNow { limit: 1234, scheduled: true });
}
