//! What the manager knows: the lists, and what is running.

use crate::model::{DownloadId, DownloadItem, DownloadStatus, Interrupted, MAIN_QUEUE_ID, Part, Queue, QueueId, Settings};
use crate::progress::Progress;
use crate::speed::{SpeedLimiter, SpeedMeter};
use crate::storage::Storage;
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Everything that can change while the app runs.
#[derive(Debug)]
pub(super) struct State {
    pub(super) settings: Settings,
    pub(super) items: BTreeMap<DownloadId, DownloadItem>,
    pub(super) queues: BTreeMap<QueueId, Queue>,
    pub(super) running: HashMap<DownloadId, Running>,
    /// How far the downloads are that do not run.
    pub(super) saved_parts: HashMap<DownloadId, Vec<Part>>,
    /// Downloads the user paused: a running queue leaves them alone until the user starts
    /// them, or the queue, again.
    pub(super) held: HashSet<DownloadId>,
    /// Downloads whose files are on their way to another folder: nothing else happens to them.
    pub(super) moving: HashSet<DownloadId>,
    /// Downloads that were last started by a queue.
    pub(super) by_queue: HashSet<DownloadId>,
    /// What was running when the app began to close. From then on, everything is stopped.
    pub(super) before_closing: Option<HashMap<DownloadId, Interrupted>>,
    next_id: DownloadId,
}

/// A download that is running.
#[derive(Debug)]
pub(super) struct Running {
    pub(super) cancel: CancellationToken,
    pub(super) progress: Arc<Progress>,
    /// This download's own speed limit.
    pub(super) limiter: Arc<SpeedLimiter>,
    pub(super) meter: SpeedMeter,
    /// Cancelled when the task that does the work has ended, however it did.
    pub(super) ended: CancellationToken,
}

impl Running {
    pub(super) fn new(speed_limit: u64) -> Self {
        Self {
            cancel: CancellationToken::new(),
            progress: Arc::default(),
            limiter: Arc::new(SpeedLimiter::new(speed_limit)),
            meter: SpeedMeter::default(),
            ended: CancellationToken::new(),
        }
    }
}

impl State {
    /// Everything as it was saved. What was running then is paused now.
    pub(super) fn load(storage: &Storage, settings: Settings) -> Result<Self> {
        let mut items: BTreeMap<_, _> = storage.load_downloads()?.into_iter().map(|item| (item.id, item)).collect();
        let mut queues: BTreeMap<_, _> = storage.load_queues()?.into_iter().map(|queue| (queue.id, queue)).collect();
        queues.entry(MAIN_QUEUE_ID).or_insert_with(|| Queue::new(MAIN_QUEUE_ID, "Main", 2));
        for item in items.values_mut() {
            if item.status == DownloadStatus::Downloading {
                item.status = DownloadStatus::Paused;
                // Until 0.11.0, nothing else told that it was running.
                item.interrupted.get_or_insert(Interrupted::Running);
            }
            if !queues.contains_key(&item.queue_id) {
                item.queue_id = MAIN_QUEUE_ID;
            }
        }
        for queue in queues.values_mut() {
            queue.active = false;
            // Every download is in its queue, once.
            let mut listed = HashSet::new();
            queue.items.retain(|id| items.get(id).is_some_and(|item| item.queue_id == queue.id) && listed.insert(*id));
            queue.items.extend(items.values().filter(|i| i.queue_id == queue.id && !listed.contains(&i.id)).map(|i| i.id));
        }
        let saved_parts = items
            .values()
            .filter(|item| item.status != DownloadStatus::Completed)
            .filter_map(|item| Some((item.id, storage.load_parts(item.id).ok()??)))
            .collect();
        Ok(Self {
            settings,
            next_id: items.keys().next_back().map_or(1, |last| last + 1),
            items,
            queues,
            running: HashMap::new(),
            saved_parts,
            held: HashSet::new(),
            moving: HashSet::new(),
            by_queue: HashSet::new(),
            before_closing: None,
        })
    }

    pub(super) fn item_mut(&mut self, id: DownloadId) -> Result<&mut DownloadItem> {
        self.items.get_mut(&id).ok_or(Error::NotFound(id))
    }

    pub(super) fn queue_mut(&mut self, id: QueueId) -> Result<&mut Queue> {
        self.queues.get_mut(&id).ok_or(Error::QueueNotFound(id))
    }

    /// Put a new download on the list and in its queue, and give it its id.
    pub(super) fn insert(&mut self, mut item: DownloadItem) -> Result<DownloadId> {
        let id = self.next_id;
        self.queue_mut(item.queue_id)?.items.push(id);
        self.next_id += 1;
        item.id = id;
        self.items.insert(id, item);
        Ok(id)
    }

    /// Take a download off the list, and stop it if it still runs. Returns that run, too.
    pub(super) fn remove(&mut self, id: DownloadId) -> Result<(DownloadItem, Option<Running>)> {
        let running = self.running.remove(&id);
        if let Some(running) = &running {
            running.cancel.cancel();
        }
        self.saved_parts.remove(&id);
        self.held.remove(&id);
        self.by_queue.remove(&id);
        for queue in self.queues.values_mut() {
            queue.items.retain(|item| *item != id);
        }
        Ok((self.items.remove(&id).ok_or(Error::NotFound(id))?, running))
    }

    /// Move a download to the end of another queue.
    pub(super) fn move_to_queue(&mut self, id: DownloadId, queue: QueueId) -> Result<()> {
        if !self.queues.contains_key(&queue) {
            return Err(Error::QueueNotFound(queue));
        }
        self.item_mut(id)?.queue_id = queue;
        for other in self.queues.values_mut() {
            other.items.retain(|item| *item != id);
        }
        self.queue_mut(queue)?.items.push(id);
        Ok(())
    }

    /// Would a queue start this download when it is its turn?
    pub(super) fn can_wait(&self, id: DownloadId) -> bool {
        let unfinished = |item: &DownloadItem| matches!(item.status, DownloadStatus::Added | DownloadStatus::Paused);
        let is_free = !self.held.contains(&id) && !self.moving.contains(&id) && !self.running.contains_key(&id);
        is_free && self.items.get(&id).is_some_and(unfinished)
    }

    /// The downloads that run, and those that wait in a running queue.
    pub(super) fn under_way(&self) -> HashMap<DownloadId, Interrupted> {
        let waiting = self.queues.values().filter(|queue| queue.active).flat_map(|queue| &queue.items).filter(|id| self.can_wait(**id));
        // One that was paused a moment ago may still be about to stop.
        let running = self.running.iter().filter(|(_, running)| !running.cancel.is_cancelled()).map(|(id, _)| {
            let in_queue = self.by_queue.contains(id) && self.items.get(id).is_some_and(|item| self.is_active(item.queue_id));
            (*id, if in_queue { Interrupted::InQueue } else { Interrupted::Running })
        });
        waiting.map(|id| (*id, Interrupted::InQueue)).chain(running).collect()
    }

    /// Whether a running queue may start one more download now.
    pub(super) fn has_room(&self, queue: QueueId) -> bool {
        self.queues.get(&queue).is_some_and(|queue| {
            let running = queue.items.iter().filter(|item| self.running.contains_key(item)).count();
            queue.active && running < queue.max_concurrent as usize
        })
    }

    pub(super) fn is_active(&self, queue: QueueId) -> bool {
        self.queues.get(&queue).is_some_and(|queue| queue.active)
    }

    /// Nothing runs or is moved, and no queue is waiting to start more.
    pub(super) fn is_idle(&self) -> bool {
        self.running.is_empty() && self.moving.is_empty() && !self.queues.values().any(|queue| queue.active)
    }

    /// The names of the files of all downloads in `folder` (in lower case), except those of `own`.
    pub(super) fn names_in(&self, folder: &Path, own: Option<DownloadId>) -> HashSet<String> {
        let others = self.items.values().filter(|item| Some(item.id) != own && is_same_folder(&item.folder, folder));
        others.flat_map(|item| std::iter::once(&item.name).chain(&item.sound)).map(|name| name.to_lowercase()).collect()
    }
}

/// Whether two paths lead to the same folder. Windows does not care about upper and lower case.
pub(super) fn is_same_folder(a: &Path, b: &Path) -> bool {
    let spelled = |path: &Path| path.components().collect::<PathBuf>().to_string_lossy().to_lowercase();
    a == b || (a.as_os_str().len() == b.as_os_str().len() && spelled(a) == spelled(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_can_be_spelled_in_several_ways() {
        let same = |a: &str, b: &str| is_same_folder(Path::new(a), Path::new(b));
        assert!(same(r"C:\Users\Films", r"C:\users\films") && same(r"C:\Übung", r"c:\übung"));
        assert!(!same(r"C:\Films", r"C:\Filme") && !same(r"C:\Films", r"C:\Films\New"));
        if cfg!(windows) {
            assert!(same(r"C:\Films", "C:/films") && same(r"C:\Films\", r"C:\Films"));
        }
    }
}
