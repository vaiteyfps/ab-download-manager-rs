//! Video-site downloads (yt-dlp): adding, running and the helper programs.

use super::*;
use crate::media::{MediaInfo, MediaItem, MediaJob, ToolsStatus};

impl DownloadManager {
    /// What a web page offers (title, qualities). Also keeps yt-dlp up to date in the background.
    pub async fn probe_media(self: &Arc<Self>, link: &str) -> Result<MediaInfo> {
        let info = self.media_tools.probe(link, self.media_proxy().as_deref()).await;
        if self.lock().settings.media.auto_update {
            let m = self.clone();
            self.rt.spawn(async move { m.media_tools.update_if_due(&m.client()).await });
        }
        info
    }

    pub fn media_tools_status(&self) -> ToolsStatus {
        self.media_tools.status()
    }

    /// Fetch, verify and install yt-dlp and FFmpeg (or update yt-dlp).
    pub async fn install_media_tools(&self, progress: crate::media::InstallProgress<'_>) -> Result<ToolsStatus> {
        self.media_tools.install_all(&self.client(), progress).await
    }

    pub async fn uninstall_media_tools(&self) -> Result<()> {
        self.media_tools.uninstall().await
    }

    /// yt-dlp gets the manual proxy (with its sign-in); otherwise it connects directly or
    /// through the proxy in the environment.
    fn media_proxy(&self) -> Option<String> {
        let p = self.lock().settings.proxy.clone();
        if p.mode != ProxyMode::Manual || p.url.is_empty() {
            return None;
        }
        let mut url = url::Url::parse(&p.url).ok()?;
        if !p.username.is_empty() {
            let _ = url.set_username(&p.username);
            let _ = url.set_password(Some(p.password.as_str()).filter(|s| !s.is_empty()));
        }
        Some(url.to_string())
    }

    pub(super) fn add_media(self: &Arc<Self>, req: NewDownload) -> Result<DownloadId> {
        let link = http::validate_link(&req.link)?.to_string();
        let format = req.media_format.unwrap_or_default();
        let title = req.media_title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "video".into());
        let name_is_fixed = req.name.as_deref().is_some_and(|n| !n.trim().is_empty());
        let raw_name = if name_is_fixed { req.name.clone().unwrap_or_default() } else { format!("{title}.{}", format.likely_extension()) };
        let id = {
            let mut inner = self.lock();
            let queue_id = req.queue_id.unwrap_or(MAIN_QUEUE_ID);
            if !inner.queues.contains_key(&queue_id) {
                return Err(Error::QueueNotFound(queue_id));
            }
            let name = sanitize_file_name(&raw_name);
            let folder = match &req.folder {
                Some(f) => validate_folder(f)?,
                None => inner.settings.auto_folder_for(&name),
            };
            let name = unique_name(&folder, &name, &|n| name_taken(&inner, &folder, n, None));
            let id = inner.next_id;
            inner.next_id += 1;
            let item = DownloadItem {
                id,
                link,
                headers: BTreeMap::new(),
                username: None,
                password: None,
                download_page: None,
                user_agent: None,
                folder,
                name,
                name_is_fixed,
                auto_folder: req.folder.is_none(),
                kind: DownloadKind::Media,
                hls_variant: None,
                hls_progress: None,
                content_length: None,
                resume_support: Some(true),
                server_etag: None,
                server_last_modified: None,
                date_added: now_millis(),
                start_time: None,
                last_try: None,
                complete_time: None,
                status: DownloadStatus::Added,
                error: None,
                connections: None,
                speed_limit: req.speed_limit,
                checksum: None,
                queue_id,
                scan: None,
                media: Some(MediaItem { format, title, downloaded: 0, total: None }),
                extract: Some(false),
                extracted: None,
            };
            inner.items.insert(id, item);
            inner.queues.get_mut(&queue_id).expect("checked").items.push(id);
            id
        };
        self.save_lists()?;
        self.emit(ManagerEvent::Changed(id));
        if req.start {
            self.start(id)?;
        }
        Ok(id)
    }

    pub(super) async fn execute_media(
        self: Arc<Self>,
        id: DownloadId,
        item: DownloadItem,
        settings: Settings,
        cancel: CancellationToken,
        shared: Arc<JobShared>,
    ) -> Result<()> {
        let media = item.media.clone().unwrap_or_default();
        let work = media_work_dir(&item);
        std::fs::create_dir_all(&work)?;
        crate::sys::hide(&work);
        ensure_space(&item.folder, media.total.unwrap_or(0).saturating_sub(media.downloaded), settings.min_free_space)?;
        shared.media.total.store(media.total.unwrap_or(0), Ordering::Relaxed);
        // yt-dlp has its own rate limit: the stricter of this download's and the global one.
        let rate = [item.speed_limit, self.speed_limit_now().limit].into_iter().filter(|v| *v > 0).min().unwrap_or(0);
        let proxy = self.media_proxy();
        let result = self
            .media_tools
            .download(MediaJob {
                url: &item.link,
                format: media.format,
                work_dir: &work,
                rate_limit: rate,
                proxy: proxy.as_deref(),
                progress: &shared.media,
                cancel: &cancel,
            })
            .await;
        // Keep the progress for display while paused.
        if let Some(m) = self.lock().items.get_mut(&id).and_then(|i| i.media.as_mut()) {
            let total = shared.media.total.load(Ordering::Relaxed);
            m.downloaded = shared.media.bytes.load(Ordering::Relaxed).max(m.downloaded);
            m.total = (total > 0).then_some(total).or(m.total);
        }
        shared.media.bytes.store(0, Ordering::Relaxed);
        let file = result?;

        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or(media.format.likely_extension()).to_ascii_lowercase();
        let base = if item.name_is_fixed {
            item.name.rsplit_once('.').map_or(item.name.as_str(), |(s, _)| s).to_string()
        } else {
            media.title.clone()
        };
        let wanted = sanitize_file_name(&format!("{base}.{ext}"));
        if settings.mark_of_the_web {
            mark_of_the_web(&file, &item.link, None);
        }
        let mut final_name = {
            let inner = self.lock();
            unique_name(&item.folder, &wanted, &|n| name_taken(&inner, &item.folder, n, Some(id)))
        };
        let mut attempts = 0;
        loop {
            match move_no_clobber(&file, &item.folder.join(&final_name)) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 20 => {
                    attempts += 1;
                    let inner = self.lock();
                    final_name = unique_name(&item.folder, &wanted, &|n| {
                        name_taken(&inner, &item.folder, n, Some(id)) || item.folder.join(n).exists()
                    });
                }
                Err(e) => return Err(e.into()),
            }
        }
        let final_path = item.folder.join(&final_name);
        let size = std::fs::metadata(&final_path).map(|m| m.len()).ok();
        if let Some(it) = self.lock().items.get_mut(&id) {
            it.name = final_name;
            it.content_length = size;
            if let Some(m) = it.media.as_mut() {
                m.downloaded = size.unwrap_or(m.downloaded);
                m.total = size;
            }
        }
        let _ = std::fs::remove_dir_all(&work);
        self.scan_files(id, &settings, &shared, &[final_path]).await
    }
}
