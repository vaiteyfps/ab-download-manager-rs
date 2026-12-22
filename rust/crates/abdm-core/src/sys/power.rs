//! Sleep, shutdown and the "all done" sound.

use std::io;

/// Reset the idle timer so that Windows does not go to sleep on its own while downloads run.
/// The user can still put the PC to sleep, and the screen can still turn off.
pub fn keep_awake() {
    imp::keep_awake();
}

/// Put the PC to sleep, or hibernate it.
pub fn suspend(hibernate: bool) -> io::Result<()> {
    imp::suspend(hibernate)
}

/// Shut Windows down the normal way: programs with unsaved work can still stop it.
pub fn shut_down() -> io::Result<()> {
    imp::shut_down()
}

/// Play the system's "information" sound.
pub fn notification_sound() {
    imp::notification_sound();
}

#[cfg(windows)]
mod imp {
    use crate::sys::{hidden_command, system_dir};
    use std::io;
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::System::Power::{ES_SYSTEM_REQUIRED, SetSuspendState, SetThreadExecutionState};
    use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

    pub(super) fn keep_awake() {
        // SAFETY: a plain flag. Without ES_CONTINUOUS this only resets the idle timer.
        unsafe { SetThreadExecutionState(ES_SYSTEM_REQUIRED) };
    }

    pub(super) fn suspend(hibernate: bool) -> io::Result<()> {
        // SAFETY: plain values.
        if unsafe { SetSuspendState(hibernate, false, false) } { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub(super) fn shut_down() -> io::Result<()> {
        let program = system_dir().ok_or_else(io::Error::last_os_error)?.join("shutdown.exe");
        let status = hidden_command(program).args(["/s", "/t", "0"]).status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("shutdown.exe failed ({status})"))) }
    }

    pub(super) fn notification_sound() {
        // SAFETY: a plain flag.
        unsafe { MessageBeep(MB_ICONINFORMATION) };
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io;

    pub(super) fn keep_awake() {}
    pub(super) fn suspend(_: bool) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn shut_down() -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn notification_sound() {}
}
