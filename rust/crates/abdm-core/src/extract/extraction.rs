//! The work folder of an extraction, and moving its contents into place.

use super::{blocking, names};
use crate::filename::{numbered, sanitize_file_name};
use crate::files::{self, Origin};
use crate::sys;
use std::io;
use std::path::{Path, PathBuf};

/// Names that are tried for the contents before giving up.
const MAX_ATTEMPTS: i64 = 999;

/// The hidden folder that the archive of download `id` is extracted into, in `folder`.
pub(crate) fn work_dir(folder: &Path, id: u64) -> PathBuf {
    folder.join(format!(".abdm-extract-{id}"))
}

/// The contents of an archive, waiting to be checked and moved into place. Until then they
/// are in a hidden work folder, which is deleted when this is dropped.
#[derive(Debug)]
pub(crate) struct Extraction {
    /// The hidden folder.
    work: PathBuf,
    /// The contents, in a folder inside of it. That one is not hidden: it can become the folder
    /// the user gets.
    contents: PathBuf,
    /// Where the archive is, and the contents will be.
    folder: PathBuf,
    /// The name of the contents' folder, if they need one.
    name: String,
}

impl Extraction {
    /// Create an empty work folder for the archive of download `id`.
    pub(super) async fn prepare(archive: &Path, id: u64) -> Result<Self, String> {
        let folder = archive.parent().ok_or("no folder")?.to_path_buf();
        let name = names::folder_name(&archive.file_name().unwrap_or_default().to_string_lossy());
        let work = work_dir(&folder, id);
        let extraction = Self { contents: work.join("out"), work, folder, name };
        blocking(move || extraction.create().map(|()| extraction)).await
    }

    fn create(&self) -> Result<(), String> {
        // From an extraction that a crash ended.
        if std::fs::symlink_metadata(&self.work).is_ok() {
            std::fs::remove_dir_all(&self.work).map_err(|e| format!("could not clear {}: {e}", self.work.display()))?;
        }
        std::fs::create_dir(&self.work)
            .and_then(|()| std::fs::create_dir(&self.contents))
            .map_err(|e| format!("could not create a folder for extracting: {e}"))?;
        sys::hide(&self.work);
        Ok(())
    }

    /// The folder with the contents.
    pub(crate) fn temp(&self) -> &Path {
        &self.contents
    }

    /// Delete every link, and mark every file with where it came from.
    pub(super) async fn clean(&self, origin: Option<&Origin>) -> Result<(), String> {
        let (contents, origin) = (self.contents.clone(), origin.cloned());
        blocking(move || clean_folder(contents, origin.as_ref()).map_err(|e| e.to_string())).await
    }

    /// Move the contents next to the archive: the only file or folder it held, or else a new
    /// folder that is named after it. Returns where they are.
    pub(crate) async fn place(self) -> Result<PathBuf, String> {
        blocking(move || self.move_into_place()).await
    }

    /// Delete the contents.
    pub(crate) async fn discard(self) {
        let _ = blocking(move || {
            drop(self);
            Ok(())
        })
        .await;
    }

    fn move_into_place(&self) -> Result<PathBuf, String> {
        let entries: Vec<_> = std::fs::read_dir(&self.contents).map_err(|e| e.to_string())?.flatten().collect();
        let (source, name) = match entries.as_slice() {
            [] => return Err("the archive is empty".to_owned()),
            [only] => (only.path(), sanitize_file_name(&only.file_name().to_string_lossy())),
            _ => (self.contents.clone(), self.name.clone()),
        };
        let is_folder = source.is_dir();
        for attempt in 1..=MAX_ATTEMPTS {
            let target = self.folder.join(match attempt {
                1 => name.clone(),
                _ if is_folder => format!("{name} ({attempt})"),
                _ => numbered(&name, attempt),
            });
            if std::fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            let moved = if is_folder { std::fs::rename(&source, &target) } else { files::move_no_clobber(&source, &target) };
            match moved {
                Ok(()) => return Ok(target),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("could not move the extracted files into place: {e}")),
            }
        }
        Err("no free name for the extracted files".to_owned())
    }
}

impl Drop for Extraction {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

/// Delete every link in `folder` without following it, since it could lead anywhere on the PC,
/// and mark every file.
fn clean_folder(folder: PathBuf, origin: Option<&Origin>) -> io::Result<()> {
    let mut folders = vec![folder];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let path = entry?.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            // Junctions are links as well. Other files with a "reparse point" are not: OneDrive, for
            // example, gives one to every file that it keeps in sync.
            if metadata.is_symlink() {
                std::fs::remove_dir(&path).or_else(|_| std::fs::remove_file(&path))?;
            } else if metadata.is_dir() {
                folders.push(path);
            } else if let Some(origin) = origin {
                origin.mark(&path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An extraction that put these files (paths with `/`) into its folder.
    async fn extracted(folder: &Path, archive: &str, files: &[&str]) -> Extraction {
        let extraction = Extraction::prepare(&folder.join(archive), 7).await.unwrap();
        for file in files {
            let path = extraction.temp().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file.as_bytes()).unwrap();
        }
        extraction
    }

    #[tokio::test]
    async fn contents_get_a_folder_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("pack")).unwrap();
        let placed = extracted(dir.path(), "pack.tar.gz", &["a.txt", "sub/b.txt"]).await.place().await.unwrap();
        assert_eq!(placed, dir.path().join("pack (2)"), "the folder that was there is not touched");
        assert_eq!(std::fs::read(placed.join("sub").join("b.txt")).unwrap(), b"sub/b.txt");
        assert!(!work_dir(dir.path(), 7).exists());
    }

    #[tokio::test]
    async fn a_single_file_or_folder_needs_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("only.txt"), b"mine").unwrap();
        let placed = extracted(dir.path(), "x.zip", &["only.txt"]).await.place().await.unwrap();
        assert_eq!(placed, dir.path().join("only (2).txt"));
        assert_eq!(std::fs::read(dir.path().join("only.txt")).unwrap(), b"mine");
        std::fs::create_dir(dir.path().join("Tool v1.2")).unwrap();
        let placed = extracted(dir.path(), "y.zip", &["Tool v1.2/run.txt"]).await.place().await.unwrap();
        assert_eq!(placed, dir.path().join("Tool v1.2 (2)"));
    }

    #[tokio::test]
    async fn nothing_is_left_of_a_failed_extraction() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(extracted(dir.path(), "x.zip", &[]).await.place().await.unwrap_err(), "the archive is empty");
        assert!(!work_dir(dir.path(), 7).exists());
        extracted(dir.path(), "x.zip", &["a", "b"]).await.discard().await;
        assert!(!work_dir(dir.path(), 7).exists());
        drop(extracted(dir.path(), "x.zip", &["a", "b"]).await);
        assert!(!work_dir(dir.path(), 7).exists());
        // What a crash left is cleared first.
        std::fs::create_dir(work_dir(dir.path(), 7)).unwrap();
        std::fs::write(work_dir(dir.path(), 7).join("old"), b"old").unwrap();
        let placed = extracted(dir.path(), "x.zip", &["new"]).await.place().await.unwrap();
        assert_eq!(placed, dir.path().join("new"));
    }

    /// A junction needs no special rights, unlike a symbolic link.
    #[cfg(windows)]
    #[tokio::test]
    async fn links_are_deleted_and_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("mine.txt"), b"mine").unwrap();
        let extraction = extracted(dir.path(), "x.zip", &["a.txt"]).await;
        let link = extraction.temp().join("link");
        let made = sys::hidden_command("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        assert!(made.status.success() && link.join("mine.txt").exists());

        let origin = Origin { url: "https://example.com/x.zip".into(), referrer: None };
        extraction.clean(Some(&origin)).await.unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert_eq!(std::fs::read(outside.join("mine.txt")).unwrap(), b"mine", "what it pointed to is not");
        assert!(std::fs::read(outside.join("mine.txt:Zone.Identifier")).is_err());
        assert!(std::fs::read(extraction.temp().join("a.txt:Zone.Identifier")).is_ok());
    }
}
