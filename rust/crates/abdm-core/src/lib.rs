//! The download engine of AB Download Manager RS.
//!
//! * Files over several connections, with parts that are split again while they are downloaded,
//!   so that every connection stays busy until the end.
//! * Video streams (HLS), and video sites through yt-dlp.
//! * Pausing and going on, also after a crash or a power cut.
//! * Speed limits for each download and for all together, on a schedule if wanted.
//! * Queues that run a few downloads at a time, by hand or on a schedule.
//! * Careful with everything that comes from outside: only `http` and `https` links, file names
//!   that can never leave their folder, checked request headers, a virus scan of what was
//!   downloaded, and nothing on the disk is ever replaced.
//!
//! [`DownloadManager`] is the way in.

#![warn(missing_docs)]

mod checksum;
pub mod error;
pub mod extract;
pub mod filename;
mod files;
pub mod hls;
pub mod http;
pub mod manager;
pub mod media;
pub mod model;
mod progress;
mod retry;
pub mod scan;
pub mod speed;
pub mod storage;
mod sync;
pub mod sys;
mod transfer;
pub mod update;

pub use error::{Error, FailureKind, Result};
pub use manager::{DownloadManager, ManagerEvent};
pub use model::*;
