//! Writing the lists, the settings and the progress to the disk.

use super::DownloadManager;
use crate::model::{DownloadId, DownloadItem, DownloadKind, Part};
use crate::progress::Progress;
use crate::sync::lock;
use crate::{Result, files};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The first change to the lists is saved at once, and what follows within this time together.
const TOGETHER: Duration = Duration::from_secs(1);

/// The progress of a running download, about to be saved.
struct Checkpoint {
    id: DownloadId,
    /// Says which run this belongs to.
    progress: Arc<Progress>,
    file: PathBuf,
    parts: Vec<Part>,
}

impl DownloadManager {
    /// Save the settings now. If that does not work, it is tried again soon.
    pub(super) fn save_settings_or_log(&self) {
        let _saving = lock(&self.saving);
        self.unsaved.settings_requested.store(false, Ordering::SeqCst);
        let settings = self.settings();
        let saved = self.storage.save_settings(&settings);
        self.unsaved.settings.store(saved.is_err(), Ordering::SeqCst);
        if let Err(e) = saved {
            tracing::error!("could not save the settings: {e}");
        }
    }

    /// Save the settings in the background: the window that was just clicked in does not wait for
    /// the disk.
    pub(super) fn save_settings_soon(self: &Arc<Self>) {
        if self.unsaved.settings_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let manager = Arc::clone(self);
        self.runtime.spawn_blocking(move || {
            // Closing the app saves them, too, and after that nothing may change on the disk.
            if manager.unsaved.settings_requested.load(Ordering::SeqCst) {
                manager.save_settings_or_log();
            }
        });
    }

    /// Save the lists now, and wait for the disk. If that does not work, it is tried again soon.
    pub(super) fn save_lists(&self) -> Result<()> {
        let _saving = lock(&self.saving);
        // Before the lists are read: a later change asks for another save.
        self.unsaved.lists_requested.store(false, Ordering::SeqCst);
        let (items, queues) = {
            let state = self.state();
            let under_way = state.before_closing.clone().unwrap_or_else(|| state.under_way());
            let note = |item: &DownloadItem| DownloadItem { interrupted: under_way.get(&item.id).copied(), ..item.clone() };
            (state.items.values().map(note).collect::<Vec<_>>(), state.queues.values().cloned().collect::<Vec<_>>())
        };
        let saved = self.storage.save_downloads(&items).and_then(|()| self.storage.save_queues(&queues));
        self.unsaved.lists.store(saved.is_err(), Ordering::SeqCst);
        *lock(&self.unsaved.last_time) = Some(Instant::now());
        saved
    }

    pub(super) fn save_lists_or_log(&self) {
        if let Err(e) = self.save_lists() {
            tracing::error!("could not save the list of downloads: {e}");
        }
    }

    /// Save the lists in the background: the caller (often the window that was just clicked in)
    /// does not wait for the disk. Changes that come soon after each other are saved together.
    pub(super) fn save_soon(self: &Arc<Self>) {
        if self.unsaved.lists_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let passed = lock(&self.unsaved.last_time).map_or(TOGETHER, |last| last.elapsed());
        let manager = Arc::clone(self);
        self.runtime.spawn(async move {
            tokio::time::sleep(TOGETHER.saturating_sub(passed)).await;
            let saved = files::blocking(move || {
                // Not if they have been saved meanwhile, for example because the app was closed.
                if manager.unsaved.lists_requested.load(Ordering::SeqCst) {
                    manager.save_lists_or_log();
                }
                Ok(())
            });
            if let Err(e) = saved.await {
                tracing::error!("could not save the list of downloads: {e}");
            }
        });
    }

    /// Try again what could not be saved (another program was reading the file, for example).
    pub(super) fn save_what_failed(self: &Arc<Self>) {
        if self.unsaved.lists.swap(false, Ordering::SeqCst) {
            self.save_soon();
        }
        if self.unsaved.settings.swap(false, Ordering::SeqCst) {
            self.save_settings_soon();
        }
    }

    /// Save how far the running downloads are, in the background.
    pub(super) fn save_progress(self: &Arc<Self>) {
        let checkpoints = self.checkpoints();
        if checkpoints.is_empty() || self.saving_all_parts.swap(true, Ordering::SeqCst) {
            return;
        }
        let manager = Arc::clone(self);
        self.runtime.spawn_blocking(move || {
            for checkpoint in checkpoints {
                manager.save_checkpoint(&checkpoint);
            }
            manager.saving_all_parts.store(false, Ordering::SeqCst);
        });
    }

    fn checkpoints(&self) -> Vec<Checkpoint> {
        let state = self.state();
        let checkpoint = |(id, running): (&DownloadId, &super::state::Running)| {
            let item = state.items.get(id).filter(|item| item.kind == DownloadKind::Http && !item.received)?;
            let parts = running.progress.parts.list();
            (!parts.is_empty()).then(|| Checkpoint { id: *id, progress: Arc::clone(&running.progress), file: item.temp_path(), parts })
        };
        state.running.iter().filter_map(checkpoint).collect()
    }

    fn save_checkpoint(&self, checkpoint: &Checkpoint) {
        // The data first, then the record of it: after a power cut or a crash, the saved
        // progress never claims bytes that are not on the disk.
        if let Err(e) = files::sync(&checkpoint.file) {
            tracing::debug!("could not flush {}: {e}", checkpoint.file.display());
            return;
        }
        let _saving = lock(&self.saving_parts);
        // Only while the same run is going on: one that ended has saved newer progress itself.
        let current = self.state().running.get(&checkpoint.id).is_some_and(|r| Arc::ptr_eq(&r.progress, &checkpoint.progress));
        if current && let Err(e) = self.storage.save_parts(checkpoint.id, &checkpoint.parts) {
            tracing::warn!("could not save the progress of download {}: {e}", checkpoint.id);
        }
    }
}
