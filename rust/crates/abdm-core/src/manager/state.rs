//! What the manager knows: the lists, and what is running.

use crate::model::{DownloadId, DownloadItem, DownloadStatus, MAIN_QUEUE_ID, Part, Queue, QueueId, Settings};
use crate::progress::Progress;
use crate::speed::{SpeedLimiter, SpeedMeter};
use crate::storage::Storage;
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tokio::task::JoinHandle;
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
    /// Downloads that were last started by a queue.
    pub(super) by_queue: HashSet<DownloadId>,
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
    /// The task that does the work.
    pub(super) task: Option<JoinHandle<()>>,
}

impl Running {
    pub(super) fn new(speed_limit: u64) -> Self {
        Self {
            cancel: CancellationToken::new(),
            progress: Arc::default(),
            limiter: Arc::new(SpeedLimiter::new(speed_limit)),
            meter: SpeedMeter::default(),
            task: None,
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
            by_queue: HashSet::new(),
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

    /// Take a download off the list, and stop it if it still runs.
    pub(super) fn remove(&mut self, id: DownloadId) -> Result<DownloadItem> {
        if let Some(running) = self.running.remove(&id) {
            running.cancel.cancel();
        }
        self.saved_parts.remove(&id);
        self.held.remove(&id);
        self.by_queue.remove(&id);
        for queue in self.queues.values_mut() {
            queue.items.retain(|item| *item != id);
        }
        self.items.remove(&id).ok_or(Error::NotFound(id))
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
        !self.held.contains(&id) && !self.running.contains_key(&id) && self.items.get(&id).is_some_and(unfinished)
    }

    pub(super) fn is_active(&self, queue: QueueId) -> bool {
        self.queues.get(&queue).is_some_and(|queue| queue.active)
    }

    /// Nothing runs, and no queue is waiting to start more.
    pub(super) fn is_idle(&self) -> bool {
        self.running.is_empty() && !self.queues.values().any(|queue| queue.active)
    }

    /// The names of the downloads in `folder` (in lower case), except the one of `own`.
    pub(super) fn names_in(&self, folder: &Path, own: Option<DownloadId>) -> HashSet<String> {
        let others = self.items.values().filter(|item| Some(item.id) != own && item.folder == folder);
        others.map(|item| item.name.to_ascii_lowercase()).collect()
    }
}
