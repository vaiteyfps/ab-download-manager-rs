//! Signed self-updates from GitHub releases.
//!
//! A release carries the installer and a `latest.json` manifest:
//!
//! ```json
//! { "payload": "<base64 JSON>", "signature": "<base64 Ed25519 signature of the payload bytes>" }
//! ```
//!
//! The payload names the app, version, target, installer file name, size and SHA-256. The app
//! only trusts a manifest signed by the publisher key compiled into it, only accepts a newer
//! version for its own target, downloads exactly the named asset, and checks its size and
//! hash before anything runs it. A compromised GitHub account, release page, CDN or network
//! therefore cannot push an installer: that needs the signing key, which never leaves the
//! publisher's PC (it is stored DPAPI-encrypted there).

use crate::{Error, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use url::Url;

pub const APP_ID: &str = "ab-download-manager-rs";
pub const MANIFEST_NAME: &str = "latest.json";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_RELEASE_JSON: u64 = 4 * 1024 * 1024;
const MAX_INSTALLER: u64 = 512 * 1024 * 1024;
const USER_AGENT: &str = "ab-download-manager-rs-updater";

/// The target this build updates: installers for other platforms are never offered.
pub fn current_target() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "windows-aarch64"
    } else {
        "unsupported"
    }
}

/// What the publisher signs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasePayload {
    pub app: String,
    pub version: String,
    pub target: String,
    /// Installer asset name in the release.
    pub file: String,
    pub size: u64,
    /// Lower-case hex SHA-256 of the installer.
    pub sha256: String,
    #[serde(default)]
    pub notes: String,
    /// Unix seconds.
    #[serde(default)]
    pub pub_date: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    payload: String,
    signature: String,
}

/// An update that passed every check, ready to download.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub pub_date: u64,
    pub file: String,
    pub size: u64,
    #[serde(skip)]
    sha256: String,
    #[serde(skip)]
    asset_id: u64,
}

/// Where to look: a GitHub repository (optionally private, with a read-only token).
#[derive(Debug, Clone)]
pub struct Source {
    /// `https://api.github.com` (tests point this at a local server).
    pub api_base: Url,
    pub repo: String,
    pub token: Option<String>,
}

impl Source {
    pub fn github(repo: &str, token: &str) -> Result<Self> {
        validate_repo(repo)?;
        let token = token.trim();
        if !token.is_empty() && !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Update("the GitHub token contains invalid characters".into()));
        }
        Ok(Self {
            api_base: Url::parse("https://api.github.com").expect("valid"),
            repo: repo.to_string(),
            token: (!token.is_empty()).then(|| token.to_string()),
        })
    }
}

fn update_err(msg: impl Into<String>) -> Error {
    Error::Update(msg.into())
}

/// `owner/name` with GitHub's allowed characters only.
pub fn validate_repo(repo: &str) -> Result<()> {
    let ok_part = |p: &str| {
        !p.is_empty() && p.len() <= 100 && p != "." && p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    match repo.split_once('/') {
        Some((owner, name)) if ok_part(owner) && ok_part(name) => Ok(()),
        _ => Err(update_err("the update repository must look like owner/name")),
    }
}

pub fn parse_public_key(hex_key: &str) -> Result<VerifyingKey> {
    let bytes: [u8; 32] =
        hex::decode(hex_key.trim()).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| update_err("invalid public key"))?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| update_err("invalid public key"))
}

/// Create a `latest.json` (publisher side).
pub fn sign_manifest(payload: &ReleasePayload, key: &SigningKey) -> String {
    let bytes = serde_json::to_vec(payload).expect("serializable");
    let sig = key.sign(&bytes);
    let m = Manifest { payload: B64.encode(&bytes), signature: B64.encode(sig.to_bytes()) };
    serde_json::to_string_pretty(&m).expect("serializable")
}

/// Check a `latest.json` against the trusted key and return what it says.
pub fn verify_manifest(json: &[u8], key: &VerifyingKey) -> Result<ReleasePayload> {
    let m: Manifest = serde_json::from_slice(json).map_err(|_| update_err("malformed update manifest"))?;
    let payload = B64.decode(m.payload.trim()).map_err(|_| update_err("malformed update manifest"))?;
    let sig: [u8; 64] =
        B64.decode(m.signature.trim()).ok().and_then(|s| s.try_into().ok()).ok_or_else(|| update_err("malformed update signature"))?;
    key.verify(&payload, &Signature::from_bytes(&sig))
        .map_err(|_| update_err("the update is not signed by the publisher of this app; refusing it"))?;
    let p: ReleasePayload = serde_json::from_slice(&payload).map_err(|_| update_err("malformed update manifest"))?;
    if p.app != APP_ID {
        return Err(update_err("the update manifest is for a different app"));
    }
    if !valid_file_name(&p.file) {
        return Err(update_err("invalid installer name in the update manifest"));
    }
    if p.size == 0 || p.size > MAX_INSTALLER {
        return Err(update_err("invalid installer size in the update manifest"));
    }
    if p.sha256.len() != 64 || !p.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(update_err("invalid installer hash in the update manifest"));
    }
    semver::Version::parse(&p.version).map_err(|_| update_err("invalid version in the update manifest"))?;
    Ok(p)
}

fn valid_file_name(name: &str) -> bool {
    name.len() <= 200
        && name.to_ascii_lowercase().ends_with(".exe")
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-()+".contains(c))
}

/// Is `candidate` strictly newer than `current`?
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (semver::Version::parse(candidate), semver::Version::parse(current)) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

#[derive(Deserialize)]
struct Release {
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
}

fn api_request(client: &reqwest::Client, source: &Source, url: Url, accept: &str) -> reqwest::RequestBuilder {
    let mut r = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::ACCEPT, accept)
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(t) = &source.token {
        // reqwest drops this header if GitHub redirects to its download CDN (another host).
        r = r.bearer_auth(t);
    }
    r
}

fn api_url(source: &Source, path: &str) -> Result<Url> {
    source.api_base.join(path).map_err(|_| update_err("invalid update URL"))
}

async fn read_limited(resp: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|l| l > limit) {
        return Err(update_err("response too large"));
    }
    let mut body = Vec::new();
    let mut s = resp.bytes_stream();
    while let Some(c) = s.next().await {
        body.extend_from_slice(&c?);
        if body.len() as u64 > limit {
            return Err(update_err("response too large"));
        }
    }
    Ok(body)
}

fn status_error(status: u16, source: &Source) -> Error {
    match status {
        404 if source.token.is_none() => {
            update_err("no release found (if the repository is private, add a read-only GitHub token in Settings)")
        }
        404 => update_err("no release found in the update repository"),
        401 | 403 => update_err("GitHub refused the request (check the token, or try again later)"),
        s => Error::HttpStatus(s),
    }
}

/// Look for a newer signed version. `Ok(None)` = up to date.
pub async fn check(client: &reqwest::Client, source: &Source, current: &str, key: &VerifyingKey) -> Result<Option<UpdateInfo>> {
    let url = api_url(source, &format!("repos/{}/releases/latest", source.repo))?;
    let resp = api_request(client, source, url, "application/vnd.github+json").send().await?;
    if !resp.status().is_success() {
        return Err(status_error(resp.status().as_u16(), source));
    }
    let release: Release =
        serde_json::from_slice(&read_limited(resp, MAX_RELEASE_JSON).await?).map_err(|_| update_err("unexpected reply from GitHub"))?;
    if release.draft {
        return Ok(None);
    }
    let Some(manifest) = release.assets.iter().find(|a| a.name == MANIFEST_NAME) else {
        return Err(update_err("the latest release has no signed update manifest"));
    };
    if manifest.size > MAX_MANIFEST {
        return Err(update_err("update manifest too large"));
    }
    let bytes = download_asset_bytes(client, source, manifest.id, MAX_MANIFEST).await?;
    let p = verify_manifest(&bytes, key)?;
    if p.target != current_target() || !is_newer(&p.version, current) {
        return Ok(None);
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == p.file && a.size == p.size)
        .ok_or_else(|| update_err("the release does not contain the signed installer"))?;
    Ok(Some(UpdateInfo {
        version: p.version,
        notes: p.notes.chars().take(4000).collect(),
        pub_date: p.pub_date,
        file: p.file,
        size: p.size,
        sha256: p.sha256,
        asset_id: asset.id,
    }))
}

async fn asset_response(client: &reqwest::Client, source: &Source, id: u64) -> Result<reqwest::Response> {
    let url = api_url(source, &format!("repos/{}/releases/assets/{id}", source.repo))?;
    let resp = api_request(client, source, url, "application/octet-stream").send().await?;
    if !resp.status().is_success() {
        return Err(status_error(resp.status().as_u16(), source));
    }
    Ok(resp)
}

async fn download_asset_bytes(client: &reqwest::Client, source: &Source, id: u64, limit: u64) -> Result<Vec<u8>> {
    read_limited(asset_response(client, source, id).await?, limit).await
}

/// Download the installer into the new, empty folder `dir` and verify it.
pub async fn download(
    client: &reqwest::Client,
    source: &Source,
    info: &UpdateInfo,
    dir: &Path,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf> {
    let path = dir.join(&info.file);
    let resp = asset_response(client, source, info.asset_id).await?;
    let mut f = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    let mut s = resp.bytes_stream();
    while let Some(c) = s.next().await {
        let c = c?;
        got += c.len() as u64;
        if got > info.size {
            drop(f);
            let _ = std::fs::remove_file(&path);
            return Err(update_err("the downloaded installer is larger than announced"));
        }
        hasher.update(&c);
        f.write_all(&c).await?;
        progress(got, info.size);
    }
    f.flush().await?;
    f.sync_all().await?;
    drop(f);
    if got != info.size || hex::encode(hasher.finalize()) != info.sha256 {
        let _ = std::fs::remove_file(&path);
        return Err(update_err("the downloaded installer does not match the signed hash"));
    }
    Ok(path)
}

/// Re-hash the file right before running it.
pub fn verify_file(path: &Path, info: &UpdateInfo) -> Result<()> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let n = std::io::copy(&mut f, &mut hasher)?;
    if n != info.size || hex::encode(hasher.finalize()) != info.sha256 {
        return Err(update_err("the installer changed on disk; refusing to run it"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn payload() -> ReleasePayload {
        ReleasePayload {
            app: APP_ID.into(),
            version: "1.2.3".into(),
            target: current_target().into(),
            file: "AB Download Manager RS_1.2.3_x64-setup.exe".into(),
            size: 10,
            sha256: "a".repeat(64),
            notes: "n".into(),
            pub_date: 1,
        }
    }

    #[test]
    fn signed_manifest_round_trip_and_tampering() {
        let k = key();
        let m = sign_manifest(&payload(), &k);
        assert_eq!(verify_manifest(m.as_bytes(), &k.verifying_key()).unwrap(), payload());

        // Signed by someone else.
        let other = SigningKey::from_bytes(&[8u8; 32]);
        assert!(verify_manifest(m.as_bytes(), &other.verifying_key()).unwrap_err().to_string().contains("not signed"));

        // Payload swapped after signing (e.g. a newer version number on an old installer).
        let mut parsed: Manifest = serde_json::from_str(&m).unwrap();
        let mut p = payload();
        p.version = "9.9.9".into();
        parsed.payload = B64.encode(serde_json::to_vec(&p).unwrap());
        let forged = serde_json::to_string(&parsed).unwrap();
        assert!(verify_manifest(forged.as_bytes(), &k.verifying_key()).is_err());
    }

    #[test]
    fn manifest_fields_are_validated() {
        let k = key();
        let bad = |f: &dyn Fn(&mut ReleasePayload)| {
            let mut p = payload();
            f(&mut p);
            verify_manifest(sign_manifest(&p, &k).as_bytes(), &k.verifying_key()).is_err()
        };
        assert!(bad(&|p| p.app = "other".into()));
        assert!(bad(&|p| p.file = "..\\..\\evil.exe".into()));
        assert!(bad(&|p| p.file = "setup.msi.bat".into()));
        assert!(bad(&|p| p.sha256 = "zz".into()));
        assert!(bad(&|p| p.size = 0));
        assert!(bad(&|p| p.version = "latest".into()));
    }

    #[test]
    fn versions_and_repos() {
        assert!(is_newer("0.3.0", "0.2.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("garbage", "0.2.0"));
        assert!(validate_repo("vaiteyfps/ab-download-manager-rs").is_ok());
        for bad in ["", "a", "a/b/c", "../x", "a/..", "a/b?x=1", "a /b", "a/b#"] {
            assert!(validate_repo(bad).is_err(), "{bad}");
        }
        assert!(Source::github("a/b", "tok\r\nX: y").is_err());
    }
}
