//! The helper programs in the app's `tools` folder: which are installed, and whether they are
//! still what was installed.

use super::ToolsStatus;
use crate::sync::lock;
use crate::{Error, Result, checksum, files, storage};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::{Mutex as AsyncMutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

const STATE_FILE: &str = "tools.json";
/// Where the programs put what they unpack while they run.
const TEMP_FOLDER: &str = "temp";

/// yt-dlp and FFmpeg, for downloads from video sites.
#[derive(Debug)]
pub struct MediaTools {
    dir: PathBuf,
    state: Mutex<State>,
    /// Held while programs are fetched, replaced or removed.
    pub(super) changing: AsyncMutex<()>,
    /// Shared by everyone who runs the programs; replacing or removing them needs it alone.
    in_use: RwLock<()>,
}

/// What `tools.json` remembers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct State {
    pub(super) ytdlp: Option<Installed>,
    pub(super) ffmpeg: Option<Installed>,
    /// When the latest version of yt-dlp was last looked up (milliseconds since 1970).
    pub(super) last_check: i64,
}

/// A program as it was installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Installed {
    pub(super) version: String,
    /// Of its files, which must all be unchanged before it runs.
    pub(super) hashes: Vec<FileHash>,
}

/// The SHA-256 of a file. Saved as `[file, hash]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "(String, String)", into = "(String, String)")]
pub(super) struct FileHash {
    /// Relative to the tools folder, with `/`.
    pub(super) file: String,
    /// In lower-case hex.
    pub(super) sha256: String,
}

impl From<(String, String)> for FileHash {
    fn from((file, sha256): (String, String)) -> Self {
        Self { file, sha256 }
    }
}

impl From<FileHash> for (String, String) {
    fn from(hash: FileHash) -> Self {
        (hash.file, hash.sha256)
    }
}

/// A helper program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Program {
    YtDlp,
    Ffmpeg,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "FFmpeg",
        }
    }

    /// The files it cannot do without (relative to the tools folder, with `/`).
    pub(super) fn files(self) -> &'static [&'static str] {
        match self {
            Self::YtDlp => &["yt-dlp.exe"],
            Self::Ffmpeg => &["ffmpeg/ffmpeg.exe", "ffmpeg/ffprobe.exe"],
        }
    }

    /// Whether `known` has the hash of each of [`Self::files`].
    pub(super) fn is_complete(self, known: &[FileHash]) -> bool {
        self.files().iter().all(|file| known.iter().any(|hash| hash.file == *file))
    }
}

impl State {
    fn installed(&self, program: Program) -> Option<&Installed> {
        match program {
            Program::YtDlp => self.ytdlp.as_ref(),
            Program::Ffmpeg => self.ffmpeg.as_ref(),
        }
    }

    /// The hashes of the files of `program`. If one is not known that it cannot do without, it
    /// does not count as installed.
    fn hashes(&self, program: Program) -> Option<Vec<FileHash>> {
        let known = &self.installed(program)?.hashes;
        program.is_complete(known).then(|| known.clone())
    }
}

/// The programs, checked and ready to run. As long as this exists, they are not replaced or
/// removed.
#[derive(Debug)]
pub(super) struct Programs<'a> {
    pub(super) ytdlp: PathBuf,
    /// The folder with FFmpeg, if it is installed.
    pub(super) ffmpeg: Option<PathBuf>,
    /// The folder for what they unpack while they run.
    pub(super) temp: PathBuf,
    _in_use: RwLockReadGuard<'a, ()>,
}

/// What became of an installed program.
enum Condition {
    Intact,
    Missing,
    Changed,
}

impl MediaTools {
    /// Use what is installed in the `tools` folder of the app's data.
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("tools");
        // Programs that were still running when the app ended have left something there.
        let _ = std::fs::remove_dir_all(dir.join(TEMP_FOLDER));
        let state = std::fs::read(dir.join(STATE_FILE)).ok().and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default();
        Self { dir, state: Mutex::new(state), changing: AsyncMutex::new(()), in_use: RwLock::new(()) }
    }

    /// Which programs are installed.
    pub fn status(&self) -> ToolsStatus {
        ToolsStatus { ytdlp: self.version(Program::YtDlp), ffmpeg: self.version(Program::Ffmpeg) }
    }

    /// Remove both programs.
    pub async fn uninstall(&self) -> Result<()> {
        let _changing = self.changing.lock().await;
        let Some(_alone) = self.alone() else {
            return Err(Error::Media("a video download is running; pause it first".into()));
        };
        let (ytdlp, ffmpeg) = (self.path("yt-dlp.exe"), self.path("ffmpeg"));
        files::blocking(move || {
            files::remove_if_exists(&ytdlp);
            let _ = std::fs::remove_dir_all(&ffmpeg);
            Ok(())
        })
        .await?;
        self.record(|state| {
            state.ytdlp = None;
            state.ffmpeg = None;
        })
        .await
    }

    /// The version of `program`, if all of its files are there.
    pub(super) fn version(&self, program: Program) -> Option<String> {
        let version = {
            let state = lock(&self.state);
            state.hashes(program)?;
            state.installed(program)?.version.clone()
        };
        program.files().iter().all(|file| self.path(file).is_file()).then_some(version)
    }

    /// When the latest version of yt-dlp was last looked up; `None` if it is not installed.
    pub(super) fn last_check(&self) -> Option<i64> {
        let state = lock(&self.state);
        state.ytdlp.is_some().then_some(state.last_check)
    }

    /// The programs, after making sure that they are still what was installed.
    pub(super) async fn programs(&self) -> Result<Programs<'_>> {
        // Before the check, so that what was checked is what runs.
        let in_use = self.in_use.read().await;
        if !self.is_intact(Program::YtDlp).await? {
            return Err(Error::Media("video downloads are not set up yet (Settings → Video sites)".into()));
        }
        let ffmpeg = self.is_intact(Program::Ffmpeg).await?.then(|| self.path("ffmpeg"));
        Ok(Programs { ytdlp: self.path("yt-dlp.exe"), ffmpeg, temp: self.path(TEMP_FOLDER), _in_use: in_use })
    }

    /// Whether `program` is installed. Fails if it is there, but not as it was installed.
    pub(super) async fn is_intact(&self, program: Program) -> Result<bool> {
        let Some(hashes) = lock(&self.state).hashes(program) else {
            return Ok(false);
        };
        let expected: Vec<(PathBuf, String)> = hashes.into_iter().map(|hash| (self.path(&hash.file), hash.sha256)).collect();
        match files::blocking(move || condition(&expected)).await? {
            Condition::Intact => Ok(true),
            Condition::Missing => Ok(false),
            Condition::Changed => {
                let name = program.name();
                Err(Error::Media(format!("{name} was changed after it was installed; reinstall it in Settings → Video sites")))
            }
        }
    }

    /// Keep everyone from starting the programs. `None` while one of them runs.
    pub(super) fn alone(&self) -> Option<RwLockWriteGuard<'_, ()>> {
        self.in_use.try_write().ok()
    }

    /// A file or folder in the tools folder; `name` may use `/`.
    pub(super) fn path(&self, name: &str) -> PathBuf {
        name.split('/').fold(self.dir.clone(), |path, part| path.join(part))
    }

    /// Change what is known about the programs, and save it. Only while `changing` is held, so
    /// that the newest state is what stays on the disk.
    pub(super) async fn record(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        let state = {
            let mut state = lock(&self.state);
            change(&mut state);
            state.clone()
        };
        let dir = self.dir.clone();
        let saved = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            storage::write_json(&dir.join(STATE_FILE), &state)
        });
        saved.await.map_err(io::Error::other)?
    }
}

/// Compare files with the hashes they had when they were installed.
fn condition(expected: &[(PathBuf, String)]) -> io::Result<Condition> {
    for (file, sha256) in expected {
        if !file.is_file() {
            return Ok(Condition::Missing);
        }
        if checksum::sha256(file)? != *sha256 {
            return Ok(Condition::Changed);
        }
    }
    Ok(Condition::Intact)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "abc" in every file.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn installed(program: Program) -> Installed {
        let hashes = program.files().iter().map(|&file| FileHash { file: file.into(), sha256: ABC.into() }).collect();
        Installed { version: "1".into(), hashes }
    }

    /// Tools whose files all hold "abc", as `tools.json` says.
    async fn tools(data: &Path) -> MediaTools {
        let tools = MediaTools::new(data);
        std::fs::create_dir_all(tools.path("ffmpeg")).unwrap();
        for file in Program::YtDlp.files().iter().chain(Program::Ffmpeg.files()) {
            std::fs::write(tools.path(file), b"abc").unwrap();
        }
        tools
            .record(|state| {
                state.ytdlp = Some(installed(Program::YtDlp));
                state.ffmpeg = Some(installed(Program::Ffmpeg));
            })
            .await
            .unwrap();
        tools
    }

    #[test]
    fn the_saved_state_can_be_read() {
        let saved = r#"{"ytdlp":{"version":"2026.12.12","hashes":[["yt-dlp.exe","aa"]]},
            "ffmpeg":{"version":"build 471abcd47990","hashes":[["ffmpeg/ffmpeg.exe","bb"],["ffmpeg/ffprobe.exe","cc"]]},"last_check":7}"#;
        let state: State = serde_json::from_str(saved).unwrap();
        assert_eq!(state.last_check, 7);
        assert_eq!(state.hashes(Program::YtDlp).unwrap()[0].sha256, "aa");
        assert_eq!(state.hashes(Program::Ffmpeg).unwrap()[1].sha256, "cc");
        let again = serde_json::to_value(&state).unwrap();
        assert_eq!(again, serde_json::from_str::<serde_json::Value>(saved).unwrap());
    }

    #[tokio::test]
    async fn only_unchanged_programs_run() {
        let dir = tempfile::tempdir().unwrap();
        let tools = tools(dir.path()).await;
        assert!(MediaTools::new(dir.path()).status().ready(), "remembered");
        let programs = tools.programs().await.unwrap();
        assert_eq!(programs.ytdlp, dir.path().join("tools").join("yt-dlp.exe"));
        assert_eq!(programs.ffmpeg.as_deref(), Some(dir.path().join("tools").join("ffmpeg").as_path()));
        drop(programs);

        std::fs::write(tools.path("ffmpeg/ffprobe.exe"), b"abd").unwrap();
        let refused = tools.programs().await.unwrap_err().to_string();
        assert_eq!(refused, "FFmpeg was changed after it was installed; reinstall it in Settings → Video sites");
        std::fs::remove_file(tools.path("ffmpeg/ffprobe.exe")).unwrap();
        assert!(tools.programs().await.unwrap().ffmpeg.is_none(), "not complete, so not used");
        assert!(tools.status().ytdlp.is_some() && tools.status().ffmpeg.is_none());

        std::fs::write(tools.path("yt-dlp.exe"), b"abd").unwrap();
        assert!(tools.programs().await.unwrap_err().to_string().starts_with("yt-dlp was changed after it was installed"));
        // Without a hash to compare with, it must not run either.
        tools.record(|state| state.ytdlp = Some(Installed { version: "1".into(), hashes: Vec::new() })).await.unwrap();
        assert!(tools.programs().await.unwrap_err().to_string().contains("not set up yet"));
        assert!(tools.status().ytdlp.is_none());
    }

    #[tokio::test]
    async fn running_programs_are_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let tools = tools(dir.path()).await;
        let running = tools.programs().await.unwrap();
        assert!(tools.uninstall().await.unwrap_err().to_string().contains("pause it first"));
        assert!(tools.status().ready());
        drop(running);
        tools.uninstall().await.unwrap();
        assert!(!tools.path("yt-dlp.exe").exists() && !tools.path("ffmpeg").exists());
        assert!(MediaTools::new(dir.path()).status().ytdlp.is_none());
    }
}
