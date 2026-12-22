//! The publisher's tool for signed updates.
//!
//! ```text
//! abdm-release keygen [--key FILE]       create the signing key (once)
//! abdm-release pubkey [--key FILE]       print the public key to compile into the app
//! abdm-release sign --installer FILE --version X.Y.Z [--notes TEXT] [--out latest.json] [--key FILE]
//! abdm-release check [--repo OWNER/NAME] [--current X.Y.Z]   verify the live release (token: ABDM_UPDATE_TOKEN)
//! ```

mod signing_key;

use abdm_core::http::build_client;
use abdm_core::update::{self, APP_ID, ReleasePayload, Source, current_target, sign_manifest, verify_manifest};
use abdm_core::{DEFAULT_UPDATE_REPO, ProxySettings};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "usage: abdm-release keygen | pubkey | sign --installer FILE --version X.Y.Z [--notes TEXT] [--out FILE] | check [--repo O/N] [--current X.Y.Z] (token in ABDM_UPDATE_TOKEN)";

fn main() -> ExitCode {
    match run(&Arguments(env::args().skip(1).collect())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &Arguments) -> Result<()> {
    let key_file = arguments.value("--key").map_or_else(signing_key::default_file, PathBuf::from);
    match arguments.command() {
        Some("keygen") => create_key(&key_file),
        Some("pubkey") => print_public_key(&key_file),
        Some("sign") => sign(arguments, &key_file),
        Some("check") => check(arguments, &key_file),
        _ => Err(USAGE.into()),
    }
}

/// The command line: a command, and options with one value each.
struct Arguments(Vec<String>);

impl Arguments {
    fn command(&self) -> Option<&str> {
        self.0.first().map(String::as_str)
    }

    fn value(&self, option: &str) -> Option<&str> {
        let mut arguments = self.0.iter();
        arguments.find(|argument| *argument == option)?;
        arguments.next().map(String::as_str)
    }

    fn required(&self, option: &str) -> Result<&str> {
        self.value(option).ok_or_else(|| format!("{option} is required").into())
    }
}

fn create_key(key_file: &Path) -> Result<()> {
    let key = signing_key::create(key_file)?;
    println!("signing key: {}", key_file.display());
    println!("public key:  {}", hex::encode(key.verifying_key().to_bytes()));
    Ok(())
}

fn print_public_key(key_file: &Path) -> Result<()> {
    println!("{}", hex::encode(signing_key::load(key_file)?.verifying_key().to_bytes()));
    Ok(())
}

/// Write the signed manifest for an installer.
fn sign(arguments: &Arguments, key_file: &Path) -> Result<()> {
    let installer = Path::new(arguments.required("--installer")?);
    let version = arguments.required("--version")?;
    let output = arguments.value("--out").unwrap_or("latest.json");
    let key = signing_key::load(key_file)?;
    let bytes = fs::read(installer).map_err(|e| format!("{}: {e}", installer.display()))?;
    let payload = ReleasePayload {
        app: APP_ID.into(),
        version: version.into(),
        target: current_target().into(),
        file: installer.file_name().and_then(OsStr::to_str).ok_or("bad installer name")?.into(),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&bytes)),
        notes: arguments.value("--notes").unwrap_or_default().into(),
        pub_date: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs()),
    };
    let manifest = sign_manifest(&payload, &key);
    // What the app would refuse must not be published.
    verify_manifest(manifest.as_bytes(), &key.verifying_key())?;
    fs::write(output, manifest)?;
    println!("signed {} {} -> {output}", payload.file, payload.version);
    Ok(())
}

/// Look for an update like the app does, to see that a published release works.
fn check(arguments: &Arguments, key_file: &Path) -> Result<()> {
    let repo = arguments.value("--repo").unwrap_or(DEFAULT_UPDATE_REPO);
    let current = arguments.value("--current").unwrap_or("0.0.0");
    let token = env::var("ABDM_UPDATE_TOKEN").unwrap_or_default();
    let key = signing_key::load(key_file)?.verifying_key();
    let source = Source::github(repo, &token)?;
    let client = build_client(&ProxySettings::default())?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    match runtime.block_on(update::check(&client, &source, current, &key))? {
        Some(update) => println!("update available: {} ({}, {} bytes)", update.version, update.file, update.size),
        None => println!("no newer version than {current}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Arguments {
        Arguments(list.iter().map(|&argument| argument.to_owned()).collect())
    }

    #[test]
    fn command_lines() {
        let given = arguments(&["sign", "--version", "1.2.3", "--notes"]);
        assert_eq!(given.command(), Some("sign"));
        assert_eq!((given.value("--version"), given.value("--notes"), given.value("--out")), (Some("1.2.3"), None, None));
        assert_eq!(given.required("--installer").unwrap_err().to_string(), "--installer is required");
        assert_eq!(run(&arguments(&[])).unwrap_err().to_string(), USAGE);
        assert_eq!(run(&arguments(&["publish"])).unwrap_err().to_string(), USAGE);
    }

    #[test]
    fn a_signed_release_is_one_the_app_accepts() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        let (key, installer, manifest) = (path("test.key"), path("App-1.2.3-setup.exe"), path("latest.json"));
        fs::write(&installer, b"installer").unwrap();
        run(&arguments(&["keygen", "--key", &key])).unwrap();
        let sign = |version: &str| {
            run(&arguments(&["sign", "--installer", &installer, "--version", version, "--notes", "New", "--out", &manifest, "--key", &key]))
        };
        sign("1.2.3").unwrap();

        let public_key = signing_key::load(Path::new(&key)).unwrap().verifying_key();
        let payload = verify_manifest(&fs::read(&manifest).unwrap(), &public_key).unwrap();
        assert_eq!((payload.file.as_str(), payload.size), ("App-1.2.3-setup.exe", 9));
        assert_eq!((payload.version.as_str(), payload.notes.as_str()), ("1.2.3", "New"));
        assert_eq!(payload.sha256, hex::encode(Sha256::digest(b"installer")));

        fs::remove_file(&manifest).unwrap();
        assert!(sign("one").is_err());
        assert!(!Path::new(&manifest).exists(), "a manifest that the app would refuse is not written");
    }
}
