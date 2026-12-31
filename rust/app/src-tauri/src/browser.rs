//! The browser extension: the local API it talks to, and what becomes of its links.

use crate::app::app;
use crate::incoming::Incoming;
use crate::{deeplink, notifications, ui};
use abdm_core::{IntegrationSettings, NewDownload};
use abdm_integration::{AddDownloadsRequest, ApiQueue, IntegrationHandler, NewDownloadTask, RecentRequests, ServerConfig, ServerHandle};
use std::io;
use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tauri::async_runtime::Mutex as AsyncMutex;
use tokio::net::TcpListener;

/// How often the app tries to get its port while another program has it.
const RETRY_EVERY: Duration = Duration::from_mins(1);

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
    /// Start the API. While another program has its port, tell the user once and try again and
    /// again. Runs as long as the app.
    pub(crate) async fn keep_open(&self) {
        self.restart().await;
        let mut told = self.status();
        told.tell();
        loop {
            tokio::time::sleep(RETRY_EVERY).await;
            self.retry().await;
            let now = self.status();
            // If it worked at the start, the user has changed something in the settings since, and
            // sees there what came of it.
            if matches!(told, BrowserStatus::Failed { .. }) && now != told {
                now.tell();
                told = now;
            }
        }
    }

    /// Start the API as the settings say, or stop it.
    pub(crate) async fn restart(&self) {
        self.open(&mut *self.server.lock().await).await;
    }

    /// Try again, if the extension cannot reach the app and that may have changed.
    pub(crate) async fn retry(&self) {
        let mut server = self.server.lock().await;
        if may_work_now(server.as_ref(), &self.status()).await {
            self.open(&mut server).await;
        }
    }

    /// The settings are read here, where only one can be: so the last change of them counts.
    async fn open(&self, server: &mut Option<ServerHandle>) {
        let status = listen(server, app().manager.settings().integration, Arc::clone(&self.recent)).await;
        let before = std::mem::replace(&mut *self.status.lock().unwrap_or_else(PoisonError::into_inner), status.clone());
        if before != status {
            tracing::info!("browser integration: {status:?}");
            ui::browser_status(status);
        }
    }

    pub(crate) fn status(&self) -> BrowserStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl BrowserStatus {
    pub(crate) fn port_warning(port: u16, why: &str) -> String {
        format!("Pause the extension. Another app could receive links and cookies. Port {port} is unavailable ({why}). Vaitex will retry.")
    }

    /// Tell the user if the extension cannot reach the app.
    fn tell(&self) {
        if let Self::Failed { port, why } = self {
            notifications::show("The browser extension cannot reach the app", Self::port_warning(*port, why));
        }
    }
}

/// End `server`, and start another one as the settings say.
async fn listen(server: &mut Option<ServerHandle>, settings: IntegrationSettings, recent: Arc<RecentRequests>) -> BrowserStatus {
    if let Some(running) = server.take() {
        running.stop().await;
    }
    if !settings.enabled {
        return BrowserStatus::Off;
    }
    let port = settings.port;
    let config = ServerConfig { port, api_key: settings.api_key, api_key_enforced: settings.api_key_enforced, recent };
    match abdm_integration::start(config, Arc::new(Api)).await {
        Ok(handle) => {
            let is_taken = handle.ipv6_is_taken;
            *server = Some(handle);
            if is_taken { BrowserStatus::Failed { port, why: TAKEN.into() } } else { BrowserStatus::Ready { port } }
        }
        Err(e) => BrowserStatus::Failed { port, why: explain(&e) },
    }
}

/// Why the app does not get its port, for the user.
fn explain(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::AddrInUse => "another program uses it".to_owned(),
        _ => error.to_string(),
    }
}

/// Whether it makes sense to try again. A server that listens, but not on `[::1]`, still serves some
/// browsers. So it is only started again once it can have both addresses.
async fn may_work_now(server: Option<&ServerHandle>, status: &BrowserStatus) -> bool {
    match (status, server) {
        (BrowserStatus::Failed { .. }, None) => true,
        (BrowserStatus::Failed { port, .. }, Some(_)) => TcpListener::bind((Ipv6Addr::LOCALHOST, *port)).await.is_ok(),
        _ => false,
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
    let (count, mut left_out) = (request.items.len(), request.left_out);
    let links: Vec<Incoming> = request.items.into_iter().filter_map(Incoming::from_source).collect();
    left_out.unusable += count - links.len();
    if links.len() < count {
        tracing::warn!("skipped {} unsupported links from the browser", count - links.len());
    }
    if links.is_empty() {
        return Err("no supported links".into());
    }
    // Several links come from a selection, with everything that was in it. The user is always asked
    // about them, as in the original app.
    // One link may be the new address of a download that waits for it. The windows know.
    if !request.options.silent_add || links.len() > 1 || ui::renew::waiting().is_some() {
        return ui::incoming(links, left_out).map_err(|e| e.to_string());
    }
    let start = request.options.silent_start;
    let mut add = |link: Incoming| app().manager.add(NewDownload { start, ..link.into_download() }).map(drop);
    links.into_iter().try_for_each(&mut add).map_err(|e| e.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::net::TcpStream;

    fn on(port: u16) -> IntegrationSettings {
        IntegrationSettings { port, ..IntegrationSettings::default() }
    }

    #[tokio::test]
    async fn the_port_is_taken_as_soon_as_it_is_free() {
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = other.local_addr().unwrap().port();
        let mut server = None;
        let status = listen(&mut server, on(port), Arc::default()).await;
        assert_eq!(status, BrowserStatus::Failed { port, why: "another program uses it".into() });
        assert!(BrowserStatus::port_warning(port, TAKEN).contains("links and cookies"));
        assert!(server.is_none() && may_work_now(server.as_ref(), &status).await);
        drop(other);
        let status = listen(&mut server, on(port), Arc::default()).await;
        assert_eq!(status, BrowserStatus::Ready { port });
        assert!(!may_work_now(server.as_ref(), &status).await, "there is nothing to improve");
        assert_eq!(listen(&mut server, IntegrationSettings { enabled: false, ..on(port) }, Arc::default()).await, BrowserStatus::Off);
        assert!(server.is_none() && !may_work_now(None, &BrowserStatus::Off).await);
    }

    #[tokio::test]
    async fn a_server_with_one_address_is_left_alone_until_it_can_have_both() {
        // Without IPv6 on this PC, there is nothing to test.
        let Ok(other) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else { return };
        let port = other.local_addr().unwrap().port();
        let mut server = None;
        let status = listen(&mut server, on(port), Arc::default()).await;
        assert_eq!(status, BrowserStatus::Failed { port, why: TAKEN.into() });
        assert!(!may_work_now(server.as_ref(), &status).await);
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_ok(), "it still listens");
        drop(other);
        assert!(may_work_now(server.as_ref(), &status).await);
        assert_eq!(listen(&mut server, on(port), Arc::default()).await, BrowserStatus::Ready { port });
    }

    #[test]
    fn a_selection_is_never_added_without_asking() {
        let json = r#"{"items":[{"link":"https://example.com/a.zip"},{"link":"https://example.com/"}],"options":{"silentAdd":true}}"#;
        assert!(receive(abdm_integration::parse_add_request(json).unwrap()).is_err(), "there is no window to ask in");
    }

    /// The extension then lets the browser download the link.
    #[test]
    fn a_link_is_not_taken_when_nobody_can_be_asked() {
        let json = r#"{"items":[{"link":"https://example.com/a.zip","type":"http"}]}"#;
        assert!(receive(abdm_integration::parse_add_request(json).unwrap()).is_err());
    }
}
