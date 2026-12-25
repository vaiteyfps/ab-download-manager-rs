//! One run of a download, from its start until it finishes, fails or is paused.

mod file;
mod finish;
#[cfg(feature = "media")]
mod site;
mod stream;

use super::{DownloadManager, ManagerEvent};
use crate::http::RequestSpec;
use crate::model::{Activity, DownloadId, DownloadItem, DownloadKind, DownloadStatus, MAX_CONNECTIONS, Part, QueueId, Settings};
use crate::progress::Progress;
use crate::speed::SpeedLimits;
use crate::sync::lock;
use crate::{Error, Result, files, http, sys};
use futures_util::FutureExt;
use reqwest::Client;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

struct Run {
    manager: Arc<DownloadManager>,
    id: DownloadId,
    /// The download, kept in step with the one on the list by [`Run::change`].
    item: DownloadItem,
    /// The settings when it started.
    settings: Settings,
    client: Client,
    cancel: CancellationToken,
    progress: Arc<Progress>,
    limits: SpeedLimits,
}

impl DownloadManager {
    /// Do the work of a download that was just started.
    pub(super) async fn run(self: Arc<Self>, id: DownloadId) {
        let result = match Run::new(&self, id) {
            Some(mut run) => {
                // A bug in the work for one download must not leave it running for ever. Nothing of
                // the run is used after that.
                let work = AssertUnwindSafe(Box::pin(run.download())).catch_unwind();
                work.await.unwrap_or_else(|_| Err(Error::Storage("the download ended because of a bug in the app".into())))
            }
            None => return,
        };
        let manager = Arc::clone(&self);
        let ended = files::blocking(move || {
            manager.end_run(id, result);
            Ok(())
        });
        if let Err(e) = ended.await {
            tracing::error!("download {id} could not be ended properly: {e}");
        }
    }

    /// Record how a run ended, and let its queue go on.
    fn end_run(self: &Arc<Self>, id: DownloadId, result: Result<()>) {
        let paused = matches!(result, Err(Error::Cancelled));
        let succeeded = result.is_ok();
        // Not the end of everything, as long as its queue may start the next one.
        self.starting.fetch_add(1, Ordering::SeqCst);
        let queue = self.record_end(id, result);
        // Otherwise it was removed meanwhile.
        if let Some(queue) = queue {
            if succeeded {
                self.finished_since_idle.store(true, Ordering::SeqCst);
            }
            self.save_soon();
            self.emit(ManagerEvent::Changed(id));
            self.advance_queue(queue);
        }
        self.starting.fetch_sub(1, Ordering::SeqCst);
        if queue.is_some() {
            self.announce_idle(!paused);
        }
    }

    /// Returns the queue of the download, or `None` if it is not on the list any more.
    fn record_end(&self, id: DownloadId, result: Result<()>) -> Option<QueueId> {
        // The progress is on the disk before the download can be started again, and the regular
        // save cannot put an older state over it.
        let parts = if result.is_ok() { Vec::new() } else { self.certain_progress(id) };
        let _saving = lock(&self.saving_parts);
        if !self.state().items.contains_key(&id) {
            return None;
        }
        if result.is_ok() {
            self.storage.delete_parts(id);
        } else if !parts.is_empty()
            && let Err(e) = self.storage.save_parts(id, &parts)
        {
            tracing::error!("could not save the progress of download {id}: {e}");
        }
        let mut state = self.state();
        state.running.remove(&id);
        if result.is_ok() {
            state.saved_parts.remove(&id);
        } else if !parts.is_empty() {
            state.saved_parts.insert(id, parts);
        }
        let item = state.items.get_mut(&id)?;
        match result {
            Ok(()) => {
                item.status = DownloadStatus::Completed;
                item.complete_time = Some(sys::now_millis());
                item.error = None;
                item.error_code = None;
                item.received = false;
                item.arrived_as = None;
            }
            Err(Error::Cancelled) => item.status = DownloadStatus::Paused,
            Err(e) => {
                tracing::warn!("download {id} failed: {e}");
                item.status = DownloadStatus::Error;
                item.error = Some(e.to_string());
                item.error_code = Some(e.kind());
            }
        }
        Some(item.queue_id)
    }

    /// How far a download is that has just stopped, as far as it is certain that the bytes are on the
    /// disk. If they cannot be flushed (its drive is gone, for example), only the progress that was
    /// saved before counts.
    fn certain_progress(&self, id: DownloadId) -> Vec<Part> {
        let (temp, parts) = {
            let state = self.state();
            let item = state.items.get(&id).filter(|item| item.kind == DownloadKind::Http && !item.received);
            let (Some(item), Some(running)) = (item, state.running.get(&id)) else { return Vec::new() };
            (item.temp_path(), running.progress.parts.list())
        };
        if parts.is_empty() {
            return parts;
        }
        match files::sync(&temp) {
            Ok(()) => parts,
            Err(e) => {
                tracing::warn!("download {id}: the last seconds are lost, {} cannot be flushed: {e}", temp.display());
                self.storage.load_parts(id).ok().flatten().unwrap_or_default()
            }
        }
    }
}

impl Run {
    /// `None` if the download was removed or stopped already.
    fn new(manager: &Arc<DownloadManager>, id: DownloadId) -> Option<Self> {
        let client = manager.client();
        let state = manager.state();
        let running = state.running.get(&id)?;
        Some(Self {
            manager: Arc::clone(manager),
            id,
            item: state.items.get(&id)?.clone(),
            settings: state.settings.clone(),
            client,
            cancel: running.cancel.clone(),
            progress: Arc::clone(&running.progress),
            limits: SpeedLimits { global: Arc::clone(&manager.global_limiter), own: Arc::clone(&running.limiter) },
        })
    }

    async fn download(&mut self) -> Result<()> {
        if self.finish_received().await? {
            return Ok(());
        }
        if self.item.extracted.is_some() {
            // That was the archive before this one.
            self.change(|item| item.extracted = None)?;
        }
        match self.item.kind {
            DownloadKind::Http => self.download_file().await,
            DownloadKind::Hls => self.download_stream().await,
            #[cfg(feature = "media")]
            DownloadKind::Media => self.download_from_site().await,
            #[cfg(not(feature = "media"))]
            DownloadKind::Media => Err(Error::Media("this build has no video-site support".into())),
        }
    }

    /// The request for this download.
    fn request(&self) -> Result<RequestSpec> {
        let item = &self.item;
        let agent = item.user_agent.as_deref().or(self.settings.default_user_agent.as_deref());
        Ok(RequestSpec::new(&item.link, &item.headers)?
            .sign_in(item.username.as_deref(), item.password.as_deref())
            .user_agent(agent)?
            .referer(item.download_page.as_deref()))
    }

    fn connections(&self) -> u32 {
        self.item.connections.unwrap_or(self.settings.default_connections).clamp(1, MAX_CONNECTIONS)
    }

    /// Change something about the download, here and on the list.
    fn change(&mut self, change: impl FnOnce(&mut DownloadItem)) -> Result<()> {
        self.item = self.manager.change_item(self.id, change)?;
        Ok(())
    }

    fn set_activity(&self, activity: Activity) {
        self.progress.set_activity(activity);
        self.manager.emit(ManagerEvent::Changed(self.id));
    }
}

/// The download is done: passwords and session cookies are not needed any more, so they do not
/// stay on the disk.
fn forget_secrets(item: &mut DownloadItem) {
    item.password = None;
    item.headers.retain(|name, _| !http::is_secret_header(name));
}
