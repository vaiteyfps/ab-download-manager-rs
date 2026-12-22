//! Files on the disk: moving finished ones into place without ever replacing anything,
//! marking where they came from, and checking for free space.

use crate::{Error, Result, http, sys};
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

/// Do `work`, which waits for the disk, on a thread that is meant for waiting.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T> {
    Ok(tokio::task::spawn_blocking(work).await.map_err(io::Error::other)??)
}

/// Rename `from` to `to`, failing with `AlreadyExists` instead of replacing `to`
/// (`std::fs::rename` silently overwrites).
pub(crate) fn move_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            let _ = std::fs::remove_file(from);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // File systems without hard links (FAT32 and exFAT USB drives, some network shares).
        Err(_) if to.exists() => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => std::fs::rename(from, to),
    }
}

/// Delete a file that may already be gone.
pub(crate) fn remove_if_exists(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!("could not delete {}: {e}", path.display());
    }
}

/// Write a file's data from the system's cache to the disk.
pub(crate) fn sync(path: &Path) -> io::Result<()> {
    OpenOptions::new().write(true).open(path)?.sync_data()
}

/// Fail early instead of filling the disk: `needed` more bytes plus a safety margin must fit.
pub(crate) fn ensure_space(folder: &Path, needed: u64, margin: u64) -> Result<()> {
    let needed = needed.saturating_add(margin);
    match sys::free_space(folder) {
        Some(available) if available < needed => Err(Error::DiskFull { needed, available }),
        _ => Ok(()),
    }
}

/// Where a file was downloaded from.
#[derive(Debug, Clone, Default)]
pub(crate) struct Origin {
    /// The address the file itself came from.
    pub(crate) url: String,
    /// The page with the link.
    pub(crate) referrer: Option<String>,
}

impl Origin {
    /// Tag a file as downloaded from the internet (the `Zone.Identifier` stream that browsers
    /// write), so that Windows SmartScreen and Office's Protected View check it before it is
    /// opened. Credentials and query strings are left out of the recorded addresses.
    pub(crate) fn mark(&self, file: &Path) {
        if !cfg!(windows) {
            return;
        }
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        if let Err(e) = std::fs::write(PathBuf::from(stream), self.zone_identifier()) {
            // Not supported on FAT32 and exFAT; the download itself is fine.
            tracing::debug!("could not mark {} as downloaded: {e}", file.display());
        }
    }

    fn zone_identifier(&self) -> String {
        let mut content = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
        for (name, url) in [("ReferrerUrl", self.referrer.as_deref()), ("HostUrl", Some(self.url.as_str()))] {
            if let Some(url) = url.and_then(http::redacted_url) {
                // Writing to a string cannot fail.
                let _ = write!(content, "{name}={url}\r\n");
            }
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (new, old) = (dir.path().join("new"), dir.path().join("old"));
        std::fs::write(&new, b"new").unwrap();
        std::fs::write(&old, b"old").unwrap();
        assert_eq!(move_no_clobber(&new, &old).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        std::fs::remove_file(&old).unwrap();
        move_no_clobber(&new, &old).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"new");
        assert!(!new.exists());
    }

    #[test]
    fn origins_do_not_tell_secrets() {
        let origin =
            Origin { url: "https://user:pw@example.com/a.zip?token=1#x".into(), referrer: Some("https://example.com/?session=2".into()) };
        assert_eq!(
            origin.zone_identifier(),
            "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.com/\r\nHostUrl=https://example.com/a.zip\r\n"
        );
    }

    #[test]
    fn space_is_checked() {
        if cfg!(windows) {
            assert!(ensure_space(&std::env::temp_dir(), 1, 0).is_ok());
            assert!(matches!(ensure_space(&std::env::temp_dir(), u64::MAX, 1), Err(Error::DiskFull { .. })));
        }
    }
}
