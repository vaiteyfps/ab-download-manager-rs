//! Downloading a video stream (HLS).

use super::Run;
use crate::filename::sanitize_file_name;
use crate::files;
use crate::hls::{self, HlsJob, Track};
use crate::retry::persistently;
use crate::{Error, Result};
use std::path::Path;
use std::sync::Arc;

impl Run {
    pub(super) async fn download_stream(&mut self) -> Result<()> {
        let request = self.request()?;
        let plan = || Box::pin(hls::plan(&self.client, &request, self.item.hls_variant.as_deref()));
        let tracks: Arc<[Track]> = persistently(&self.cancel, self.settings.max_retries, plan).await?.into();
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
            let wanted = if is_video(&old.name) { old.name.clone() } else { sanitize_file_name(&format!("{}.{container}", old.stem())) };
            let name = if new { names.free(&folder, &wanted, Some(id)) } else { old.name.clone() };
            let is_moved = (&name, &folder) != (&old.name, &old.folder);
            let item = manager.change_item(id, |item| {
                item.resume_support = Some(true);
                item.folder = folder;
                item.name = name;
            });
            if is_moved {
                // Saved before there is a work folder: from then on, the name on the list counts.
                manager.save_lists_or_log();
            }
            Ok(item)
        })
        .await??;
        Ok(())
    }

    /// Join the segments of each track into a file. Nothing gets its final name before every track
    /// is joined: if the sound failed after the video, the next try would save the video again.
    async fn join(&mut self, job: &HlsJob, tracks: &[Track]) -> Result<()> {
        let (work_dir, folder, margin) = (job.work_dir.clone(), self.item.folder.clone(), self.settings.min_free_space);
        files::blocking(move || Ok(files::ensure_space(&folder, size_of_files(&work_dir)?, margin))).await??;

        let (mut size, mut sound) = (0, None);
        for (index, track) in tracks.iter().enumerate() {
            let temp = if track.suffix.is_empty() {
                self.item.temp_path()
            } else {
                sound = Some(sanitize_file_name(&format!("{}{}.{}", self.item.stem(), track.suffix, track.container())));
                self.item.sound_temp_path()
            };
            size += job.join(index, track, &temp).await?;
        }
        self.arrived(&self.item.temp_path(), sound, size).await?;
        let origin = tracks.first().and_then(|track| self.origin(track.url().to_string()));
        self.finish(origin).await
    }
}

fn is_video(name: &str) -> bool {
    let extension = Path::new(name).extension();
    extension.is_some_and(|extension| ["ts", "mp4", "m4v", "mkv"].iter().any(|video| extension.eq_ignore_ascii_case(video)))
}

fn size_of_files(folder: &Path) -> std::io::Result<u64> {
    std::fs::read_dir(folder)?.map(|entry| Ok(entry?.metadata()?.len())).sum()
}
