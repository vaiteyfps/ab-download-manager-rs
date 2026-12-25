//! Files on the disk: moving finished ones into place without ever replacing anything,
//! marking where they came from, and checking for free space.

use crate::{Error, Result, http, sys};
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Do `work`, which waits for the disk, on a thread that is meant for waiting.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T> {
    Ok(tokio::task::spawn_blocking(work).await.map_err(io::Error::other)??)
}

/// Whether another program keeps us from a file. That is usually over in a moment: a virus scanner
/// or a backup reads it.
pub(crate) fn is_busy(error: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    cfg!(windows) && matches!(error.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION))
}

/// Do `work` with a file again and again for a second or two, as long as another program holds it.
pub(crate) fn patiently<T>(work: impl Fn() -> io::Result<T>) -> io::Result<T> {
    const TRIES: u32 = 15;
    const PAUSE: Duration = Duration::from_millis(100);
    for _ in 1..TRIES {
        match work() {
            Err(e) if is_busy(&e) => std::thread::sleep(PAUSE),
            result => return result,
        }
    }
    work()
}

/// Delete a file that the user wants to be gone. It may be gone already.
pub(crate) fn delete(path: &Path) -> io::Result<()> {
    match patiently(|| std::fs::remove_file(path)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Err(io::Error::new(e.kind(), format!("\"{name}\" could not be deleted: {e}")))
        }
        _ => Ok(()),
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
        // Writing the mark to a file that is not there would create it.
        if !cfg!(windows) || !file.is_file() {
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

    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_deleted_a_little_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.exe");
        std::fs::write(&path, b"x").unwrap();
        let reader = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let other = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(reader);
        });
        delete(&path).unwrap();
        other.join().unwrap();
        assert!(!path.exists());
        delete(&path).unwrap();
        let _reader = OpenOptions::new().write(true).create(true).truncate(false).share_mode(1).open(&path).unwrap();
        assert!(delete(&path).unwrap_err().to_string().starts_with("\"a.exe\" could not be deleted: "));
    }

    #[test]
    fn a_mark_does_not_create_a_file() {
        let file = tempfile::tempdir().unwrap().path().join("gone");
        Origin { url: "https://x.com/".into(), referrer: None }.mark(&file);
        assert!(!file.exists());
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
