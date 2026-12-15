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
    let Some(h) = stored.strip_prefix(DPAPI_PREFIX) else { return stored.to_string() };
    hex::decode(h)
        .ok()
        .and_then(|b| imp::unprotect(&b))
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_else(|| {
            tracing::warn!("a saved secret could not be decrypted (different user or machine); it was cleared");
            String::new()
        })
}

/// Bytes available to this user on the volume holding `path` (which must exist).
pub fn free_space(path: &Path) -> Option<u64> {
    imp::free_space(path)
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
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
                CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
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
