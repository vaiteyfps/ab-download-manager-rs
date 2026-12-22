//! The signed updater, from the first question to the checked installer, with a server that
//! acts like GitHub.

#![cfg(test)]

use abdm_core::update::{self, APP_ID, ReleasePayload, Source, UpdateInfo};
use abdm_core::{ProxyMode, ProxySettings, Result};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use ed25519_dalek::SigningKey;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const INSTALLER_ID: u64 = 11;
const MANIFEST_ID: u64 = 12;
const FILE: &str = "AB Download Manager RS_9.0.0_x64-setup.exe";

/// What the server has, and what it was asked for.
struct GitHub {
    port: u16,
    draft: bool,
    /// Nothing is found without a token.
    private: bool,
    manifest: Vec<u8>,
    /// The size of the installer that the release announces.
    announced: u64,
    /// The installer that is really sent.
    installer: Vec<u8>,
    /// The connection breaks off after the installer.
    breaks_off: bool,
    /// What was asked for, and whether the token came with it.
    seen: Mutex<Vec<(String, bool)>>,
}

impl GitHub {
    /// A public release of version 9.0.0 with everything as it should be.
    fn new() -> Self {
        let installer = installer();
        Self {
            port: 0,
            draft: false,
            private: false,
            manifest: signed(&payload("9.0.0")),
            announced: installer.len() as u64,
            installer,
            breaks_off: false,
            seen: Mutex::default(),
        }
    }

    /// Start it. The [`Source`] leads to it.
    async fn serve(mut self) -> (Arc<Self>, Source) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        self.port = listener.local_addr().unwrap().port();
        let source = Source {
            api_base: format!("http://127.0.0.1:{}/", self.port).parse().unwrap(),
            repo: "owner/repo".into(),
            token: self.private.then(|| "secret-token".to_owned()),
        };
        let github = Arc::new(self);
        let app = Router::new()
            .route("/repos/owner/repo/releases/latest", get(latest))
            .route("/repos/owner/repo/releases/assets/{id}", get(asset))
            .route("/cdn/installer", get(cdn))
            .with_state(github.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (github, source)
    }

    /// Note a request, and say whether it is allowed.
    fn admits(&self, what: &str, headers: &HeaderMap) -> bool {
        let has_token = headers.contains_key(header::AUTHORIZATION);
        self.seen.lock().unwrap().push((what.to_owned(), has_token));
        has_token || !self.private
    }
}

async fn latest(State(github): State<Arc<GitHub>>, headers: HeaderMap) -> Response {
    if !github.admits("latest", &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let release = json!({
        "tag_name": "v9.0.0",
        "draft": github.draft,
        "assets": [
            { "id": INSTALLER_ID, "name": FILE, "size": github.announced },
            { "id": MANIFEST_ID, "name": "latest.json", "size": github.manifest.len() },
        ]
    });
    ([(header::CONTENT_TYPE, "application/json")], release.to_string()).into_response()
}

async fn asset(State(github): State<Arc<GitHub>>, Path(id): Path<u64>, headers: HeaderMap) -> Response {
    if !github.admits("asset", &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    assert_eq!(headers.get(header::ACCEPT).unwrap(), "application/octet-stream");
    match id {
        MANIFEST_ID => github.manifest.clone().into_response(),
        // GitHub redirects to a download server, which is another host.
        INSTALLER_ID => Redirect::temporary(&format!("http://localhost:{}/cdn/installer", github.port)).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn cdn(State(github): State<Arc<GitHub>>, headers: HeaderMap) -> Response {
    github.admits("cdn", &headers);
    let installer: std::io::Result<Vec<u8>> = Ok(github.installer.clone());
    let failure = github.breaks_off.then(|| Err(std::io::ErrorKind::ConnectionReset.into()));
    Body::from_stream(futures_util::stream::iter([installer].into_iter().chain(failure))).into_response()
}

fn installer() -> Vec<u8> {
    (0..300_000_u32).map(|i| (i * 7 % 251) as u8).collect()
}

/// What the publisher says about [`installer`].
fn payload(version: &str) -> ReleasePayload {
    let installer = installer();
    ReleasePayload {
        app: APP_ID.into(),
        version: version.into(),
        target: update::current_target().into(),
        file: FILE.into(),
        size: installer.len() as u64,
        sha256: hex::encode(Sha256::digest(&installer)),
        notes: "Bug fixes".into(),
        pub_date: 1,
    }
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[42; 32])
}

fn signed(payload: &ReleasePayload) -> Vec<u8> {
    update::sign_manifest(payload, &key()).into_bytes()
}

fn client() -> reqwest::Client {
    abdm_core::http::build_client(&ProxySettings { mode: ProxyMode::None, ..Default::default() }).unwrap()
}

async fn check(source: &Source, current: &str) -> Result<Option<UpdateInfo>> {
    update::check(&client(), source, current, &key().verifying_key()).await
}

/// Download the installer that `github` has, which must fail and leave nothing behind.
async fn download_fails(github: GitHub) -> String {
    let (_github, source) = github.serve().await;
    let info = check(&source, "0.3.0").await.unwrap().expect("a newer version");
    let folder = tempfile::tempdir().unwrap();
    let error = update::download(&client(), &source, &info, folder.path(), |_, _| {}).await.unwrap_err();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0, "the bad file is deleted");
    error.to_string()
}

#[tokio::test]
async fn a_signed_update_is_found_downloaded_and_checked() {
    let (github, source) = GitHub { private: true, ..GitHub::new() }.serve().await;
    let info = check(&source, "0.3.0").await.unwrap().expect("a newer version");
    assert_eq!((info.version.as_str(), info.notes.as_str()), ("9.0.0", "Bug fixes"));

    let folder = tempfile::tempdir().unwrap();
    let told = Mutex::new(Vec::new());
    let path = update::download(&client(), &source, &info, folder.path(), |got, all| told.lock().unwrap().push((got, all))).await.unwrap();
    assert_eq!(path, folder.path().join(FILE));
    assert_eq!(std::fs::read(&path).unwrap(), installer());
    assert_eq!(told.lock().unwrap().last(), Some(&(300_000, 300_000)));
    update::verify_file(&path, &info).unwrap();

    // The token goes to the API, and never to the download server behind the redirect.
    let seen = github.seen.lock().unwrap().clone();
    assert!(seen.contains(&("cdn".to_owned(), false)), "{seen:?}");
    assert!(seen.iter().all(|(what, has_token)| *has_token == (what != "cdn")), "{seen:?}");

    // What is there already is not written over.
    assert!(update::download(&client(), &source, &info, folder.path(), |_, _| {}).await.is_err());
    update::verify_file(&path, &info).unwrap();

    // A file that was changed afterwards is not run.
    let mut changed = installer();
    changed[5] ^= 1;
    std::fs::write(&path, changed).unwrap();
    assert!(update::verify_file(&path, &info).unwrap_err().to_string().contains("changed on disk"));
    std::fs::write(&path, b"swapped").unwrap();
    assert!(update::verify_file(&path, &info).is_err());
}

#[tokio::test]
async fn only_newer_versions_for_this_pc_are_offered() {
    let (_github, source) = GitHub::new().serve().await;
    assert!(check(&source, "8.9.9").await.unwrap().is_some());
    assert!(check(&source, "9.0.0").await.unwrap().is_none());
    assert!(check(&source, "10.0.0").await.unwrap().is_none());

    let for_others = ReleasePayload { target: "macos-aarch64".into(), ..payload("9.0.0") };
    let (_github, source) = GitHub { manifest: signed(&for_others), ..GitHub::new() }.serve().await;
    assert!(check(&source, "0.3.0").await.unwrap().is_none());

    let (_github, source) = GitHub { draft: true, ..GitHub::new() }.serve().await;
    assert!(check(&source, "0.3.0").await.unwrap().is_none());
}

#[tokio::test]
async fn a_private_repository_needs_a_token() {
    let (_github, mut source) = GitHub { private: true, ..GitHub::new() }.serve().await;
    source.token = None;
    let error = check(&source, "0.3.0").await.unwrap_err().to_string();
    assert!(error.contains("add a read-only GitHub token"), "{error}");
}

#[tokio::test]
async fn foreign_and_oversized_manifests_are_refused() {
    // For example from someone who took over the GitHub account.
    let foreign = update::sign_manifest(&payload("9.0.0"), &SigningKey::from_bytes(&[1; 32])).into_bytes();
    let (_github, source) = GitHub { manifest: foreign, ..GitHub::new() }.serve().await;
    let error = check(&source, "0.3.0").await.unwrap_err().to_string();
    assert!(error.contains("not signed"), "{error}");

    let (_github, source) = GitHub { manifest: vec![b' '; 65 * 1024], ..GitHub::new() }.serve().await;
    let error = check(&source, "0.3.0").await.unwrap_err().to_string();
    assert!(error.contains("too large"), "{error}");
}

#[tokio::test]
async fn only_the_signed_installer_is_accepted() {
    let good = installer();

    // Other bytes of the same size.
    let mut other = good.clone();
    other[1000] ^= 0xFF;
    let error = download_fails(GitHub { installer: other, ..GitHub::new() }).await;
    assert!(error.contains("signed hash"), "{error}");

    let too_long = [good.as_slice(), &[0; 5000]].concat();
    let error = download_fails(GitHub { installer: too_long, ..GitHub::new() }).await;
    assert!(error.contains("larger than announced"), "{error}");

    let too_short = good[..1000].to_vec();
    let error = download_fails(GitHub { installer: too_short.clone(), ..GitHub::new() }).await;
    assert!(error.contains("signed hash"), "{error}");
    download_fails(GitHub { installer: too_short, breaks_off: true, ..GitHub::new() }).await;

    // The release announces another size than the publisher signed.
    let (_github, source) = GitHub { announced: good.len() as u64 + 1, ..GitHub::new() }.serve().await;
    let error = check(&source, "0.3.0").await.unwrap_err().to_string();
    assert!(error.contains("does not contain the signed installer"), "{error}");
}
