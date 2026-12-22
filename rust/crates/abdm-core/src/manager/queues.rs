//! Queues: changing them, and starting their downloads one after the other.

use super::{DownloadManager, ManagerEvent};
use crate::model::{DownloadId, MAIN_QUEUE_ID, Queue, QueueId, Schedule};
use crate::{Error, Result};
use std::sync::Arc;

const MAX_NAME_LENGTH: usize = 100;

fn checked_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > MAX_NAME_LENGTH {
        return Err(Error::InvalidArgument(format!("queue name must be 1-{MAX_NAME_LENGTH} characters")));
    }
    Ok(name)
}

impl DownloadManager {
    /// All queues.
    pub fn queues(&self) -> Vec<Queue> {
        self.state().queues.values().cloned().collect()
    }

    /// Add an empty queue that runs `max_concurrent` downloads at the same time.
    pub fn create_queue(&self, name: &str, max_concurrent: u32) -> Result<QueueId> {
        let name = checked_name(name)?;
        let id = {
            let queues = &mut self.state().queues;
            let id = queues.keys().next_back().map_or(1, |last| last + 1);
            queues.insert(id, Queue::new(id, name, max_concurrent));
            id
        };
        self.queues_changed()?;
        Ok(id)
    }

    /// Change a queue's name and how many of its downloads run at the same time.
    pub fn update_queue(&self, id: QueueId, name: &str, max_concurrent: u32) -> Result<()> {
        let name = checked_name(name)?;
        {
            let mut state = self.state();
            let queue = state.queue_mut(id)?;
            name.clone_into(&mut queue.name);
            queue.set_max_concurrent(max_concurrent);
        }
        self.queues_changed()
    }

    /// Set when a queue starts and stops by itself.
    pub fn set_queue_schedule(&self, id: QueueId, schedule: Schedule) -> Result<()> {
        self.state().queue_mut(id)?.schedule = schedule.sanitized();
        self.queues_changed()
    }

    /// Delete a queue; its downloads move to the main queue.
    pub fn delete_queue(&self, id: QueueId) -> Result<()> {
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
        self.queues_changed()?;
        self.emit_changed(moved);
        Ok(())
    }

    /// Put a download at the end of another queue.
    pub fn move_to_queue(&self, id: DownloadId, queue: QueueId) -> Result<()> {
        self.state().move_to_queue(id, queue)?;
        self.queues_changed()?;
        self.emit_changed([id]);
        Ok(())
    }

    fn queues_changed(&self) -> Result<()> {
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        Ok(())
    }

    /// Start the downloads of a queue in order, the ones that were paused included.
    pub fn start_queue(self: &Arc<Self>, id: QueueId) -> Result<()> {
        let items = {
            let mut state = self.state();
            let queue = state.queue_mut(id)?;
            queue.active = true;
            let items = queue.items.clone();
            state.held.retain(|held| !items.contains(held));
            items
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.advance_queue(id);
        self.emit_waiting(&items);
        Ok(())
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
        let due = |active: bool, is_due: &dyn Fn(&Schedule) -> bool| -> Vec<QueueId> {
            self.state().queues.values().filter(|q| q.active == active && is_due(&q.schedule)).map(|q| q.id).collect()
        };
        let to_stop = due(true, &|schedule| schedule.stops_at(weekday, minute));
        let to_start = due(false, &|schedule| schedule.starts_at(weekday, minute));
        for id in to_stop {
            tracing::info!("schedule: stopping queue {id}");
            let _ = self.stop_queue(id);
        }
        for id in to_start {
            tracing::info!("schedule: starting queue {id}");
            let _ = self.start_queue(id);
        }
    }

    /// Start the next downloads of a running queue, as many as it may run at the same time. A
    /// queue with nothing left to do stops.
    pub(super) fn advance_queue(self: &Arc<Self>, id: QueueId) {
        let (next, finished) = {
            let mut state = self.state();
            let Some(queue) = state.queues.get(&id).filter(|queue| queue.active) else {
                return;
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
