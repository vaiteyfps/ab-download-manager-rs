//! The private key that signs updates.
//!
//! The file is encrypted for the current Windows user (DPAPI), so it is of no use on another
//! account or PC. Installed copies of the app only take updates that are signed with this
//! key: without it, they never get another one.

use crate::Result;
use abdm_core::sys::{protect, unprotect};
use ed25519_dalek::SigningKey;
use rand::RngCore;
use rand::rngs::OsRng;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where the key is, if `--key` does not say.
pub(crate) fn default_file() -> PathBuf {
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".abdm-rs-release").join("update-signing.key")
}

/// Make a new key and save it in a new file. An existing key is never overwritten.
pub(crate) fn create(path: &Path) -> Result<SigningKey> {
    let mut seed = [0; 32];
    OsRng.fill_bytes(&mut seed);
    let key = SigningKey::from_bytes(&seed);
    save(path, &key)?;
    Ok(key)
}

/// Save a key in a new file, for this Windows account. An existing key is never overwritten.
pub(crate) fn save(path: &Path, key: &SigningKey) -> Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let protected = protect(&hex::encode(key.to_bytes()));
    if cfg!(windows) && !protected.starts_with("dpapi:") {
        return Err("DPAPI encryption failed".into());
    }
    let mut file =
        File::create_new(path).map_err(|e| format!("{}: {e} (a key already exists? it is never overwritten)", path.display()))?;
    file.write_all(protected.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// Read the key from its file.
pub(crate) fn load(path: &Path) -> Result<SigningKey> {
    let stored = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let plain = unprotect(stored.trim());
    if plain.is_empty() {
        return Err("cannot decrypt the signing key (wrong Windows account?)".into());
    }
    let mut seed = [0; 32];
    hex::decode_to_slice(plain.trim(), &mut seed).map_err(|_| "corrupt signing key")?;
    Ok(SigningKey::from_bytes(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_saved_encrypted_and_never_overwritten() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("keys").join("test.key");
        let key = create(&path).unwrap();
        assert_eq!(load(&path).unwrap(), key);
        let stored = fs::read_to_string(&path).unwrap();
        assert!(!cfg!(windows) || !stored.contains(&hex::encode(key.to_bytes())));

        assert!(create(&path).unwrap_err().to_string().contains("never overwritten"));
        assert_eq!(fs::read_to_string(&path).unwrap(), stored);
    }

    #[test]
    fn broken_key_files() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("test.key");
        let problem = || load(&path).unwrap_err().to_string();
        assert!(problem().starts_with("cannot read "));
        for (stored, why) in [
            ("dpapi:00ff", "cannot decrypt the signing key (wrong Windows account?)"),
            ("abcd", "corrupt signing key"),
            ("x", "corrupt signing key"),
        ] {
            fs::write(&path, stored).unwrap();
            assert_eq!(problem(), why);
        }
    }
}
