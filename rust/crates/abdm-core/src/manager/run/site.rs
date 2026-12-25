//! Downloading video or audio from a web page, through yt-dlp.

use super::Run;
use crate::filename::sanitize_file_name;
use crate::files;
use crate::media::{MediaItem, MediaJob};
use crate::retry::unless_stopped;
use crate::{Result, http, sys};
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Run {
    pub(super) async fn download_from_site(&mut self) -> Result<()> {
        self.learn_title().await?;
        let media = self.item.media.clone().unwrap_or_default();
        let work_dir = self.item.site_folder();
        self.prepare_site_folder(&media, work_dir.clone()).await?;
        self.progress.update(|live| live.site_total = media.total);

        let file = self.fetch(&media, &work_dir).await?;
        let name = self.name_of(&file, &media);
        let made = file.clone();
        let size = files::blocking(move || {
            files::sync(&made)?;
            Ok(made.metadata()?.len())
        })
        .await?;
        self.change(|item| {
            item.name = name;
            if let Some(media) = &mut item.media {
                (media.downloaded, media.total) = (size, Some(size));
            }
        })?;
        self.arrived(&file, None, size).await?;
        self.finish(self.origin(self.item.link.clone())).await
    }

    /// One of many links is added without looking at its page. Its file gets its name now.
    async fn learn_title(&mut self) -> Result<()> {
        let Some(media) = self.item.media.as_ref().filter(|media| media.title.is_empty()) else {
            return Ok(());
        };
        let extension = media.format.likely_extension();
        let page = unless_stopped(&self.cancel, self.manager.probe_media(&self.link_with_sign_in())).await??;
        // A slash in it does not lead into a folder.
        let title = page.title.replace(['/', '\\'], "_");
        let name = sanitize_file_name(&format!("{title}.{extension}"));
        self.change(|item| {
            if let Some(media) = &mut item.media {
                media.title = title;
            }
            if !item.name_is_fixed {
                item.name = name;
            }
        })
    }

    /// yt-dlp only takes a sign-in in the link, where it is not saved.
    fn link_with_sign_in(&self) -> String {
        http::with_sign_in(&self.item.link, self.item.username.as_deref(), self.item.password.as_deref())
    }

    async fn prepare_site_folder(&self, media: &MediaItem, work_dir: PathBuf) -> Result<()> {
        let missing = media.total.unwrap_or(0).saturating_sub(media.downloaded);
        let (folder, margin) = (self.item.folder.clone(), self.settings.min_free_space);
        files::blocking(move || {
            std::fs::create_dir_all(&work_dir)?;
            sys::hide(&work_dir);
            Ok(files::ensure_space(&folder, missing, margin))
        })
        .await?
    }

    /// Let yt-dlp do the work. Returns the finished file.
    async fn fetch(&mut self, media: &MediaItem, work_dir: &Path) -> Result<PathBuf> {
        let manager = Arc::clone(&self.manager);
        let proxy = manager.media_proxy();
        let link = self.link_with_sign_in();
        let result = manager
            .media_tools
            .download(MediaJob {
                url: &link,
                format: media.format,
                work_dir,
                // yt-dlp has only one limit: the stricter one of this download's and that for all.
                rate_limit: [self.item.speed_limit, manager.speed_limit_now().limit]
                    .into_iter()
                    .filter(|limit| *limit > 0)
                    .min()
                    .unwrap_or(0),
                proxy: proxy.as_deref(),
                progress: &self.progress,
                cancel: &self.cancel,
            })
            .await;
        // Kept for display while it is not running.
        let live = self.progress.live();
        self.change(|item| {
            if let Some(media) = &mut item.media {
                media.downloaded = media.downloaded.max(live.site_received);
                media.total = live.site_total.or(media.total);
            }
        })?;
        result
    }

    /// The name the user chose, or the title, with the extension the file really has.
    fn name_of(&self, file: &Path, media: &MediaItem) -> String {
        let extension = file.extension().and_then(|e| e.to_str()).unwrap_or(media.format.likely_extension()).to_ascii_lowercase();
        let base = if self.item.name_is_fixed { self.item.stem() } else { media.title.as_str() };
        sanitize_file_name(&format!("{base}.{extension}"))
    }
}
