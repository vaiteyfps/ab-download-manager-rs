//! Updates of the app itself, from the releases of its GitHub repository.
//!
//! Next to the installer, a release has a `latest.json`:
//!
//! ```json
//! { "payload": "<base64 JSON>", "signature": "<base64 Ed25519 signature of the payload>" }
//! ```
//!
//! The payload names the app, the version, the kind of PC it is for, and the installer with its
//! size and SHA-256 ([`ReleasePayload`]). The app trusts it only with the signature of the
//! publisher, whose public key is built into the app, and only if it is for this kind of PC and
//! newer than what is installed. Then it downloads exactly the file that is named, and checks
//! its size and hash before anything runs it.
//!
//! So nobody can send out an installer by taking over the GitHub account, the download servers
//! or the network. That takes the private key, which never leaves the publisher's PC.

mod github;
mod installer;
mod manifest;

pub use github::{Source, validate_repo};
pub use installer::{download, verify_file};
pub use manifest::{
    APP_ID, BLOOD_APP_ID, ReleasePayload, current_target, parse_public_key, sign_manifest, verify_manifest, verify_manifest_of,
};

use crate::{Error, Result};
use ed25519_dalek::VerifyingKey;
use reqwest::Client;
use serde::Serialize;

/// The signed part of a release.
const MANIFEST_NAME: &str = "latest.json";
const MAX_MANIFEST: usize = 64 * 1024;
/// Characters of the release notes that are kept.
const MAX_NOTES: usize = 4000;

/// A newer version that passed every check and is ready to be downloaded.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    /// The new version, like `1.2.3`.
    pub version: String,
    /// What is new, as the publisher wrote it.
    pub notes: String,
    /// When it was published, in seconds since 1970.
    pub pub_date: u64,
    /// The name of the installer.
    pub file: String,
    /// Bytes of the installer.
    pub size: u64,
    #[serde(skip)]
    sha256: String,
    #[serde(skip)]
    asset_id: u64,
}

/// Look for a version that is newer than `current`, signed with the publisher's `key`.
pub async fn check(client: &Client, source: &Source, current: &str, key: &VerifyingKey) -> Result<Option<UpdateInfo>> {
    let release = source.latest_release(client).await?;
    if release.draft {
        return Ok(None);
    }
    let manifest = release.asset(MANIFEST_NAME).ok_or_else(|| failed("the latest release has no signed update manifest"))?;
    if manifest.size > MAX_MANIFEST as u64 {
        return Err(failed("update manifest too large"));
    }
    let json = github::read(source.asset(client, manifest.id).await?, MAX_MANIFEST).await?;
    let payload = verify_manifest(&json, key)?;
    if payload.target != current_target() || !manifest::is_newer(&payload.version, current) {
        return Ok(None);
    }
    let installer = release.asset(&payload.file).filter(|installer| installer.size == payload.size);
    let installer = installer.ok_or_else(|| failed("the release does not contain the signed installer"))?;
    Ok(Some(UpdateInfo {
        version: payload.version,
        notes: payload.notes.chars().take(MAX_NOTES).collect(),
        pub_date: payload.pub_date,
        file: payload.file,
        size: payload.size,
        sha256: payload.sha256,
        asset_id: installer.id,
    }))
}

fn failed(why: &str) -> Error {
    Error::Update(why.to_owned())
}
