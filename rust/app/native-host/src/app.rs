//! Handing links to the app, which is started if it is closed.
//!
//! The links come with the browser's cookies, and the app wants its API key with them. While
//! the app is closed, any other program could take its port and wait for both. So nothing is
//! sent before the program on the port has proved that it knows the key.

use crate::http;
use abdm_core::{IntegrationSettings, Settings, sys};
use abdm_integration::{API_KEY_HEADER, CHALLENGE_HEADER, PROOF_HEADER, key_proof, random_token, secrets_match};
use serde::Deserialize;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const APP_IDENTIFIER: &str = "dev.abdm-rs.app";
const APP_FILE: &str = if cfg!(windows) { "abdm-app.exe" } else { "abdm-app" };
const START_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Any JSON object. What is in it is for the app to check.
#[derive(Deserialize)]
struct Object {}

/// Hand the links in `request` to the app: the same JSON that the extension sends to `/add`.
pub(crate) fn add(request: &str) -> Result<(), String> {
    serde_json::from_str::<Object>(request).map_err(|e| format!("invalid add request: {e}"))?;
    let settings = load_settings()?;
    if !settings.enabled {
        return Err("browser integration is turned off in AB Download Manager".into());
    }
    if !is_running(&settings)? {
        start()?;
        wait_until_running(&settings)?;
    }
    // The app may have created its key only now. It has to prove itself again, right before
    // the key and the cookies are sent.
    let settings = load_settings()?;
    if !is_running(&settings)? {
        return Err("AB Download Manager stopped".into());
    }
    send(&settings, request)
}

/// The app's settings for the extension.
fn load_settings() -> Result<IntegrationSettings, String> {
    let settings: Settings = match fs::read(data_folder()?.join("settings.json")) {
        Ok(json) => serde_json::from_slice(&json).map_err(|e| format!("settings: {e}"))?,
        // The app creates them on its first start.
        Err(_) => Settings::default(),
    };
    let api_key = sys::unprotect(&settings.integration.api_key);
    Ok(IntegrationSettings { api_key, ..settings.integration })
}

fn data_folder() -> Result<PathBuf, String> {
    if let Some(folder) = env::var_os("ABDM_RS_DATA_DIR") {
        return Ok(folder.into());
    }
    let app_data = env::var_os("APPDATA").ok_or("APPDATA is not set")?;
    Ok(PathBuf::from(app_data).join(APP_IDENTIFIER))
}

/// Whether the app listens on its port. If another program does, that is an error.
fn is_running(settings: &IntegrationSettings) -> Result<bool, String> {
    if settings.api_key.is_empty() {
        // The app creates its key on its first start.
        return Ok(false);
    }
    let challenge = random_token();
    let answer = match http::post(settings.port, "/ping", (CHALLENGE_HEADER, &challenge), "{}") {
        Ok(answer) => answer,
        Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::TimedOut) => return Ok(false),
        Err(e) => return Err(format!("could not reach AB Download Manager: {e}")),
    };
    let expected = key_proof(&settings.api_key, &challenge);
    if answer.header(PROOF_HEADER).is_some_and(|proof| secrets_match(proof, &expected)) {
        return Ok(true);
    }
    Err(format!("another program is using port {} and could not prove it is AB Download Manager; nothing was sent to it", settings.port))
}

/// Send the links, with the API key.
fn send(settings: &IntegrationSettings, request: &str) -> Result<(), String> {
    // A line break in the key would begin another header.
    let key: String = settings.api_key.chars().filter(char::is_ascii_alphanumeric).collect();
    let answer = http::post(settings.port, "/add", (API_KEY_HEADER, &key), request).map_err(|e| e.to_string())?;
    match answer.status() {
        Some(200..=299) => Ok(()),
        Some(status) => Err(format!("the app refused the request (HTTP {status}): {}", answer.body())),
        None => Err("invalid data".into()),
    }
}

/// Start the app, which is installed next to this program, without its window.
fn start() -> Result<(), String> {
    let app = env::current_exe().map_err(|e| e.to_string())?.with_file_name(APP_FILE);
    if !app.is_file() {
        return Err(format!("AB Download Manager not found at {}", app.display()));
    }
    keep_connection_private();
    let mut command = Command::new(app);
    command.arg("--background").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    spawn_detached(&mut command).map_err(|e| format!("could not start AB Download Manager: {e}"))?;
    Ok(())
}

/// Do not pass the connection to the browser on to the app. It would stay open as long as the
/// app runs, and the browser would never notice that this program has ended.
#[cfg(windows)]
fn keep_connection_private() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    for handle in [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
        // SAFETY: only changes a flag of a handle of this program. A handle that is missing is
        // refused.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

#[cfg(not(windows))]
fn keep_connection_private() {}

/// Start a program that goes on when this one and the browser end.
#[cfg(windows)]
fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // Browsers run this program in a job, which ends with all programs in it. Not every job
    // lets a new program leave.
    command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| command.creation_flags(flags).spawn())
}

#[cfg(not(windows))]
fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    command.spawn()
}

fn wait_until_running(last_known: &IntegrationSettings) -> Result<(), String> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        thread::sleep(POLL_INTERVAL);
        // The app may be writing them at this moment.
        let settings = load_settings().unwrap_or_else(|_| last_known.clone());
        if is_running(&settings)? {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err("AB Download Manager did not start in time".into());
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT, SetHandleInformation};

    #[test]
    fn other_programs_do_not_get_the_connection() {
        let output = io::stdout().as_raw_handle();
        let mut flags = 0;
        // SAFETY: these only change and read the flags of a handle of this program.
        let is_known = unsafe {
            SetHandleInformation(output, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            keep_connection_private();
            GetHandleInformation(output, &raw mut flags)
        };
        assert!(is_known == 0 || flags & HANDLE_FLAG_INHERIT == 0);
    }
}
