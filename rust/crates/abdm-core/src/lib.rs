//! `abdm-core`: the download engine of AB Download Manager (Rust edition).
//!
//! * Multi-connection segmented HTTP(S) downloads with dynamic part splitting
//!   (a connection that finishes early takes over half of the largest remaining part).
//! * Pause / resume that survives restarts (part state is persisted atomically).
//! * Global and per-download speed limits (token bucket).
//! * Queues with a configurable number of concurrent downloads.
//! * Defensive by default: only `http`/`https` links, sanitized file names that can
//!   never escape the destination folder, validated request headers, bounded
//!   redirects, TLS via rustls, optional SHA-256/SHA-512 checksum verification.

pub mod error;
pub mod extract;
pub mod filename;
pub mod hls;
pub mod http;
mod job;
pub mod manager;
pub mod media;
pub mod model;
pub mod scan;
pub mod speed;
pub mod split;
pub mod storage;
pub mod sys;
pub mod torrent;
pub mod update;

pub use error::{Error, Result};
pub use manager::{DownloadManager, ManagerEvent};
pub use model::*;
