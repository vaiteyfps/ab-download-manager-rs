//! Writing the lists, the settings and the progress to the disk.

use super::DownloadManager;
use crate::model::{DownloadId, DownloadKind, Part};
use crate::progress::Progress;
use crate::sync::lock;
use crate::{Result, files};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The progress of a running download, about to be saved.
struct Checkpoint {
    id: DownloadId,
    /// Says which run this belongs to.
    progress: Arc<Progress>,
    file: PathBuf,
    parts: Vec<Part>,
}

impl DownloadManager {
    pub(super) fn save_settings(&self) -> Result<()> {
        let _saving = lock(&self.saving);
        let settings = self.settings();
        self.storage.save_settings(&settings)
    }

    pub(super) fn save_lists(&self) -> Result<()> {
        let _saving = lock(&self.saving);
        let (items, queues) = {
            let state = self.state();
            (state.items.values().cloned().collect::<Vec<_>>(), state.queues.values().cloned().collect::<Vec<_>>())
        };
        self.storage.save_downloads(&items)?;
        self.storage.save_queues(&queues)
    }

    pub(super) fn save_lists_or_log(&self) {
        if let Err(e) = self.save_lists() {
            tracing::error!("could not save the list of downloads: {e}");
        }
    }

    /// Save the lists right away, but in the background: the caller (often the window that was
    /// just clicked in) does not wait for the disk. Changes made meanwhile are saved together.
    pub(super) fn save_soon(self: &Arc<Self>) {
        if self.save_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let manager = Arc::clone(self);
        self.runtime.spawn_blocking(move || {
            // Before the lists are read: a later change asks for another save.
            manager.save_requested.store(false, Ordering::SeqCst);
            manager.save_lists_or_log();
        });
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
            let item = state.items.get(id).filter(|item| item.kind == DownloadKind::Http)?;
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
