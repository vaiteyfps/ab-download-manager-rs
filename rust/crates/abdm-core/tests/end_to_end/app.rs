//! A download manager with folders of its own, and ways to wait for it.

use abdm_core::{DownloadId, DownloadManager, DownloadSnapshot, DownloadStatus, Failure, ManagerEvent, NewDownload, Settings};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;
use tokio::time::{Instant, sleep};

/// Long enough for a busy PC.
const TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct App {
    manager: Arc<DownloadManager>,
    dir: TempDir,
}

impl Deref for App {
    type Target = Arc<DownloadManager>;

    fn deref(&self) -> &Self::Target {
        &self.manager
    }
}

impl App {
    /// Its data and its downloads are in a temporary folder.
    pub(crate) fn new() -> Self {
        Self::with_settings(&serde_json::json!({}))
    }

    /// Like [`Self::new`], with saved settings of another version, for example.
    pub(crate) fn with_settings(saved: &serde_json::Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Before the first start, so that nothing can ever get into the real Downloads folder.
        let mut settings = serde_json::json!({ "default_folder": dir.path().join("downloads"), "min_part_size": 64 * 1024 });
        settings.as_object_mut().unwrap().extend(saved.as_object().unwrap().clone());
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data").join("settings.json"), settings.to_string()).unwrap();
        Self { manager: open(dir.path()), dir }
    }

    /// Close the app and open it again.
    pub(crate) async fn reopen(self) -> Self {
        self.manager.shutdown().await;
        let Self { manager, dir } = self;
        drop(manager);
        Self { manager: open(dir.path()), dir }
    }

    /// Close the app, change the first download on the saved list, and open it again: as if a crash
    /// had come at another moment. (Closed in the right way, it saves less often.)
    pub(crate) async fn reopen_with(self, change: serde_json::Value) -> Self {
        self.manager.shutdown().await;
        let Self { manager, dir } = self;
        drop(manager);
        let path = dir.path().join("data").join("downloads.json");
        let mut list: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        list[0].as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        std::fs::write(path, list.to_string()).unwrap();
        Self { manager: open(dir.path()), dir }
    }

    /// A file in the downloads folder.
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("downloads").join(name)
    }

    pub(crate) fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap()
    }

    /// Write a file into the downloads folder.
    pub(crate) fn write(&self, name: &str, content: &[u8]) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// The names of everything in the downloads folder.
    pub(crate) fn names(&self) -> Vec<String> {
        names_in(&self.path(""))
    }

    /// A file in the folder with the app's data.
    pub(crate) fn data(&self, name: &str) -> PathBuf {
        self.dir.path().join("data").join(name)
    }

    pub(crate) fn set(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings();
        change(&mut settings);
        self.update_settings(settings).unwrap();
    }

    /// A download into the downloads folder that starts at once.
    pub(crate) fn request(&self, link: impl Into<String>) -> NewDownload {
        NewDownload { link: link.into(), folder: Some(self.path("")), start: true, connections: Some(6), ..NewDownload::default() }
    }

    /// Add a download that starts at once.
    pub(crate) fn begin(&self, link: impl Into<String>) -> DownloadId {
        self.add(self.request(link)).unwrap()
    }

    /// Add a download that starts at once and takes a second or more for each megabyte.
    pub(crate) fn begin_slowly(&self, link: impl Into<String>) -> DownloadId {
        self.add(NewDownload { speed_limit: 1024 * 1024, ..self.request(link) }).unwrap()
    }

    /// Download a link and wait until it is finished.
    pub(crate) async fn download(&self, link: impl Into<String>) -> DownloadSnapshot {
        self.finished(self.begin(link)).await
    }

    pub(crate) fn status(&self, id: DownloadId) -> DownloadStatus {
        self.get(id).unwrap().status
    }

    /// Wait until a download is finished.
    pub(crate) async fn finished(&self, id: DownloadId) -> DownloadSnapshot {
        self.wait_for(id, DownloadStatus::Completed).await
    }

    /// Wait until a download has failed.
    pub(crate) async fn failed(&self, id: DownloadId) -> Failure {
        self.wait_for(id, DownloadStatus::Error).await.failure.unwrap()
    }

    /// Pause a download and wait until it has stopped.
    pub(crate) async fn paused(&self, id: DownloadId) -> DownloadSnapshot {
        self.pause(id).unwrap();
        self.wait_for(id, DownloadStatus::Paused).await
    }

    async fn wait_for(&self, id: DownloadId, status: DownloadStatus) -> DownloadSnapshot {
        let mut last = self.get(id).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while last.status != status {
            let ended = matches!(last.status, DownloadStatus::Completed | DownloadStatus::Error);
            assert!(!ended, "{:?} instead of {status:?}: {:?}", last.status, last.failure);
            assert!(Instant::now() < deadline, "still {:?} instead of {status:?}", last.status);
            sleep(Duration::from_millis(10)).await;
            last = self.get(id).unwrap();
        }
        last
    }

    /// Wait until something has arrived.
    pub(crate) async fn receiving(&self, id: DownloadId) {
        wait_until("something arrives", || self.get(id).unwrap().downloaded > 0).await;
    }

    /// The saved entry of a finished download, once it is saved as finished.
    pub(crate) async fn saved_as_finished(&self, id: DownloadId) -> serde_json::Value {
        let mut found = None;
        wait_until("the finished state is saved", || {
            let list: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(self.data("downloads.json")).unwrap()).unwrap();
            found = list.into_iter().find(|item| item["id"] == id && item["status"] == "Completed");
            found.is_some()
        })
        .await;
        found.unwrap()
    }
}

fn open(dir: &Path) -> Arc<DownloadManager> {
    let manager = DownloadManager::open(dir.join("data")).unwrap();
    // Tests must not depend on the antivirus of the PC they run on.
    manager.set_virus_scanner(None);
    manager
}

pub(crate) fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

pub(crate) async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "waited too long until {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

/// How often "everything is finished" was announced.
pub(crate) async fn all_done(events: &mut Receiver<ManagerEvent>) -> usize {
    sleep(Duration::from_millis(200)).await;
    let mut count = 0;
    while let Ok(event) = events.try_recv() {
        count += usize::from(event == ManagerEvent::AllDone);
    }
    count
}
