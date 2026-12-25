//! The app's own data: settings, downloads, queues and progress, as JSON files that survive
//! a crash.
//!
//! Every file is written under another name first, flushed to the disk and then renamed over
//! the old one, so a crash or power cut leaves either the old or the new version, never half a
//! file. The previous version stays as `<name>.bak`: a file that cannot be read is set aside
//! and its backup is used, so the app always starts.

use crate::model::{DownloadId, DownloadItem, Part, Queue, Settings};
use crate::sync::lock;
use crate::{Error, Result, files, http, sys};
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The folder with the app's data.
#[derive(Debug, Clone)]
pub struct Storage {
    root: PathBuf,
    encrypted: Encrypted,
}

impl Storage {
    /// Use (and create, if needed) the data folder `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let storage = Self { root: root.into(), encrypted: Encrypted::default() };
        std::fs::create_dir_all(storage.parts_folder())?;
        restrict_permissions(&storage.root);
        remove_unfinished_writes(&storage.root);
        remove_unfinished_writes(&storage.parts_folder());
        remove_torrent_leftovers(&storage.root);
        Ok(storage)
    }

    /// The data folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The saved settings, or the defaults on a first start.
    pub fn load_settings(&self) -> Result<Settings> {
        let mut settings: Settings = read_json(&self.settings_file())?.unwrap_or_default();
        for secret in settings_secrets(&mut settings) {
            *secret = sys::unprotect(secret);
        }
        Ok(settings)
    }

    /// Save the settings; the secrets in them are encrypted for the Windows user first.
    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let mut settings = settings.clone();
        for secret in settings_secrets(&mut settings) {
            *secret = sys::protect(secret);
        }
        write_json(&self.settings_file(), &settings)
    }

    /// The saved downloads.
    pub fn load_downloads(&self) -> Result<Vec<DownloadItem>> {
        let entries: Vec<SavedDownload> = read_json(&self.downloads_file())?.unwrap_or_default();
        let mut items: Vec<DownloadItem> = entries.into_iter().filter_map(SavedDownload::into_item).collect();
        for item in &mut items {
            self.encrypted.unprotect(item_secrets(item));
            item.password.take_if(|p| p.is_empty());
        }
        Ok(items)
    }

    /// Save the downloads; passwords, cookies and the like are encrypted for the Windows user
    /// first.
    pub fn save_downloads(&self, items: &[DownloadItem]) -> Result<()> {
        let mut items = items.to_vec();
        self.encrypted.protect(items.iter_mut().flat_map(item_secrets));
        write_json(&self.downloads_file(), &items)
    }

    /// The saved queues.
    pub fn load_queues(&self) -> Result<Vec<Queue>> {
        Ok(read_json(&self.queues_file())?.unwrap_or_default())
    }

    /// Save the queues.
    pub fn save_queues(&self, queues: &[Queue]) -> Result<()> {
        write_json(&self.queues_file(), queues)
    }

    /// How far a download is.
    pub fn load_parts(&self, id: DownloadId) -> Result<Option<Vec<Part>>> {
        read_json(&self.parts_file(id))
    }

    /// Save how far a download is.
    pub fn save_parts(&self, id: DownloadId, parts: &[Part]) -> Result<()> {
        write_json(&self.parts_file(id), parts)
    }

    /// Forget how far a download is.
    pub fn delete_parts(&self, id: DownloadId) {
        let file = self.parts_file(id);
        // The backup too, or it would bring the old progress back.
        files::remove_if_exists(&backup_file(&file));
        files::remove_if_exists(&file);
    }

    fn settings_file(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    fn downloads_file(&self) -> PathBuf {
        self.root.join("downloads.json")
    }

    fn queues_file(&self) -> PathBuf {
        self.root.join("queues.json")
    }

    fn parts_folder(&self) -> PathBuf {
        self.root.join("parts")
    }

    fn parts_file(&self, id: DownloadId) -> PathBuf {
        self.parts_folder().join(format!("{id}.json"))
    }
}

// ------------------------------------------------------------------ secrets

fn settings_secrets(settings: &mut Settings) -> [&mut String; 3] {
    [&mut settings.integration.api_key, &mut settings.proxy.password, &mut settings.updates.token]
}

fn item_secrets(item: &mut DownloadItem) -> impl Iterator<Item = &mut String> {
    let headers = item.headers.iter_mut().filter(|(name, _)| http::is_secret_header(name)).map(|(_, value)| value);
    item.password.iter_mut().chain(headers)
}

/// The secrets of the downloads, with the encrypted form they are saved in. Encrypting takes Windows
/// a moment, and the list is saved often: what has not changed is not encrypted again.
#[derive(Clone, Default)]
struct Encrypted(Arc<Mutex<HashMap<String, String>>>);

impl fmt::Debug for Encrypted {
    /// Secrets do not belong in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Encrypted(..)")
    }
}

impl Encrypted {
    /// Encrypt all secrets there are, for the Windows user.
    fn protect<'a>(&self, secrets: impl Iterator<Item = &'a mut String>) {
        let mut known = lock(&self.0);
        let mut current: HashMap<String, String> = HashMap::new();
        for secret in secrets {
            let before = known.get(secret.as_str()).or_else(|| current.get(secret.as_str())).cloned();
            let encrypted = before.unwrap_or_else(|| sys::protect(secret));
            current.insert(std::mem::replace(secret, encrypted.clone()), encrypted);
        }
        *known = current;
    }

    /// Decrypt some secrets.
    fn unprotect<'a>(&self, secrets: impl Iterator<Item = &'a mut String>) {
        let mut known = lock(&self.0);
        for secret in secrets {
            let plain = sys::unprotect(secret);
            let saved = std::mem::replace(secret, plain.clone());
            // Not one from before there was encryption, or one that could not be decrypted.
            if saved != plain && !plain.is_empty() {
                known.insert(plain, saved);
            }
        }
    }
}

// ------------------------------------------------------------------ files from older versions

/// An entry of `downloads.json`. Torrents (until 0.7.0) are recognised and dropped; anything
/// else that cannot be read counts as damage, so that the backup is used.
enum SavedDownload {
    Item(Box<DownloadItem>),
    Torrent,
}

impl SavedDownload {
    fn into_item(self) -> Option<DownloadItem> {
        match self {
            Self::Item(item) => Some(*item),
            Self::Torrent => {
                tracing::info!("dropping a saved torrent (torrents were removed in 0.7.0; its files are kept)");
                None
            }
        }
    }
}

impl<'de> Deserialize<'de> for SavedDownload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entry = serde_json::Value::deserialize(deserializer)?;
        if entry.get("kind").and_then(serde_json::Value::as_str) == Some("Torrent") {
            return Ok(Self::Torrent);
        }
        serde_json::from_value(entry).map(Self::Item).map_err(D::Error::custom)
    }
}

/// The app's own torrent data from before 0.7.0: `.torrent` files, the list of peers and a
/// scratch folder. Downloaded files are elsewhere and are never touched.
fn remove_torrent_leftovers(root: &Path) {
    let _ = std::fs::remove_dir_all(root.join("torrents"));
    let _ = std::fs::remove_dir_all(root.join("torrent-tmp"));
    let _ = std::fs::remove_file(root.join("torrent-dht.json"));
}

// ------------------------------------------------------------------ JSON files

/// Read `path`, or its backup. A file that cannot be understood is renamed to
/// `<name>.corrupt-<time>` (to be rescued by hand) instead of stopping the app.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => return Ok(Some(value)),
            Err(e) => {
                tracing::error!("{}: {e}; setting the damaged file aside", path.display());
                let _ = std::fs::rename(path, sibling(path, &format!(".corrupt-{}", sys::now_millis())));
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        // Not damaged, but out of reach (locked by another program): report it, change nothing.
        Err(e) => return Err(Error::Storage(format!("{}: {e}", path.display()))),
    }
    let backup = std::fs::read(backup_file(path)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    if backup.is_some() {
        tracing::warn!("{}: using the backup", path.display());
    }
    Ok(backup)
}

/// Save `value` as the new version of `path`, and keep the current one as the backup.
pub(crate) fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let new = unfinished_file(path);
    let written = write_to_disk(&new, &bytes).and_then(|()| {
        keep_backup(path);
        files::patiently(|| std::fs::rename(&new, path))
    });
    written.inspect_err(|_| files::remove_if_exists(&new)).map_err(Error::from)
}

fn write_to_disk(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Make the current version of `path` its backup. It stays in place all the time: the backup
/// is a second name for it (or a copy, on file systems without hard links).
fn keep_backup(path: &Path) {
    let copy = unfinished_file(path);
    let copied = std::fs::hard_link(path, &copy).or_else(|_| std::fs::copy(path, &copy).map(drop));
    if copied.and_then(|()| std::fs::rename(&copy, backup_file(path))).is_err() {
        // Nothing to back up yet, or the backup is in use: the older one stays.
        let _ = std::fs::remove_file(&copy);
    }
}

fn backup_file(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

/// A name for a file that is being written: `.<name>.<process>.<number>.tmp`.
fn unfinished_file(path: &Path) -> PathBuf {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let mut name = OsStr::new(".").to_owned();
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}.{}.tmp", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
    path.with_file_name(name)
}

/// The path with `suffix` added to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

/// Delete what a crash left of files that were being written.
fn remove_unfinished_writes(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") && name.as_encoded_bytes().ends_with(b".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The data can contain passwords: keep it private to the user.
#[cfg(unix)]
fn restrict_permissions(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
}

/// On Windows, the user's app data folder is already closed to other users.
#[cfg(not(unix))]
fn restrict_permissions(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DownloadKind;

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn progress_is_saved_and_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        assert!(storage.load_parts(1).unwrap().is_none());
        storage.save_parts(1, &[Part::new(0, Some(9))]).unwrap();
        storage.save_parts(1, &[Part::new(0, Some(19))]).unwrap();
        assert_eq!(storage.load_parts(1).unwrap().unwrap(), [Part::new(0, Some(19))]);
        assert_eq!(names_in(&dir.path().join("parts")), ["1.json", "1.json.bak"]);
        // It does not come back from the backup.
        storage.delete_parts(1);
        storage.delete_parts(1);
        assert!(storage.load_parts(1).unwrap().is_none());
        assert!(names_in(&dir.path().join("parts")).is_empty());
    }

    #[test]
    fn a_damaged_file_never_stops_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let file = dir.path().join("queues.json");
        storage.save_queues(&[Queue::new(0, "first", 1)]).unwrap();
        storage.save_queues(&[Queue::new(0, "second", 1)]).unwrap();
        assert_eq!(storage.load_queues().unwrap()[0].name, "second");
        // Damaged: the previous version comes back, and the damaged file is kept aside.
        std::fs::write(&file, b"{not json").unwrap();
        assert_eq!(storage.load_queues().unwrap()[0].name, "first");
        assert!(names_in(dir.path()).iter().any(|n| n.starts_with("queues.json.corrupt-")));
        // Gone: the backup again.
        assert!(!file.exists());
        assert_eq!(storage.load_queues().unwrap()[0].name, "first");
        // Damaged, and no backup: start empty.
        std::fs::write(dir.path().join("downloads.json"), b"{not json").unwrap();
        assert!(storage.load_downloads().unwrap().is_empty());
    }

    #[test]
    fn what_a_crash_left_is_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".queues.json.1.2.tmp"), b"half").unwrap();
        std::fs::create_dir(dir.path().join("torrents")).unwrap();
        Storage::open(dir.path()).unwrap();
        assert_eq!(names_in(dir.path()), ["parts"]);
    }

    #[test]
    fn secrets_are_encrypted_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut item = DownloadItem::new(1, DownloadKind::Http, "https://x.com/a".into(), dir.path().into(), "a".into());
        item.password = Some("hunter2".into());
        item.headers = [("Cookie".into(), "session=1".into()), ("Accept".into(), "text/plain".into())].into();
        storage.save_downloads(&[item]).unwrap();
        let mut settings = Settings::default();
        settings.updates.token = "hunter2".into();
        storage.save_settings(&settings).unwrap();
        if cfg!(windows) {
            let saved = std::fs::read_to_string(dir.path().join("downloads.json")).unwrap()
                + &std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
            assert!(!saved.contains("hunter2") && !saved.contains("session=1"));
            assert!(saved.contains("text/plain"));
        }
        assert!(!format!("{storage:?}").contains("hunter2"));
        let back = storage.load_downloads().unwrap().remove(0);
        assert_eq!((back.password.as_deref(), back.headers["Cookie"].as_str()), (Some("hunter2"), "session=1"));
        assert_eq!(storage.load_settings().unwrap(), settings);
        // What has not changed is not encrypted again, also after a restart of the app.
        if cfg!(windows) {
            let saved = || std::fs::read(dir.path().join("downloads.json")).unwrap();
            let before = saved();
            storage.save_downloads(std::slice::from_ref(&back)).unwrap();
            assert!(saved() == before);
            let storage = Storage::open(dir.path()).unwrap();
            storage.save_downloads(&storage.load_downloads().unwrap()).unwrap();
            assert!(saved() == before);
            storage.save_downloads(&[DownloadItem { password: Some("another one".into()), ..back }]).unwrap();
            assert_eq!(storage.load_downloads().unwrap()[0].password.as_deref(), Some("another one"));
        }
    }

    #[test]
    fn torrents_from_older_versions_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let item = DownloadItem::new(1, DownloadKind::Http, "https://x.com/a".into(), dir.path().into(), "a".into());
        let mut torrent = serde_json::to_value(&item).unwrap();
        torrent["kind"] = "Torrent".into();
        let list = serde_json::to_vec(&vec![torrent, serde_json::to_value(&item).unwrap()]).unwrap();
        std::fs::write(dir.path().join("downloads.json"), list).unwrap();
        assert_eq!(storage.load_downloads().unwrap().len(), 1);
    }
}
