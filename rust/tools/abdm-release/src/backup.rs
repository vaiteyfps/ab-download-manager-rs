//! A copy of the signing key that opens with a password, on any PC.
//!
//! The key itself only opens for the Windows account that made it. If that is lost, and Windows
//! only has to be installed anew for that, the key is lost as well without such a copy.

use crate::Result;
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::SigningKey;
use rand::RngCore;
use rand::rngs::OsRng;

/// The first line of the file. It is also protected against changes.
const HEADER: &str = "abdm-release key backup 1 (argon2id 256 MiB x3, xchacha20-poly1305)";
/// Guessing a password has to be slow: 256 MB of memory and three rounds for each try.
const MEMORY_KIB: u32 = 256 * 1024;
const ROUNDS: u32 = 3;
const SALT: usize = 16;
const NONCE: usize = 24;
/// Shorter passwords can be guessed even so.
pub(crate) const MIN_LENGTH: usize = 12;

/// Lock a key with a password. Returns the text of the file.
pub(crate) fn lock(key: &SigningKey, password: &str) -> Result<String> {
    if password.chars().count() < MIN_LENGTH {
        return Err(format!("the password needs at least {MIN_LENGTH} characters").into());
    }
    let (salt, nonce) = (random::<SALT>()?, random::<NONCE>()?);
    let seed = key.to_bytes();
    let locked = cipher(password, &salt)?
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: &seed, aad: HEADER.as_bytes() })
        .map_err(|_| "the key could not be encrypted")?;
    let text = format!("{HEADER}\n{}\n{}\n{}\n", hex::encode(salt), hex::encode(nonce), hex::encode(locked));
    // A copy that does not open is worse than none.
    if open(&text, password)? != *key {
        return Err("the backup does not open again".into());
    }
    Ok(text)
}

/// Open such a file again.
pub(crate) fn open(text: &str, password: &str) -> Result<SigningKey> {
    let mut lines = text.lines().map(str::trim);
    if lines.next() != Some(HEADER) {
        return Err("this is not a backup of a signing key".into());
    }
    let mut next = || -> Result<Vec<u8>> { Ok(hex::decode(lines.next().unwrap_or_default()).map_err(|_| "the backup is damaged")?) };
    let (salt, nonce, locked) = (next()?, next()?, next()?);
    if salt.len() != SALT || nonce.len() != NONCE {
        return Err("the backup is damaged".into());
    }
    let seed = cipher(password, &salt)?
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: &locked, aad: HEADER.as_bytes() })
        .map_err(|_| "wrong password, or the backup is damaged")?;
    let seed: [u8; 32] = seed.try_into().map_err(|_| "the backup is damaged")?;
    Ok(SigningKey::from_bytes(&seed))
}

/// New random bytes from Windows, or an error: never the zeros they are written over.
fn random<const LENGTH: usize>() -> Result<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    OsRng.try_fill_bytes(&mut bytes).map_err(|e| format!("Windows gave no random numbers: {e}"))?;
    Ok(bytes)
}

fn cipher(password: &str, salt: &[u8]) -> Result<XChaCha20Poly1305> {
    let params = Params::new(MEMORY_KIB, ROUNDS, 1, Some(32)).map_err(|e| e.to_string())?;
    let mut key = [0; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| e.to_string())?;
    Ok(XChaCha20Poly1305::new(&key.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same words with different endings, new for every test.
    fn password(ending: &str) -> String {
        format!("{} {ending}", hex::encode(rand::random::<[u8; 8]>()))
    }

    #[test]
    fn a_backup_opens_with_its_password_only() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let password = &password("Übung");
        let text = lock(&key, password).unwrap();
        assert!(!text.contains(&hex::encode([7; 32])));
        assert_eq!(open(&text, password).unwrap(), key);
        assert_eq!(open(&text.replace('\n', "\r\n"), password).unwrap(), key);
        assert!(open(&text, &password.replace('Ü', "U")).unwrap_err().to_string().starts_with("wrong password"));

        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let other = if lines[3].starts_with('0') { "1" } else { "0" };
        lines[3].replace_range(0..1, other);
        assert!(open(&lines.join("\n"), password).is_err(), "every change is noticed");

        let second = lock(&key, password).unwrap();
        assert_eq!(open(&second, password).unwrap(), key);
        for (line, (old, new)) in text.lines().zip(second.lines()).enumerate().skip(1) {
            assert!(old != new, "line {line}: the salt, the nonce and the locked key are never the same again");
        }
    }

    #[test]
    fn other_files_and_short_passwords_are_refused() {
        let password = password("battery");
        let short = &password[..MIN_LENGTH - 1];
        assert!(lock(&SigningKey::from_bytes(&[7; 32]), short).unwrap_err().to_string().contains("at least 12"));
        for text in ["", "dpapi:00ff", HEADER, &format!("{HEADER}\n00\n00\n00")] {
            assert!(open(text, &password).is_err(), "{text}");
        }
    }
}
