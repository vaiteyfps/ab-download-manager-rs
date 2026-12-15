//! Extract finished archives with Windows' own `tar.exe` (libarchive: zip, 7z, rar, tar and
//! tar.gz / .bz2 / .xz / .zst).
//!
//! Safety, in order: the archive is listed first and refused if any entry is absolute, has a
//! drive letter or stream name (`:`) or climbs out with `..`, or if it holds more than
//! 100,000 entries. It is then extracted into a new, empty, hidden folder (libarchive also
//! refuses `..`, absolute paths and writing through links by itself), while free disk space
//! is watched so an archive bomb cannot fill the disk. Every link or junction that came out
//! of the archive is deleted, every file is marked as downloaded from the internet, and only
//! then is the result moved into place under a name that is not taken. Nothing that
//! already exists is ever overwritten.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub const MAX_ENTRIES: usize = 100_000;
const LIST_TIMEOUT: Duration = Duration::from_secs(120);
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// A listing longer than this is refused (about 100,000 long names).
const MAX_LISTING: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum ExtractResult {
    /// Where the contents went: a new folder, or the single file or folder the archive held.
    Extracted(PathBuf),
    /// Why nothing was extracted (the download itself is fine).
    Failed(String),
}

const EXTENSIONS: &[&str] =
    &[".zip", ".7z", ".rar", ".tar", ".tgz", ".tbz", ".tbz2", ".txz", ".tzst", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"];

/// Whether a file with this name is an archive this module extracts. Only the first volume
/// of a multi-part RAR counts (`.part1.rar`); the others are read through it.
pub fn is_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !EXTENSIONS.iter().any(|e| lower.ends_with(e)) {
        return false;
    }
    match lower.strip_suffix(".rar").and_then(volume_number) {
        Some(n) => n == 1,
        None => true,
    }
}

/// `"name.part03"` -> 3.
fn volume_number(stem: &str) -> Option<u32> {
    let (_, n) = stem.rsplit_once(".part")?;
    (!n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

/// The archive's name without its archive extension (`"photos.tar.gz"` -> `"photos"`).
pub fn stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let cut = EXTENSIONS.iter().filter(|e| lower.ends_with(*e)).map(|e| e.len()).max().unwrap_or(0);
    let mut s = name[..name.len() - cut].to_string();
    if volume_number(&s.to_ascii_lowercase()).is_some() {
        s.truncate(s.to_ascii_lowercase().rfind(".part").unwrap_or(s.len()));
    }
    if s.trim().is_empty() {
        return "archive".into();
    }
    crate::filename::sanitize_file_name(s.trim())
}

/// Reject entry names that could land outside the destination folder.
pub fn check_entry(name: &str) -> Result<(), String> {
    let n = name.replace('\\', "/");
    if n.starts_with('/') || n.contains(':') || n.split('/').any(|c| c == "..") {
        return Err(format!("the archive contains an unsafe path ({})", n.chars().take(120).collect::<String>()));
    }
    Ok(())
}

fn tar_exe() -> Result<PathBuf, String> {
    let p = crate::sys::system_dir().map(|d| d.join("tar.exe")).filter(|p| p.is_file());
    p.ok_or_else(|| "Windows' tar.exe was not found (it comes with Windows 10 1803 and later)".into())
}

fn command(program: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// List the archive's entries (names only).
pub async fn list(archive: &Path) -> Result<Vec<String>, String> {
    let tar = tar_exe()?;
    let mut child = command(&tar)
        .arg("-tf")
        .arg(archive)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("tar.exe could not be started: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let work = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let read_out = async {
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut buf).await.unwrap_or(0);
                if n == 0 || out.len() + n > MAX_LISTING {
                    return n == 0;
                }
                out.extend_from_slice(&buf[..n]);
            }
        };
        let (complete, _) = tokio::join!(read_out, stderr.read_to_end(&mut err));
        let status = child.wait().await;
        (complete, out, err, status)
    };
    let (complete, out, err, status) =
        tokio::time::timeout(LIST_TIMEOUT, work).await.map_err(|_| "reading the archive took too long".to_string())?;
    if !complete {
        return Err("the archive lists too many files".into());
    }
    let status = status.map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(unreadable(&String::from_utf8_lossy(&err)));
    }
    let names: Vec<String> = String::from_utf8_lossy(&out).lines().map(str::to_string).filter(|l| !l.is_empty()).collect();
    if names.len() > MAX_ENTRIES {
        return Err(format!("the archive holds more than {MAX_ENTRIES} entries"));
    }
    for n in &names {
        check_entry(n)?;
    }
    Ok(names)
}

fn unreadable(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("encrypt") || lower.contains("passphrase") || lower.contains("password") {
        return "the archive is password-protected".into();
    }
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let last = last.trim_start_matches("tar.exe: ").trim_start_matches("tar: ");
    if last.is_empty() {
        "the archive could not be read (damaged or not supported)".into()
    } else {
        format!("the archive could not be read: {}", last.chars().take(200).collect::<String>())
    }
}

/// Contents extracted into a hidden folder, waiting to be checked and moved into place.
/// Dropping it deletes the folder.
pub struct Extraction {
    temp: Option<PathBuf>,
    folder: PathBuf,
    name: String,
}

impl Extraction {
    pub fn temp(&self) -> &Path {
        self.temp.as_deref().expect("not placed yet")
    }

    /// Move the contents into the archive's folder: the single top-level file or folder the
    /// archive held, or else a new folder named after the archive. Never replaces anything.
    pub fn place(mut self) -> Result<PathBuf, String> {
        let temp = self.temp.clone().expect("not placed yet");
        let entries: Vec<_> = std::fs::read_dir(&temp).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).collect();
        let (src, name) = match entries.as_slice() {
            [] => return Err("the archive is empty".into()),
            [one] => (one.path(), one.file_name().to_string_lossy().into_owned()),
            _ => (temp.clone(), self.name.clone()),
        };
        let name = crate::filename::sanitize_file_name(&name);
        let is_dir = src.is_dir();
        for n in 1..1000u32 {
            let candidate = if n == 1 { name.clone() } else { numbered(&name, n, is_dir) };
            let target = self.folder.join(&candidate);
            if std::fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            let moved = if is_dir { std::fs::rename(&src, &target) } else { crate::manager::move_no_clobber(&src, &target) };
            match moved {
                Ok(()) => {
                    if src != temp {
                        let _ = std::fs::remove_dir_all(&temp);
                    }
                    self.temp = None;
                    return Ok(target);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("could not move the extracted files into place: {e}")),
            }
        }
        Err("no free name for the extracted files".into())
    }
}

impl Drop for Extraction {
    fn drop(&mut self) {
        if let Some(t) = self.temp.take() {
            let _ = std::fs::remove_dir_all(t);
        }
    }
}

/// `"name"` -> `"name (2)"`, keeping a file's extension: `"a.txt"` -> `"a (2).txt"`.
fn numbered(name: &str, n: u32, is_dir: bool) -> String {
    match name.rsplit_once('.') {
        Some((s, e)) if !is_dir && !s.is_empty() => format!("{s} ({n}).{e}"),
        _ => format!("{name} ({n})"),
    }
}

/// Where an archive of download `id` is unpacked before it is checked.
pub fn work_dir(folder: &Path, id: u64) -> PathBuf {
    folder.join(format!(".abdm-extract-{id}"))
}

/// Unpack `archive` into a new hidden folder next to it (see the module docs).
/// `mark` is called for every extracted file (Mark-of-the-Web).
pub async fn unpack(
    archive: &Path,
    id: u64,
    min_free_space: u64,
    cancel: &CancellationToken,
    mark: &(dyn Fn(&Path) + Sync),
) -> Result<Extraction, String> {
    let folder = archive.parent().ok_or("no folder")?.to_path_buf();
    let name = stem(&archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    list(archive).await?;
    let temp = work_dir(&folder, id);
    if std::fs::symlink_metadata(&temp).is_ok() {
        std::fs::remove_dir_all(&temp).map_err(|e| format!("could not clear {}: {e}", temp.display()))?;
    }
    std::fs::create_dir(&temp).map_err(|e| format!("could not create a folder for extracting: {e}"))?;
    crate::sys::hide(&temp);
    // From here on, dropping `extraction` removes the folder again.
    let extraction = Extraction { temp: Some(temp.clone()), folder: folder.clone(), name };

    let tar = tar_exe()?;
    let mut child = command(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&temp)
        .current_dir(&temp)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("tar.exe could not be started: {e}"))?;
    let mut stderr = child.stderr.take().expect("piped");
    let err_reader = tokio::spawn(async move {
        let mut err = Vec::new();
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut err).await;
        err
    });
    let deadline = tokio::time::Instant::now() + EXTRACT_TIMEOUT;
    let status = loop {
        tokio::select! {
            s = child.wait() => break s.map_err(|e| e.to_string())?,
            _ = cancel.cancelled() => { let _ = child.kill().await; return Err("stopped".into()); }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if crate::sys::free_space(&folder).is_some_and(|f| f < min_free_space) {
                    let _ = child.kill().await;
                    return Err("stopped: the disk is almost full (the archive unpacks to more than the free space)".into());
                }
                if tokio::time::Instant::now() > deadline {
                    let _ = child.kill().await;
                    return Err("extracting took too long".into());
                }
            }
        }
    };
    let err = err_reader.await.unwrap_or_default();
    if !status.success() {
        return Err(unreadable(&String::from_utf8_lossy(&err)));
    }
    let files = tokio::task::spawn_blocking(move || clean_tree(&temp)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    for f in &files {
        mark(f);
    }
    Ok(extraction)
}

/// Delete every link / junction under `dir` (they could point anywhere) and return the files.
fn clean_tree(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if is_link(&meta) {
                if std::fs::remove_dir(&path).is_err() {
                    std::fs::remove_file(&path)?;
                }
            } else if meta.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    Ok(files)
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_names() {
        for n in ["a.zip", "B.7Z", "c.rar", "d.tar.gz", "e.tgz", "f.part1.rar", "g.part01.rar", "h.tar"] {
            assert!(is_archive(n), "{n}");
        }
        for n in ["a.exe", "b.part2.rar", "c.part02.rar", "d.gz", "e.zip.001", "f.r00"] {
            assert!(!is_archive(n), "{n}");
        }
        assert_eq!(stem("photos.tar.gz"), "photos");
        assert_eq!(stem("Game.part1.rar"), "Game");
        assert_eq!(stem("x.zip"), "x");
        assert_eq!(stem(".zip"), "archive");
        assert_eq!(numbered("a.txt", 2, false), "a (2).txt");
        assert_eq!(numbered("dir.v2", 3, true), "dir.v2 (3)");
    }

    #[test]
    fn unsafe_entries() {
        assert!(check_entry("folder/file.txt").is_ok());
        assert!(check_entry("./a/b").is_ok());
        for bad in ["../evil", "a/../../b", "/etc/passwd", "C:/Windows/x", "C:evil", "a\\..\\b", "file.txt:stream"] {
            assert!(check_entry(bad).is_err(), "{bad}");
        }
    }
}
