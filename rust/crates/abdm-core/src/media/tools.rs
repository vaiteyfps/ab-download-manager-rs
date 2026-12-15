//! Installing, checking and running yt-dlp and FFmpeg (see the parent module).

use super::*;
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const YTDLP_KEY: &str = include_str!("yt-dlp-signing-key.asc");
/// Fingerprint of yt-dlp's release signing key (Simon Sawicki, yt-dlp signing key).
const YTDLP_FINGERPRINT: &str = "AC0CBBE6848D6A873464AF4E57CF65933B5A7581";
const YTDLP_LATEST: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest";
const YTDLP_DOWNLOAD: &str = "https://github.com/yt-dlp/yt-dlp/releases/download";
const FFMPEG_BASE: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest";
const FFMPEG_ZIP: &str = "ffmpeg-master-latest-win64-gpl-shared.zip";
const MAX_YTDLP: u64 = 200 * 1024 * 1024;
const MAX_FFMPEG: u64 = 600 * 1024 * 1024;
const UPDATE_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(90);
/// Largest page description accepted from yt-dlp.
const MAX_PROBE_OUTPUT: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ToolsState {
    ytdlp: Option<Installed>,
    ffmpeg: Option<Installed>,
    /// When the latest yt-dlp version was last looked up (ms since 1970).
    last_check: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Installed {
    version: String,
    /// SHA-256 of each program file, by file name.
    hashes: Vec<(String, String)>,
}

/// The helper programs in `<data dir>/tools`.
pub struct MediaTools {
    dir: PathBuf,
    state: std::sync::Mutex<ToolsState>,
    install: tokio::sync::Mutex<()>,
    /// Number of yt-dlp processes running (the program can't be replaced meanwhile).
    running: AtomicU64,
}

/// Progress callback for installs: (what, bytes received, total bytes).
pub type InstallProgress<'a> = &'a (dyn Fn(&str, u64, Option<u64>) + Send + Sync);

impl MediaTools {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("tools");
        let state = std::fs::read(dir.join("tools.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { dir, state: std::sync::Mutex::new(state), install: tokio::sync::Mutex::new(()), running: AtomicU64::new(0) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ToolsState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save(&self) -> Result<()> {
        let s = self.state().clone();
        std::fs::create_dir_all(&self.dir)?;
        crate::storage::write_json(&self.dir.join("tools.json"), &s)
    }

    pub fn status(&self) -> ToolsStatus {
        let s = self.state();
        let present = |i: &Option<Installed>| -> Option<String> {
            i.as_ref().filter(|i| i.hashes.iter().all(|(f, _)| self.dir.join(sub(f)).is_file())).map(|i| i.version.clone())
        };
        ToolsStatus { ytdlp: present(&s.ytdlp), ffmpeg: present(&s.ffmpeg) }
    }

    /// Install (or update) yt-dlp and FFmpeg.
    pub async fn install_all(&self, client: &reqwest::Client, progress: InstallProgress<'_>) -> Result<ToolsStatus> {
        self.install_ytdlp(client, progress).await?;
        if self.status().ffmpeg.is_none() {
            self.install_ffmpeg(client, progress).await?;
        }
        Ok(self.status())
    }

    /// Remove both programs.
    pub async fn uninstall(&self) -> Result<()> {
        let _g = self.install.lock().await;
        if self.running.load(Ordering::SeqCst) > 0 {
            return Err(Error::Media("a video download is running; pause it first".into()));
        }
        let _ = std::fs::remove_file(self.dir.join("yt-dlp.exe"));
        let _ = std::fs::remove_dir_all(self.dir.join("ffmpeg"));
        let mut s = self.state();
        s.ytdlp = None;
        s.ffmpeg = None;
        drop(s);
        self.save()
    }

    async fn latest_ytdlp_tag(&self, client: &reqwest::Client) -> Result<String> {
        // GitHub answers ".../releases/latest" with a redirect to ".../releases/tag/<version>".
        let resp = client
            .head(YTDLP_LATEST)
            .timeout(Duration::from_secs(30))
            .send()
            .await?
            .error_for_status()
            .map_err(|e| Error::Media(format!("could not look up the latest yt-dlp: {e}")))?;
        let final_url = resp.url().clone();
        if final_url.host_str() != Some("github.com") || !final_url.path().starts_with("/yt-dlp/yt-dlp/releases/tag/") {
            return Err(Error::Media("could not look up the latest yt-dlp".into()));
        }
        let tag = final_url.path_segments().and_then(|mut s| s.next_back()).unwrap_or_default().to_string();
        // Releases are dated: 2026.12.12 or 2026.12.12.1. Anything else is refused.
        if tag.is_empty() || tag.len() > 20 || !tag.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return Err(Error::Media(format!("unexpected yt-dlp release name {tag:?}")));
        }
        Ok(tag)
    }

    pub async fn install_ytdlp(&self, client: &reqwest::Client, progress: InstallProgress<'_>) -> Result<String> {
        let _g = self.install.lock().await;
        let tag = self.latest_ytdlp_tag(client).await?;
        let base = format!("{YTDLP_DOWNLOAD}/{tag}");
        let sums = fetch_small(client, &format!("{base}/SHA2-256SUMS"), 64 * 1024).await?;
        let sig = fetch_small(client, &format!("{base}/SHA2-256SUMS.sig"), 16 * 1024).await?;
        verify_signature(&sums, &sig)?;
        let expected = sum_for(&String::from_utf8_lossy(&sums), "yt-dlp.exe")
            .ok_or_else(|| Error::Media("the signed checksum list has no yt-dlp.exe".into()))?;
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join("yt-dlp.exe.download");
        let got = fetch_to(client, &format!("{base}/yt-dlp.exe"), &tmp, MAX_YTDLP, &|r, t| progress("yt-dlp", r, t)).await?;
        if got != expected {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::Media("yt-dlp.exe does not match its signed checksum; nothing was installed".into()));
        }
        if self.running.load(Ordering::SeqCst) > 0 {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::Media("a video download is running; try again when it has finished".into()));
        }
        std::fs::rename(&tmp, self.dir.join("yt-dlp.exe"))?;
        {
            let mut s = self.state();
            s.ytdlp = Some(Installed { version: tag.clone(), hashes: vec![("yt-dlp.exe".into(), expected)] });
            s.last_check = crate::model::now_millis();
        }
        self.save()?;
        tracing::info!("installed yt-dlp {tag}");
        Ok(tag)
    }

    /// Update yt-dlp when a newer release is out (at most one lookup a day).
    pub async fn update_if_due(&self, client: &reqwest::Client) {
        let due = {
            let s = self.state();
            s.ytdlp.is_some() && crate::model::now_millis() - s.last_check > UPDATE_EVERY_MS
        };
        if !due || self.running.load(Ordering::SeqCst) > 0 {
            return;
        }
        match self.latest_ytdlp_tag(client).await {
            Ok(tag) if self.status().ytdlp.as_deref() != Some(tag.as_str()) => {
                if let Err(e) = self.install_ytdlp(client, &|_, _, _| {}).await {
                    tracing::warn!("yt-dlp update failed: {e}");
                }
            }
            Ok(_) => {
                self.state().last_check = crate::model::now_millis();
                let _ = self.save();
            }
            Err(e) => tracing::debug!("yt-dlp update check: {e}"),
        }
    }

    pub async fn install_ffmpeg(&self, client: &reqwest::Client, progress: InstallProgress<'_>) -> Result<String> {
        let _g = self.install.lock().await;
        let sums = fetch_small(client, &format!("{FFMPEG_BASE}/checksums.sha256"), 64 * 1024).await?;
        let expected = sum_for(&String::from_utf8_lossy(&sums), FFMPEG_ZIP)
            .ok_or_else(|| Error::Media("the FFmpeg checksum list has no Windows build".into()))?;
        std::fs::create_dir_all(&self.dir)?;
        let zip = self.dir.join("ffmpeg.zip.download");
        let got = fetch_to(client, &format!("{FFMPEG_BASE}/{FFMPEG_ZIP}"), &zip, MAX_FFMPEG, &|r, t| progress("FFmpeg", r, t)).await?;
        let result = async {
            if got != expected {
                return Err(Error::Media("the FFmpeg download does not match its checksum; nothing was installed".into()));
            }
            // Only the programs and their libraries, from the archive's bin folder.
            let entries = crate::extract::list(&zip).await.map_err(Error::Media)?;
            let wanted: Vec<String> = entries
                .into_iter()
                .filter(|e| {
                    let parts: Vec<&str> = e.split('/').collect();
                    parts.len() == 3
                        && parts[1] == "bin"
                        && !parts[2].is_empty()
                        && !parts[2].starts_with('-')
                        && (parts[2].ends_with(".dll") || parts[2] == "ffmpeg.exe" || parts[2] == "ffprobe.exe")
                })
                .collect();
            if !wanted.iter().any(|e| e.ends_with("/ffmpeg.exe")) {
                return Err(Error::Media("the FFmpeg archive has no ffmpeg.exe".into()));
            }
            let staging = self.dir.join("ffmpeg.new");
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir(&staging)?;
            let tar = crate::sys::system_dir().map(|d| d.join("tar.exe")).ok_or_else(|| Error::Media("tar.exe not found".into()))?;
            let mut cmd = tokio::process::Command::new(tar);
            cmd.arg("-xf").arg(&zip).arg("-C").arg(&staging).args(["--strip-components", "2"]).args(&wanted);
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000);
            let status = tokio::time::timeout(Duration::from_secs(600), cmd.status())
                .await
                .map_err(|_| Error::Media("unpacking FFmpeg took too long".into()))??;
            if !status.success() || !staging.join("ffmpeg.exe").is_file() {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(Error::Media("FFmpeg could not be unpacked".into()));
            }
            let mut hashes = Vec::new();
            for exe in ["ffmpeg.exe", "ffprobe.exe"] {
                let p = staging.join(exe);
                hashes.push((format!("ffmpeg/{exe}"), hash_file(p).await?));
            }
            if self.running.load(Ordering::SeqCst) > 0 {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(Error::Media("a video download is running; try again when it has finished".into()));
            }
            let target = self.dir.join("ffmpeg");
            let _ = std::fs::remove_dir_all(&target);
            std::fs::rename(&staging, &target)?;
            let version = format!("build {}", &expected[..12]);
            self.state().ffmpeg = Some(Installed { version: version.clone(), hashes });
            self.save()?;
            tracing::info!("installed FFmpeg ({version})");
            Ok(version)
        }
        .await;
        let _ = std::fs::remove_file(&zip);
        result
    }

    /// yt-dlp's path, after checking it is still the file that was verified at install time.
    async fn checked(&self, which: &Option<Installed>, name: &str) -> Result<Option<PathBuf>> {
        let Some(inst) = which else { return Ok(None) };
        for (file, hash) in &inst.hashes {
            let p = self.dir.join(sub(file));
            if !p.is_file() {
                return Ok(None);
            }
            if &hash_file(p).await? != hash {
                return Err(Error::Media(format!("{name} was changed after it was installed; reinstall it in Settings → Video sites")));
            }
        }
        Ok(Some(self.dir.join(sub(&inst.hashes[0].0))))
    }

    async fn programs(&self) -> Result<(PathBuf, Option<PathBuf>)> {
        let (y, f) = {
            let s = self.state();
            (s.ytdlp.clone(), s.ffmpeg.clone())
        };
        let ytdlp = self
            .checked(&y, "yt-dlp")
            .await?
            .ok_or_else(|| Error::Media("video downloads are not set up yet (Settings → Video sites)".into()))?;
        let ffmpeg = self.checked(&f, "FFmpeg").await?.and_then(|p| p.parent().map(Path::to_path_buf));
        Ok((ytdlp, ffmpeg))
    }

    /// Read what the page offers.
    pub async fn probe(&self, url: &str, proxy: Option<&str>) -> Result<MediaInfo> {
        let link = crate::http::validate_link(url)?.to_string();
        let (ytdlp, _) = self.programs().await?;
        let mut cmd = base_command(&ytdlp, proxy);
        cmd.args(["-J", "--no-playlist", "--flat-playlist", "--", &link]);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        self.running.fetch_add(1, Ordering::SeqCst);
        let out = async {
            let child = cmd.spawn().map_err(|e| Error::Media(format!("yt-dlp could not be started: {e}")))?;
            let _tree = crate::sys::ProcessTree::contain(&child);
            tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
                .await
                .map_err(|_| Error::Media("the site took too long to answer".into()))?
                .map_err(Error::from)
        }
        .await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        let out = out?;
        if !out.status.success() {
            return Err(Error::Media(error_message(&String::from_utf8_lossy(&out.stderr))));
        }
        if out.stdout.len() > MAX_PROBE_OUTPUT {
            return Err(Error::Media("the page description is too large".into()));
        }
        parse_info(&out.stdout)
    }

    /// Download into `work_dir` and return the finished file (inside `work_dir`).
    pub(crate) async fn download(&self, job: MediaJob<'_>) -> Result<PathBuf> {
        let (ytdlp, ffmpeg) = self.programs().await?;
        if job.format == MediaFormat::Mp3 && ffmpeg.is_none() {
            return Err(Error::Media("MP3 needs FFmpeg (Settings → Video sites)".into()));
        }
        let link = crate::http::validate_link(job.url)?.to_string();
        let mut cmd = base_command(&ytdlp, job.proxy);
        cmd.args(job.format.selection(ffmpeg.is_some()));
        if let Some(f) = &ffmpeg {
            cmd.arg("--ffmpeg-location").arg(f);
        }
        if job.rate_limit > 0 {
            cmd.args(["--limit-rate", &job.rate_limit.to_string()]);
        }
        cmd.args([
            "--no-playlist",
            // A link to a whole playlist: one job is one file, so only its first video.
            "--playlist-items",
            "1",
            "--newline",
            "--progress",
            "--no-simulate",
            "--no-mtime",
            "--continue",
            "--print",
            "before_dl:ABDM-S %(filesize,filesize_approx)s",
            "--print",
            "after_move:ABDM-F %(filepath)j",
            "--progress-template",
            "download:ABDM-P %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(info.format_id)j",
            "--progress-template",
            "postprocess:ABDM-PP %(progress.postprocessor)s %(progress.status)s",
            "-o",
            "media.%(ext)s",
            "-P",
        ]);
        cmd.arg(job.work_dir).arg("--").arg(&link);
        cmd.current_dir(job.work_dir).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());

        self.running.fetch_add(1, Ordering::SeqCst);
        let result = run_download(cmd, job.work_dir, job.progress, job.cancel).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

/// One video-site download run.
pub(crate) struct MediaJob<'a> {
    pub url: &'a str,
    pub format: MediaFormat,
    pub work_dir: &'a Path,
    pub rate_limit: u64,
    pub proxy: Option<&'a str>,
    pub progress: &'a MediaProgress,
    pub cancel: &'a tokio_util::sync::CancellationToken,
}

/// Tool file names in the state are relative to the tools folder, with `/`.
fn sub(file: &str) -> PathBuf {
    file.split('/').collect()
}

fn base_command(ytdlp: &Path, proxy: Option<&str>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(ytdlp);
    cmd.args(["--ignore-config", "--no-plugin-dirs", "--encoding", "utf-8", "--color", "never", "--no-warnings"]);
    if let Some(p) = proxy.filter(|p| !p.is_empty()) {
        cmd.args(["--proxy", p]);
    }
    cmd.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8").stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

async fn run_download(
    mut cmd: tokio::process::Command,
    work_dir: &Path,
    progress: &MediaProgress,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<PathBuf> {
    use tokio::io::AsyncBufReadExt;
    let mut child = cmd.spawn().map_err(|e| Error::Media(format!("yt-dlp could not be started: {e}")))?;
    let tree = crate::sys::ProcessTree::contain(&child);
    let stdout = tokio::io::BufReader::new(child.stdout.take().expect("piped")).lines();
    let stderr = tokio::io::BufReader::new(child.stderr.take().expect("piped")).lines();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    for mut lines in [Box::new(stdout) as Box<dyn LineSource>, Box::new(stderr)] {
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(l) = lines.next().await {
                if tx.send(l).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut acc = Accounting::default();
    let mut file: Option<PathBuf> = None;
    let mut errors: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                drop(tree);
                let _ = child.kill().await;
                return Err(Error::Cancelled);
            }
            line = rx.recv() => match line {
                Some(l) => {
                    if let Some(f) = acc.line(&l, progress) {
                        file = Some(f);
                    } else if let Some(e) = l.strip_prefix("ERROR: ") {
                        errors.push(e.to_string());
                    }
                }
                None => break,
            }
        }
    }
    let status = tokio::select! {
        s = child.wait() => s?,
        _ = cancel.cancelled() => { drop(tree); let _ = child.kill().await; return Err(Error::Cancelled); }
    };
    if !status.success() {
        return Err(Error::Media(error_message(&errors.join("\n"))));
    }
    // The finished file must be inside our folder; otherwise look for it there.
    let dir = std::fs::canonicalize(work_dir)?;
    let reported = file.and_then(|f| std::fs::canonicalize(f).ok()).filter(|f| f.parent() == Some(dir.as_path()) && f.is_file());
    reported.or_else(|| find_output(&dir)).ok_or_else(|| Error::Media("yt-dlp finished but no file was found".into()))
}

trait LineSource: Send {
    fn next(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>>;
}
impl<R: tokio::io::AsyncBufRead + Unpin + Send> LineSource for tokio::io::Lines<R> {
    fn next(&mut self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>> {
        Box::pin(async move { self.next_line().await.ok().flatten() })
    }
}

/// The largest finished `media.*` file in the folder.
fn find_output(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            n.starts_with("media.") && !n.ends_with(".part") && !n.ends_with(".ytdl") && !n.contains(".temp.") && p.is_file()
        })
        .max_by_key(|p| p.metadata().map(|m| m.len()).unwrap_or(0))
}

/// Progress across the streams of one download (video, then audio).
#[derive(Default)]
struct Accounting {
    done: u64,
    format: String,
    current: u64,
    current_total: u64,
    estimate: u64,
}

impl Accounting {
    /// Handle one output line; returns the finished file when yt-dlp reports it.
    fn line(&mut self, line: &str, p: &MediaProgress) -> Option<PathBuf> {
        let num = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| v as u64);
        if let Some(rest) = line.strip_prefix("ABDM-S ") {
            self.estimate = num(rest.trim()).unwrap_or(0);
            p.total.store(self.estimate.max(self.done + self.current_total), Ordering::Relaxed);
        } else if let Some(rest) = line.strip_prefix("ABDM-P ") {
            let mut it = rest.splitn(4, ' ');
            let (dl, total, est, fmt) = (it.next()?, it.next()?, it.next()?, it.next().unwrap_or(""));
            if fmt != self.format {
                if !self.format.is_empty() {
                    self.done += self.current.max(self.current_total);
                }
                self.format = fmt.to_string();
                self.current_total = 0;
            }
            self.current = num(dl).unwrap_or(self.current);
            self.current_total = num(total).or_else(|| num(est)).unwrap_or(self.current_total);
            p.bytes.store(self.done + self.current, Ordering::Relaxed);
            p.total.store(self.estimate.max(self.done + self.current_total), Ordering::Relaxed);
            p.processing.store(false, Ordering::Relaxed);
        } else if let Some(rest) = line.strip_prefix("ABDM-PP ") {
            let working = rest.ends_with("started") || rest.ends_with("processing");
            if !rest.starts_with("MoveFiles") {
                p.processing.store(working, Ordering::Relaxed);
            }
        } else if let Some(rest) = line.strip_prefix("ABDM-F ") {
            return serde_json::from_str::<String>(rest.trim()).ok().map(PathBuf::from);
        }
        None
    }
}

/// A readable message from yt-dlp's errors.
fn error_message(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .map(|l| l.trim().trim_start_matches("ERROR: "))
        .find(|l| !l.is_empty() && !l.starts_with("WARNING"))
        .unwrap_or("yt-dlp failed");
    // "[youtube] abc123: Video unavailable" -> "Video unavailable"
    let line = match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, m)| m),
        None => line,
    };
    let lower = line.to_ascii_lowercase();
    if lower.contains("unsupported url") {
        return "this page has no video or audio that can be downloaded".into();
    }
    line.chars().take(300).collect()
}

fn parse_info(json: &[u8]) -> Result<MediaInfo> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| Error::Media(format!("unexpected answer from yt-dlp: {e}")))?;
    let s = |k: &str| v[k].as_str().map(str::to_string);
    let mut info = MediaInfo {
        title: s("title").filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "video".into()),
        duration: v["duration"].as_f64(),
        uploader: s("uploader").or_else(|| s("channel")),
        site: s("extractor_key").or_else(|| s("extractor")).unwrap_or_default(),
        thumbnail: s("thumbnail").filter(|t| t.starts_with("https://")),
        ..Default::default()
    };
    if v["_type"].as_str() == Some("playlist") {
        info.playlist = true;
        info.playlist_count = v["playlist_count"].as_u64().or_else(|| v["entries"].as_array().map(|a| a.len() as u64));
        return Ok(info);
    }
    let has = |f: &serde_json::Value, k: &str| f[k].as_str().is_none_or(|c| c != "none");
    let empty = vec![];
    let formats = v["formats"].as_array().unwrap_or(&empty);
    let single = [v.clone()];
    let formats: &[serde_json::Value] = if formats.is_empty() { &single } else { formats };
    for f in formats {
        if f["protocol"].as_str() == Some("mhtml") || f["ext"].as_str() == Some("mhtml") {
            continue; // storyboards
        }
        let video = f["vcodec"].as_str() != Some("none") && f["height"].as_u64().is_some_and(|h| h > 0);
        if has(f, "acodec") && f["acodec"].as_str() != Some("none") {
            info.has_audio = true;
        }
        if let (true, Some(h)) = (video, f["height"].as_u64()) {
            let h = h as u32;
            if !info.heights.contains(&h) {
                info.heights.push(h);
            }
            if f["acodec"].as_str() != Some("none") && !info.combined_heights.contains(&h) {
                info.combined_heights.push(h);
            }
        }
    }
    info.heights.sort_unstable_by(|a, b| b.cmp(a));
    info.combined_heights.sort_unstable_by(|a, b| b.cmp(a));
    Ok(info)
}

/// `<hex>  <name>` lines (GNU style; `*` marks binary mode).
fn sum_for(list: &str, name: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

/// Check yt-dlp's detached signature over its checksum list.
fn verify_signature(sums: &[u8], sig: &[u8]) -> Result<()> {
    let bad = |e: String| Error::Media(format!("yt-dlp's release signature is not valid: {e}"));
    let key = super::openpgp::primary_rsa_key(YTDLP_KEY).map_err(bad)?;
    if key.fingerprint_hex() != YTDLP_FINGERPRINT {
        return Err(bad("wrong signing key".into()));
    }
    super::openpgp::verify_detached(&key, sums, sig).map_err(bad)
}

async fn read_capped(resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if out.len() + chunk.len() > max {
            return Err(Error::Media("the server sent more data than expected".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn fetch_small(client: &reqwest::Client, url: &str, max: usize) -> Result<Vec<u8>> {
    let resp = client.get(url).timeout(Duration::from_secs(60)).send().await?.error_for_status()?;
    read_capped(resp, max).await
}

/// Stream `url` into `dest`, returning the SHA-256 (lower-case hex).
async fn fetch_to(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    max: u64,
    progress: &(dyn Fn(u64, Option<u64>) + Sync),
) -> Result<String> {
    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    let resp = client.get(url).send().await?.error_for_status()?;
    let total = resp.content_length();
    if total.is_some_and(|t| t > max) {
        return Err(Error::Media("the download is larger than expected".into()));
    }
    let _ = std::fs::remove_file(dest);
    let mut f = tokio::fs::OpenOptions::new().write(true).create_new(true).open(dest).await?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    let mut stream = resp.bytes_stream();
    let mut last = std::time::Instant::now();
    let result = async {
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .map_err(|_| Error::Io(std::io::ErrorKind::TimedOut.into()))?
        {
            let chunk = chunk?;
            got += chunk.len() as u64;
            if got > max {
                return Err(Error::Media("the download is larger than expected".into()));
            }
            hasher.update(&chunk);
            f.write_all(&chunk).await?;
            if last.elapsed() > Duration::from_millis(250) {
                progress(got, total);
                last = std::time::Instant::now();
            }
        }
        f.flush().await?;
        f.sync_all().await?;
        progress(got, total);
        Ok(())
    }
    .await;
    drop(f);
    if let Err(e) = result {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn hash_file(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut f = std::fs::File::open(path)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await
    .map_err(|e| Error::Media(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_checksums_from_a_real_release_verify() {
        // yt-dlp 2026.12.12: its SHA2-256SUMS and SHA2-256SUMS.sig.
        let sums = include_bytes!("test-SHA2-256SUMS");
        let sig = include_bytes!("test-SHA2-256SUMS.sig");
        verify_signature(sums, sig).unwrap();
        assert_eq!(
            sum_for(&String::from_utf8_lossy(sums), "yt-dlp.exe").as_deref(),
            Some("4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6")
        );
        // One changed byte and the signature no longer holds.
        let mut tampered = sums.to_vec();
        tampered[10] ^= 1;
        assert!(verify_signature(&tampered, sig).is_err());
        // A changed signature byte, a cut signature and an empty one are refused too.
        let mut bad_sig = sig.to_vec();
        let last = bad_sig.len() - 1;
        bad_sig[last] ^= 1;
        assert!(verify_signature(sums, &bad_sig).is_err());
        assert!(verify_signature(sums, &sig[..sig.len() - 1]).is_err());
        assert!(verify_signature(sums, b"").is_err());
    }

    #[test]
    fn checksum_lines() {
        let list =
            "abc  short\n471abcd479906e834f49ab5fdae842f6f34560a55df7301866621968b093a596  ffmpeg-master-latest-win64-gpl-shared.zip\n";
        assert!(sum_for(list, FFMPEG_ZIP).is_some());
        assert!(sum_for(list, "short").is_none());
        assert!(sum_for(list, "other.zip").is_none());
    }

    #[test]
    fn progress_across_streams() {
        let p = MediaProgress::default();
        let mut a = Accounting::default();
        a.line("ABDM-S 475961", &p);
        a.line("ABDM-P 1024 223779 NA \"395\"", &p);
        a.line("ABDM-P 223779 223779 NA \"395\"", &p);
        assert_eq!(p.bytes.load(Ordering::Relaxed), 223779);
        a.line("ABDM-P 1000 252182 NA \"251\"", &p);
        assert_eq!(p.bytes.load(Ordering::Relaxed), 224779);
        assert_eq!(p.total.load(Ordering::Relaxed), 475961);
        a.line("ABDM-PP Merger started", &p);
        assert!(p.processing.load(Ordering::Relaxed));
        a.line("ABDM-PP Merger finished", &p);
        assert!(!p.processing.load(Ordering::Relaxed));
        let f = a.line("ABDM-F \"C:\\\\x\\\\media.mkv\"", &p).unwrap();
        assert_eq!(f, PathBuf::from("C:\\x\\media.mkv"));
    }

    #[test]
    fn formats_and_errors() {
        let json = br#"{"title":"T","duration":19,"extractor_key":"Youtube","formats":[
            {"format_id":"sb0","ext":"mhtml","protocol":"mhtml","vcodec":"none","acodec":"none","height":180},
            {"format_id":"140","vcodec":"none","acodec":"mp4a.40.2"},
            {"format_id":"137","vcodec":"avc1","acodec":"none","height":1080},
            {"format_id":"18","vcodec":"avc1","acodec":"mp4a","height":360}]}"#;
        let i = parse_info(json).unwrap();
        assert_eq!(i.heights, vec![1080, 360]);
        assert_eq!(i.combined_heights, vec![360]);
        assert!(i.has_audio && !i.playlist);
        assert_eq!(error_message("WARNING: x\nERROR: [youtube] abc: Video unavailable"), "Video unavailable");
        assert!(error_message("ERROR: Unsupported URL: https://x").contains("no video"));
        assert_eq!(MediaFormat::P720.selection(false), vec!["-f".to_string(), "b[height<=720]/b".to_string()]);
    }
}
