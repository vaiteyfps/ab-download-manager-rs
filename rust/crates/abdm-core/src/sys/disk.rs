//! Files, folders and disk space.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Bytes available to this user on the disk that holds `path` (which must exist).
pub fn free_space(path: &Path) -> Option<u64> {
    imp::free_space(path)
}

/// Give a file or folder the "hidden" attribute (work folders next to downloads).
pub fn hide(path: &Path) {
    imp::hide(path);
}

/// Explorer obeys a `desktop.ini` only in folders that are read-only or belong to the system. It
/// can point the folder's icon at a foreign server, which then gets the user's login hash.
pub(crate) fn make_ordinary(folder: &Path) {
    imp::make_ordinary(folder);
}

/// Give `from` the name `to`, or fail with `AlreadyExists` if something has it: nothing is ever
/// replaced (`std::fs::rename` does that without a word). It is a single step, so after a crash the
/// file has one of the two names, and never both.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    imp::rename_new(from, to)
}

/// Say that what is not written of a file takes no space (a "sparse" file), or that this is over.
/// Returns whether it worked: NTFS and `ReFS` can do it, FAT32 and exFAT cannot.
pub(crate) fn set_sparse(file: &File, sparse: bool) -> bool {
    imp::set_sparse(file, sparse)
}

/// The space a file takes on the disk. For a sparse file, that is less than its size.
pub(crate) fn allocated_size(path: &Path) -> Option<u64> {
    imp::allocated_size(path)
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
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, GetCompressedFileSizeW, GetDiskFreeSpaceExW,
        INVALID_FILE_SIZE, MoveFileExW, SetFileAttributesW,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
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

    pub(super) fn make_ordinary(folder: &Path) {
        use std::os::windows::fs::MetadataExt as _;

        let Ok(metadata) = std::fs::symlink_metadata(folder) else { return };
        let now = metadata.file_attributes();
        let wanted = now & !(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM);
        if wanted != now {
            let folder = wide(folder.as_os_str());
            // SAFETY: `folder` ends with a zero.
            unsafe { SetFileAttributesW(folder.as_ptr(), wanted) };
        }
    }

    /// A path that may be longer than 260 characters.
    fn long(path: &Path) -> io::Result<Vec<u16>> {
        let path = std::path::absolute(path)?;
        let text = wide(path.as_os_str());
        let with = |prefix: &str, skip: usize| prefix.encode_utf16().chain(text.iter().copied().skip(skip)).collect();
        Ok(match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) => with(r"\\?\", 0),
                Prefix::UNC(..) => with(r"\\?\UNC\", 2),
                _ => text,
            },
            _ => text,
        })
    }

    pub(super) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (long(from)?, long(to)?);
        // SAFETY: both paths end with a zero. No flag: an existing file is not replaced.
        let renamed = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0;
        if renamed { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub(super) fn set_sparse(file: &File, sparse: bool) -> bool {
        // The whole of `FILE_SET_SPARSE_BUFFER` is this one byte.
        let (sparse, mut returned) = (u8::from(sparse), 0);
        // SAFETY: the handle is open, the input is one byte long, and there is no output.
        let done = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                (&raw const sparse).cast(),
                1,
                null_mut(),
                0,
                &raw mut returned,
                null_mut(),
            )
        };
        done != 0
    }

    pub(super) fn allocated_size(path: &Path) -> Option<u64> {
        let path = long(path).ok()?;
        let mut high = 0;
        // SAFETY: the path ends with a zero, and the out-pointer is valid.
        let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &raw mut high) };
        (low != INVALID_FILE_SIZE).then(|| u64::from(high) << 32 | u64::from(low))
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
    use std::fs::File;
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        std::fs::hard_link(from, to)?;
        std::fs::remove_file(from)
    }
    pub(super) fn set_sparse(_: &File, _: bool) -> bool {
        true
    }
    pub(super) fn allocated_size(_: &Path) -> Option<u64> {
        None
    }

    pub(super) fn free_space(_: &Path) -> Option<u64> {
        None
    }
    pub(super) fn hide(_: &Path) {}

    pub(super) fn make_ordinary(_: &Path) {}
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

    #[test]
    fn nothing_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // Longer than the 260 characters that Windows allows for simple paths.
        let folder = dir.path().join("a".repeat(150)).join("b".repeat(150));
        std::fs::create_dir_all(&folder).unwrap();
        let (new, old) = (folder.join("new"), folder.join("old"));
        std::fs::write(&new, b"new").unwrap();
        std::fs::write(&old, b"old").unwrap();
        assert_eq!(rename_new(&new, &old).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        std::fs::remove_file(&old).unwrap();
        rename_new(&new, &old).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"new");
        assert!(!new.exists());
        assert_eq!(rename_new(&new, &old).unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
