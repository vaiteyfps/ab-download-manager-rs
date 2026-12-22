//! The API key, which the app shares with the extension and with its own helper programs.

use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// The header that carries the API key.
pub const API_KEY_HEADER: &str = "x-api-key";
/// The header with which a program asks the app to prove that it knows the key: 32 to 128
/// random hex digits.
pub const CHALLENGE_HEADER: &str = "x-abdm-challenge";
/// The header with the app's proof (see [`key_proof`]).
pub const PROOF_HEADER: &str = "x-abdm-proof";

/// 256 random bits as 64 hex digits: a new API key, a challenge, or a name that nobody can
/// guess.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Proves that its maker knows `key`, without giving the key away:
/// `hex(SHA-256(key || 0 || challenge || 0 || key))`.
pub fn key_proof(key: &str, challenge: &str) -> String {
    let mut hasher = Sha256::new();
    for piece in [key, "\0", challenge, "\0", key] {
        hasher.update(piece);
    }
    hex::encode(hasher.finalize())
}

/// Whether two secrets are the same. Every wrong guess of the right length takes equally
/// long, so nobody can work a secret out piece by piece.
pub fn secrets_match(given: &str, expected: &str) -> bool {
    given.as_bytes().ct_eq(expected.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_long() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn proofs_have_a_fixed_form() {
        assert_eq!(key_proof("key", "challenge"), "0617c19e078f76d7a4f8c17f8808f2588df97584e6965cb861692a8b43a8c970");
        assert_ne!(key_proof("key", "challenge"), key_proof("other", "challenge"));
        assert_ne!(key_proof("key", "challenge"), key_proof("key", "other"));
    }

    #[test]
    fn secrets_are_compared_whole() {
        assert!(secrets_match("abc", "abc"));
        assert!(!secrets_match("abc", "abd"));
        assert!(!secrets_match("abc", "ab"));
        assert!(!secrets_match("", "abc"));
    }
}
