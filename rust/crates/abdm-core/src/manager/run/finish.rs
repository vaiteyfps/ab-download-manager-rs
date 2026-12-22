//! The last steps once a file is complete: its place, the virus scan and extracting.

use super::Run;
use crate::extract::{self, ExtractResult};
use crate::files::{self, Origin};
use crate::model::Activity;
use crate::retry::unless_stopped;
use crate::scan::ScanResult;
use crate::sync::read;
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

impl Run {
    /// If everything had arrived when the app was closed, only the last steps are left. Returns
    /// whether that was so.
    pub(super) async fn finish_received(&mut self) -> Result<bool> {
        if !self.item.received {
            return Ok(false);
        }
        let file = self.item.final_path();
        let size = files::blocking(move || Ok(file.metadata().ok().map(|file| file.len()))).await?;
        if size.is_none() || size != self.item.content_length {
            // It was moved or changed since: download it again.
            self.change(|item| item.received = false)?;
            return Ok(false);
        }
        self.check_and_extract(self.origin(self.item.link.clone())).await?;
        Ok(true)
    }

    /// Where a finished file comes from, if it is to be marked with that.
    pub(super) fn origin(&self, url: String) -> Option<Origin> {
        self.settings.mark_of_the_web.then(|| Origin { url, referrer: self.item.download_page.clone() })
    }

    /// Mark a finished file and move it into the download's folder as `name`, or under the next
    /// free name. Returns the name it got.
    pub(super) async fn place(&self, file: PathBuf, name: String, origin: Option<Origin>) -> Result<String> {
        let (manager, id, folder) = (self.manager.clone(), self.id, self.item.folder.clone());
        files::blocking(move || {
            if let Some(origin) = origin {
                origin.mark(&file);
            }
            Ok(manager.names().place(&file, &folder, &name, id))
        })
        .await?
    }

    /// Check the finished file for viruses and, if it is an archive, extract it.
    pub(super) async fn check_and_extract(&mut self, origin: Option<Origin>) -> Result<()> {
        let file = self.item.final_path();
        self.check(std::slice::from_ref(&file)).await?;
        if self.settings.extracts(self.item.extract, &self.item.name) {
            self.extract(file, origin).await?;
        }
        Ok(())
    }

    /// Check finished files for viruses. A threat fails the download. A file that could not be
    /// checked does not: the reason is shown with it.
    pub(super) async fn check(&mut self, files: &[PathBuf]) -> Result<()> {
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

    /// Scan files or folders; `None` if scanning is turned off.
    async fn scan(&self, files: &[PathBuf]) -> Result<Option<ScanResult>> {
        if !self.settings.scan_downloads {
            return Ok(None);
        }
        let Some(scanner) = read(&self.manager.scanner).clone() else {
            return Ok(Some(ScanResult::NotScanned("Microsoft Defender is not available on this PC".into())));
        };
        let before = self.progress.live().activity;
        self.set_activity(Activity::Scanning);
        let _slot = self.manager.scans.acquire().await;
        let mut result = ScanResult::Clean;
        for file in files {
            let scan = scanner.scan(file);
            // A scan can only be stopped if the download can go on from here later.
            let one = if self.item.received { unless_stopped(&self.cancel, scan).await? } else { scan.await };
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
        let result = self.unpack(&archive, origin.as_ref()).await;
        if self.cancel.is_cancelled() && result.is_err() {
            // It goes on with this step when the download is started again.
            return Err(Error::Cancelled);
        }
        let result = match result {
            Ok(place) => {
                if self.settings.extract.delete_archive {
                    files::blocking(move || {
                        files::remove_if_exists(&archive);
                        Ok(())
                    })
                    .await?;
                }
                ExtractResult::Extracted(place)
            }
            Err(e) => {
                tracing::warn!("download {}: not extracted: {e}", self.id);
                ExtractResult::Failed(e)
            }
        };
        self.change(|item| item.extracted = Some(result))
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
