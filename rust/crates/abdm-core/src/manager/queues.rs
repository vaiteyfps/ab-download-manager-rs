//! Queues: changing them, and starting their downloads one after the other.

use super::{DownloadManager, ManagerEvent};
use crate::error::FailureKind;
use crate::model::{DownloadId, DownloadItem, DownloadStatus, MAIN_QUEUE_ID, Queue, QueueId, Schedule};
use crate::{Error, Result};
use std::collections::BTreeSet;
use std::sync::Arc;

const MAX_NAME_LENGTH: usize = 100;

fn checked_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > MAX_NAME_LENGTH {
        return Err(Error::InvalidArgument(format!("queue name must be 1-{MAX_NAME_LENGTH} characters")));
    }
    Ok(name)
}

/// Whether a download has failed for a reason that can be gone the next time, without the user doing
/// anything about it: the network, a busy server, or a drive that was not there.
fn failed_for_now(item: &DownloadItem) -> bool {
    use FailureKind::{
        ConnectionReset, DiskFull, ServerError, ServiceUnavailable, Timeout, TooManyRequests, UnknownHost, Unreachable, Write,
    };
    let for_now = |kind: &FailureKind| {
        matches!(
            kind,
            ConnectionReset | DiskFull | ServerError | ServiceUnavailable | Timeout | TooManyRequests | UnknownHost | Unreachable | Write
        )
    };
    item.status == DownloadStatus::Error && item.error_code.as_ref().is_some_and(for_now)
}

impl DownloadManager {
    /// All queues.
    pub fn queues(&self) -> Vec<Queue> {
        self.state().queues.values().cloned().collect()
    }

    /// Add an empty queue that runs `max_concurrent` downloads at the same time.
    pub fn create_queue(self: &Arc<Self>, name: &str, max_concurrent: u32) -> Result<QueueId> {
        let name = checked_name(name)?;
        let id = {
            let queues = &mut self.state().queues;
            let id = queues.keys().next_back().map_or(1, |last| last + 1);
            queues.insert(id, Queue::new(id, name, max_concurrent));
            id
        };
        self.queues_changed();
        Ok(id)
    }

    /// Change a queue's name and how many of its downloads run at the same time.
    pub fn update_queue(self: &Arc<Self>, id: QueueId, name: &str, max_concurrent: u32) -> Result<()> {
        let name = checked_name(name)?;
        {
            let mut state = self.state();
            let queue = state.queue_mut(id)?;
            name.clone_into(&mut queue.name);
            queue.set_max_concurrent(max_concurrent);
        }
        self.queues_changed();
        Ok(())
    }

    /// Set when a queue starts and stops by itself.
    pub fn set_queue_schedule(self: &Arc<Self>, id: QueueId, schedule: Schedule) -> Result<()> {
        self.state().queue_mut(id)?.schedule = schedule.sanitized();
        self.queues_changed();
        Ok(())
    }

    /// Delete a queue; its downloads move to the main queue.
    pub fn delete_queue(self: &Arc<Self>, id: QueueId) -> Result<()> {
        if id == MAIN_QUEUE_ID {
            return Err(Error::InvalidArgument("the main queue cannot be deleted".into()));
        }
        let moved = {
            let mut state = self.state();
            let moved = state.queues.remove(&id).ok_or(Error::QueueNotFound(id))?.items;
            for item in &moved {
                state.move_to_queue(*item, MAIN_QUEUE_ID)?;
            }
            moved
        };
        self.queues_changed();
        self.emit_changed(moved);
        Ok(())
    }

    /// Put a download at the end of another queue.
    pub fn move_to_queue(self: &Arc<Self>, id: DownloadId, queue: QueueId) -> Result<()> {
        self.state().move_to_queue(id, queue)?;
        self.queues_changed();
        self.emit_changed([id]);
        Ok(())
    }

    /// Save the queues and tell everyone. What it means for a running queue, the ticker finds out.
    fn queues_changed(self: &Arc<Self>) {
        self.save_soon();
        self.emit(ManagerEvent::QueuesChanged);
    }

    /// Start the downloads of a queue in order, the ones that were paused included, and those that
    /// failed for a reason that may have gone.
    pub fn start_queue(self: &Arc<Self>, id: QueueId) -> Result<()> {
        let items = {
            let mut state = self.state();
            let queue = state.queue_mut(id)?;
            queue.active = true;
            let items = queue.items.clone();
            state.held.retain(|held| !items.contains(held));
            for id in &items {
                if let Some(item) = state.items.get_mut(id).filter(|item| failed_for_now(item)) {
                    item.status = DownloadStatus::Paused;
                    (item.error, item.error_code) = (None, None);
                }
            }
            items
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.advance_queue(id);
        self.emit_waiting(&items);
        Ok(())
    }

    /// Start new downloads one after the other, as many at the same time as their queue allows. What
    /// has waited in the queue goes on waiting until the queue is started, unless it runs already.
    pub(super) fn start_in_turn(self: &Arc<Self>, ids: &[DownloadId]) {
        if ids.is_empty() {
            return;
        }
        let queues: BTreeSet<QueueId> = {
            let mut state = self.state();
            let queues: BTreeSet<QueueId> = ids.iter().filter_map(|id| state.items.get(id)).map(|item| item.queue_id).collect();
            let stopped = state.queues.values().filter(|queue| !queue.active && queues.contains(&queue.id));
            let waiting: Vec<DownloadId> = stopped.flat_map(|queue| &queue.items).copied().filter(|id| state.can_wait(*id)).collect();
            state.held.extend(waiting);
            for id in ids {
                state.held.remove(id);
            }
            for queue in state.queues.values_mut().filter(|queue| queues.contains(&queue.id)) {
                queue.active = true;
            }
            queues
        };
        self.emit(ManagerEvent::QueuesChanged);
        for queue in queues {
            self.advance_queue(queue);
        }
        self.emit_waiting(ids);
    }

    /// Stop a queue and pause its downloads.
    pub fn stop_queue(&self, id: QueueId) -> Result<()> {
        let items = {
            let mut state = self.state();
            let queue = state.queue_mut(id)?;
            queue.active = false;
            let items = queue.items.clone();
            for running in items.iter().filter_map(|item| state.running.get(item)) {
                running.cancel.cancel();
            }
            items
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.emit_waiting(&items);
        Ok(())
    }

    /// Start and stop the queues whose time has come. Called once for every minute.
    pub fn apply_schedule(self: &Arc<Self>, weekday: u8, minute: u32) {
        let due = |is_due: &dyn Fn(&Queue) -> bool| -> Vec<QueueId> {
            self.state().queues.values().filter(|queue| is_due(queue)).map(|queue| queue.id).collect()
        };
        let to_stop = due(&|queue| queue.active && queue.schedule.stops_at(weekday, minute));
        // Also one that runs already: maybe only for some of its downloads (see `start_in_turn`).
        let to_start = due(&|queue| queue.schedule.starts_at(weekday, minute) && !to_stop.contains(&queue.id));
        for id in to_stop {
            tracing::info!("schedule: stopping queue {id}");
            let _ = self.stop_queue(id);
        }
        for id in to_start {
            tracing::info!("schedule: starting queue {id}");
            let _ = self.start_queue(id);
        }
    }

    /// Look after the running queues: a download was added or moved, or more of them may run at the
    /// same time than before.
    pub(super) fn advance_queues(self: &Arc<Self>) {
        let active: Vec<QueueId> = self.state().queues.values().filter(|queue| queue.active).map(|queue| queue.id).collect();
        for id in active {
            if self.advance_queue(id) {
                self.announce_idle(true);
            }
        }
    }

    /// Start the next downloads of a running queue, as many as it may run at the same time. A
    /// queue with nothing left to do stops. Returns whether it has.
    pub(super) fn advance_queue(self: &Arc<Self>, id: QueueId) -> bool {
        let (next, finished) = {
            let mut state = self.state();
            let Some(queue) = state.queues.get(&id).filter(|queue| queue.active) else {
                return false;
            };
            let running = queue.items.iter().filter(|item| state.running.contains_key(item)).count();
            let free = (queue.max_concurrent as usize).saturating_sub(running);
            let mut waiting = queue.items.iter().copied().filter(|item| state.can_wait(*item)).peekable();
            let finished = running == 0 && waiting.peek().is_none();
            let next: Vec<DownloadId> = waiting.take(free).collect();
            if finished && let Some(queue) = state.queues.get_mut(&id) {
                queue.active = false;
            }
            (next, finished)
        };
        if finished {
            self.emit(ManagerEvent::QueuesChanged);
        }
        for item in next {
            if let Err(e) = self.start_from_queue(item, id) {
                tracing::warn!("queue {id}: could not start download {item}: {e}");
            }
        }
        finished
    }

    /// A queue started or stopped: the downloads that wait in it look different now.
    pub(super) fn emit_waiting(&self, items: &[DownloadId]) {
        let waiting: Vec<DownloadId> = {
            let state = self.state();
            items.iter().copied().filter(|item| state.can_wait(*item)).collect()
        };
        self.emit_changed(waiting);
    }

    pub(super) fn emit_changed(&self, items: impl IntoIterator<Item = DownloadId>) {
        for id in items {
            self.emit(ManagerEvent::Changed(id));
        }
    }
}
