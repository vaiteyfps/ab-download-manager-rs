//! The local HTTP API through which the browser extension and scripts hand downloads to the
//! app.
//!
//! It works like AB Download Manager's own (same port, paths and JSON) and adds protections
//! that the original does not have:
//!
//! * it listens on this PC only, on both of its addresses (127.0.0.1 and `[::1]`);
//! * **web pages cannot use it**: a request from a page is refused, so a malicious site cannot
//!   push downloads (browsers always send `Origin` with a POST to another site). No CORS
//!   headers are ever sent, so pages cannot read the answers either;
//! * **DNS rebinding does not help them**: the `Host` header must name this PC;
//! * the API key is compared in constant time. Without it, only the official extension in Chrome
//!   and its relatives can add a download without asking (it has a switch for that); for all
//!   others, the app asks the user. The key can be asked for on every request;
//! * the size of a request, the time it takes, how many there are at once, the number of links
//!   and headers and the length of a link are limited, and a request that is sent twice is
//!   handled once.
//!
//! Without the `server` feature only the helpers for the API key and the names of the extension
//! are left, for programs that talk to the app.

#![warn(missing_docs)]

mod extension;
#[cfg(feature = "server")]
mod guard;
mod key;
#[cfg(feature = "server")]
mod recent;
#[cfg(feature = "server")]
mod request;
#[cfg(feature = "server")]
mod server;
#[cfg(feature = "server")]
mod visits;

pub use extension::{CHROME_EXTENSION, FIREFOX_EXTENSION};
pub use key::{API_KEY_HEADER, CHALLENGE_HEADER, PROOF_HEADER, key_proof, random_token, secrets_match};
#[cfg(feature = "server")]
pub use recent::RecentRequests;
#[cfg(feature = "server")]
pub use request::{AddDownloadsRequest, AddOptions, DownloadSource, LeftOut, NewDownloadTask, SourceKind, parse_add_request};
#[cfg(feature = "server")]
pub use server::{ApiQueue, IntegrationHandler, ServerConfig, ServerHandle, start};
