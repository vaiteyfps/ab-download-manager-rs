//! Finds, fetches and installs new versions of the app (see [`abdm_core::update`]). Nothing is
//! installed that the publisher did not sign.

use crate::app::app;
use crate::{notifications, sandbox, ui};
use abdm_core::http;
use abdm_core::update::{self, Source, UpdateInfo};
use reqwest::Client;
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::async_runtime::Mutex as AsyncMutex;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

/// The version of this app.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The key a new version must be signed with (Ed25519; `abdm-release keygen` made it, and its
/// secret half never left the publisher's PC).
const PUBLIC_KEY: &str = "9e328aae96be4f32bfe80c72fc23ce98c4e2f693e3b05f350c1f847307db3c79";
const FIRST_CHECK_AFTER: Duration = Duration::from_mins(1);
const CHECK_EVERY: Duration = Duration::from_hours(12);
/// How often the background check looks whether it is time, and whether it is still wanted.
const LOOK_EVERY: Duration = Duration::from_mins(15);
const CHECK_TIMEOUT: Duration = Duration::from_mins(1);
const REPORT_EVERY: Duration = Duration::from_millis(100);
/// Installers are fetched into folders with this name, in the folder for temporary files.
const FOLDER_PREFIX: &str = "abdm-rs-update-";

type Failure = Box<dyn Error + Send + Sync>;

/// What is known about new versions.
#[derive(Debug, Clone, Default)]
pub(crate) struct UpdateState {
    /// The newer version that was found.
    pub(crate) available: Option<UpdateInfo>,
    pub(crate) step: Step,
}

/// What is going on.
#[derive(Debug, Clone, Default)]
pub(crate) enum Step {
    /// Nobody has looked since the app started.
    #[default]
    NotChecked,
    Checking,
    /// The answer is in [`UpdateState::available`].
    Checked,
    Downloading {
        received: u64,
        size: u64,
    },
    /// The app closes in a moment, and the new version starts.
    Installing,
    Failed(String),
}

#[derive(Default)]
pub(crate) struct Updater {
    state: Mutex<UpdateState>,
    /// Held while something is fetched. One thing at a time.
    busy: AsyncMutex<()>,
}

impl Updater {
    pub(crate) fn state(&self) -> UpdateState {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn change(&self, change: impl FnOnce(&mut UpdateState)) {
        let state = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            change(&mut state);
            state.clone()
        };
        ui::update_changed(state);
    }

    fn go_to(&self, step: Step) {
        self.change(|state| state.step = step);
    }

    fn failed(&self, what: &str, why: &Failure) {
        tracing::warn!("{what}: {why}");
        self.go_to(Step::Failed(format!("{what}: {why}")));
    }

    /// Look for a new version from time to time, if the user wants that.
    pub(crate) async fn check_regularly(&self) {
        let mut last: Option<Instant> = None;
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        loop {
            if app().manager.settings().updates.auto_check && last.is_none_or(|last| last.elapsed() >= CHECK_EVERY) {
                last = Some(Instant::now());
                self.check().await;
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    /// Look for a new version now. The windows hear about the result.
    pub(crate) async fn check(&self) {
        // If something is going on already, its result is what the user wants to know.
        if let Ok(_busy) = self.busy.try_lock()
            && let Err(why) = self.look().await
        {
            self.failed("Could not look for updates", &why);
        }
    }

    /// Returns the newer version, if there is one. Only while `busy` is held.
    async fn look(&self) -> Result<Option<UpdateInfo>, Failure> {
        if sandbox::is_test_copy() {
            return Err("this is a test copy, which is never updated".into());
        }
        self.go_to(Step::Checking);
        let known = self.state().available.map(|update| update.version);
        let (source, client) = source()?;
        let key = update::parse_public_key(PUBLIC_KEY)?;
        let answer = tokio::time::timeout(CHECK_TIMEOUT, update::check(&client, &source, VERSION, &key)).await;
        let found = answer.map_err(|_| "the server took too long to answer")??;
        if let Some(update) = found.as_ref().filter(|update| known.as_ref() != Some(&update.version)) {
            let text = format!("Version {} is ready to be installed. Open the app to see what is new.", update.version);
            notifications::show("AB Download Manager can be updated", text);
        }
        self.change(|state| *state = UpdateState { available: found.clone(), step: Step::Checked });
        Ok(found)
    }

    /// Fetch the new version and start its installer, which replaces the app and starts it again.
    pub(crate) async fn install(&self) {
        let Ok(_busy) = self.busy.try_lock() else { return };
        if let Err(why) = self.fetch_and_install().await {
            self.failed("The update was not installed", &why);
        }
    }

    async fn fetch_and_install(&self) -> Result<(), Failure> {
        // Look again: right before it is installed, everything about it is verified once more.
        let Some(update) = self.look().await? else { return Ok(()) };
        let (source, client) = source()?;
        let folder = std::env::temp_dir().join(format!("{FOLDER_PREFIX}{:.16}", abdm_integration::random_token()));
        std::fs::create_dir(&folder)?;

        self.go_to(Step::Downloading { received: 0, size: update.size });
        let reported = Mutex::new(Instant::now());
        let report = |received, size| {
            let mut reported = reported.lock().unwrap_or_else(PoisonError::into_inner);
            if reported.elapsed() >= REPORT_EVERY {
                *reported = Instant::now();
                self.go_to(Step::Downloading { received, size });
            }
        };
        let installer = update::download(&client, &source, &update, &folder, report).await?;

        self.go_to(Step::Installing);
        start_installer(&installer, &update)?;
        tracing::info!("the installer of version {} has started", update.version);
        // On the way out, the progress of the downloads is saved. The new version goes on with them.
        app().quit();
        Ok(())
    }
}

/// Where new versions come from, and how to get there.
fn source() -> Result<(Source, Client), Failure> {
    let settings = app().manager.settings();
    Ok((Source::github(&settings.updates.repo, &settings.updates.token)?, http::build_client(&settings.proxy)?))
}

/// Check an installer, and start it. It asks nothing, replaces the app and starts it again.
fn start_installer(installer: &Path, update: &UpdateInfo) -> Result<(), Failure> {
    // From the check until it runs, no other program can change it.
    let _held = hold(installer)?;
    update::verify_file(installer, update)?;
    let start = |flags| Command::new(installer).args(["/P", "/UPDATE", "/R"]).creation_flags(flags).spawn();
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // It has to live on when the app ends, also if that belongs to a job, which would end it as well.
    // Not every job allows that.
    start(flags | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(flags))?;
    Ok(())
}

/// As long as the result is kept, others can read and start this file, but not change it.
fn hold(file: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(file)
}

/// Delete the installers of earlier updates.
pub(crate) fn clean_up() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let is_ours = entry.file_name().to_string_lossy().starts_with(FOLDER_PREFIX) && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_ours && let Err(e) = std::fs::remove_dir_all(entry.path()) {
            tracing::debug!("an old installer was not deleted: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abdm_core::sys;

    #[test]
    fn a_checked_installer_can_start_but_not_change() {
        let folder = tempfile::tempdir().unwrap();
        let (installer, other) = (folder.path().join("setup.exe"), folder.path().join("other.exe"));
        std::fs::copy(sys::system_dir().unwrap().join("where.exe"), &installer).unwrap();
        std::fs::write(&other, b"not signed").unwrap();
        let _held = hold(&installer).unwrap();
        assert!(std::fs::write(&installer, b"not signed").is_err());
        assert!(std::fs::rename(&other, &installer).is_err() && std::fs::remove_file(&installer).is_err());
        assert!(sys::hidden_command(&installer).arg("cmd").output().unwrap().status.success());
    }
}
