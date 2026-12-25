//! Fetching yt-dlp and FFmpeg from their official releases. Nothing takes its place in the
//! tools folder before it has passed its checks.

use super::ToolsStatus;
use super::openpgp::RsaKey;
use super::tools::{FileHash, Installed, MediaTools, Program, State};
use crate::http::{read_limited, send};
use crate::{Error, Result, checksum, extract, files, sys};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::fs::DirEntry;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

/// Told while a program is fetched: its name, the bytes received and the size, if known.
pub type InstallProgress<'a> = &'a (dyn Fn(&str, u64, Option<u64>) + Send + Sync);

const YTDLP_KEY: &str = include_str!("yt-dlp-signing-key.asc");
/// The fingerprint of that key (Simon Sawicki, yt-dlp signing key).
const YTDLP_FINGERPRINT: &str = "AC0CBBE6848D6A873464AF4E57CF65933B5A7581";
const YTDLP_RELEASES: &str = "https://github.com/yt-dlp/yt-dlp/releases";
const FFMPEG_RELEASE: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest";
const FFMPEG_ZIP: &str = "ffmpeg-master-latest-win64-gpl-shared.zip";

const MIB: u64 = 1024 * 1024;
const MAX_YTDLP: u64 = 200 * MIB;
const MAX_FFMPEG: u64 = 600 * MIB;
const MAX_CHECKSUMS: usize = 64 * 1024;
const MAX_SIGNATURE: usize = 16 * 1024;

const UPDATE_EVERY_MILLIS: i64 = 24 * 60 * 60 * 1000;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

const REPORT_EVERY: Duration = Duration::from_millis(250);

impl MediaTools {
    /// Install yt-dlp and FFmpeg. If they are there already, yt-dlp is installed again in its
    /// latest version, and FFmpeg stays unless something is wrong with it.
    pub async fn install_all(&self, client: &Client, progress: InstallProgress<'_>) -> Result<ToolsStatus> {
        let _changing = self.changing.lock().await;
        let version = latest_ytdlp(client).await?;
        self.install_ytdlp(client, &version, progress).await?;
        if !matches!(self.is_intact(Program::Ffmpeg).await, Ok(true)) {
            self.install_ffmpeg(client, progress).await?;
        }
        Ok(self.status())
    }

    /// Update yt-dlp when a newer release is out (looked up at most once a day).
    pub async fn update_if_due(&self, client: &Client) {
        // An install that is under way ends with the latest version anyway.
        let Ok(_changing) = self.changing.try_lock() else { return };
        let is_due = self.last_check().is_some_and(|last| sys::now_millis().saturating_sub(last) > UPDATE_EVERY_MILLIS);
        if !is_due || self.alone().is_none() {
            return;
        }
        let latest = match latest_ytdlp(client).await {
            Ok(latest) => latest,
            Err(e) => {
                tracing::debug!("yt-dlp update check: {e}");
                return;
            }
        };
        let updated = if self.version(Program::YtDlp).as_ref() == Some(&latest) {
            self.record(|state| state.last_check = sys::now_millis()).await
        } else {
            self.install_ytdlp(client, &latest, &|_, _, _| {}).await
        };
        if let Err(e) = updated {
            tracing::warn!("yt-dlp update failed: {e}");
        }
    }

    /// Install the release `version` of yt-dlp. Only while `changing` is held.
    async fn install_ytdlp(&self, client: &Client, version: &str, progress: InstallProgress<'_>) -> Result<()> {
        let release = format!("{YTDLP_RELEASES}/download/{version}");
        let sums = fetch_small(client, &format!("{release}/SHA2-256SUMS"), MAX_CHECKSUMS).await?;
        let signature = fetch_small(client, &format!("{release}/SHA2-256SUMS.sig"), MAX_SIGNATURE).await?;
        verify_signature(&sums, &signature)?;
        let expected = checksum_of("yt-dlp.exe", &sums).ok_or_else(|| Error::Media("the signed checksum list has no yt-dlp.exe".into()))?;

        let new = Unfinished::at(self.path("yt-dlp.exe.download")).await?;
        let url = format!("{release}/yt-dlp.exe");
        let got = fetch_file(client, &url, new.path(), MAX_YTDLP, |received, size| progress("yt-dlp", received, size)).await?;
        if got != expected {
            return Err(Error::Media("yt-dlp.exe does not match its signed checksum; nothing was installed".into()));
        }

        let hashes = vec![FileHash { file: "yt-dlp.exe".into(), sha256: expected }];
        self.put_in_place(&new, "yt-dlp.exe", |state| {
            state.ytdlp = Some(Installed { version: version.to_owned(), hashes });
            state.last_check = sys::now_millis();
        })
        .await?;
        tracing::info!("installed yt-dlp {version}");
        Ok(())
    }

    /// Install the latest build of FFmpeg. Only while `changing` is held.
    async fn install_ffmpeg(&self, client: &Client, progress: InstallProgress<'_>) -> Result<()> {
        let sums = fetch_small(client, &format!("{FFMPEG_RELEASE}/checksums.sha256"), MAX_CHECKSUMS).await?;
        let expected =
            checksum_of(FFMPEG_ZIP, &sums).ok_or_else(|| Error::Media("the FFmpeg checksum list has no Windows build".into()))?;

        let zip = Unfinished::at(self.path("ffmpeg.zip.download")).await?;
        let url = format!("{FFMPEG_RELEASE}/{FFMPEG_ZIP}");
        let got = fetch_file(client, &url, zip.path(), MAX_FFMPEG, |received, size| progress("FFmpeg", received, size)).await?;
        if got != expected {
            return Err(Error::Media("the FFmpeg download does not match its checksum; nothing was installed".into()));
        }

        let new = Unfinished::at(self.path("ffmpeg.new")).await?;
        unpack_ffmpeg(zip.path(), new.path()).await?;
        let unpacked = new.path().to_path_buf();
        let hashes = files::blocking(move || hash_ffmpeg(&unpacked)).await?;
        if !Program::Ffmpeg.is_complete(&hashes) {
            return Err(Error::Media("the FFmpeg archive is not complete; nothing was installed".into()));
        }

        let version = format!("build {expected:.12}");
        let installed = Installed { version: version.clone(), hashes };
        self.put_in_place(&new, "ffmpeg", |state| state.ffmpeg = Some(installed)).await?;
        tracing::info!("installed FFmpeg ({version})");
        Ok(())
    }

    /// Move something new to its place in the tools folder, and remember it there.
    async fn put_in_place(&self, new: &Unfinished, name: &str, remember: impl FnOnce(&mut State)) -> Result<()> {
        // Until its hash is remembered, the new program would look like one that was changed.
        let _alone = self.alone().ok_or_else(|| Error::Media("a video download is running; try again when it has finished".into()))?;
        let (from, to) = (new.path().to_path_buf(), self.path(name));
        files::blocking(move || {
            // An old folder has to go first. An old file is replaced.
            let _ = std::fs::remove_dir_all(&to);
            std::fs::rename(from, to)
        })
        .await?;
        self.record(remember).await
    }
}

/// A file or folder that is not finished: deleted when this is dropped, unless it was moved to
/// its place.
#[derive(Debug)]
struct Unfinished(PathBuf);

impl Unfinished {
    /// Make room for something new: what a crash may have left there is deleted.
    async fn at(path: PathBuf) -> Result<Self> {
        files::blocking(move || {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let new = Self(path);
            new.clear();
            Ok(new)
        })
        .await
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(&self.0).or_else(|_| std::fs::remove_dir_all(&self.0));
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.clear();
    }
}

// ------------------------------------------------------------------ yt-dlp

/// The name of yt-dlp's latest release. GitHub answers `releases/latest` with a redirect to
/// `releases/tag/<name>`.
async fn latest_ytdlp(client: &Client) -> Result<String> {
    let request = client.head(format!("{YTDLP_RELEASES}/latest")).timeout(LOOKUP_TIMEOUT);
    let response =
        send(client, request).await?.error_for_status().map_err(|e| Error::Media(format!("could not look up the latest yt-dlp: {e}")))?;
    release_name(response.url().as_str())
}

/// The release that a `releases/tag/<name>` address is about.
fn release_name(url: &str) -> Result<String> {
    let name = url
        .strip_prefix(YTDLP_RELEASES)
        .and_then(|rest| rest.strip_prefix("/tag/"))
        .ok_or_else(|| Error::Media("could not look up the latest yt-dlp".into()))?;
    // Releases are dated: 2026.12.12 or 2026.12.12.1. Anything else is refused.
    if name.is_empty() || name.len() > 20 || !name.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(Error::Media(format!("unexpected yt-dlp release name {name:?}")));
    }
    Ok(name.to_owned())
}

/// Check yt-dlp's signature of its checksum list.
fn verify_signature(sums: &[u8], signature: &[u8]) -> Result<()> {
    let verified = RsaKey::from_armored(YTDLP_KEY).and_then(|key| {
        if key.fingerprint_hex() != YTDLP_FINGERPRINT {
            return Err("wrong signing key".into());
        }
        key.verify(sums, signature)
    });
    verified.map_err(|e| Error::Media(format!("yt-dlp's release signature is not valid: {e}")))
}

/// The hash of `file` in a list of `<hash>  <file>` lines (`*` before the name marks binary
/// mode).
fn checksum_of(file: &str, list: &[u8]) -> Option<String> {
    String::from_utf8_lossy(list).lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let is_sha256 = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        (is_sha256 && name.trim().trim_start_matches('*') == file).then(|| hash.to_ascii_lowercase())
    })
}

// ------------------------------------------------------------------ FFmpeg

/// Unpack the programs and their libraries into the new folder `to`.
async fn unpack_ffmpeg(zip: &Path, to: &Path) -> Result<()> {
    let entries = extract::list(zip).await.map_err(Error::Media)?;
    let wanted: Vec<String> = entries.into_iter().filter(|entry| is_ffmpeg_file(entry)).collect();
    if wanted.is_empty() {
        // Without names, everything would be unpacked.
        return Err(Error::Media("the FFmpeg archive has no programs in it".into()));
    }
    tokio::fs::create_dir(to).await?;
    let unpacked = extract::pick(zip, &wanted, 2, to).await;
    unpacked.map_err(|why| Error::Media(format!("FFmpeg could not be unpacked: {why}")))
}

/// Whether an entry of the archive is needed: `<build>/bin/` holds the programs and their
/// libraries.
fn is_ffmpeg_file(entry: &str) -> bool {
    let mut parts = entry.split('/');
    let (Some(build), Some("bin"), Some(file), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    // `tar.exe` would take a name that begins with a dash for an option.
    let is_name = !build.starts_with('-') && !file.starts_with('-');
    let is_library = Path::new(file).extension().is_some_and(|extension| extension == "dll");
    is_name && (is_library || matches!(file, "ffmpeg.exe" | "ffprobe.exe"))
}

/// The hashes of the programs and their libraries, which are still in `folder`.
fn hash_ffmpeg(folder: &Path) -> io::Result<Vec<FileHash>> {
    let hash = |entry: io::Result<DirEntry>| {
        let entry = entry?;
        let file = format!("ffmpeg/{}", entry.file_name().to_string_lossy());
        Ok(FileHash { file, sha256: checksum::sha256(&entry.path())? })
    };
    std::fs::read_dir(folder)?.map(hash).collect()
}

// ------------------------------------------------------------------ downloads

/// Download a small file into memory.
async fn fetch_small(client: &Client, url: &str, max: usize) -> Result<Vec<u8>> {
    let response = send(client, client.get(url).timeout(LIST_TIMEOUT)).await?.error_for_status()?;
    read_limited(response, max).await?.ok_or_else(|| Error::Media("the server sent more data than expected".into()))
}

/// Download `url` into the new file `to`. Returns its SHA-256 in lower-case hex.
async fn fetch_file(client: &Client, url: &str, to: &Path, max: u64, progress: impl Fn(u64, Option<u64>)) -> Result<String> {
    let too_large = || Error::Media("the download is larger than expected".into());
    let mut response = send(client, client.get(url)).await?.error_for_status()?;
    let size = response.content_length();
    if size.is_some_and(|size| size > max) {
        return Err(too_large());
    }
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(to).await?;
    let mut hasher = Sha256::new();
    let mut received = 0;
    let mut reported = Instant::now();
    while let Some(chunk) = timeout(STALL_TIMEOUT, response.chunk()).await.map_err(io::Error::from)?? {
        received += chunk.len() as u64;
        if received > max {
            return Err(too_large());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        if reported.elapsed() > REPORT_EVERY {
            progress(received, size);
            reported = Instant::now();
        }
    }
    file.flush().await?;
    file.sync_all().await?;
    progress(received, size);
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, Bytes};
    use axum::routing::get;
    use std::convert::Infallible;
    use std::sync::Mutex;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn signed_checksums_of_a_real_release_verify() {
        // yt-dlp 2026.12.12: its SHA2-256SUMS and SHA2-256SUMS.sig.
        let sums = include_bytes!("test-SHA2-256SUMS");
        let signature = include_bytes!("test-SHA2-256SUMS.sig");
        verify_signature(sums, signature).unwrap();
        assert_eq!(checksum_of("yt-dlp.exe", sums).as_deref(), Some("4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6"));
        // One changed byte and the signature no longer holds.
        let mut tampered = sums.to_vec();
        tampered[10] ^= 1;
        assert!(verify_signature(&tampered, signature).is_err());
        // A changed signature byte, a cut signature and an empty one are refused too.
        let mut bad_signature = signature.to_vec();
        *bad_signature.last_mut().unwrap() ^= 1;
        assert!(verify_signature(sums, &bad_signature).is_err());
        assert!(verify_signature(sums, &signature[..signature.len() - 1]).is_err());
        assert!(verify_signature(sums, b"").is_err());
    }

    #[test]
    fn checksum_lists() {
        let hash = "471abcd479906e834f49ab5fdae842f6f34560a55df7301866621968b093a596";
        let list = format!("abc  short\n{hash}  {FFMPEG_ZIP}\n{} *binary.exe\n", hash.to_uppercase());
        assert_eq!(checksum_of(FFMPEG_ZIP, list.as_bytes()).as_deref(), Some(hash));
        assert_eq!(checksum_of("binary.exe", list.as_bytes()).as_deref(), Some(hash));
        assert!(checksum_of("short", list.as_bytes()).is_none());
        assert!(checksum_of("other.zip", list.as_bytes()).is_none());
    }

    #[test]
    fn release_names_are_dates() {
        let name = |path: &str| release_name(&format!("https://github.com/{path}")).ok();
        assert_eq!(name("yt-dlp/yt-dlp/releases/tag/2026.12.12").as_deref(), Some("2026.12.12"));
        assert_eq!(name("yt-dlp/yt-dlp/releases/tag/2026.12.12.1").as_deref(), Some("2026.12.12.1"));
        for bad in [
            "yt-dlp/yt-dlp/releases",
            "yt-dlp/yt-dlp/releases/tag/",
            "yt-dlp/yt-dlp/releases/tag/nightly",
            "yt-dlp/yt-dlp/releases/tag/2026.12.12/../../x",
            "yt-dlp/yt-dlp/releases/tag/2026.12.12.2026.12.12.1",
            "someone/yt-dlp/releases/tag/2026.12.12",
        ] {
            assert!(name(bad).is_none(), "{bad}");
        }
        assert!(release_name("https://example.com/yt-dlp/yt-dlp/releases/tag/2026.12.12").is_err());
    }

    #[test]
    fn only_programs_and_libraries_are_unpacked() {
        for wanted in ["b/bin/ffmpeg.exe", "b/bin/ffprobe.exe", "b/bin/avcodec-62.dll"] {
            assert!(is_ffmpeg_file(wanted), "{wanted}");
        }
        for other in [
            "b/bin/",
            "b/bin/ffplay.exe",
            "b/bin/readme.txt",
            "b/bin/-x.dll",
            "-b/bin/x.dll",
            "b/lib/x.dll",
            "b/bin/x/y.dll",
            "bin/ffmpeg.exe",
        ] {
            assert!(!is_ffmpeg_file(other), "{other}");
        }
    }

    #[test]
    fn hashes_are_those_of_the_unpacked_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ffmpeg.exe"), b"abc").unwrap();
        assert!(!Program::Ffmpeg.is_complete(&hash_ffmpeg(dir.path()).unwrap()), "ffprobe.exe is missing");
        std::fs::write(dir.path().join("ffprobe.exe"), b"").unwrap();
        std::fs::write(dir.path().join("avcodec-62.dll"), b"").unwrap();
        let hashes = hash_ffmpeg(dir.path()).unwrap();
        assert!(Program::Ffmpeg.is_complete(&hashes));
        assert!(hashes.contains(&FileHash { file: "ffmpeg/ffmpeg.exe".into(), sha256: ABC.into() }));
        assert!(hashes.iter().any(|hash| hash.file == "ffmpeg/avcodec-62.dll"), "the libraries are watched as well");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn only_what_ffmpeg_needs_is_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let pack = |zip: &Path, files: &[&str]| {
            let build = tempfile::tempdir().unwrap();
            for file in files {
                let file = build.path().join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, b"abc").unwrap();
            }
            let mut tar = sys::hidden_command(sys::system_dir().unwrap().join("tar.exe"));
            assert!(tar.arg("-acf").arg(zip).arg("-C").arg(build.path()).arg("b").status().unwrap().success());
        };
        let (zip, to) = (dir.path().join("ffmpeg.zip"), dir.path().join("ffmpeg.new"));
        pack(&zip, &["b/LICENSE.txt", "b/bin/avcodec-62.dll", "b/bin/ffmpeg.exe", "b/bin/ffplay.exe", "b/bin/ffprobe.exe", "b/lib/x.dll"]);
        unpack_ffmpeg(&zip, &to).await.unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&to).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["avcodec-62.dll", "ffmpeg.exe", "ffprobe.exe"]);

        pack(&zip, &["b/ffmpeg.exe", "b/doc/bin/ffmpeg.exe"]);
        let why = unpack_ffmpeg(&zip, &dir.path().join("other")).await.unwrap_err().to_string();
        assert_eq!(why, "the FFmpeg archive has no programs in it");
    }

    #[tokio::test]
    async fn unfinished_things_do_not_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (file, folder) = (dir.path().join("tools").join("file"), dir.path().join("tools").join("folder"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("x"), b"left by a crash").unwrap();
        std::fs::write(&file, b"left by a crash").unwrap();
        let (new_file, new_folder) = (Unfinished::at(file.clone()).await.unwrap(), Unfinished::at(folder.clone()).await.unwrap());
        assert!(!file.exists() && !folder.exists());
        std::fs::write(new_file.path(), b"new").unwrap();
        std::fs::create_dir(new_folder.path()).unwrap();
        std::fs::write(new_folder.path().join("x"), b"new").unwrap();
        // One is finished, the other is not.
        std::fs::rename(new_file.path(), dir.path().join("done")).unwrap();
        drop((new_file, new_folder));
        assert!(dir.path().join("done").exists() && !file.exists() && !folder.exists());
    }

    #[tokio::test]
    async fn programs_in_use_are_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let tools = MediaTools::new(dir.path());
        let install = async |version: &str, content: &[u8]| {
            let new = Unfinished::at(tools.path("yt-dlp.exe.download")).await.unwrap();
            std::fs::write(new.path(), content).unwrap();
            let hashes = vec![FileHash { file: "yt-dlp.exe".into(), sha256: hex::encode(Sha256::digest(content)) }];
            let installed = Installed { version: version.into(), hashes };
            tools.put_in_place(&new, "yt-dlp.exe", |state| state.ytdlp = Some(installed)).await
        };
        install("1", b"abc").await.unwrap();
        let running = tools.programs().await.unwrap();
        assert!(install("2", b"abd").await.unwrap_err().to_string().contains("a video download is running"));
        assert_eq!(std::fs::read(&running.ytdlp).unwrap(), b"abc");
        assert_eq!(tools.status().ytdlp.as_deref(), Some("1"));
        drop(running);
        install("2", b"abd").await.unwrap();
        assert_eq!(std::fs::read(&tools.programs().await.unwrap().ytdlp).unwrap(), b"abd");
        assert_eq!(MediaTools::new(dir.path()).status().ytdlp.as_deref(), Some("2"), "remembered");
    }

    /// A server with `abc` at `/abc`, and at `/abc-stream` without saying how much it is.
    async fn server() -> String {
        let stream =
            || async { Body::from_stream(futures_util::stream::iter(["a", "bc"].map(|part| Ok::<_, Infallible>(Bytes::from(part))))) };
        let site = axum::Router::new().route("/abc", get(|| async { "abc" })).route("/abc-stream", get(stream));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, site).await });
        address
    }

    #[tokio::test]
    async fn downloads_are_hashed_and_limited() {
        let dir = tempfile::tempdir().unwrap();
        let (client, server) = (Client::builder().no_proxy().build().unwrap(), server().await);
        for (name, size) in [("abc", Some(3)), ("abc-stream", None)] {
            let (url, file) = (format!("{server}/{name}"), dir.path().join(name));
            let reports = Mutex::new(Vec::new());
            let hash = fetch_file(&client, &url, &file, 3, |received, size| reports.lock().unwrap().push((received, size))).await;
            assert_eq!(hash.unwrap(), ABC);
            assert_eq!(std::fs::read(&file).unwrap(), b"abc");
            assert_eq!(reports.into_inner().unwrap().last(), Some(&(3, size)));

            assert!(fetch_file(&client, &url, &file, 3, |_, _| {}).await.is_err(), "never over a file that is there");
            let too_large = fetch_file(&client, &url, &dir.path().join("large"), 2, |_, _| {}).await.unwrap_err().to_string();
            assert_eq!(too_large, "the download is larger than expected");
            let _ = std::fs::remove_file(dir.path().join("large"));

            assert_eq!(fetch_small(&client, &url, 3).await.unwrap(), b"abc");
            let too_large = fetch_small(&client, &url, 2).await.unwrap_err().to_string();
            assert_eq!(too_large, "the server sent more data than expected");
        }
        assert!(fetch_small(&client, &format!("{server}/missing"), 3).await.is_err());
    }
}
