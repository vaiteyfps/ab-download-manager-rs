//! Video sites: looking at a page, and the helper programs yt-dlp and FFmpeg.

use super::DownloadManager;
use crate::Result;
use crate::media::{InstallProgress, MediaInfo, ToolsStatus};
use crate::model::ProxyMode;
use std::sync::Arc;
use url::Url;

impl DownloadManager {
    /// What a web page offers (its title and the qualities). Also keeps yt-dlp up to date, in
    /// the background.
    pub async fn probe_media(self: &Arc<Self>, link: &str) -> Result<MediaInfo> {
        let info = self.media_tools.probe(link, self.media_proxy().as_deref()).await;
        if self.settings().media.auto_update {
            let manager = Arc::clone(self);
            self.runtime.spawn(async move { manager.media_tools.update_if_due(&manager.client()).await });
        }
        info
    }

    /// Which helper programs are installed.
    pub fn media_tools_status(&self) -> ToolsStatus {
        self.media_tools.status()
    }

    /// Fetch, check and install yt-dlp and FFmpeg, or update yt-dlp.
    pub async fn install_media_tools(&self, progress: InstallProgress<'_>) -> Result<ToolsStatus> {
        self.media_tools.install_all(&self.client(), progress).await
    }

    /// Delete the helper programs.
    pub async fn uninstall_media_tools(&self) -> Result<()> {
        self.media_tools.uninstall().await
    }

    /// The proxy for yt-dlp, with its sign-in. Without one in the settings it connects directly
    /// or through the one in the environment.
    pub(super) fn media_proxy(&self) -> Option<String> {
        let proxy = self.settings().proxy;
        if proxy.mode != ProxyMode::Manual || proxy.url.is_empty() {
            return None;
        }
        let mut url = Url::parse(&proxy.url).ok()?;
        if !proxy.username.is_empty() {
            url.set_username(&proxy.username).ok()?;
            url.set_password(Some(proxy.password.as_str()).filter(|password| !password.is_empty())).ok()?;
        }
        Some(url.into())
    }
}
