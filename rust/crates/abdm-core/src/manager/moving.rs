//! Moving downloads to another folder, together with their files.

use super::state::is_same_folder;
use super::{DownloadManager, ManagerEvent, Names};
use crate::filename::validate_folder;
use crate::model::{DownloadId, DownloadItem, DownloadKind, DownloadStatus};
use crate::{Error, Result, files, sys};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A file that goes along with its download.
#[derive(Debug, Clone)]
struct Luggage {
    /// Where it is.
    from: PathBuf,
    what: What,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    /// The finished file.
    File,
    /// What there is of an unfinished one.
    Part,
    /// The sound of a stream, which has a name of its own.
    Sound,
}

/// Nothing else happens to a download while this exists.
struct Underway {
    manager: Arc<DownloadManager>,
    id: DownloadId,
}

impl Drop for Underway {
    fn drop(&mut self) {
        let queue = {
            let mut state = self.manager.state();
            state.moving.remove(&self.id);
            state.items.get(&self.id).map(|item| item.queue_id)
        };
        if let Some(queue) = queue {
            // It may have been its turn meanwhile.
            self.manager.advance_queue(queue);
        }
        self.manager.announce_idle(true);
    }
}

impl DownloadManager {
    /// Move a download to another folder, with its file. Nothing there is ever replaced: if the name is
    /// taken, the file gets the next free one. A download that runs stays where it is, and so does an
    /// unfinished video, because its many pieces belong to its folder.
    pub async fn move_to_folder(self: &Arc<Self>, id: DownloadId, folder: &Path) -> Result<()> {
        let folder = validate_folder(folder)?;
        {
            let mut state = self.state();
            if state.running.contains_key(&id) {
                return Err(Error::InvalidArgument("a download cannot be moved while it runs".into()));
            }
            if is_same_folder(&state.item_mut(id)?.folder, &folder) {
                return Ok(());
            }
            if !state.moving.insert(id) {
                return Err(Error::InvalidArgument("the download is being moved already".into()));
            }
        }
        let underway = Underway { manager: Arc::clone(self), id };
        files::blocking(move || Ok(underway.manager.carry(id, &folder, false))).await??;
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// `always_copy`: as if the folder were on another drive.
    fn carry(&self, id: DownloadId, folder: &Path, always_copy: bool) -> Result<()> {
        let item = self.item(id).ok_or(Error::NotFound(id))?;
        let luggage = luggage(&item)?;
        std::fs::create_dir_all(folder)?;
        if !always_copy {
            match self.names().relocate(id, folder, &luggage) {
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::CrossesDevices => {}
                result => {
                    result?;
                    self.save_lists_or_log();
                    return Ok(());
                }
            }
        }
        // To another drive, a file is copied under a name of the app first. So there is never half a file
        // that looks like a whole one, and the old one only goes when the list knows the new one.
        let sizes = luggage.iter().map(|file| file.from.metadata().map(|data| data.len())).sum::<io::Result<u64>>()?;
        files::ensure_space(folder, sizes, self.state().settings.min_free_space)?;
        let copies: Vec<Luggage> =
            (0..).zip(&luggage).map(|(n, file)| Luggage { from: folder.join(format!(".abdm-move-{id}-{n}")), ..*file }).collect();
        let result = luggage.iter().zip(&copies).try_for_each(|(file, copy)| {
            std::fs::copy(&file.from, &copy.from)?;
            files::sync(&copy.from)
        });
        if let Err(e) = result.map_err(Error::from).and_then(|()| self.names().relocate(id, folder, &copies)) {
            for copy in &copies {
                files::remove_if_exists(&copy.from);
            }
            return Err(e);
        }
        self.save_lists_or_log();
        luggage.iter().try_for_each(|file| files::delete(&file.from)).map_err(Error::from)
    }
}

/// The files of a download, or why it cannot be moved now.
fn luggage(item: &DownloadItem) -> Result<Vec<Luggage>> {
    if item.status == DownloadStatus::Completed {
        let file = Luggage { from: item.final_path(), what: What::File };
        if !file.from.is_file() {
            return Err(io::Error::other(format!("\"{}\" is no longer in its folder", item.name)).into());
        }
        let sound = item.sound_path().filter(|path| path.is_file()).map(|from| Luggage { from, what: What::Sound });
        return Ok([file].into_iter().chain(sound).collect());
    }
    let has_pieces = item.kind != DownloadKind::Http && (item.stream_folder().exists() || item.site_folder().exists());
    if item.received || has_pieces {
        return Err(Error::InvalidArgument("this download can be moved when it is finished".into()));
    }
    let part = item.temp_path();
    Ok(if part.is_file() { vec![Luggage { from: part, what: What::Part }] } else { Vec::new() })
}

impl Names<'_> {
    /// Give the files of a download their names in another folder, and tell the list. If one of them
    /// cannot get there, all of them stay where they are.
    fn relocate(&self, id: DownloadId, folder: &Path, luggage: &[Luggage]) -> Result<()> {
        let item = self.manager.item(id).ok_or(Error::NotFound(id))?;
        let (mut name, mut sound) = (None, item.sound.clone());
        let mut moved: Vec<(&Path, PathBuf)> = Vec::new();
        let go_back = |moved: &[(&Path, PathBuf)]| {
            for (from, to) in moved.iter().rev() {
                if let Err(e) = sys::rename_new(to, from) {
                    tracing::warn!("{} did not get back: {e}", to.display());
                }
            }
        };
        for file in luggage {
            let wanted = if file.what == What::Sound { item.sound.as_deref().unwrap_or_default() } else { &item.name };
            match self.put(id, folder, wanted, file) {
                Ok((given, place)) => {
                    moved.push((&file.from, place));
                    if file.what == What::Sound { sound = Some(given) } else { name = Some(given) }
                }
                Err(e) => {
                    go_back(&moved);
                    return Err(e);
                }
            }
        }
        let name = name.unwrap_or_else(|| self.free(folder, &item.name, Some(id)));
        let mut state = self.manager.state();
        match state.item_mut(id) {
            Ok(item) => {
                (item.name, item.sound) = (name, sound);
                (item.folder, item.auto_folder) = (folder.to_path_buf(), false);
                Ok(())
            }
            Err(e) => {
                drop(state);
                go_back(&moved);
                Err(e)
            }
        }
    }

    /// Returns the name that a file got, and where it is now.
    fn put(&self, id: DownloadId, folder: &Path, wanted: &str, file: &Luggage) -> Result<(String, PathBuf)> {
        const ATTEMPTS: usize = 20;
        for _ in 0..ATTEMPTS {
            let name = self.free(folder, wanted, Some(id));
            let place = folder.join(if file.what == What::Part { format!("{name}.abdm-part") } else { name.clone() });
            match files::patiently(|| sys::rename_new(&file.from, &place)) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                result => return Ok(result.map(|()| (name, place))?),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewDownload;
    use std::fs::{read, write};

    /// To another drive, files are copied. There is only one drive here, so this is asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_gets_to_another_drive() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        let manager = DownloadManager::open(dir.path().join("data")).unwrap();
        let request = NewDownload { link: "https://example.com/a.bin".into(), folder: Some(old.clone()), ..NewDownload::default() };
        let id = manager.add(request).unwrap();
        for folder in [&old, &new] {
            std::fs::create_dir_all(folder).unwrap();
        }
        write(old.join("a.bin"), b"mine").unwrap();
        write(new.join("a.bin"), b"theirs").unwrap();
        manager.state().item_mut(id).unwrap().status = DownloadStatus::Completed;

        manager.carry(id, &new, true).unwrap();
        let item = manager.item(id).unwrap();
        assert_eq!((item.folder.as_path(), item.name.as_str()), (new.as_path(), "a (1).bin"));
        assert_eq!(read(new.join("a (1).bin")).unwrap(), b"mine");
        assert_eq!(read(new.join("a.bin")).unwrap(), b"theirs", "nothing is replaced");
        assert!(!old.join("a.bin").exists(), "it is there only once");
        assert_eq!(std::fs::read_dir(&new).unwrap().count(), 2, "nothing else is left");

        // Somebody else has deleted it: the download stays as it is.
        std::fs::remove_file(new.join("a (1).bin")).unwrap();
        assert!(manager.carry(id, &old, true).unwrap_err().to_string().contains("no longer in its folder"));
        assert_eq!(manager.item(id).unwrap().folder, new);
    }
}
