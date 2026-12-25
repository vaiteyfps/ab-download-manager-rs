//! The browser extension: the local API it talks to, and what becomes of its links.

use crate::app::app;
use crate::incoming::Incoming;
use crate::{deeplink, notifications, ui};
use abdm_core::NewDownload;
use abdm_integration::{AddDownloadsRequest, ApiQueue, IntegrationHandler, NewDownloadTask, RecentRequests, ServerConfig, ServerHandle};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tauri::async_runtime::Mutex as AsyncMutex;

/// Why the extension may not reach the app, although that listens. The other program gets the links
/// then, and the cookies that come with them.
const TAKEN: &str = "another program has it on [::1], where browsers look first";

/// The API for the extension.
#[derive(Default)]
pub(crate) struct Browser {
    server: AsyncMutex<Option<ServerHandle>>,
    status: Mutex<BrowserStatus>,
    /// The requests that arrived, over the API or as an `abdm://` link.
    recent: Arc<RecentRequests>,
}

/// Whether the extension can reach the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum BrowserStatus {
    /// It is turned off in the settings.
    #[default]
    Off,
    Ready {
        port: u16,
    },
    Failed {
        port: u16,
        why: String,
    },
}

impl Browser {
    /// Start the API as the settings say, or stop it.
    pub(crate) async fn restart(&self) {
        let mut server = self.server.lock().await;
        if let Some(running) = server.take() {
            running.stop().await;
        }
        let settings = app().manager.settings().integration;
        let port = settings.port;
        let status = if settings.enabled {
            let config = ServerConfig {
                port,
                api_key: settings.api_key,
                api_key_enforced: settings.api_key_enforced,
                recent: Arc::clone(&self.recent),
            };
            match abdm_integration::start(config, Arc::new(Api)).await {
                Ok(handle) => {
                    let is_taken = handle.ipv6_is_taken;
                    *server = Some(handle);
                    if is_taken { BrowserStatus::Failed { port, why: TAKEN.into() } } else { BrowserStatus::Ready { port } }
                }
                Err(e) => BrowserStatus::Failed { port, why: e.to_string() },
            }
        } else {
            BrowserStatus::Off
        };
        tracing::info!("browser integration: {status:?}");
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status.clone();
        ui::browser_status(status);
    }

    pub(crate) fn status(&self) -> BrowserStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// What the API does with a request.
struct Api;

impl IntegrationHandler for Api {
    fn add_by_gui(&self, request: AddDownloadsRequest) -> Result<(), String> {
        receive(request)
    }

    fn list_queues(&self) -> Vec<ApiQueue> {
        app().manager.queues().into_iter().map(|queue| ApiQueue { id: queue.id, name: queue.name }).collect()
    }

    fn add_download(&self, task: NewDownloadTask) -> Result<(), String> {
        let manager = &app().manager;
        let link = Incoming::from_source(task.download_source).ok_or("unsupported download")?;
        let queue = task.queue_id.filter(|_| task.start_queue);
        let mut download = NewDownload {
            folder: task.folder.map(PathBuf::from),
            queue_id: task.queue_id,
            start: task.start_download && queue.is_none(),
            ..link.into_download()
        };
        download.name = task.name.or(download.name);
        manager.add(download).map_err(|e| e.to_string())?;
        queue.map_or(Ok(()), |queue| manager.start_queue(queue)).map_err(|e| e.to_string())
    }
}

/// Show links to the user, or add them right away if the request says so. (The API only lets those
/// say that whom the user trusts.)
fn receive(request: AddDownloadsRequest) -> Result<(), String> {
    let count = request.items.len();
    let links: Vec<Incoming> = request.items.into_iter().filter_map(Incoming::from_source).collect();
    if links.len() < count {
        tracing::warn!("skipped {} unsupported links from the browser", count - links.len());
    }
    if links.is_empty() {
        return Err("no supported links".into());
    }
    if !request.options.silent_add {
        ui::incoming(links);
        return Ok(());
    }
    let start = request.options.silent_start;
    let downloads = links.into_iter().map(|link| NewDownload { start, ..link.into_download() }).collect();
    let added: Result<Vec<_>, _> = app().manager.add_all(downloads).into_iter().collect();
    added.map(drop).map_err(|e| e.to_string())
}

/// Somebody opened an `abdm://` link: the extension when it cannot reach the API, or a web page.
pub(crate) fn open_deep_link(link: &str) {
    let app = app();
    if !app.manager.settings().app.deep_links {
        tracing::warn!("ignored an abdm:// link: they are turned off in the settings");
        return;
    }
    let request = match deeplink::parse(link) {
        Ok(request) => request,
        Err(why) => {
            tracing::warn!("an abdm:// link is not valid: {why}");
            ui::show_main();
            notifications::show("Could not open the link", format!("This abdm:// link is not valid: {why}"));
            return;
        }
    };
    // The extension opens such a link when its request failed or took too long. If the request did
    // arrive, this is the same click once more.
    let id = request.request_id.clone();
    if !app.browser.recent.first_time(id.as_deref()) {
        tracing::info!("ignored an abdm:// link: its request has already arrived");
        return;
    }
    if let Err(why) = receive(request) {
        app.browser.recent.forget(id.as_deref());
        tracing::warn!("an abdm:// link was not used: {why}");
    }
}
