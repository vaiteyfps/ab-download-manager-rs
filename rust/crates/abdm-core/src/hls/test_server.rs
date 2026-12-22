//! A web server for the tests, which can be as unhelpful as real ones.

use crate::http::{RequestSpec, build_client};
use crate::model::{ProxyMode, ProxySettings};
use crate::sync::lock;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use reqwest::Client;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use url::Url;

/// A server with a few files.
#[derive(Default)]
pub(super) struct Server {
    /// Their names and what is in them.
    pub(super) files: Vec<(&'static str, Vec<u8>)>,
    /// It always sends the whole file.
    pub(super) ignores_ranges: bool,
    /// It refuses every request once before it answers.
    pub(super) busy_at_first: bool,
    /// The requests it has refused.
    pub(super) refused: Mutex<HashSet<String>>,
}

impl Server {
    /// Returns its address.
    pub(super) async fn start(self) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let routes = Router::new().route("/{name}", get(answer)).with_state(Arc::new(self));
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        Url::parse(&url).unwrap()
    }
}

async fn answer(State(server): State<Arc<Server>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    let range = headers.get(header::RANGE).map(|range| range.to_str().unwrap());
    if server.busy_at_first && lock(&server.refused).insert(format!("{name} {range:?}")) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Some((_, file)) = server.files.iter().find(|(file, _)| *file == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match range {
        Some(range) if !server.ignores_ranges => {
            let (from, to) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            let range = from.parse::<usize>().unwrap()..=to.parse::<usize>().unwrap();
            (StatusCode::PARTIAL_CONTENT, file[range].to_vec()).into_response()
        }
        _ => file.clone().into_response(),
    }
}

/// A client that connects directly, whatever the settings of this PC are.
pub(super) fn client() -> Client {
    build_client(&ProxySettings { mode: ProxyMode::None, ..ProxySettings::default() }).unwrap()
}

/// A request without cookies or a sign-in.
pub(super) fn request(url: &Url) -> RequestSpec {
    RequestSpec::new(url.as_str(), &BTreeMap::new()).unwrap()
}
