//! The server: its addresses, and what the app has to do for each.

use crate::guard::{Guard, HEADLESS, PING, Refusal, guard};
use crate::recent::RecentRequests;
use crate::request::{AddDownloadsRequest, NewDownloadTask, parse_add_request, parse_task};
use axum::extract::{DefaultBodyLimit, State};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use serde::Serialize;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const MAX_BODY: usize = 1024 * 1024;

/// A queue of the app, as scripts see it.
#[derive(Debug, Clone, Serialize)]
pub struct ApiQueue {
    /// What scripts send as `queueId`.
    pub id: u64,
    /// Its name.
    pub name: String,
}

/// What the app does with the requests. Errors are short texts.
pub trait IntegrationHandler: Send + Sync + 'static {
    /// From the browser: show the links to the user, or add them right away if the request
    /// says so. An error only goes into the log.
    fn add_by_gui(&self, request: AddDownloadsRequest) -> Result<(), String>;

    /// The queues of the app.
    fn list_queues(&self) -> Vec<ApiQueue>;

    /// From a script: add this download without asking. An error is sent back.
    fn add_download(&self, task: NewDownloadTask) -> Result<(), String>;
}

/// How the server runs.
#[derive(Clone)]
pub struct ServerConfig {
    /// The port on 127.0.0.1; 0 = any free one.
    pub port: u16,
    /// The key that requests must have, where one is needed.
    pub api_key: String,
    /// Ask for the key on every request.
    pub api_key_enforced: bool,
    /// The requests that were here already. The app shares it with its other way in
    /// (`abdm://` links), so that one click is handled once.
    pub recent: Arc<RecentRequests>,
}

impl fmt::Debug for ServerConfig {
    /// Without the key, which does not belong in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig").field("port", &self.port).field("api_key_enforced", &self.api_key_enforced).finish_non_exhaustive()
    }
}

/// A running server. It ends when this is dropped, too.
#[derive(Debug)]
pub struct ServerHandle {
    /// Where it listens.
    pub addr: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl ServerHandle {
    /// Take no more requests, and wait until the current ones are answered.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// Listen on 127.0.0.1 until the result is stopped or dropped.
pub async fn start(config: ServerConfig, handler: Arc<dyn IntegrationHandler>) -> io::Result<ServerHandle> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).await?;
    let addr = listener.local_addr()?;
    let guard = Guard { port: addr.port(), api_key: config.api_key, api_key_enforced: config.api_key_enforced };
    let routes = routes(guard, Api { handler, recent: config.recent });
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        let server = axum::serve(listener, routes).with_graceful_shutdown(async {
            // Dropping the handle ends the wait, too.
            let _ = stopped.await;
        });
        if let Err(e) = server.await {
            tracing::error!("integration server stopped: {e}");
        }
    });
    tracing::info!("integration server listening on {addr}");
    Ok(ServerHandle { addr, stop, task })
}

/// What the answers are made from.
#[derive(Clone)]
struct Api {
    handler: Arc<dyn IntegrationHandler>,
    recent: Arc<RecentRequests>,
}

fn routes(checks: Guard, api: Api) -> Router {
    Router::new()
        .route(PING, post(ping))
        .route("/queues", get(queues))
        .route("/add", post(add))
        .route(HEADLESS, post(headless))
        .layer(middleware::from_fn_with_state(Arc::new(checks), guard))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(api)
}

async fn ping() -> &'static str {
    "pong"
}

async fn queues(State(api): State<Api>) -> Json<Vec<ApiQueue>> {
    Json(api.handler.list_queues())
}

async fn add(State(api): State<Api>, body: String) -> Result<&'static str, Refusal> {
    let request = parse_add_request(&body).map_err(Refusal::bad_request)?;
    let id = request.request_id.clone();
    if api.recent.first_time(id.as_deref())
        && let Err(e) = api.handler.add_by_gui(request)
    {
        api.recent.forget(id.as_deref());
        tracing::warn!("add from integration failed: {e}");
        return Err(Refusal::bad_request("could not add download"));
    }
    Ok("OK")
}

async fn headless(State(api): State<Api>, body: String) -> Result<&'static str, Refusal> {
    let task = parse_task(&body).map_err(Refusal::bad_request)?;
    api.handler.add_download(task).map_err(|e| {
        tracing::warn!("headless download failed: {e}");
        Refusal::bad_request(e)
    })?;
    Ok("OK")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_stays_out_of_logs() {
        let config = ServerConfig { port: 1, api_key: "hunter2".into(), api_key_enforced: true, recent: Arc::default() };
        assert!(!format!("{config:?}").contains("hunter2"));
    }
}
