//! Live progress of a running download, shared between its job and everyone who shows it.

use crate::model::{Activity, StreamProgress};
use crate::sync::lock;
use crate::transfer::PartTable;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// How far a running download is, and what it is doing.
#[derive(Debug, Default)]
pub(crate) struct Progress {
    /// Files: their parts.
    pub(crate) parts: PartTable,
    live: Mutex<Live>,
    connections: AtomicU32,
}

/// What is known about a running download besides its parts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Live {
    /// What it is doing.
    pub(crate) activity: Activity,
    /// Video streams: segments and bytes that are there.
    pub(crate) stream: StreamProgress,
    /// Video sites: bytes received.
    pub(crate) site_received: u64,
    /// Video sites: the size that is expected.
    pub(crate) site_total: Option<u64>,
}

impl Progress {
    /// Read it all at once.
    pub(crate) fn live(&self) -> Live {
        *lock(&self.live)
    }

    /// Change something.
    pub(crate) fn update(&self, change: impl FnOnce(&mut Live)) {
        change(&mut lock(&self.live));
    }

    /// Say what the download is doing now.
    pub(crate) fn set_activity(&self, activity: Activity) {
        self.update(|live| live.activity = activity);
    }

    /// Bytes received, however it is fetched.
    pub(crate) fn downloaded(&self) -> u64 {
        let live = self.live();
        self.parts.downloaded() + live.stream.bytes + live.site_received
    }

    /// Connections that are receiving right now.
    pub(crate) fn connections(&self) -> u32 {
        self.connections.load(Ordering::Relaxed)
    }

    /// Count a connection for as long as the result is kept.
    pub(crate) fn connected(&self) -> Connected<'_> {
        self.connections.fetch_add(1, Ordering::Relaxed);
        Connected(&self.connections)
    }
}

/// One connection that is receiving.
#[derive(Debug)]
pub(crate) struct Connected<'a>(&'a AtomicU32);

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
