//! The last steps once a file is complete: its final name, the virus scan and extracting.
//!
//! A crash at any point of this costs nothing. First it is saved that everything has arrived. A file
//! gets its final name in a single step, and a name that is not the planned one is saved before
//! that. So the list always knows where the file is, and nothing is downloaded or saved twice.

use super::{Run, forget_secrets};
use crate::extract::{self, ExtractResult};
use crate::files::{self, Origin};
use crate::model::{Activity, DownloadItem};
use crate::retry::unless_stopped;
use crate::scan::ScanResult;
use crate::sync::read;
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Another program (a virus scanner, a backup) may hold a finished file for a moment. It is tried
/// this many times to give it its final name...
const BUSY_TRIES: u32 = 40;
/// ...with this pause.
const BUSY_PAUSE: Duration = Duration::from_millis(250);

impl Run {
    /// If everything had arrived when the app was closed, only the last steps are left. Returns
    /// whether that was so.
    pub(super) async fn finish_received(&mut self) -> Result<bool> {
        if !self.item.received {
            return Ok(false);
        }
        let item = self.item.clone();
        let size = files::blocking(move || Ok(size_of_received(&item))).await?;
        if size.is_none() && matches!(self.item.extracted, Some(ExtractResult::Extracted(_))) {
            // An archive that was deleted, as the settings say, after it had been extracted.
            return Ok(true);
        }
        if size.is_none() || size != self.item.content_length {
            // It was moved or changed since: download it again.
            self.change(|item| {
                item.received = false;
                (item.arrived_as, item.sound) = (None, None);
            })?;
            return Ok(false);
        }
        self.finish(self.origin(self.item.link.clone())).await?;
        Ok(true)
    }

    /// Where a finished file comes from, if it is to be marked with that.
    pub(super) fn origin(&self, url: String) -> Option<Origin> {
        self.settings.mark_of_the_web.then(|| Origin { url, referrer: self.item.download_page.clone() })
    }

    /// Save that every byte has arrived and is flushed to the disk, before anything else happens.
    /// `file` is where it is until it gets its final name, `sound` the name for the sound of a
    /// stream that comes separately, and `size` that of both together.
    pub(super) async fn arrived(&mut self, file: &Path, sound: Option<String>, size: u64) -> Result<()> {
        let place = file.strip_prefix(&self.item.folder).unwrap_or(file).to_string_lossy().into_owned();
        self.change(|item| {
            item.received = true;
            item.arrived_as = Some(place);
            item.sound = sound;
            item.content_length = Some(size);
            forget_secrets(item);
        })?;
        self.save_now().await
    }

    /// Save the list, and wait until it is on the disk.
    async fn save_now(&self) -> Result<()> {
        let manager = Arc::clone(&self.manager);
        files::blocking(move || {
            manager.save_lists_or_log();
            Ok(())
        })
        .await
    }

    /// The last steps for everything that has arrived.
    pub(super) async fn finish(&mut self, origin: Option<Origin>) -> Result<()> {
        // The sound first: until the file itself has its name, the work folder with it is kept.
        if self.item.sound.is_some() {
            self.place(self.item.sound_temp_path(), true, origin.clone()).await?;
        }
        if self.item.arrived_as.is_some() {
            self.place(self.item.temp_path(), false, origin.clone()).await?;
            self.change(|item| item.arrived_as = None)?;
        }
        self.remove_work_folders().await?;
        let file = self.item.final_path();
        self.check(&[Some(file.clone()), self.item.sound_path()].into_iter().flatten().collect::<Vec<_>>()).await?;
        if self.settings.extracts(self.item.extract, &self.item.name) {
            self.extract(file, origin).await?;
        }
        Ok(())
    }

    /// Mark a file that has arrived, and give it its final name or the next free one.
    async fn place(&mut self, file: PathBuf, is_sound: bool, origin: Option<Origin>) -> Result<()> {
        let id = self.id;
        for tries in 1.. {
            let (manager, file, origin) = (Arc::clone(&self.manager), file.clone(), origin.clone());
            let placed = files::blocking(move || {
                if let Some(origin) = origin {
                    origin.mark(&file);
                }
                Ok(manager.names().place(id, &file, is_sound))
            });
            match placed.await? {
                Err(Error::Io(e)) if files::is_busy(&e) && tries < BUSY_TRIES => {
                    unless_stopped(&self.cancel, tokio::time::sleep(BUSY_PAUSE)).await?;
                }
                Err(e) => return Err(e),
                Ok(()) => break,
            }
        }
        self.item = self.manager.item(id).ok_or(Error::NotFound(id))?;
        Ok(())
    }

    async fn remove_work_folders(&self) -> Result<()> {
        let folders = [self.item.stream_folder(), self.item.site_folder()];
        files::blocking(move || {
            for folder in folders {
                let _ = std::fs::remove_dir_all(folder);
            }
            Ok(())
        })
        .await
    }

    /// Check finished files for viruses. A threat fails the download. A file that could not be
    /// checked does not: the reason is shown with it.
    async fn check(&mut self, files: &[PathBuf]) -> Result<()> {
        let Some(result) = self.scan(files).await? else {
            return Ok(());
        };
        self.change(|item| item.scan = Some(result.clone()))?;
        match result {
            ScanResult::Clean => Ok(()),
            ScanResult::NotScanned(why) => {
                tracing::warn!("download {} was not checked for viruses: {why}", self.id);
                Ok(())
            }
            ScanResult::Threat(name) => {
                let advice = if were_removed(files).await {
                    "Defender removed the file."
                } else {
                    "The file is still in the folder: delete it unless you are sure it is safe."
                };
                Err(Error::Threat(format!("Microsoft Defender found a threat in this file ({name}). {advice}")))
            }
        }
    }

    /// Scan files or folders; `None` if scanning is turned off. It can be stopped at any time: the
    /// download goes on from here when it is started again.
    async fn scan(&self, files: &[PathBuf]) -> Result<Option<ScanResult>> {
        if !self.settings.scan_downloads {
            return Ok(None);
        }
        let Some(scanner) = read(&self.manager.scanner).clone() else {
            return Ok(Some(ScanResult::NotScanned("Microsoft Defender is not available on this PC".into())));
        };
        let before = self.progress.live().activity;
        self.set_activity(Activity::Scanning);
        let _slot = unless_stopped(&self.cancel, self.manager.scans.acquire()).await?;
        let mut result = ScanResult::Clean;
        for file in files {
            let one = unless_stopped(&self.cancel, scanner.scan(file)).await?;
            if one != ScanResult::Clean {
                result = one;
            }
            if matches!(result, ScanResult::Threat(_)) {
                break;
            }
        }
        self.set_activity(before);
        Ok(Some(result))
    }

    /// Extract a finished archive next to it. This never fails the download; what came of it is
    /// shown with it.
    async fn extract(&mut self, archive: PathBuf, origin: Option<Origin>) -> Result<()> {
        self.set_activity(Activity::Extracting);
        let result = match self.extracted_before().await? {
            Some(result) => result,
            None => self.unpack(&archive, origin.as_ref()).await,
        };
        if self.cancel.is_cancelled() && result.is_err() {
            // It goes on with this step when the download is started again.
            return Err(Error::Cancelled);
        }
        if let Err(why) = &result {
            tracing::warn!("download {}: not extracted: {why}", self.id);
        }
        let is_unwanted = result.is_ok() && self.settings.extract.delete_archive;
        self.change(|item| item.extracted = Some(result.map_or_else(ExtractResult::Failed, ExtractResult::Extracted)))?;
        // Saved first: without the archive and the work folder, nothing else says that this is done.
        self.save_now().await?;
        let (folder, id) = (self.item.folder.clone(), self.id);
        files::blocking(move || {
            if is_unwanted {
                files::remove_if_exists(&archive);
            }
            extract::clean_up(&folder, id);
            Ok(())
        })
        .await
    }

    /// What came of extracting the archive, if a crash came after that.
    async fn extracted_before(&self) -> Result<Option<Result<PathBuf, String>>> {
        match &self.item.extracted {
            Some(ExtractResult::Extracted(place)) => return Ok(Some(Ok(place.clone()))),
            Some(ExtractResult::Failed(why)) => return Ok(Some(Err(why.clone()))),
            None => {}
        }
        let (folder, id) = (self.item.folder.clone(), self.id);
        files::blocking(move || Ok(extract::placed_before(&folder, id))).await
    }

    /// Returns where the files are.
    async fn unpack(&self, archive: &Path, origin: Option<&Origin>) -> Result<PathBuf, String> {
        let extraction = extract::unpack(archive, self.id, self.settings.min_free_space, &self.cancel, origin).await?;
        let why = match self.scan(&[extraction.temp().to_path_buf()]).await {
            Ok(Some(ScanResult::Threat(name))) => {
                format!("Microsoft Defender found a threat in the extracted files ({name}); they were deleted")
            }
            Ok(_) => return extraction.place().await,
            Err(e) => e.to_string(),
        };
        extraction.discard().await;
        Err(why)
    }
}

/// The size of everything that has arrived, wherever it is by now. `None` if something is missing.
fn size_of_received(item: &DownloadItem) -> Option<u64> {
    let size = |temp: Option<PathBuf>, file: PathBuf| {
        let waiting = temp.and_then(|temp| temp.metadata().ok());
        waiting.or_else(|| file.metadata().ok()).map(|file| file.len())
    };
    let sound = item.sound_path().map_or(Some(0), |file| size(Some(item.sound_temp_path()), file));
    let file = size(item.arrived_as.is_some().then(|| item.temp_path()), item.final_path());
    Some(file? + sound?)
}

/// Defender usually puts a dangerous file into quarantine within moments. Whether it did.
async fn were_removed(files: &[PathBuf]) -> bool {
    for _ in 0..10 {
        if files.iter().all(|file| !file.exists()) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    false
}
