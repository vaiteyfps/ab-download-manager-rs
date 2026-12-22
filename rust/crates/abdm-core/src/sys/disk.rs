//! Folders and disk space.

use std::path::{Path, PathBuf};

/// Bytes available to this user on the disk that holds `path` (which must exist).
pub fn free_space(path: &Path) -> Option<u64> {
    imp::free_space(path)
}

/// Give a file or folder the "hidden" attribute (work folders next to downloads).
pub fn hide(path: &Path) {
    imp::hide(path);
}

/// The user's Downloads folder: where Windows says it is (it can be moved), or `Downloads` in
/// the home folder.
pub fn downloads_folder() -> PathBuf {
    imp::downloads_folder().unwrap_or_else(|| {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        home.map_or_else(|| PathBuf::from("."), |home| PathBuf::from(home).join("Downloads"))
    })
}

#[cfg(windows)]
mod imp {
    use crate::sys::wide;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, GetDiskFreeSpaceExW, SetFileAttributesW};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    pub(super) fn free_space(path: &Path) -> Option<u64> {
        let path = wide(path.as_os_str());
        let mut available = 0u64;
        // SAFETY: `path` ends with a zero; the out-pointers are valid or null.
        let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &raw mut available, null_mut(), null_mut()) };
        (ok != 0).then_some(available)
    }

    pub(super) fn hide(path: &Path) {
        let path = wide(path.as_os_str());
        // SAFETY: `path` ends with a zero.
        unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    }

    pub(super) fn downloads_folder() -> Option<PathBuf> {
        let mut path = null_mut();
        // SAFETY: on success `path` points to a text that ends with a zero. It is ours to
        // free, also after a failure (freeing null does nothing).
        unsafe {
            let result = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT as u32, null_mut(), &raw mut path);
            let folder = (result >= 0 && !path.is_null()).then(|| {
                let mut length = 0;
                while *path.add(length) != 0 {
                    length += 1;
                }
                PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(path, length)))
            });
            CoTaskMemFree(path.cast());
            folder.filter(|f| f.is_absolute())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    pub(super) fn free_space(_: &Path) -> Option<u64> {
        None
    }
    pub(super) fn hide(_: &Path) {}
    pub(super) fn downloads_folder() -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_space() {
        if cfg!(windows) {
            assert!(free_space(&std::env::temp_dir()).unwrap() > 0);
            assert!(downloads_folder().is_absolute());
        }
    }
}
