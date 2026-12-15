//! Crash-safe JSON persistence.
//!
//! Every file is written to a temporary file in the same folder, flushed to disk and then
//! renamed over the old one, so a crash or power loss leaves either the old or the new
//! version, never a half-written file.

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
        restrict_permissions(&root);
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
        let mut items: Vec<DownloadItem> = read_json(&self.root.join("downloads.json"))?.unwrap_or_default();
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

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| Error::Storage(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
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
    fn corrupt_file_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let s = Storage::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("downloads.json"), b"{not json").unwrap();
        assert!(s.load_downloads().is_err());
    }
}
