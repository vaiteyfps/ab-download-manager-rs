//! End-to-end tests: a real download manager, and small web servers on this PC.

#![cfg(test)]

mod app;
mod archives;
mod files;
mod finishing;
mod folders;
mod network;
mod queues;
mod raw;
mod resume;
mod safety;
mod saving;
mod server;
#[cfg(feature = "media")]
mod sites;
mod streams;
