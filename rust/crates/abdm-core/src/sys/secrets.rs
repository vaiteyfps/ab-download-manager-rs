//! Secrets on disk: the API key, passwords, tokens and cookies.

const PREFIX: &str = "dpapi:";

/// Encrypt a secret for storage on disk.
///
/// On Windows this uses DPAPI (`CryptProtectData`): only the same Windows user on the same
/// PC can decrypt it, so copying the data folder elsewhere, or another account on the PC,
/// does not reveal it. On other systems the value is kept as it is.
pub fn protect(plain: &str) -> String {
    if plain.is_empty() || plain.starts_with(PREFIX) {
        return plain.to_owned();
    }
    match imp::protect(plain.as_bytes()) {
        Some(blob) => format!("{PREFIX}{}", hex::encode(blob)),
        None => plain.to_owned(),
    }
}

/// The reverse of [`protect`]. Values from before encryption existed are returned as they
/// are; one that cannot be decrypted (another user or PC) becomes empty.
pub fn unprotect(stored: &str) -> String {
    let Some(blob) = stored.strip_prefix(PREFIX) else {
        return stored.to_owned();
    };
    let plain = hex::decode(blob).ok().and_then(|b| imp::unprotect(&b)).and_then(|b| String::from_utf8(b).ok());
    plain.unwrap_or_else(|| {
        tracing::warn!("a saved secret could not be decrypted (another user or PC); it was cleared");
        String::new()
    })
}

#[cfg(windows)]
mod imp {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

    /// Mixed into the encryption, so that the values belong to this app.
    const ENTROPY: &[u8] = b"ab-download-manager-rs/secrets/v1";

    /// What Windows only reads (the type has no variant for that).
    fn input(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
    }

    /// Copy what Windows returned, and give its memory back.
    fn take(output: &CRYPT_INTEGER_BLOB) -> Option<Vec<u8>> {
        if output.pbData.is_null() {
            return None;
        }
        // SAFETY: Windows returned `cbData` bytes at `pbData`, which are ours to free once.
        unsafe {
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Some(bytes)
        }
    }

    pub(super) fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let (data, entropy, mut output) = (input(data), input(ENTROPY), CRYPT_INTEGER_BLOB::default());
        // SAFETY: the inputs outlive the call, and the output is only used if it succeeds.
        let ok = unsafe {
            CryptProtectData(&raw const data, null(), &raw const entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &raw mut output)
        };
        if ok == 0 { None } else { take(&output) }
    }

    pub(super) fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let (data, entropy, mut output) = (input(data), input(ENTROPY), CRYPT_INTEGER_BLOB::default());
        // SAFETY: as in `protect`; the description Windows could return is not asked for.
        let ok = unsafe {
            CryptUnprotectData(&raw const data, null_mut(), &raw const entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &raw mut output)
        };
        if ok == 0 { None } else { take(&output) }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn protect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub(super) fn unprotect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let stored = protect("session=abc; token=xyz");
        if cfg!(windows) {
            assert!(stored.starts_with(PREFIX));
            assert!(!stored.contains("session"));
        }
        assert_eq!(unprotect(&stored), "session=abc; token=xyz");
        assert_eq!(unprotect("legacy-plain"), "legacy-plain");
        assert_eq!(protect(""), "");
        assert_eq!(unprotect("dpapi:00ff"), "", "garbage is cleared, not returned");
    }
}
