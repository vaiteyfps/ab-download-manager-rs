//! The local HTTP API through which the browser extension and scripts hand downloads to the
//! app.
//!
//! It works like AB Download Manager's own (same port, paths and JSON) and adds protections
//! that the original does not have:
//!
//! * it listens on 127.0.0.1 only;
//! * **web pages cannot use it**: a request from a page is refused, so a malicious site cannot
//!   push downloads (browsers always send `Origin` with a POST to another site). No CORS
//!   headers are ever sent, so pages cannot read the answers either;
//! * **DNS rebinding does not help them**: the `Host` header must name this PC;
//! * the API key is compared in constant time. It is always needed to add a download without
//!   asking, and it can be asked for on every request;
//! * the size of a request, the number of links and headers and the length of a link are
//!   limited, and a request that is sent twice is handled once.
//!
//! Without the `server` feature only the helpers for the API key are left, for programs that
//! talk to the app.

#![warn(missing_docs)]

#[cfg(feature = "server")]
mod guard;
mod key;
#[cfg(feature = "server")]
mod recent;
#[cfg(feature = "server")]
mod request;
#[cfg(feature = "server")]
mod server;

pub use key::{API_KEY_HEADER, CHALLENGE_HEADER, PROOF_HEADER, key_proof, random_token, secrets_match};
#[cfg(feature = "server")]
pub use recent::RecentRequests;
#[cfg(feature = "server")]
pub use request::{AddDownloadsRequest, AddOptions, DownloadSource, NewDownloadTask, SourceKind, parse_add_request};
#[cfg(feature = "server")]
pub use server::{ApiQueue, IntegrationHandler, ServerConfig, ServerHandle, start};
