//! Crash-safe JSON persistence.
//!
//! Every file is written to a temporary file in the same folder, flushed to disk and then
//! renamed over the old one, so a crash or power loss leaves either the old or the new
//! version, never a half-written file. The previous version is kept as `<name>.bak`: if a file
//! is ever unreadable it is set aside and the backup is used, so the app always starts.

use crate::model::{DownloadId, DownloadItem, Part, Queue, Settings};
use crate::{http, sys, Error, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Storage {
    root: PathBuf,
}

impl Storage {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(root.join("parts"))?;
        remove_stale_temp_files(&root);
        remove_stale_temp_files(&root.join("parts"));
        restrict_permissions(&root);
        remove_torrent_leftovers(&root);
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    // Secrets (API key, proxy password, download passwords, cookie / auth headers) are
    // encrypted with the Windows user's DPAPI key before they touch the disk.

    pub fn load_settings(&self) -> Result<Settings> {
        let mut s: Settings = read_json(&self.root.join("settings.json"))?.unwrap_or_default();
        s.integration.api_key = sys::unprotect(&s.integration.api_key);
        s.proxy.password = sys::unprotect(&s.proxy.password);
        s.updates.token = sys::unprotect(&s.updates.token);
        Ok(s)
    }
    pub fn save_settings(&self, s: &Settings) -> Result<()> {
        let mut s = s.clone();
        s.integration.api_key = sys::protect(&s.integration.api_key);
        s.proxy.password = sys::protect(&s.proxy.password);
        s.updates.token = sys::protect(&s.updates.token);
        write_json(&self.root.join("settings.json"), &s)
    }

    pub fn load_downloads(&self) -> Result<Vec<DownloadItem>> {
        let saved: Vec<Saved> = read_json(&self.root.join("downloads.json"))?.unwrap_or_default();
        let mut items: Vec<DownloadItem> = saved
            .into_iter()
            .filter_map(|s| match s {
                Saved::Item(i) => Some(*i),
                Saved::Torrent => {
                    tracing::info!("dropping a saved torrent download (torrent support was removed; its files are kept)");
                    None
                }
            })
            .collect();
        for i in &mut items {
            map_secrets(i, sys::unprotect);
        }
        Ok(items)
    }
    pub fn save_downloads(&self, items: &[DownloadItem]) -> Result<()> {
        let mut items = items.to_vec();
        for i in &mut items {
            map_secrets(i, sys::protect);
        }
        write_json(&self.root.join("downloads.json"), &items)
    }

    pub fn load_queues(&self) -> Result<Vec<Queue>> {
        Ok(read_json(&self.root.join("queues.json"))?.unwrap_or_default())
    }
    pub fn save_queues(&self, q: &[Queue]) -> Result<()> {
        write_json(&self.root.join("queues.json"), &q)
    }

    fn parts_path(&self, id: DownloadId) -> PathBuf {
        self.root.join("parts").join(format!("{id}.json"))
    }
    pub fn load_parts(&self, id: DownloadId) -> Result<Option<Vec<Part>>> {
        read_json(&self.parts_path(id))
    }
    pub fn save_parts(&self, id: DownloadId, parts: &[Part]) -> Result<()> {
        write_json(&self.parts_path(id), &parts)
    }
    pub fn delete_parts(&self, id: DownloadId) -> Result<()> {
        // The backup too, or it would bring finished progress back.
        let _ = std::fs::remove_file(backup_path(&self.parts_path(id)));
        match std::fs::remove_file(self.parts_path(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

fn map_secrets(item: &mut DownloadItem, f: fn(&str) -> String) {
    if let Some(p) = &item.password {
        item.password = Some(f(p)).filter(|p| !p.is_empty());
    }
    for (k, v) in item.headers.iter_mut() {
        if http::is_secret_header(k) {
            *v = f(v);
        }
    }
}

/// A saved download as read from `downloads.json`. Torrent downloads (removed in 0.7.0) are
/// recognised and dropped; anything else that cannot be read still counts as damage, so the
/// backup copy is used as before.
enum Saved {
    Item(Box<DownloadItem>),
    Torrent,
}

impl<'de> serde::Deserialize<'de> for Saved {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        if v.get("kind").and_then(|k| k.as_str()) == Some("Torrent") {
            return Ok(Saved::Torrent);
        }
        serde_json::from_value(v).map(|i| Saved::Item(Box::new(i))).map_err(serde::de::Error::custom)
    }
}

/// The app's own torrent data from before 0.7.0: kept `.torrent` metadata, the DHT node list
/// and the engine's scratch folder. Downloaded files elsewhere are never touched.
fn remove_torrent_leftovers(root: &Path) {
    let _ = std::fs::remove_dir_all(root.join("torrents"));
    let _ = std::fs::remove_dir_all(root.join("torrent-tmp"));
    let _ = std::fs::remove_file(root.join("torrent-dht.json"));
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    path.with_file_name(name)
}

fn read_one<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| Error::Storage(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Read `path`, falling back to its backup. A file that cannot be parsed is renamed to
/// `<name>.corrupt-<time>` (kept for recovery by hand) instead of stopping the app.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let primary = read_one(path);
    if let Ok(Some(v)) = primary {
        return Ok(Some(v));
    }
    if let Err(Error::Io(e)) = &primary {
        // Not a damaged file (e.g. locked by another program): report it, change nothing.
        return Err(Error::Storage(format!("{}: {e}", path.display())));
    }
    if let Err(e) = &primary {
        tracing::error!("{e}; setting the damaged file aside");
        let mut aside = path.file_name().unwrap_or_default().to_os_string();
        aside.push(format!(".corrupt-{}", crate::model::now_millis()));
        let _ = std::fs::rename(path, path.with_file_name(aside));
    }
    match read_one(&backup_path(path)) {
        Ok(Some(v)) => {
            tracing::warn!("{}: using the backup copy", path.display());
            Ok(Some(v))
        }
        _ => Ok(None),
    }
}

fn remove_stale_temp_files(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub(crate) fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    let dir = path.parent().ok_or_else(|| Error::Storage("no parent dir".into()))?;
    let bytes = serde_json::to_vec_pretty(value)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("data"),
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    // Keep the current version as the backup, then move the new one in.
    if path.exists() {
        let _ = std::fs::rename(path, backup_path(path));
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// The data folder can contain download credentials: keep it private to the current user.
#[cfg(unix)]
fn restrict_permissions(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
}
#[cfg(not(unix))]
fn restrict_permissions(_root: &Path) {
    // On Windows the per-user app data folder already only grants access to the user,
    // SYSTEM and administrators.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_atomic_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let s = Storage::open(dir.path()).unwrap();
        assert!(s.load_parts(1).unwrap().is_none());
        s.save_parts(1, &[Part::new(0, Some(9))]).unwrap();
        s.save_parts(1, &[Part::new(0, Some(19))]).unwrap();
        assert_eq!(s.load_parts(1).unwrap().unwrap(), vec![Part::new(0, Some(19))]);
        s.delete_parts(1).unwrap();
        s.delete_parts(1).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("parts")).unwrap().collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn damaged_file_falls_back_to_backup_and_never_blocks_startup() {
        let dir = tempfile::tempdir().unwrap();
        let s = Storage::open(dir.path()).unwrap();
        let q =
            |name: &str| Queue { id: 0, name: name.into(), max_concurrent: 1, items: vec![], active: false, schedule: Default::default() };
        s.save_queues(&[q("first")]).unwrap();
        s.save_queues(&[q("second")]).unwrap();
        // Damaged: the previous version comes back and the bad file is kept aside.
        std::fs::write(dir.path().join("queues.json"), b"{not json").unwrap();
        assert_eq!(s.load_queues().unwrap()[0].name, "first");
        let aside =
            std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("queues.json.corrupt-"));
        assert!(aside);
        // Missing (crash between the two renames): the backup is used.
        std::fs::remove_file(dir.path().join("queues.json")).ok();
        assert_eq!(s.load_queues().unwrap()[0].name, "first");
        // Damaged and no backup: start empty instead of failing.
        std::fs::write(dir.path().join("downloads.json"), b"{not json").unwrap();
        assert!(s.load_downloads().unwrap().is_empty());
        // Finished downloads do not come back from a backup.
        s.save_parts(7, &[Part::new(0, Some(9))]).unwrap();
        s.save_parts(7, &[Part::new(0, Some(9))]).unwrap();
        s.delete_parts(7).unwrap();
        assert!(s.load_parts(7).unwrap().is_none());
    }
}
