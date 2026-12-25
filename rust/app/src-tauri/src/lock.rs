//! Keeps a second copy of the app away from the data of the first.
//!
//! Usually a second start only shows the window of the first copy, and ends. But a copy that runs as
//! administrator cannot be found by one that does not. Both would then write the same files, and
//! each would undo what the other has saved.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

/// The file in the data folder that the app holds open. It is empty, and it stays when the app
/// ends. What counts is only whether somebody has it open, so a crash never locks the app out.
const FILE: &str = "app.lock";
/// A copy that is just ending has it a moment longer, and a virus scanner may look into it.
const PATIENCE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(50);

/// Another copy of the app uses the data.
#[derive(Debug, thiserror::Error)]
#[error("It is already running, perhaps as administrator. Look for its icon in the notification area.")]
pub(crate) struct AlreadyRunning;

/// The data belongs to this copy of the app as long as this lives.
#[derive(Debug)]
pub(crate) struct DataLock {
    /// `None` if the file could not be used.
    _file: Option<File>,
}

impl DataLock {
    /// Take the data in `folder` for this copy of the app.
    pub(crate) fn take(folder: &Path) -> Result<Self, AlreadyRunning> {
        Ok(Self { _file: take_within(PATIENCE, folder)? })
    }
}

/// Take the file, or wait for it for at most `patience`. `None` if it cannot be used.
fn take_within(patience: Duration, folder: &Path) -> Result<Option<File>, AlreadyRunning> {
    let deadline = Instant::now() + patience;
    loop {
        match hold(folder) {
            Ok(file) => return Ok(Some(file)),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                if Instant::now() >= deadline {
                    return Err(AlreadyRunning);
                }
                thread::sleep(PAUSE);
            }
            // The app must start anyway. If the folder cannot be used at all, the engine says so.
            Err(e) => {
                tracing::warn!("the data folder is not locked: {e}");
                return Ok(None);
            }
        }
    }
}

/// Open the file, so that nobody else can as long as the result is kept.
fn hold(folder: &Path) -> io::Result<File> {
    std::fs::create_dir_all(folder)?;
    OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(folder.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn only_one_copy_gets_the_data() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("made at the first start");
        let first = take_within(NOW, &folder).unwrap();
        assert!(first.is_some() && take_within(NOW, &folder).is_err());
        // The file is still there, as after a crash, and does not matter.
        drop(first);
        assert!(folder.join(FILE).is_file());
        assert!(take_within(NOW, &folder).unwrap().is_some());
    }

    #[test]
    fn a_copy_that_is_ending_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let first = take_within(NOW, dir.path()).unwrap();
        let ending = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(first);
        });
        assert!(take_within(Duration::from_secs(20), dir.path()).unwrap().is_some());
        ending.join().unwrap();
    }

    #[test]
    fn a_folder_that_cannot_be_locked_does_not_stop_the_app() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), b"").unwrap();
        assert!(take_within(NOW, &dir.path().join("file")).unwrap().is_none());
    }
}
