//! Helper programs: yt-dlp, FFmpeg, Windows' `tar.exe` and Microsoft Defender.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

/// A program that starts without a console window flashing up.
pub fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    imp::hide_console(&mut command);
    command
}

/// Windows' own `System32` folder (never taken from `PATH`).
pub fn system_dir() -> Option<PathBuf> {
    imp::system_dir()
}

/// A started program and every program it starts, ended together when this is dropped (a
/// Windows job object with "kill on close").
#[derive(Debug)]
pub struct ProcessTree {
    /// Closing this handle is what ends the programs.
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
}

impl ProcessTree {
    /// Put `child`, and every program it will start, into a new job.
    pub fn contain(child: &tokio::process::Child) -> Option<Self> {
        imp::contain(child)
    }
}

#[cfg(windows)]
mod imp {
    use super::ProcessTree;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::ptr::null;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    pub(super) fn hide_console(command: &mut Command) {
        command.creation_flags(CREATE_NO_WINDOW);
    }

    pub(super) fn system_dir() -> Option<PathBuf> {
        let mut buffer = [0u16; 512];
        // SAFETY: the buffer and its length belong together.
        let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        // 0 is a failure; a length beyond the buffer means that it was too small.
        buffer.get(..length).filter(|path| !path.is_empty()).map(|path| PathBuf::from(OsString::from_wide(path)))
    }

    pub(super) fn contain(child: &tokio::process::Child) -> Option<ProcessTree> {
        let process = child.raw_handle()?;
        // SAFETY: no attributes and no name are needed for a private job.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: a new handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: both handles are open, and the size is that of the struct passed.
        let contained = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
                && AssignProcessToJobObject(job.as_raw_handle(), process) != 0
        };
        contained.then_some(ProcessTree { _job: job })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ProcessTree;
    use std::path::PathBuf;
    use std::process::Command;

    pub(super) fn hide_console(_: &mut Command) {}
    pub(super) fn system_dir() -> Option<PathBuf> {
        None
    }
    pub(super) fn contain(_: &tokio::process::Child) -> Option<ProcessTree> {
        Some(ProcessTree {})
    }
}
