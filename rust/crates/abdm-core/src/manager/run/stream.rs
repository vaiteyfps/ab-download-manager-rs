//! Downloading a video stream (HLS).

use super::{Run, forget_secrets};
use crate::filename::sanitize_file_name;
use crate::files;
use crate::hls::{self, HlsJob, Track};
use crate::retry::unless_stopped;
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Run {
    pub(super) async fn download_stream(&mut self) -> Result<()> {
        let request = self.request()?;
        let plan = hls::plan(&self.client, &request, self.item.hls_variant.as_deref());
        let tracks: Arc<[Track]> = unless_stopped(&self.cancel, Box::pin(plan)).await??.into();
        let container = tracks.first().map(Track::container).ok_or_else(|| Error::Hls("the stream is empty".into()))?;
        self.name_after(container).await?;

        let job = Arc::new(HlsJob {
            client: self.client.clone(),
            request,
            work_dir: self.item.stream_folder(),
            limits: self.limits.clone(),
            cancel: self.cancel.clone(),
            connections: self.connections(),
            max_retries: self.settings.max_retries,
            min_free_space: self.settings.min_free_space,
            progress: Arc::clone(&self.progress),
        });
        let result = Box::pin(job.download(&tracks)).await;
        // Kept for display while it is not running.
        let progress = self.progress.live().stream;
        self.change(|item| {
            item.hls_progress = (progress.segments > 0).then_some(progress);
            item.content_length = None;
        })?;
        result?;
        self.join(&job, &tracks).await
    }

    /// A stream is saved as `<name>.ts` or `<name>.mp4`, never under the name of its playlist.
    /// A new download also moves to the folder for videos.
    async fn name_after(&mut self, container: &'static str) -> Result<()> {
        let (manager, id, old, settings) = (Arc::clone(&self.manager), self.id, self.item.clone(), self.settings.clone());
        self.item = files::blocking(move || {
            let new = !old.stream_folder().exists();
            let folder = if new && old.auto_folder { settings.auto_folder_for(&format!("x.{container}")) } else { old.folder.clone() };
            std::fs::create_dir_all(&folder)?;
            let names = manager.names();
            let name = if new && !is_video(&old.name) {
                names.free(&folder, &sanitize_file_name(&format!("{}.{container}", old.stem())), Some(id))
            } else {
                old.name.clone()
            };
            Ok(manager.change_item(id, |item| {
                item.resume_support = Some(true);
                item.folder = folder;
                item.name = name;
            }))
        })
        .await??;
        Ok(())
    }

    /// Join the segments of each track into a file, and move the files into place.
    async fn join(&mut self, job: &HlsJob, tracks: &[Track]) -> Result<()> {
        let (work_dir, folder, margin) = (job.work_dir.clone(), self.item.folder.clone(), self.settings.min_free_space);
        files::blocking(move || Ok(files::ensure_space(&folder, size_of_files(&work_dir)?, margin))).await??;

        // Nothing is placed before every track is joined. If the sound failed after the video was
        // placed, the next try would save the video a second time.
        let mut joined = Vec::new();
        let mut size = 0;
        for (index, track) in tracks.iter().enumerate() {
            let name = match track.suffix {
                "" => self.item.name.clone(),
                suffix => sanitize_file_name(&format!("{}{suffix}.{}", self.item.stem(), track.container())),
            };
            let temp = self.item.folder.join(format!("{name}.abdm-part"));
            size += job.join(index, track, &temp).await?;
            joined.push((temp, name, track.url().to_string()));
        }
        let mut names = Vec::new();
        for (temp, name, url) in joined {
            names.push(self.place(temp, name, self.origin(url)).await?);
        }

        let files: Vec<PathBuf> = names.iter().map(|name| self.item.folder.join(name)).collect();
        self.change(|item| {
            // With a second file, the checks could not go on after a restart of the app.
            item.received = names.len() == 1;
            if let Some(video) = names.into_iter().next() {
                item.name = video;
            }
            item.content_length = Some(size);
            forget_secrets(item);
        })?;
        let work_dir = job.work_dir.clone();
        files::blocking(move || std::fs::remove_dir_all(work_dir)).await.ok();
        self.check(&files).await
    }
}

fn is_video(name: &str) -> bool {
    let extension = Path::new(name).extension();
    extension.is_some_and(|extension| ["ts", "mp4", "m4v", "mkv"].iter().any(|video| extension.eq_ignore_ascii_case(video)))
}

fn size_of_files(folder: &Path) -> std::io::Result<u64> {
    std::fs::read_dir(folder)?.map(|entry| Ok(entry?.metadata()?.len())).sum()
}
