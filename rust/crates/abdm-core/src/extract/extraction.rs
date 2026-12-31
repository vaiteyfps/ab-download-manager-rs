//! The work folder of an extraction, and moving its contents into place.

use super::left_out::LeftOut;
use super::{blocking, names};
use crate::filename::{HARMLESS, is_shown_by_explorer, numbered, sanitize_file_name};
use crate::files::{self, Origin};
use crate::sys;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

/// Names that are tried for the contents before giving up.
const MAX_ATTEMPTS: i64 = 999;
const EMPTY: &str = "the archive is empty";
/// Notes in the work folder under which name the contents are going to be.
const NOTE: &str = "placed";
/// The folder with the contents in the work folder.
const CONTENTS: &str = "out";
/// Says in the work folder what of the archive is not in the contents.
const MISSING: &str = "missing";

/// The hidden folder that the archive of download `id` is extracted into, in `folder`.
pub(crate) fn work_dir(folder: &Path, id: u64) -> PathBuf {
    folder.join(format!(".abdm-extract-{id}"))
}

/// What came of extracting the archive of download `id`, if a crash came right after its contents had
/// been moved into place: where they are, or what is missing of them.
pub(crate) fn placed_before(folder: &Path, id: u64) -> Option<Result<PathBuf, String>> {
    let work = work_dir(folder, id);
    let place = folder.join(std::fs::read_to_string(work.join(NOTE)).ok()?);
    let is_empty = std::fs::read_dir(work.join(CONTENTS)).map_or(true, |mut contents| contents.next().is_none());
    if !is_empty || !place.exists() {
        return None;
    }
    Some(match std::fs::read_to_string(work.join(MISSING)) {
        Ok(missing) => Err(incomplete(&missing, &place)),
        Err(_) => Ok(place),
    })
}

/// What to tell the user when something was left out. It counts as a failure, so that the archive is
/// not deleted.
fn incomplete(missing: &str, place: &Path) -> String {
    format!("{missing}. Everything else is in {}", place.display())
}

/// Delete the work folder of download `id`, once it is saved where the contents are.
pub(crate) fn clean_up(folder: &Path, id: u64) {
    let _ = std::fs::remove_dir_all(work_dir(folder, id));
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
    /// What of the archive is not in the contents.
    pub(super) left_out: LeftOut,
    /// The contents have been moved. The work folder with the note about it is still needed.
    is_placed: bool,
}

impl Extraction {
    /// Create an empty work folder for the archive of download `id`.
    pub(super) async fn prepare(archive: &Path, id: u64) -> Result<Self, String> {
        let folder = archive.parent().ok_or("no folder")?.to_path_buf();
        let name = names::folder_name(&archive.file_name().unwrap_or_default().to_string_lossy());
        let work = work_dir(&folder, id);
        let extraction = Self { contents: work.join(CONTENTS), work, folder, name, left_out: LeftOut::default(), is_placed: false };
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

    /// Delete every link and every file that no program could open, and mark the others with
    /// where they came from.
    pub(super) async fn clean(&mut self, origin: Option<&Origin>) -> Result<(), String> {
        let (contents, origin) = (self.contents.clone(), origin.cloned());
        let deleted = blocking(move || clean_folder(contents, origin.as_ref()).map_err(|e| e.to_string())).await?;
        self.left_out.add(deleted);
        Ok(())
    }

    /// Move the contents next to the archive: the only file or folder it held, or else a new
    /// folder that is named after it. Returns where they are. When that is saved, it is time to
    /// [`clean_up`]; after a crash before that, [`placed_before`] knows it.
    ///
    /// If something was left out, this is an error that says what, and where the rest is: the
    /// user has to know, and the archive must not be deleted.
    pub(crate) async fn place(self) -> Result<PathBuf, String> {
        blocking(move || {
            let mut extraction = self;
            let missing = extraction.left_out.describe();
            if let Some(missing) = &missing {
                std::fs::write(extraction.work.join(MISSING), missing).map_err(|e| e.to_string())?;
            }
            let place = match (extraction.move_into_place(), &missing) {
                (Err(why), Some(missing)) if why == EMPTY => return Err(missing.clone()),
                (result, _) => result?,
            };
            extraction.is_placed = true;
            missing.map_or_else(|| Ok(place.clone()), |missing| Err(incomplete(&missing, &place)))
        })
        .await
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
            [] => return Err(EMPTY.to_owned()),
            [only] => (only.path(), sanitize_file_name(&only.file_name().to_string_lossy())),
            _ => (self.contents.clone(), self.name.clone()),
        };
        let is_folder = source.is_dir();
        for attempt in 1..=MAX_ATTEMPTS {
            let free = match attempt {
                1 => name.clone(),
                _ if is_folder => format!("{name} ({attempt})"),
                _ => numbered(&name, attempt),
            };
            let target = self.folder.join(&free);
            if std::fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            // For `placed_before`.
            std::fs::write(self.work.join(NOTE), free).map_err(|e| e.to_string())?;
            match files::patiently(|| sys::rename_new(&source, &target)) {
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
        if !self.is_placed {
            let _ = std::fs::remove_dir_all(&self.work);
        }
    }
}

/// Delete every link in `folder` without following it, since it could lead anywhere on the PC,
/// and every file with a name that no program could open. Mark the other files. Returns the
/// names of what was deleted.
fn clean_folder(folder: PathBuf, origin: Option<&Origin>) -> io::Result<Vec<String>> {
    // This puts `\\?\` before the path. Without that, `notes.` would mean the file `notes`.
    let top = std::fs::canonicalize(&folder).unwrap_or(folder);
    let mut deleted = Vec::new();
    let mut folders = vec![top.clone()];
    while let Some(folder) = folders.pop() {
        sys::make_ordinary(&folder);
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            // Junctions are links as well. Other files with a "reparse point" are not: OneDrive, for
            // example, gives one to every file that it keeps in sync.
            if metadata.is_symlink() || !can_be_opened(&entry.file_name().to_string_lossy()) {
                delete(&path, &metadata)?;
                deleted.push(path.strip_prefix(&top).unwrap_or(&path).to_string_lossy().replace('\\', "/"));
            } else if metadata.is_dir() {
                folders.push(path);
            } else {
                let path = made_harmless(path)?;
                if let Some(origin) = origin {
                    origin.mark(&path);
                }
            }
        }
    }
    Ok(deleted)
}

/// Give a file that Windows Explorer would look into by itself a name with which it does not.
/// Returns where the file is.
fn made_harmless(file: PathBuf) -> io::Result<PathBuf> {
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !is_shown_by_explorer(&name) {
        return Ok(file);
    }
    for attempt in 1..=MAX_ATTEMPTS {
        let name = format!("{name}{HARMLESS}");
        let new = file.with_file_name(if attempt == 1 { name } else { numbered(&name, attempt) });
        match files::patiently(|| sys::rename_new(&file, &new)) {
            Ok(()) => return Ok(new),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Whether programs can open something with this name. Windows drops dots and spaces at the
/// end, and `nul` is a device.
fn can_be_opened(name: &str) -> bool {
    !name.ends_with(['.', ' ']) && !name.eq_ignore_ascii_case("nul")
}

/// Delete a file, a folder with everything in it, or a link but not what it leads to.
fn delete(path: &Path, metadata: &Metadata) -> io::Result<()> {
    if metadata.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path)) }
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
        clean_up(dir.path(), 7);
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

    /// A crash right before the contents get their final name, and right after that.
    #[tokio::test]
    async fn after_a_crash_the_contents_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name);
        let work = work_dir(dir.path(), 7);
        for files in [&["a.txt", "b.txt"][..], &["only.txt"]] {
            let extraction = extracted(dir.path(), "pack.zip", files).await;
            assert_eq!(placed_before(dir.path(), 7), None, "nothing has been moved yet");
            let place = extraction.place().await.unwrap();
            assert!(place.exists());
            assert_eq!(placed_before(dir.path(), 7), Some(Ok(place)));
            clean_up(dir.path(), 7);
            assert_eq!(placed_before(dir.path(), 7), None);
        }
        std::fs::create_dir_all(work.join(CONTENTS).join("half")).unwrap();
        std::fs::write(work.join(NOTE), "pack").unwrap();
        assert_eq!(placed_before(dir.path(), 7), None, "the crash came before the move");
        assert!(folder("pack").is_dir() && folder("only.txt").is_file());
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
        let mut extraction = extracted(dir.path(), "x.zip", &["a.txt"]).await;
        let link = extraction.temp().join("link");
        let made = sys::hidden_command("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        assert!(made.status.success() && link.join("mine.txt").exists());

        let origin = Origin { url: "https://example.com/x.zip".into(), referrer: None };
        extraction.clean(Some(&origin)).await.unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert_eq!(std::fs::read(outside.join("mine.txt")).unwrap(), b"mine", "what it pointed to is not");
        assert!(std::fs::read(outside.join("mine.txt:Zone.Identifier")).is_err());
        assert!(std::fs::read(extraction.temp().join("a.txt:Zone.Identifier")).is_ok());
        let why = extraction.place().await.unwrap_err();
        assert!(why.starts_with("link (a link") && why.ends_with("a.txt"), "{why}");
        assert!(dir.path().join("a.txt").exists(), "everything else arrives");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn explorer_ignores_a_desktop_ini_from_an_archive() {
        use std::os::windows::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let mut extraction = extracted(dir.path(), "x.zip", &["a.txt"]).await;
        let (top, inner) = (extraction.temp().to_path_buf(), extraction.temp().join("pictures"));
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(inner.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        for (folder, sign) in [(&inner, "+r"), (&top, "+s")] {
            assert!(sys::hidden_command("attrib.exe").arg(sign).arg(folder).status().unwrap().success());
            assert_ne!(std::fs::metadata(folder).unwrap().file_attributes() & 5, 0);
        }
        extraction.clean(None).await.unwrap();
        for folder in [&inner, &top] {
            assert_eq!(std::fs::metadata(folder).unwrap().file_attributes() & 5, 0);
        }
        assert!(inner.join("desktop.ini").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn explorer_does_not_look_into_files_from_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["Read me.lnk", "Read me.lnk.download", "a/b.SCF", "a/site.url", "a/url.txt"];
        let mut extraction = extracted(dir.path(), "x.zip", &files).await;
        let origin = Origin { url: "https://example.com/x.zip".into(), referrer: None };
        extraction.clean(Some(&origin)).await.unwrap();
        let place = extraction.place().await.unwrap();
        for (now, before) in [
            ("Read me.lnk.download", files[1]),
            ("Read me.lnk (2).download", files[0]),
            ("a/b.SCF.download", files[2]),
            ("a/site.url.download", files[3]),
            ("a/url.txt", files[4]),
        ] {
            assert_eq!(std::fs::read(place.join(now)).unwrap(), before.as_bytes(), "{now}");
            assert!(std::fs::read(place.join(format!("{now}:Zone.Identifier"))).is_ok(), "{now} is marked");
        }
        for gone in ["Read me.lnk", "a/b.SCF", "a/site.url"] {
            assert!(!place.join(gone).exists(), "{gone}");
        }
    }

    #[test]
    fn some_names_cannot_be_opened() {
        for name in ["a.txt", ".profile", "a. b", "null", "con.txt"] {
            assert!(can_be_opened(name), "{name}");
        }
        for name in ["notes.", "notes ", "NUL"] {
            assert!(!can_be_opened(name), "{name}");
        }
    }

    /// Otherwise, an archive that is to be deleted after it was extracted would be gone, and with it
    /// what is missing.
    #[tokio::test]
    async fn what_is_missing_is_still_known_after_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let mut extraction = extracted(dir.path(), "pack.zip", &["a.txt", "b.txt"]).await;
        extraction.left_out.add(vec!["link".to_owned()]);
        let why = extraction.place().await.unwrap_err();
        assert!(why.starts_with("link (") && why.contains("Everything else is in"), "{why}");
        assert_eq!(placed_before(dir.path(), 7), Some(Err(why)));
    }
}
