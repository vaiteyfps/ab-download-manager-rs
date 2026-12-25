//! Extracting finished archives with Windows' own `tar.exe` (libarchive: zip, 7z, rar, tar and
//! `.tar.gz`, `.bz2`, `.xz`, `.zst`).
//!
//! An archive can come from anyone, so this happens in steps:
//! 1. It is listed first, and refused if a name in it is absolute, has a drive or stream (`:`)
//!    or climbs out with `..`, or if it holds too many entries.
//! 2. It is extracted into a new folder of its own (libarchive itself also refuses `..`,
//!    absolute names and writing through links). The free disk space is watched meanwhile, so
//!    an archive bomb cannot fill the disk.
//! 3. Every link that came out of it is deleted, and every file is marked as downloaded from
//!    the internet.
//! 4. The caller can check the files, and only then are they moved into place, under a name
//!    that is not taken. Nothing that exists is ever replaced.
//!
//! Links, and names that Windows or `tar.exe` cannot handle, are left out. The rest still
//! arrives, and the user is told what is missing.

mod extraction;
mod left_out;
mod names;
mod rar;
mod tar;

pub(crate) use extraction::{Extraction, clean_up, placed_before, work_dir};
pub use names::is_archive;
pub(crate) use tar::list;
#[cfg(feature = "media")]
pub(crate) use tar::pick;

use crate::files::{self, Origin};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

/// What came of extracting an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum ExtractResult {
    /// Where the contents are: a new folder, or the only file or folder the archive held.
    Extracted(PathBuf),
    /// Why nothing was extracted (the download itself is fine).
    Failed(String),
}

/// Extract the archive of download `id` into a hidden work folder next to it (steps 1 to 3
/// above). Stops when less than `min_free_space` bytes are left on the disk.
pub(crate) async fn unpack(
    archive: &Path,
    id: u64,
    min_free_space: u64,
    cancel: &CancellationToken,
    origin: Option<&Origin>,
) -> Result<Extraction, String> {
    let file = archive.to_path_buf();
    if blocking(move || rar::is_in_parts(&file)).await? {
        return Err(rar::IN_PARTS.to_owned());
    }
    list(archive).await?;
    let mut extraction = Extraction::prepare(archive, id).await?;
    let extracted = async {
        extraction.left_out = tar::extract(archive, extraction.temp(), min_free_space, cancel).await?;
        extraction.clean(origin).await
    };
    match extracted.await {
        Ok(()) => Ok(extraction),
        Err(why) => {
            extraction.discard().await;
            Err(why)
        }
    }
}

/// [`files::blocking`] for work that explains its failures itself.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    files::blocking(move || Ok(work())).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_saved_as_before() {
        for (result, saved) in [
            (ExtractResult::Extracted("a".into()), r#"{"result":"extracted","detail":"a"}"#),
            (ExtractResult::Failed("why".into()), r#"{"result":"failed","detail":"why"}"#),
        ] {
            assert_eq!(serde_json::to_string(&result).unwrap(), saved);
            assert_eq!(serde_json::from_str::<ExtractResult>(saved).unwrap(), result);
        }
    }

    /// With real archives, which `tar.exe` has to make first. Without it there is nothing to test.
    #[cfg(windows)]
    mod with_tar {
        use super::*;
        use crate::sys;
        use std::os::windows::fs::MetadataExt;
        use tempfile::TempDir;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

        /// A folder with an archive that holds `readme.txt` and `sub/data.bin`.
        fn folder_with(archive: &str) -> Option<TempDir> {
            let dir = tempfile::tempdir().unwrap();
            let contents = tempfile::tempdir().unwrap();
            std::fs::write(contents.path().join("readme.txt"), b"hello").unwrap();
            std::fs::create_dir(contents.path().join("sub")).unwrap();
            std::fs::write(contents.path().join("sub").join("data.bin"), b"12345").unwrap();
            let archive = dir.path().join(archive);
            let tar = sys::system_dir()?.join("tar.exe");
            let packed = sys::hidden_command(tar).arg("-acf").arg(archive).arg("-C").arg(contents.path()).arg(".").status().ok()?;
            assert!(packed.success());
            Some(dir)
        }

        fn files_in(folder: &Path) -> usize {
            std::fs::read_dir(folder).unwrap().count()
        }

        #[tokio::test]
        async fn archives_of_every_kind_are_extracted() {
            for (id, extension) in (1..).zip(["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"]) {
                let Some(dir) = folder_with(&format!("x.{extension}")) else { return };
                let origin = Origin { url: "https://example.com/get".into(), referrer: None };
                let archive = dir.path().join(format!("x.{extension}"));
                let extraction = unpack(&archive, id, 0, &CancellationToken::new(), Some(&origin)).await.unwrap();
                assert!(extraction.temp().starts_with(work_dir(dir.path(), id)));
                assert_eq!(std::fs::read(extraction.temp().join("readme.txt")).unwrap(), b"hello", "{extension}");

                let placed = extraction.place().await.unwrap();
                clean_up(dir.path(), id);
                assert_eq!(placed, dir.path().join("x"));
                assert_eq!(std::fs::read(placed.join("sub").join("data.bin")).unwrap(), b"12345", "{extension}");
                let mark = std::fs::read_to_string(placed.join("sub").join("data.bin:Zone.Identifier")).unwrap();
                assert!(mark.contains("ZoneId=3") && mark.contains("https://example.com/get"), "{mark}");
                assert_eq!(placed.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN, 0, "the user can see it");
                assert_eq!(files_in(dir.path()), 2, "{extension}: only the archive and its contents are left");
            }
        }

        #[tokio::test]
        async fn names_can_be_in_any_script() {
            let Some(dir) = folder_with("x.7z") else { return };
            let folder = dir.path().join("Übung 日本語 😀");
            std::fs::create_dir(&folder).unwrap();
            let archive = folder.join("فیلم 日本.7z");
            std::fs::rename(dir.path().join("x.7z"), &archive).unwrap();
            let extraction = unpack(&archive, 1, 0, &CancellationToken::new(), None).await.unwrap();
            assert_eq!(extraction.place().await.unwrap(), folder.join("فیلم 日本"));
        }

        /// Archives from Linux and macOS often hold links and names with a `:`.
        #[tokio::test]
        async fn what_cannot_be_created_is_left_out() {
            let dir = tempfile::tempdir().unwrap();
            // From such a list of files `tar.exe` makes an archive with anything in it.
            let list = "#mtree\nproj type=dir mode=0755\nproj/lib.so type=link link=lib.so.1 mode=0777\n\
                proj/File::Spec.3 type=file size=0 mode=0644\nproj/a.txt:stream type=file size=0 mode=0644\n";
            std::fs::write(dir.path().join("list"), list).unwrap();
            let Some(tar) = sys::system_dir().map(|system| system.join("tar.exe")).filter(|tar| tar.is_file()) else { return };
            let made = sys::hidden_command(tar).args(["-cf", "proj.tar", "@list"]).current_dir(dir.path()).status().unwrap();
            assert!(made.success());

            let extraction = unpack(&dir.path().join("proj.tar"), 1, 0, &CancellationToken::new(), None).await.unwrap();
            let why = extraction.place().await.unwrap_err();
            let place = dir.path().join("proj");
            let rest = format!("proj/lib.so (a link, or a name that Windows does not allow). Everything else is in {}", place.display());
            assert_eq!(why, rest);
            let mut names: Vec<_> = std::fs::read_dir(place).unwrap().map(|entry| entry.unwrap().file_name()).collect();
            names.sort();
            assert_eq!(names, ["File__Spec.3", "a.txt_stream"], "no hidden stream was made");
        }

        #[tokio::test]
        async fn what_cannot_be_extracted_leaves_nothing_behind() {
            let Some(dir) = folder_with("x.zip") else { return };
            let archive = dir.path().join("x.zip");
            let stop = CancellationToken::new();
            stop.cancel();
            assert_eq!(unpack(&archive, 1, 0, &stop, None).await.unwrap_err(), "stopped");
            assert_eq!(files_in(dir.path()), 1);

            let whole = std::fs::read(&archive).unwrap();
            std::fs::write(&archive, &whole[..whole.len() / 2]).unwrap();
            let why = unpack(&archive, 1, 0, &CancellationToken::new(), None).await.unwrap_err();
            assert!(why.starts_with("the archive could not be read: "), "{why}");
            std::fs::write(&archive, b"not a zip file at all").unwrap();
            let why = unpack(&archive, 1, 0, &CancellationToken::new(), None).await.unwrap_err();
            assert!(why.starts_with("the archive could not be read: "), "{why}");
            assert_eq!(files_in(dir.path()), 1);
        }

        /// The disk is looked at right away, before `tar.exe` can be done.
        #[tokio::test]
        async fn a_full_disk_stops_it() {
            let Some(dir) = folder_with("x.zip") else { return };
            let into = tempfile::tempdir().unwrap();
            let archive = dir.path().join("x.zip");
            let why = tar::extract(&archive, into.path(), u64::MAX, &CancellationToken::new()).await.unwrap_err();
            assert!(why.contains("the disk is almost full"), "{why}");
            // `tar.exe` has ended: nothing holds the folder any more.
            into.close().unwrap();
        }
    }
}
