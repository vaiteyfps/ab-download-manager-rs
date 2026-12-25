//! A web server with one file, which misbehaves on request.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Response, StatusCode, header};
use axum::routing::get;
use futures_util::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How the server treats a link, given as query parameters of the link.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Behaviour {
    /// Always sends the whole file.
    no_ranges: bool,
    /// Does not say how large the file is.
    no_length: bool,
    /// Sends 16 KB every 5 milliseconds.
    slow: bool,
    /// The value of the `Content-Disposition` header.
    disposition: Option<String>,
    /// Marks the file with its version (`ETag`).
    versioned: bool,
    /// Breaks off in the middle of every nth transfer.
    flaky: Option<usize>,
    /// Refuses more connections than this...
    max: Option<usize>,
    /// ...with this status.
    refuse_with: Option<u16>,
    /// Remembers which ranges were asked for.
    record: bool,
    /// Refuses every request for a part of the file with this status.
    no_parts: Option<u16>,
}

pub(crate) struct Server {
    base: String,
    shared: Arc<Shared>,
}

struct Shared {
    file: Bytes,
    requests: AtomicUsize,
    version: AtomicUsize,
    sending: Arc<AtomicUsize>,
    refused: AtomicUsize,
    recorded: Mutex<Vec<(u64, u64)>>,
}

impl Server {
    pub(crate) async fn start(file: &[u8]) -> Self {
        let shared = Arc::new(Shared {
            file: Bytes::copy_from_slice(file),
            requests: AtomicUsize::new(0),
            version: AtomicUsize::new(1),
            sending: Arc::default(),
            refused: AtomicUsize::new(0),
            recorded: Mutex::default(),
        });
        let app = Router::new().route("/files/{name}", get(serve)).with_state(Arc::clone(&shared));
        Self { base: listen(app).await, shared }
    }

    /// A link to the file, with any name, and with its [`Behaviour`] after a `?`.
    pub(crate) fn link(&self, name: &str) -> String {
        format!("{}/files/{name}", self.base)
    }

    pub(crate) fn requests(&self) -> usize {
        self.shared.requests.load(Ordering::SeqCst)
    }

    /// How many connections were too many.
    pub(crate) fn refused(&self) -> usize {
        self.shared.refused.load(Ordering::SeqCst)
    }

    /// The publisher puts another version of the file on the server.
    pub(crate) fn change_file(&self) {
        self.shared.version.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn recorded_ranges(&self) -> Vec<(u64, u64)> {
        self.shared.recorded.lock().unwrap().clone()
    }
}

/// Serve on a free port. Returns the address.
pub(crate) async fn listen(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// Bytes that look random and are always the same.
pub(crate) fn bytes(count: usize) -> Vec<u8> {
    let mut x: u32 = 0x1234_5678;
    let next = |_| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..count).map(next).collect()
}

/// Counts a transfer for as long as it lasts.
struct Sending(Arc<AtomicUsize>);

impl Drop for Sending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn serve(State(shared): State<Arc<Shared>>, Query(behaviour): Query<Behaviour>, headers: HeaderMap) -> Response<Body> {
    let number = shared.requests.fetch_add(1, Ordering::SeqCst) + 1;
    let etag = format!("\"v{}\"", shared.version.load(Ordering::SeqCst));
    let asked = requested_range(&headers);
    if let Some(status) = behaviour.no_parts.filter(|_| asked.is_some()) {
        return Response::builder().status(status).body(Body::empty()).unwrap();
    }
    // With another version than the client knows, the whole new file is sent (RFC 9110).
    let outdated = behaviour.versioned && headers.get(header::IF_RANGE).is_some_and(|known| *known != *etag);
    let size = shared.file.len() as u64;
    let range = asked.filter(|_| !behaviour.no_ranges && !outdated).map(|(from, to)| (from, to.unwrap_or(size).min(size - 1)));
    // The link check asks for everything from the first byte on, and hangs up after the headers.
    let is_check = matches!(asked, Some((_, None)));

    let sending = Sending(Arc::clone(&shared.sending));
    let now = shared.sending.fetch_add(1, Ordering::SeqCst) + 1;
    if !is_check && behaviour.max.is_some_and(|max| now > max) {
        shared.refused.fetch_add(1, Ordering::SeqCst);
        return Response::builder().status(behaviour.refuse_with.unwrap()).body(Body::empty()).unwrap();
    }

    let (from, to) = range.unwrap_or((0, size - 1));
    if behaviour.record && !is_check {
        shared.recorded.lock().unwrap().push((from, to));
    }
    let mut response = Response::builder();
    if range.is_some() {
        response = response.status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{size}"));
    }
    if let Some(disposition) = behaviour.disposition {
        response = response.header(header::CONTENT_DISPOSITION, disposition);
    }
    if behaviour.versioned {
        response = response.header(header::ETAG, etag);
    }
    if !behaviour.no_length {
        response = response.header(header::CONTENT_LENGTH, to - from + 1);
    }
    let part = shared.file.slice(from as usize..=to as usize);
    let breaks_off = behaviour.flaky.is_some_and(|nth| number.is_multiple_of(nth)) && !is_check && part.len() > 64 * 1024;
    response.body(Body::from_stream(transfer(part, behaviour.slow, breaks_off, sending))).unwrap()
}

fn requested_range(headers: &HeaderMap) -> Option<(u64, Option<u64>)> {
    let (from, to) = headers.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?.split_once('-')?;
    Some((from.parse().unwrap(), to.parse().ok()))
}

fn transfer(mut part: Bytes, slow: bool, breaks_off: bool, sending: Sending) -> impl Stream<Item = io::Result<Bytes>> {
    const CHUNK: usize = 16 * 1024;
    let end = if breaks_off { part.len() / 2 } else { 0 };
    let chunks = std::iter::from_fn(move || {
        // It is dropped with this closure, at the end of the transfer.
        let _ = &sending;
        let chunk = part.split_to(part.len().min(CHUNK));
        let result = if part.len() >= end { Ok(chunk.clone()) } else { Err(io::Error::other("broken off for the test")) };
        (!chunk.is_empty()).then_some(result)
    });
    stream::iter(chunks).then(move |chunk| async move {
        if slow {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        chunk
    })
}
