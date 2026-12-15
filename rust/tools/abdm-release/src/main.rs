//! Publisher tool for signed updates.
//!
//! ```text
//! abdm-release keygen [--key FILE]       create the signing key (once)
//! abdm-release pubkey [--key FILE]       print the public key to compile into the app
//! abdm-release sign --installer FILE --version X.Y.Z [--notes TEXT] [--out latest.json] [--key FILE]
//! abdm-release check [--repo OWNER/NAME] [--current X.Y.Z]   verify the live release (token: ABDM_UPDATE_TOKEN)
//! ```
//!
//! The private key is stored encrypted with Windows DPAPI for the current user, so the file
//! is useless on another account or PC. Back it up with `keygen`'s printed instructions in
//! mind: without it, no further updates can be published to installed copies.

use abdm_core::update::{current_target, sign_manifest, ReleasePayload, APP_ID};
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn default_key() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    home.join(".abdm-rs-release").join("update-signing.key")
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn load_key(path: &Path) -> Result<SigningKey, String> {
    let stored = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let plain = abdm_core::sys::unprotect(stored.trim());
    if plain.is_empty() {
        return Err("cannot decrypt the signing key (wrong Windows account?)".into());
    }
    let seed: [u8; 32] = hex::decode(plain.trim()).ok().and_then(|b| b.try_into().ok()).ok_or("corrupt signing key")?;
    Ok(SigningKey::from_bytes(&seed))
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let key_path = arg(&args, "--key").map(PathBuf::from).unwrap_or_else(default_key);
    match args.first().map(String::as_str) {
        Some("keygen") => {
            if let Some(dir) = key_path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let mut seed = [0u8; 32];
            rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
            let key = SigningKey::from_bytes(&seed);
            let protected = abdm_core::sys::protect(&hex::encode(key.to_bytes()));
            if !protected.starts_with("dpapi:") && cfg!(windows) {
                return Err("DPAPI encryption failed".into());
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&key_path)
                .map_err(|e| format!("{}: {e} (a key already exists? it is never overwritten)", key_path.display()))?;
            f.write_all(protected.as_bytes()).map_err(|e| e.to_string())?;
            println!("signing key: {}", key_path.display());
            println!("public key:  {}", hex::encode(key.verifying_key().to_bytes()));
            Ok(())
        }
        Some("pubkey") => {
            println!("{}", hex::encode(load_key(&key_path)?.verifying_key().to_bytes()));
            Ok(())
        }
        Some("sign") => {
            let installer = PathBuf::from(arg(&args, "--installer").ok_or("--installer is required")?);
            let version = arg(&args, "--version").ok_or("--version is required")?;
            let notes = arg(&args, "--notes").unwrap_or_default();
            let out = PathBuf::from(arg(&args, "--out").unwrap_or_else(|| "latest.json".into()));
            let key = load_key(&key_path)?;
            let bytes = std::fs::read(&installer).map_err(|e| format!("{}: {e}", installer.display()))?;
            let file = installer.file_name().and_then(|n| n.to_str()).ok_or("bad installer name")?.to_string();
            let payload = ReleasePayload {
                app: APP_ID.into(),
                version,
                target: current_target().into(),
                file,
                size: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(&bytes)),
                notes,
                pub_date: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            };
            let manifest = sign_manifest(&payload, &key);
            // Refuse to write something the app would reject.
            abdm_core::update::verify_manifest(manifest.as_bytes(), &key.verifying_key()).map_err(|e| e.to_string())?;
            std::fs::write(&out, manifest).map_err(|e| e.to_string())?;
            println!("signed {} {} -> {}", payload.file, payload.version, out.display());
            Ok(())
        }
        Some("check") => {
            // Run the same check the app does against a live release.
            let repo = arg(&args, "--repo").unwrap_or_else(|| abdm_core::DEFAULT_UPDATE_REPO.into());
            let current = arg(&args, "--current").unwrap_or_else(|| "0.0.0".into());
            let token = std::env::var("ABDM_UPDATE_TOKEN").unwrap_or_default();
            let key = load_key(&key_path)?.verifying_key();
            let source = abdm_core::update::Source::github(&repo, &token).map_err(|e| e.to_string())?;
            let client = abdm_core::http::build_client(&Default::default()).map_err(|e| e.to_string())?;
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
            match rt.block_on(abdm_core::update::check(&client, &source, &current, &key)).map_err(|e| e.to_string())? {
                Some(i) => println!("update available: {} ({}, {} bytes)", i.version, i.file, i.size),
                None => println!("no newer version than {current}"),
            }
            Ok(())
        }
        _ => Err("usage: abdm-release keygen | pubkey | sign --installer FILE --version X.Y.Z [--notes TEXT] [--out FILE] | check [--repo O/N] [--current X.Y.Z] (token in ABDM_UPDATE_TOKEN)".into()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
