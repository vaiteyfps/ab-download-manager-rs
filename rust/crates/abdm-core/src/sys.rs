//! Small platform helpers: encrypting secrets at rest and querying free disk space.

use std::path::Path;

const DPAPI_PREFIX: &str = "dpapi:";

/// Encrypt a secret for storage on disk.
///
/// On Windows this uses DPAPI (`CryptProtectData`): only the same Windows user on the same
/// machine can decrypt it, so copying the data folder elsewhere, or another account on the
/// PC, does not reveal cookies, passwords or the API key. Elsewhere the value is kept as is.
pub fn protect(plain: &str) -> String {
    if plain.is_empty() || plain.starts_with(DPAPI_PREFIX) {
        return plain.to_string();
    }
    match imp::protect(plain.as_bytes()) {
        Some(blob) => format!("{DPAPI_PREFIX}{}", hex::encode(blob)),
        None => plain.to_string(),
    }
}

/// Reverse of [`protect`]. Values written before encryption existed are returned unchanged.
/// A value that cannot be decrypted (another user / machine) becomes empty.
pub fn unprotect(stored: &str) -> String {
    let Some(h) = stored.strip_prefix(DPAPI_PREFIX) else {
        return stored.to_string();
    };
    hex::decode(h).ok().and_then(|b| imp::unprotect(&b)).and_then(|b| String::from_utf8(b).ok()).unwrap_or_else(|| {
        tracing::warn!("a saved secret could not be decrypted (different user or machine); it was cleared");
        String::new()
    })
}

/// Bytes available to this user on the volume holding `path` (which must exist).
pub fn free_space(path: &Path) -> Option<u64> {
    imp::free_space(path)
}

/// Reset the idle timer so Windows does not go to sleep on its own while downloads run.
/// The user can still put the PC to sleep, and the screen can still turn off.
pub fn keep_awake() {
    imp::keep_awake()
}

/// Put the PC to sleep, or hibernate it.
pub fn suspend(hibernate: bool) -> std::io::Result<()> {
    imp::suspend(hibernate)
}

/// Shut Windows down the normal way: programs with unsaved work can still stop it.
pub fn shut_down() -> std::io::Result<()> {
    imp::shut_down()
}

/// Play the system "information" sound.
pub fn notification_sound() {
    imp::notification_sound()
}

/// Windows' own `System32` folder (never taken from `PATH`).
pub fn system_dir() -> Option<std::path::PathBuf> {
    imp::system_dir()
}

/// A started program and every process it starts, ended together when this is dropped
/// (a Windows job object with "kill on close").
pub struct ProcessTree {
    #[cfg(windows)]
    job: isize,
}

impl ProcessTree {
    /// Put `child` (and the processes it will start) into a new job.
    pub fn contain(child: &tokio::process::Child) -> Option<Self> {
        imp::contain(child)
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job as _) };
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    // Extra entropy ties the blobs to this application.
    const ENTROPY: &[u8] = b"ab-download-manager-rs/secrets/v1";

    fn run(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: all pointers refer to live buffers for the duration of the call; the output
        // buffer is allocated by the system and released with LocalFree below.
        let ok = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            }
        };
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        // SAFETY: the system returned `cbData` valid bytes at `pbData`.
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe { LocalFree(out.pbData as _) };
        Some(v)
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        run(data, true)
    }
    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        run(data, false)
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut avail = 0u64;
        // SAFETY: `wide` is NUL-terminated; the out-pointers are valid or null.
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(avail)
    }

    pub fn keep_awake() {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_SYSTEM_REQUIRED};
        // SAFETY: plain flag argument. Without ES_CONTINUOUS this only resets the idle timer.
        unsafe { SetThreadExecutionState(ES_SYSTEM_REQUIRED) };
    }

    pub fn suspend(hibernate: bool) -> std::io::Result<()> {
        use windows_sys::Win32::System::Power::SetSuspendState;
        // SAFETY: plain value arguments.
        let ok = unsafe { SetSuspendState(hibernate, false, false) };
        if ok {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub fn system_dir() -> Option<std::path::PathBuf> {
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buf = [0u16; 512];
        // SAFETY: the buffer and its length match.
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        (n > 0 && n < buf.len()).then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    pub fn contain(child: &tokio::process::Child) -> Option<super::ProcessTree> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let process = child.raw_handle()?;
        // SAFETY: plain Win32 calls with valid arguments; the job handle is owned by the
        // returned ProcessTree (or closed here on failure).
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
                && AssignProcessToJobObject(job, process as _) != 0;
            if !ok {
                CloseHandle(job);
                return None;
            }
            Some(super::ProcessTree { job: job as isize })
        }
    }

    pub fn shut_down() -> std::io::Result<()> {
        use std::os::windows::process::CommandExt;
        let exe = system_dir().ok_or_else(std::io::Error::last_os_error)?.join("shutdown.exe");
        let status = std::process::Command::new(exe).args(["/s", "/t", "0"]).creation_flags(0x0800_0000).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("shutdown.exe failed ({status})")))
        }
    }

    pub fn notification_sound() {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;
        // SAFETY: plain flag argument.
        unsafe { MessageBeep(MB_ICONINFORMATION) };
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;
    pub fn protect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn free_space(_: &Path) -> Option<u64> {
        None
    }
    pub fn keep_awake() {}
    pub fn suspend(_: bool) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn shut_down() -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn notification_sound() {}
    pub fn system_dir() -> Option<std::path::PathBuf> {
        None
    }
    pub fn contain(_: &tokio::process::Child) -> Option<super::ProcessTree> {
        Some(super::ProcessTree {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = protect("session=abc; token=xyz");
        if cfg!(windows) {
            assert!(s.starts_with("dpapi:"));
            assert!(!s.contains("session"));
        }
        assert_eq!(unprotect(&s), "session=abc; token=xyz");
        assert_eq!(unprotect("legacy-plain"), "legacy-plain");
        assert_eq!(protect(""), "");
        assert_eq!(unprotect("dpapi:00ff"), "", "garbage is cleared, not returned");
    }

    #[test]
    fn free_space_reports_something() {
        if cfg!(windows) {
            assert!(free_space(&std::env::temp_dir()).unwrap() > 0);
        }
    }
}

/// A local wall-clock minute, for queue schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMinute {
    /// Days since 1970-01-01 (local calendar).
    pub day: i64,
    /// 0 = Monday ... 6 = Sunday.
    pub weekday: u8,
    /// Minutes after midnight.
    pub minute: u32,
}

impl LocalMinute {
    pub fn from_day_minute(day: i64, minute: u32) -> Self {
        // 1970-01-01 was a Thursday (= 3 when Monday is 0).
        Self { day, weekday: (day + 3).rem_euclid(7) as u8, minute }
    }
    fn total(&self) -> i64 {
        self.day * 1440 + self.minute as i64
    }
    pub fn minutes_since(&self, earlier: &LocalMinute) -> i64 {
        self.total() - earlier.total()
    }
    pub fn minus_minutes(&self, m: i64) -> LocalMinute {
        let t = self.total() - m;
        Self::from_day_minute(t.div_euclid(1440), t.rem_euclid(1440) as u32)
    }
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The current local time, to the minute.
pub fn local_now() -> LocalMinute {
    imp_time::local_now()
}

#[cfg(windows)]
mod imp_time {
    use super::{days_from_civil, LocalMinute};
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    pub fn local_now() -> LocalMinute {
        // SAFETY: GetLocalTime fills the struct we pass.
        let t: SYSTEMTIME = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        let day = days_from_civil(t.wYear as i64, t.wMonth as u32, t.wDay as u32);
        LocalMinute::from_day_minute(day, t.wHour as u32 * 60 + t.wMinute as u32)
    }
}

#[cfg(not(windows))]
mod imp_time {
    use super::LocalMinute;
    pub fn local_now() -> LocalMinute {
        // Without a time-zone database we fall back to UTC.
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        LocalMinute::from_day_minute(secs.div_euclid(86_400), (secs.rem_euclid(86_400) / 60) as u32)
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn calendar_math() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        let d = days_from_civil(2026, 12, 14); // a Monday
        assert_eq!(LocalMinute::from_day_minute(d, 0).weekday, 0);
        let sun = LocalMinute::from_day_minute(days_from_civil(2026, 12, 13), 23 * 60 + 59);
        assert_eq!(sun.weekday, 6);
        let mon = sun.minus_minutes(-1);
        assert_eq!((mon.weekday, mon.minute), (0, 0));
        assert_eq!(mon.minutes_since(&sun), 1);
        let now = local_now();
        assert!(now.minute < 1440 && now.weekday < 7);
    }
}

/// Give a file or folder the "hidden" attribute (work folders next to downloads).
pub fn hide(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated wide string.
        unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    }
    #[cfg(not(windows))]
    let _ = path;
}
