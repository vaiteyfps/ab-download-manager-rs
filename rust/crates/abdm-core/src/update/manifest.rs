//! What the publisher signs, and everything that is checked before it is believed.

use super::failed;
use crate::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Stands in every payload, so that a file signed for another app is of no use here.
///
/// Not the name that users see: older versions only accept updates with this one.
pub const APP_ID: &str = "ab-download-manager-rs";
/// The version in Blood, which has updates of its own. This app never takes them.
pub const BLOOD_APP_ID: &str = "ab-download-manager-blood";
const MAX_INSTALLER: u64 = 512 * 1024 * 1024;
const MAX_FILE_NAME: usize = 200;

/// The part of `latest.json` that is signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasePayload {
    /// Which app it is: [`APP_ID`], or [`BLOOD_APP_ID`] for the other version.
    pub app: String,
    /// The version, like `1.2.3`.
    pub version: String,
    /// The kind of PC the installer is for (see [`current_target`]).
    pub target: String,
    /// The name of the installer in the release.
    pub file: String,
    /// Bytes of the installer.
    pub size: u64,
    /// SHA-256 of the installer, in lower-case hex.
    pub sha256: String,
    /// What is new.
    #[serde(default)]
    pub notes: String,
    /// When it was published, in seconds since 1970.
    #[serde(default)]
    pub pub_date: u64,
}

/// `latest.json` itself. Both parts are base64.
#[derive(Debug, Deserialize)]
struct Manifest {
    payload: String,
    signature: String,
}

/// The kind of PC this app was built for. Installers for others are never offered.
pub fn current_target() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "windows-aarch64"
    } else {
        "unsupported"
    }
}

/// Read an Ed25519 public key, written in hex.
pub fn parse_public_key(hex_key: &str) -> Result<VerifyingKey> {
    let mut bytes = [0; 32];
    let decoded = hex::decode_to_slice(hex_key.trim(), &mut bytes).ok();
    decoded.and_then(|()| VerifyingKey::from_bytes(&bytes).ok()).ok_or_else(|| failed("invalid public key"))
}

/// Write a `latest.json` (the publisher's side).
pub fn sign_manifest(payload: &ReleasePayload, key: &SigningKey) -> String {
    let payload = json!(payload).to_string();
    let signature = key.sign(payload.as_bytes()).to_bytes();
    format!("{:#}", json!({ "payload": BASE64.encode(payload), "signature": BASE64.encode(signature) }))
}

/// Check a `latest.json` for this app with the publisher's key, and return what it says.
pub fn verify_manifest(json: &[u8], key: &VerifyingKey) -> Result<ReleasePayload> {
    verify_manifest_of(APP_ID, json, key)
}

/// The same for the app with this id (the publisher's side).
pub fn verify_manifest_of(app: &str, json: &[u8], key: &VerifyingKey) -> Result<ReleasePayload> {
    let malformed = || failed("malformed update manifest");
    let manifest: Manifest = serde_json::from_slice(json).map_err(|_| malformed())?;
    let payload = BASE64.decode(manifest.payload.trim()).map_err(|_| malformed())?;
    let signature = BASE64.decode(manifest.signature.trim()).ok().and_then(|bytes| Signature::from_slice(&bytes).ok());
    let signature = signature.ok_or_else(|| failed("malformed update signature"))?;
    // The signature comes first: what is in the payload is not even looked at without it.
    key.verify(&payload, &signature).map_err(|_| failed("the update is not signed by the publisher of this app; refusing it"))?;
    let payload: ReleasePayload = serde_json::from_slice(&payload).map_err(|_| malformed())?;
    match problem(&payload, app) {
        Some(problem) => Err(failed(problem)),
        None => Ok(payload),
    }
}

/// Whether `candidate` is a higher version than `current`. An older one is never installed,
/// because it could bring back a security hole that has been closed.
pub(super) fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((Version::parse(candidate), Version::parse(current)), (Ok(candidate), Ok(current)) if candidate > current)
}

/// What is wrong with a payload, although it is signed.
fn problem(payload: &ReleasePayload, app: &str) -> Option<&'static str> {
    if payload.app != app {
        Some("the update manifest is for a different app")
    } else if !is_installer_name(&payload.file) {
        Some("invalid installer name in the update manifest")
    } else if !(1..=MAX_INSTALLER).contains(&payload.size) {
        Some("invalid installer size in the update manifest")
    } else if payload.sha256.len() != 64 || !payload.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Some("invalid installer hash in the update manifest")
    } else if Version::parse(&payload.version).is_err() {
        Some("invalid version in the update manifest")
    } else {
        None
    }
}

/// The plain name of an `.exe` file, which cannot lead to another folder.
fn is_installer_name(name: &str) -> bool {
    name.len() <= MAX_FILE_NAME
        && name.to_ascii_lowercase().ends_with(".exe")
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-()+".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    fn payload() -> ReleasePayload {
        ReleasePayload {
            app: APP_ID.into(),
            version: "1.2.3".into(),
            target: current_target().into(),
            file: "AB Download Manager RS_1.2.3_x64-setup.exe".into(),
            size: 10,
            sha256: "a".repeat(64),
            notes: "n".into(),
            pub_date: 1,
        }
    }

    fn verify(manifest: &str) -> Result<ReleasePayload, String> {
        verify_manifest(manifest.as_bytes(), &key().verifying_key()).map_err(|e| e.to_string())
    }

    #[test]
    fn only_the_publishers_signature_counts() {
        let signed = sign_manifest(&payload(), &key());
        assert_eq!(verify(&signed), Ok(payload()));

        let by_someone_else = sign_manifest(&payload(), &SigningKey::from_bytes(&[8; 32]));
        assert!(verify(&by_someone_else).unwrap_err().contains("not signed"));

        // Another payload under the real signature, like a new version number on an old installer.
        let mut forged: serde_json::Value = serde_json::from_str(&signed).unwrap();
        let newer = ReleasePayload { version: "9.9.9".into(), ..payload() };
        forged["payload"] = BASE64.encode(json!(newer).to_string()).into();
        assert!(verify(&forged.to_string()).unwrap_err().contains("not signed"));
    }

    #[test]
    fn broken_manifests_are_refused() {
        let signed: serde_json::Value = serde_json::from_str(&sign_manifest(&payload(), &key())).unwrap();
        for (field, value, why) in [
            ("payload", "%", "malformed update manifest"),
            ("signature", "%", "malformed update signature"),
            ("signature", "AAAA", "malformed update signature"),
            ("signature", "", "malformed update signature"),
        ] {
            let mut broken = signed.clone();
            broken[field] = value.into();
            assert!(verify(&broken.to_string()).unwrap_err().contains(why), "{field}: {value}");
        }
        assert!(verify("").is_err());
        assert!(verify("{}").is_err());
    }

    #[test]
    fn payloads_are_checked() {
        let change = |change: fn(&mut ReleasePayload)| {
            let mut payload = payload();
            change(&mut payload);
            verify(&sign_manifest(&payload, &key()))
        };
        assert!(change(|p| p.size = MAX_INSTALLER).is_ok());
        assert!(change(|p| p.app = "other".into()).unwrap_err().contains("different app"));
        assert!(change(|p| p.app = BLOOD_APP_ID.into()).unwrap_err().contains("different app"));
        for (result, what) in [
            (change(|p| p.file = "..\\..\\evil.exe".into()), "name"),
            (change(|p| p.file = "a..exe".into()), "name"),
            (change(|p| p.file = ".exe".into()), "name"),
            (change(|p| p.file = "C:setup.exe".into()), "name"),
            (change(|p| p.file = "setup.msi.bat".into()), "name"),
            (change(|p| p.file = format!("{}.exe", "a".repeat(200))), "name"),
            (change(|p| p.size = 0), "size"),
            (change(|p| p.size = MAX_INSTALLER + 1), "size"),
            (change(|p| p.sha256 = "zz".into()), "hash"),
            (change(|p| p.sha256 = "A".repeat(64)), "hash"),
            (change(|p| p.sha256 = "g".repeat(64)), "hash"),
            (change(|p| p.version = "latest".into()), "version"),
        ] {
            let why = result.unwrap_err();
            assert!(why.contains(&format!("invalid {what}")) || why.contains(&format!("invalid installer {what}")), "{what}: {why}");
        }
    }

    #[test]
    fn versions_only_go_up() {
        for (candidate, current, newer) in [
            ("0.3.0", "0.2.0", true),
            ("0.10.0", "0.9.9", true),
            ("0.2.0", "0.2.0", false),
            ("0.1.9", "0.2.0", false),
            ("1.0.0-beta", "1.0.0", false),
            ("garbage", "0.2.0", false),
        ] {
            assert_eq!(is_newer(candidate, current), newer, "{candidate} after {current}");
        }
    }

    #[test]
    fn public_keys() {
        let key = key().verifying_key();
        let hex_key = hex::encode(key.as_bytes());
        assert_eq!(parse_public_key(&format!(" {} \n", hex_key.to_uppercase())).unwrap(), key);
        for bad in ["", "abc", "zz", &hex_key[2..], &format!("{hex_key}00")] {
            assert!(parse_public_key(bad).is_err(), "{bad}");
        }
    }
}
