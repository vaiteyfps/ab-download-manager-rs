//! End-to-end tests of the signed updater against a fake GitHub API.

use abdm_core::update::{self, ReleasePayload, Source, APP_ID};
use abdm_core::{ProxyMode, ProxySettings};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const INSTALLER_ID: u64 = 11;
const MANIFEST_ID: u64 = 12;
const FILE: &str = "AB Download Manager RS_9.0.0_x64-setup.exe";

struct Gh {
    port: u16,
    manifest: Vec<u8>,
    /// What the CDN serves for the installer.
    served: Vec<u8>,
    announced_size: u64,
    private: bool,
    /// (path, had Authorization header)
    seen: Mutex<Vec<(String, bool)>>,
}

fn installer() -> Vec<u8> {
    (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn payload(version: &str, bytes: &[u8]) -> ReleasePayload {
    ReleasePayload {
        app: APP_ID.into(),
        version: version.into(),
        target: update::current_target().into(),
        file: FILE.into(),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
        notes: "Bug fixes".into(),
        pub_date: 1,
    }
}

fn record(gh: &Gh, path: &str, headers: &HeaderMap) {
    gh.seen.lock().unwrap().push((path.to_string(), headers.contains_key(header::AUTHORIZATION)));
}

async fn latest(State(gh): State<Arc<Gh>>, headers: HeaderMap) -> Response {
    record(&gh, "latest", &headers);
    if gh.private && !headers.contains_key(header::AUTHORIZATION) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let body = serde_json::json!({
        "tag_name": "v9.0.0",
        "draft": false,
        "assets": [
            { "id": INSTALLER_ID, "name": FILE, "size": gh.announced_size },
            { "id": MANIFEST_ID, "name": "latest.json", "size": gh.manifest.len() },
        ]
    });
    ([(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

async fn asset(State(gh): State<Arc<Gh>>, Path((_o, _r, id)): Path<(String, String, u64)>, headers: HeaderMap) -> Response {
    record(&gh, &format!("asset{id}"), &headers);
    if gh.private && !headers.contains_key(header::AUTHORIZATION) {
        return StatusCode::NOT_FOUND.into_response();
    }
    assert_eq!(headers.get(header::ACCEPT).unwrap(), "application/octet-stream");
    match id {
        MANIFEST_ID => gh.manifest.clone().into_response(),
        // Like GitHub: redirect to a download host (a different host name here).
        INSTALLER_ID => Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, format!("http://localhost:{}/cdn/installer", gh.port))
            .body(axum::body::Body::empty())
            .unwrap(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn cdn(State(gh): State<Arc<Gh>>, headers: HeaderMap) -> Response {
    record(&gh, "cdn", &headers);
    gh.served.clone().into_response()
}

async fn serve(manifest: String, served: Vec<u8>, announced_size: u64, private: bool) -> (Arc<Gh>, Source) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let gh = Arc::new(Gh { port, manifest: manifest.into_bytes(), served, announced_size, private, seen: Mutex::default() });
    let app = Router::new()
        .route("/repos/{o}/{r}/releases/latest", get(latest))
        .route("/repos/{o}/{r}/releases/assets/{id}", get(asset))
        .route("/cdn/installer", get(cdn))
        .with_state(gh.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let source = Source {
        api_base: url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
        repo: "owner/repo".into(),
        token: private.then(|| "secret-token".to_string()),
    };
    (gh, source)
}

fn client() -> reqwest::Client {
    abdm_core::http::build_client(&ProxySettings { mode: ProxyMode::None, ..Default::default() }).unwrap()
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[42u8; 32])
}

#[tokio::test]
async fn finds_downloads_and_verifies_a_signed_update_from_a_private_repo() {
    let bytes = installer();
    let manifest = update::sign_manifest(&payload("9.0.0", &bytes), &key());
    let (gh, source) = serve(manifest, bytes.clone(), bytes.len() as u64, true).await;
    let c = client();
    let info = update::check(&c, &source, "0.3.0", &key().verifying_key()).await.unwrap().expect("newer version");
    assert_eq!(info.version, "9.0.0");
    assert_eq!(info.notes, "Bug fixes");

    let dir = tempfile::tempdir().unwrap();
    let path = update::download(&c, &source, &info, dir.path(), |_, _| {}).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    update::verify_file(&path, &info).unwrap();
    // The token goes to the API, but never to the download host after the redirect.
    let seen = gh.seen.lock().unwrap().clone();
    assert!(seen.iter().filter(|(p, _)| p != "cdn").all(|(_, auth)| *auth));
    assert!(seen.iter().any(|(p, auth)| p == "cdn" && !auth), "{seen:?}");

    // Same or older versions are not offered.
    assert!(update::check(&c, &source, "9.0.0", &key().verifying_key()).await.unwrap().is_none());
    assert!(update::check(&c, &source, "10.0.0", &key().verifying_key()).await.unwrap().is_none());

    // A file changed after download is refused.
    std::fs::write(&path, b"swapped").unwrap();
    assert!(update::verify_file(&path, &info).is_err());
}

#[tokio::test]
async fn private_repo_without_token_explains_what_to_do() {
    let bytes = installer();
    let manifest = update::sign_manifest(&payload("9.0.0", &bytes), &key());
    let (_gh, mut source) = serve(manifest, bytes.clone(), bytes.len() as u64, true).await;
    source.token = None;
    let err = update::check(&client(), &source, "0.3.0", &key().verifying_key()).await.unwrap_err();
    assert!(err.to_string().contains("token"), "{err}");
}

#[tokio::test]
async fn foreign_signatures_and_tampered_installers_are_refused() {
    let bytes = installer();
    // Signed by a different key (e.g. an attacker who took over the GitHub account).
    let forged = update::sign_manifest(&payload("9.0.0", &bytes), &SigningKey::from_bytes(&[1u8; 32]));
    let (_gh, source) = serve(forged, bytes.clone(), bytes.len() as u64, false).await;
    let err = update::check(&client(), &source, "0.3.0", &key().verifying_key()).await.unwrap_err();
    assert!(err.to_string().contains("not signed"), "{err}");

    // Correct manifest, but the download host serves different bytes of the same size.
    let manifest = update::sign_manifest(&payload("9.0.0", &bytes), &key());
    let mut evil = bytes.clone();
    evil[1000] ^= 0xff;
    let (_gh, source) = serve(manifest.clone(), evil, bytes.len() as u64, false).await;
    let c = client();
    let info = update::check(&c, &source, "0.3.0", &key().verifying_key()).await.unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let err = update::download(&c, &source, &info, dir.path(), |_, _| {}).await.unwrap_err();
    assert!(err.to_string().contains("signed hash"), "{err}");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "the bad file is deleted");

    // A bigger file than announced is cut off.
    let mut big = bytes.clone();
    big.extend_from_slice(&[0u8; 5000]);
    let (_gh, source) = serve(manifest.clone(), big, bytes.len() as u64, false).await;
    let info = update::check(&c, &source, "0.3.0", &key().verifying_key()).await.unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(update::download(&c, &source, &info, dir.path(), |_, _| {}).await.is_err());

    // The release's installer asset must match the signed size.
    let (_gh, source) = serve(manifest, bytes.clone(), bytes.len() as u64 + 1, false).await;
    assert!(update::check(&c, &source, "0.3.0", &key().verifying_key()).await.is_err());
}
