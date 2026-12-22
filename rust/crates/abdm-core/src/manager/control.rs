//! Starting, pausing, restarting and removing downloads.

use super::state::{Running, State};
use super::{DownloadManager, ManagerEvent};
use crate::model::{DownloadId, DownloadItem, DownloadStatus, MAX_CONNECTIONS, QueueId};
use crate::sync::lock;
use crate::{Error, Result, extract, files, sys};
use std::sync::{Arc, MutexGuard};
use std::time::Duration;

/// How long a download may take to stop (it saves its progress first).
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

impl DownloadManager {
    /// Start a download, or go on with it.
    pub fn start(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        let mut state = self.state();
        state.held.remove(&id);
        if state.running.contains_key(&id) {
            return Ok(());
        }
        state.by_queue.remove(&id);
        self.launch(state, id)
    }

    /// Start a download because it is its turn in a queue.
    pub(super) fn start_from_queue(self: &Arc<Self>, id: DownloadId, queue: QueueId) -> Result<()> {
        let mut state = self.state();
        // Checked again, now that the state cannot change: the user may have paused the
        // download or stopped the queue since it was picked.
        if !state.can_wait(id) || !state.is_active(queue) {
            return Ok(());
        }
        state.by_queue.insert(id);
        self.launch(state, id)
    }

    fn launch(self: &Arc<Self>, mut state: MutexGuard<'_, State>, id: DownloadId) -> Result<()> {
        let item = state.item_mut(id)?;
        if item.status == DownloadStatus::Completed && item.final_path().exists() {
            return Ok(());
        }
        let now = sys::now_millis();
        item.status = DownloadStatus::Downloading;
        item.error = None;
        item.error_code = None;
        item.complete_time = None;
        item.scan = None;
        item.start_time.get_or_insert(now);
        item.last_try = Some(now);
        let mut running = Running::new(item.speed_limit);
        let manager = Arc::clone(self);
        // It begins once `state` is free again.
        running.task = Some(self.runtime.spawn(async move { manager.run(id).await }));
        state.running.insert(id, running);
        drop(state);
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// Pause a download. A queue will not start it again by itself.
    pub fn pause(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        {
            let mut state = self.state();
            let item = state.item_mut(id)?;
            if item.status == DownloadStatus::Added {
                item.status = DownloadStatus::Paused;
            }
            state.held.insert(id);
            if let Some(running) = state.running.get(&id) {
                // It reports the change once it has stopped.
                running.cancel.cancel();
                return Ok(());
            }
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// Throw away what was downloaded so far and download the file again from the start (it
    /// changed on the server, or what arrived was damaged).
    pub async fn restart(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        self.stop_for_good(id).await?;
        let manager = Arc::clone(self);
        files::blocking(move || Ok(manager.forget_progress(id))).await??;
        self.start(id)
    }

    fn forget_progress(&self, id: DownloadId) -> Result<()> {
        let _saving = lock(&self.saving_parts);
        let before = {
            let mut state = self.state();
            if state.running.contains_key(&id) {
                return Err(Error::InvalidArgument("the download is still busy; try again in a moment".into()));
            }
            state.saved_parts.remove(&id);
            let item = state.item_mut(id)?;
            if item.status == DownloadStatus::Completed {
                return Err(Error::InvalidArgument("the download is finished".into()));
            }
            let before = item.clone();
            item.content_length = None;
            item.server_etag = None;
            item.server_last_modified = None;
            item.hls_progress = None;
            item.received = false;
            if let Some(media) = &mut item.media {
                (media.downloaded, media.total) = (0, None);
            }
            before
        };
        self.storage.delete_parts(id);
        remove_unfinished_files(&before);
        Ok(())
    }

    /// Remove a download. What it left unfinished is deleted, and with `delete_file` the
    /// finished file is, too.
    pub async fn remove(self: &Arc<Self>, id: DownloadId, delete_file: bool) -> Result<()> {
        self.stop_for_good(id).await?;
        let manager = Arc::clone(self);
        let queue = files::blocking(move || Ok(manager.remove_stopped(id, delete_file))).await??;
        self.emit(ManagerEvent::Removed(id));
        self.advance_queue(queue);
        Ok(())
    }

    /// Returns the queue it was in.
    fn remove_stopped(&self, id: DownloadId, delete_file: bool) -> Result<QueueId> {
        let item = {
            let _saving = lock(&self.saving_parts);
            // If it did not stop in time, or was started meanwhile, it is stopped now: it must
            // not go on without being on the list.
            let item = self.state().remove(id)?;
            self.storage.delete_parts(id);
            item
        };
        remove_unfinished_files(&item);
        // The whole file is there, too, when a threat was found in it or it was being checked.
        if delete_file && (item.status == DownloadStatus::Completed || item.received) {
            files::remove_if_exists(&item.final_path());
        }
        self.save_lists()?;
        Ok(item.queue_id)
    }

    /// Stop a download, and keep the queues from starting it again.
    async fn stop_for_good(&self, id: DownloadId) -> Result<()> {
        {
            let mut state = self.state();
            state.item_mut(id)?;
            state.held.insert(id);
        }
        self.stop(id).await;
        Ok(())
    }

    /// Stop a download if it runs, and wait until its progress is saved.
    async fn stop(&self, id: DownloadId) {
        let task = self.state().running.get_mut(&id).and_then(|running| {
            running.cancel.cancel();
            running.task.take()
        });
        if let Some(task) = task {
            let _ = tokio::time::timeout(STOP_TIMEOUT, task).await;
        }
    }

    /// Stop every download and every queue.
    pub fn pause_all(&self) {
        let waiting: Vec<DownloadId> = {
            let mut state = self.state();
            let mut waiting = Vec::new();
            // The queues first, or they would start the next download as soon as one stops.
            for queue in state.queues.values_mut().filter(|queue| queue.active) {
                queue.active = false;
                waiting.extend(&queue.items);
            }
            for running in state.running.values() {
                running.cancel.cancel();
            }
            waiting
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.emit_changed(waiting);
    }

    /// Stop everything, and wait until all progress is saved. For closing the app.
    pub async fn shutdown(&self) {
        self.pause_all();
        let running: Vec<DownloadId> = self.state().running.keys().copied().collect();
        futures_util::future::join_all(running.into_iter().map(|id| self.stop(id))).await;
        self.save_lists_or_log();
    }

    /// Change a download's own speed limit (bytes per second; 0 = no limit). Applies at once.
    pub fn set_speed_limit(self: &Arc<Self>, id: DownloadId, bytes_per_second: u64) -> Result<()> {
        self.change_item(id, |item| item.speed_limit = bytes_per_second)?;
        if let Some(running) = self.state().running.get(&id) {
            running.limiter.set_rate(bytes_per_second);
        }
        Ok(())
    }

    /// Change how many connections a download uses, from its next start on.
    pub fn set_connections(self: &Arc<Self>, id: DownloadId, connections: u32) -> Result<()> {
        self.change_item(id, |item| item.connections = Some(connections.clamp(1, MAX_CONNECTIONS))).map(drop)
    }

    /// Change something about a download, save it and tell everyone. Returns the new state.
    pub(super) fn change_item(self: &Arc<Self>, id: DownloadId, change: impl FnOnce(&mut DownloadItem)) -> Result<DownloadItem> {
        let item = {
            let mut state = self.state();
            let item = state.item_mut(id)?;
            change(item);
            item.clone()
        };
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(item)
    }
}

/// Delete everything an unfinished download left in its folder.
fn remove_unfinished_files(item: &DownloadItem) {
    files::remove_if_exists(&item.temp_path());
    for folder in [item.stream_folder(), item.site_folder(), extract::work_dir(&item.folder, item.id)] {
        let _ = std::fs::remove_dir_all(folder);
    }
}
