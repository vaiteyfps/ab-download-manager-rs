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
        // download or stopped the queue since it was picked, or others were started.
        if !state.can_wait(id) || !state.has_room(queue) {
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
        let running = Running::new(item.speed_limit);
        let (manager, ended) = (Arc::clone(self), running.ended.clone().drop_guard());
        // It begins once `state` is free again.
        self.runtime.spawn(async move {
            let _ended = ended;
            manager.run(id).await;
        });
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
        let item = self.item(id).ok_or(Error::NotFound(id))?;
        if item.received {
            // The whole file is there, but not finished: a threat was found in it, for example. It
            // must not stay beside the new one.
            delete_files(&item)?;
        }
        let _saving = lock(&self.saving_parts);
        let before = {
            let mut state = self.state();
            if state.running.contains_key(&id) {
                return Err(Error::InvalidArgument("the download is still busy; try again in a moment".into()));
            }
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
            (item.arrived_as, item.sound, item.extracted) = (None, None, None);
            if let Some(media) = &mut item.media {
                (media.downloaded, media.total) = (0, None);
            }
            state.saved_parts.remove(&id);
            before
        };
        self.storage.delete_parts(id);
        remove_unfinished_files(&before);
        Ok(())
    }

    /// Remove a download. What it left unfinished is deleted (also a file with a threat, which never
    /// counts as finished), and with `delete_file` the finished file is, too. Fails if the file
    /// cannot be deleted: then the download stays on the list.
    pub async fn remove(self: &Arc<Self>, id: DownloadId, delete_file: bool) -> Result<()> {
        self.stop_for_good(id).await?;
        let manager = Arc::clone(self);
        let (item, still_running) = files::blocking(move || Ok(manager.take_off_the_list(id, delete_file))).await??;
        // It did not stop in time, or was started meanwhile. It could make its files anew until it ends.
        if let Some(running) = still_running {
            let _ = tokio::time::timeout(STOP_TIMEOUT, running.ended.cancelled()).await;
        }
        let (manager, queue) = (Arc::clone(self), item.queue_id);
        files::blocking(move || {
            let _saving = lock(&manager.saving_parts);
            manager.storage.delete_parts(id);
            remove_unfinished_files(&item);
            Ok(())
        })
        .await?;
        self.save_soon();
        self.emit(ManagerEvent::Removed(id));
        self.advance_queue(queue);
        Ok(())
    }

    /// Delete the finished file, if that is wanted or it must not stay, and take the download off the
    /// list. If it runs, it is stopped: it must not go on without being on the list.
    fn take_off_the_list(&self, id: DownloadId, delete_file: bool) -> Result<(DownloadItem, Option<Running>)> {
        let item = self.item(id).ok_or(Error::NotFound(id))?;
        if item.received || (delete_file && item.status == DownloadStatus::Completed) {
            delete_files(&item)?;
        }
        // The regular save of the progress looks at the list, too.
        let _saving = lock(&self.saving_parts);
        self.state().remove(id)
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
        let ended = self.state().running.get(&id).map(|running| {
            running.cancel.cancel();
            running.ended.clone()
        });
        if let Some(ended) = ended {
            let _ = tokio::time::timeout(STOP_TIMEOUT, ended.cancelled()).await;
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
        // This is the last word: a save that was asked for before does not come any more after it.
        self.save_lists_or_log();
        self.save_settings_or_log();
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

/// Delete the files of a download that have their final names: the file itself, and the sound of a
/// stream if that has its own. As long as one still has its temporary name, a file with its final
/// name belongs to somebody else.
fn delete_files(item: &DownloadItem) -> Result<()> {
    let is_placed = item.arrived_as.is_none() || !item.temp_path().exists();
    let file = is_placed.then(|| item.final_path());
    let sound = item.sound_path().filter(|_| !item.sound_temp_path().exists());
    for file in file.into_iter().chain(sound) {
        files::delete(&file)?;
    }
    Ok(())
}

/// Delete everything an unfinished download left in its folder.
fn remove_unfinished_files(item: &DownloadItem) {
    files::remove_if_exists(&item.temp_path());
    for folder in [item.stream_folder(), item.site_folder(), extract::work_dir(&item.folder, item.id)] {
        let _ = std::fs::remove_dir_all(folder);
    }
}
