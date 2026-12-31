//! The publisher's tool for signed updates.
//!
//! ```text
//! abdm-release keygen [--key FILE]       create the signing key (once)
//! abdm-release pubkey [--key FILE]       print the public key to compile into the app
//! abdm-release backup --out FILE [--key FILE]     lock a copy of the signing key with a password
//! abdm-release restore --from FILE [--key FILE]  get the signing key back from such a copy
//! abdm-release sign --installer FILE --version X.Y.Z [--app rust|blood] [--notes TEXT] [--out latest.json] [--key FILE]
//! abdm-release check [--repo OWNER/NAME] [--current X.Y.Z]   verify the live release (token: ABDM_UPDATE_TOKEN)
//! ```

mod backup;
mod signing_key;

use abdm_core::http::build_client;
use abdm_core::update::{self, APP_ID, BLOOD_APP_ID, ReleasePayload, Source, current_target, sign_manifest, verify_manifest_of};
use abdm_core::{DEFAULT_UPDATE_REPO, ProxySettings};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "usage: abdm-release keygen | pubkey | backup --out FILE | restore --from FILE | sign --installer FILE --version X.Y.Z [--app rust|blood] [--notes TEXT] [--out FILE] | check [--repo O/N] [--current X.Y.Z] (token in ABDM_UPDATE_TOKEN)";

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
        Some("backup") => back_up(arguments, &key_file),
        Some("restore") => restore(arguments, &key_file),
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

/// Ask for a new password, and save a copy of the key that opens with it.
fn back_up(arguments: &Arguments, key_file: &Path) -> Result<()> {
    let output = Path::new(arguments.required("--out")?);
    let key = signing_key::load(key_file)?;
    println!("Choose a password for the backup of the signing key, with at least {} characters.", backup::MIN_LENGTH);
    println!("Nothing is shown while you type. Without this password, the backup is of no use to anybody.");
    let password = rpassword::prompt_password("Password: ")?;
    if rpassword::prompt_password("The same once more: ")? != password {
        return Err("the two passwords are not the same; nothing was saved".into());
    }
    let text = backup::lock(&key, &password)?;
    let mut file =
        fs::File::create_new(output).map_err(|e| format!("{}: {e} (an existing file is never overwritten)", output.display()))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    println!("saved and checked: {}", output.display());
    Ok(())
}

/// Ask for the password of a backup, and make its key the one of this Windows account.
fn restore(arguments: &Arguments, key_file: &Path) -> Result<()> {
    let text = fs::read_to_string(arguments.required("--from")?)?;
    let key = backup::open(&text, &rpassword::prompt_password("Password of the backup: ")?)?;
    signing_key::save(key_file, &key)?;
    println!("signing key: {}", key_file.display());
    println!("public key:  {}", hex::encode(key.verifying_key().to_bytes()));
    Ok(())
}

/// Which version of the app an installer is for. Each only takes updates that name it.
fn app_id(arguments: &Arguments, installer: &str) -> Result<&'static str> {
    let is_blood = match arguments.value("--app") {
        None | Some("rust") => false,
        Some("blood") => true,
        Some(other) => return Err(format!("--app is rust or blood, not {other}").into()),
    };
    // A mistake here would send one version to the users of the other.
    if installer.to_ascii_lowercase().contains("blood") != is_blood {
        return Err(format!("{installer} is not the installer of this version of the app (see --app)").into());
    }
    Ok(if is_blood { BLOOD_APP_ID } else { APP_ID })
}

/// Write the signed manifest for an installer.
fn sign(arguments: &Arguments, key_file: &Path) -> Result<()> {
    let installer = Path::new(arguments.required("--installer")?);
    let version = arguments.required("--version")?;
    let output = arguments.value("--out").unwrap_or("latest.json");
    let name = installer.file_name().and_then(OsStr::to_str).ok_or("bad installer name")?;
    let app = app_id(arguments, name)?;
    let key = signing_key::load(key_file)?;
    let bytes = fs::read(installer).map_err(|e| format!("{}: {e}", installer.display()))?;
    let payload = ReleasePayload {
        app: app.into(),
        version: version.into(),
        target: current_target().into(),
        file: name.into(),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&bytes)),
        notes: arguments.value("--notes").unwrap_or_default().into(),
        pub_date: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs()),
    };
    let manifest = sign_manifest(&payload, &key);
    // What the app would refuse must not be published.
    verify_manifest_of(app, manifest.as_bytes(), &key.verifying_key())?;
    fs::write(output, manifest)?;
    println!("signed {} {} for {app} -> {output}", payload.file, payload.version);
    Ok(())
}

/// Look for an update like the app does, to see that a published release works.
fn check(arguments: &Arguments, key_file: &Path) -> Result<()> {
    if arguments.value("--app").is_some_and(|app| app != "rust") {
        return Err("check only knows the releases of the Rust version; the Blood app looks for its own".into());
    }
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
    use abdm_core::update::verify_manifest;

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

    #[test]
    fn each_version_of_the_app_has_updates_of_its_own() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        let (key, manifest) = (path("test.key"), path("latest.json"));
        run(&arguments(&["keygen", "--key", &key])).unwrap();
        let public_key = signing_key::load(Path::new(&key)).unwrap().verifying_key();
        let sign = |name: &str, app: &[&str]| {
            fs::write(path(name), b"installer").unwrap();
            let installer = path(name);
            let mut list = vec!["sign", "--installer", &installer, "--version", "1.2.3", "--out", &manifest, "--key", &key];
            list.extend(app);
            run(&arguments(&list)).map_err(|e| e.to_string())
        };
        sign("App-Blood-setup.exe", &["--app", "blood"]).unwrap();
        let json = fs::read(&manifest).unwrap();
        assert_eq!(verify_manifest_of(BLOOD_APP_ID, &json, &public_key).unwrap().app, BLOOD_APP_ID);
        assert!(verify_manifest(&json, &public_key).unwrap_err().to_string().contains("different app"));
        sign("App-RS-setup.exe", &["--app", "rust"]).unwrap();
        assert!(verify_manifest(&fs::read(&manifest).unwrap(), &public_key).is_ok());

        fs::remove_file(&manifest).unwrap();
        for (name, app) in [
            ("App-Blood-setup.exe", &[][..]),
            ("App-Blood-setup.exe", &["--app", "rust"]),
            ("App-RS-setup.exe", &["--app", "blood"]),
            ("App-RS-setup.exe", &["--app", "other"]),
        ] {
            assert!(sign(name, app).is_err(), "{name} {app:?}");
        }
        assert!(!Path::new(&manifest).exists());
        assert!(run(&arguments(&["check", "--app", "blood", "--key", &key])).is_err());
    }
}
