//! Downloading a file over HTTP.

use super::{Run, forget_secrets};
use crate::checksum::Checksum;
use crate::files::{self, Origin};
use crate::model::{DownloadItem, Part, ProbeInfo, Settings};
use crate::retry::unless_stopped;
use crate::transfer::{Transfer, cover, initial_parts};
use crate::{Error, Result, http};
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Arc;

impl Run {
    pub(super) async fn download_file(&mut self) -> Result<()> {
        let request = self.request()?;
        let info = unless_stopped(&self.cancel, http::probe(&self.client, &request)).await??;
        let saved = self.saved_parts(&info).await?;
        self.record(&info).await?;

        let parts = self.prepare(&info, saved).await?;
        self.progress.parts.set(parts);
        if let Err(e) = self.manager.storage.save_parts(self.id, &self.progress.parts.list()) {
            tracing::warn!("could not save the progress of download {}: {e}", self.id);
        }
        let transfer = Arc::new(Transfer {
            client: self.client.clone(),
            request,
            file: self.item.temp_path(),
            size: info.content_length,
            resumable: info.resume_support,
            validator: info.validator(),
            connections: self.connections(),
            split: self.settings.dynamic_part_creation.then_some(self.settings.min_part_size),
            max_retries: self.settings.max_retries,
            min_free_space: self.settings.min_free_space,
            limits: self.limits.clone(),
            cancel: self.cancel.clone(),
            progress: Arc::clone(&self.progress),
        });
        transfer.run().await?;
        self.verify(info.content_length).await?;
        self.move_into_place(self.origin(info.final_url)).await
    }

    /// The saved progress, if there is any that can be used. Fails if it belongs to another
    /// version of the file.
    async fn saved_parts(&self, info: &ProbeInfo) -> Result<Option<Vec<Part>>> {
        let (manager, id, temp) = (Arc::clone(&self.manager), self.id, self.item.temp_path());
        let parts = files::blocking(move || Ok(if temp.exists() { manager.storage.load_parts(id) } else { Ok(None) })).await??;
        if parts.as_ref().is_some_and(|parts| parts.iter().any(|part| part.downloaded() > 0)) {
            let other_size = self.item.content_length.is_some() && self.item.content_length != info.content_length;
            let other_mark = matches!((&self.item.server_etag, &info.etag), (Some(old), Some(new)) if old != new);
            if other_size || other_mark {
                return Err(Error::FileChanged);
            }
        }
        Ok(parts)
    }

    /// Keep what the server said about the file. A new download also takes the name the server
    /// gives it (unless the user chose one), and moves to the folder for that kind of file.
    async fn record(&mut self, info: &ProbeInfo) -> Result<()> {
        let (manager, id, info, settings) = (Arc::clone(&self.manager), self.id, info.clone(), self.settings.clone());
        let old = self.item.clone();
        self.item = files::blocking(move || {
            let new = !old.temp_path().exists();
            let wanted = if old.name_is_fixed { &old.name } else { &info.suggested_name };
            let folder = if new && old.auto_folder { settings.auto_folder_for(wanted) } else { old.folder.clone() };
            let names = manager.names();
            let name = if new && !old.name_is_fixed { names.free(&folder, wanted, Some(id)) } else { old.name.clone() };
            Ok(manager.change_item(id, |item| {
                item.content_length = info.content_length;
                item.resume_support = Some(info.resume_support);
                item.server_etag = info.etag;
                item.server_last_modified = info.last_modified;
                item.folder = folder;
                item.name = name;
            }))
        })
        .await??;
        Ok(())
    }

    /// Get the temp file ready. Returns what there is to do.
    async fn prepare(&self, info: &ProbeInfo, saved: Option<Vec<Part>>) -> Result<Vec<Part>> {
        let (item, settings, connections) = (self.item.clone(), self.settings.clone(), self.connections());
        let (size, resumable) = (info.content_length, info.resume_support);
        files::blocking(move || {
            Ok(prepare(&item, &settings, size, saved.filter(|_| resumable))
                .map(|parts| parts.unwrap_or_else(|| initial_parts(size, resumable, connections, settings.min_part_size))))
        })
        .await?
    }

    /// Whether the whole file arrived, and is the one the user expects.
    async fn verify(&self, expected: Option<u64>) -> Result<()> {
        let got = self.progress.parts.downloaded();
        let temp = self.item.temp_path();
        match expected {
            Some(expected) if expected != got => return Err(Error::SizeMismatch { expected, got }),
            Some(_) => {}
            None => {
                // An earlier attempt may have left more than this one received.
                let temp = temp.clone();
                files::blocking(move || OpenOptions::new().write(true).open(temp)?.set_len(got)).await?;
            }
        }
        match &self.item.checksum {
            Some(checksum) => checksum.parse::<Checksum>()?.verify(&temp).await,
            None => Ok(()),
        }
    }

    /// Give the file its final name, then check it.
    async fn move_into_place(&mut self, origin: Option<Origin>) -> Result<()> {
        let (temp, name) = (self.item.temp_path(), self.item.name.clone());
        let name = self.place(temp, name, origin.clone()).await?;
        let size = self.progress.parts.downloaded();
        self.change(|item| {
            item.name = name;
            item.content_length = Some(size);
            item.received = true;
            forget_secrets(item);
        })?;
        self.check_and_extract(origin).await
    }
}

/// Check the free space and get the temp file ready. Returns the saved parts if the download
/// can go on with them, or `None` after a new, empty file was made.
fn prepare(item: &DownloadItem, settings: &Settings, size: Option<u64>, saved: Option<Vec<Part>>) -> Result<Option<Vec<Part>>> {
    std::fs::create_dir_all(&item.folder)?;
    let temp = item.temp_path();
    let space = |needed| files::ensure_space(&item.folder, needed, settings.min_free_space);
    if let (Some(parts), Some(size)) = (saved, size)
        && let Some(length) = usable_length(&temp, &parts, size)
    {
        space(size.saturating_sub(length))?;
        return Ok(Some(parts));
    }
    // `create_new` never follows a link that someone may have put there.
    files::remove_if_exists(&temp);
    if let Some(size) = size {
        space(size)?;
    }
    let file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    if let Some(size) = size.filter(|_| settings.preallocate) {
        file.set_len(size)?;
    }
    Ok(None)
}

/// The length of the temp file, if it holds everything that was recorded.
fn usable_length(temp: &Path, parts: &[Part], size: u64) -> Option<u64> {
    let length = temp.metadata().ok()?.len();
    let recorded = parts.iter().filter(|part| part.downloaded() > 0).map(|part| part.current).max().unwrap_or(0);
    (cover(parts, size) && (recorded..=size).contains(&length)).then_some(length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DownloadKind;

    #[test]
    fn a_temp_file_is_only_used_if_everything_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { min_free_space: 0, ..Settings::default() };
        let item = DownloadItem::new(1, DownloadKind::Http, "https://x.com/a".into(), dir.path().join("new"), "a".into());
        let length = || item.temp_path().metadata().unwrap().len();
        let half = vec![Part { from: 0, to: Some(99), current: 50 }];

        assert_eq!(prepare(&item, &settings, Some(100), Some(half.clone())).unwrap(), None, "there is no temp file yet");
        assert_eq!(length(), 100, "the space is reserved");
        assert_eq!(prepare(&item, &settings, Some(100), Some(half.clone())).unwrap(), Some(half.clone()));
        assert_eq!(prepare(&item, &settings, Some(200), Some(half.clone())).unwrap(), None, "another size");
        std::fs::write(item.temp_path(), [1; 49]).unwrap();
        assert_eq!(prepare(&item, &settings, Some(100), Some(half)).unwrap(), None, "a byte is missing");
        let no_reserve = Settings { preallocate: false, ..settings };
        assert_eq!(prepare(&item, &no_reserve, Some(100), None).unwrap(), None);
        assert_eq!(length(), 0);
    }
}
