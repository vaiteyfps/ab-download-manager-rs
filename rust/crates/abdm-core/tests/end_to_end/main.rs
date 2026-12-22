//! End-to-end tests: a real download manager, and small web servers on this PC.

#![cfg(test)]

mod app;
mod archives;
mod files;
mod folders;
mod queues;
mod resume;
mod safety;
mod server;
#[cfg(feature = "media")]
mod sites;
mod streams;
