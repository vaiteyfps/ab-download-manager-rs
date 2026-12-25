//! Running yt-dlp: asking it what a page offers, and downloading with it.

use super::output::{REPORT_ARGUMENTS, Report, failure, page_info};
use super::tools::{MediaTools, Programs};
use super::{MediaFormat, MediaInfo};
use crate::http::validate_link;
use crate::progress::Progress;
use crate::retry::unless_stopped;
use crate::sys::ProcessTree;
use crate::{Error, Result, files, sys};
use futures_util::{Stream, StreamExt, stream};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::runtime::Handle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const PROBE_TIMEOUT: Duration = Duration::from_secs(90);
/// The largest page description that is accepted.
const MAX_PAGE: usize = 64 * 1024 * 1024;
/// Of the errors about a page, this much is read.
const MAX_ERRORS: usize = 1024 * 1024;

/// A download from a video site. (Not `Debug`: the proxy may hold a password.)
pub(crate) struct MediaJob<'a> {
    /// The address of the page.
    pub(crate) url: &'a str,
    /// What to download.
    pub(crate) format: MediaFormat,
    /// Where the file is put together. What is there already is continued.
    pub(crate) work_dir: &'a Path,
    /// Bytes per second; 0 = no limit.
    pub(crate) rate_limit: u64,
    /// The proxy to connect through.
    pub(crate) proxy: Option<&'a str>,
    /// Told how far it is.
    pub(crate) progress: &'a Progress,
    /// Stops it.
    pub(crate) cancel: &'a CancellationToken,
}

impl MediaTools {
    /// Ask what a page offers.
    pub async fn probe(&self, url: &str, proxy: Option<&str>) -> Result<MediaInfo> {
        let link = validate_link(url)?;
        let programs = self.programs().await?;
        let mut call = programs.ytdlp(proxy);
        call.command.args(["-J", "--no-playlist", "--flat-playlist", "--", link.as_str()]);
        let answer = timeout(PROBE_TIMEOUT, collect(call)).await;
        let answer = answer.map_err(|_| Error::Media("the site took too long to answer".into()))??;
        if answer.stdout.len() > MAX_PAGE {
            return Err(Error::Media("the page description is too large".into()));
        }
        if !answer.status.success() {
            return Err(failure(&String::from_utf8_lossy(&answer.stderr)));
        }
        page_info(&answer.stdout)
    }

    /// Download a video or its sound, and return the finished file (inside the job's
    /// `work_dir`).
    pub(crate) async fn download(&self, job: MediaJob<'_>) -> Result<PathBuf> {
        let programs = self.programs().await?;
        let call = job.call(&programs)?;
        let mut report = Report::default();
        let status = follow(call, job.cancel, |line| report.line(line, job.progress)).await?;
        if !status.success() {
            return Err(report.failure());
        }
        let (folder, reported) = (job.work_dir.to_path_buf(), report.file().map(Path::to_path_buf));
        let file = files::blocking(move || finished_file(&folder, reported.as_deref())).await?;
        file.ok_or_else(|| Error::Media("yt-dlp finished but no file was found".into()))
    }
}

// ------------------------------------------------------------------ the command

/// A program to run.
struct Call {
    command: Command,
    /// What it gets to read. Unlike its arguments, other programs cannot see this.
    input: Option<String>,
    /// Where it puts its temporary files.
    temp: Option<TempFolder>,
}

impl MediaJob<'_> {
    fn call(&self, programs: &Programs<'_>) -> Result<Call> {
        if self.format == MediaFormat::Mp3 && programs.ffmpeg.is_none() {
            return Err(Error::Media("MP3 needs FFmpeg (Settings → Video sites)".into()));
        }
        let link = validate_link(self.url)?;
        let mut call = programs.ytdlp(self.proxy);
        let command = &mut call.command;
        match &programs.ffmpeg {
            Some(ffmpeg) => command.args(best_streams(self.format)).arg("--ffmpeg-location").arg(ffmpeg),
            None => command.args(whole_streams(self.format)),
        };
        if self.rate_limit > 0 {
            command.args(["--limit-rate", &self.rate_limit.to_string()]);
        }
        // One job is one file: only the first video of a playlist.
        command.args(["--no-playlist", "--playlist-items", "1"]);
        command.args(["--no-simulate", "--no-mtime", "--continue"]).args(REPORT_ARGUMENTS);
        command.args(["-o", "media.%(ext)s", "-P"]).arg(self.work_dir).args(["--", link.as_str()]);
        Ok(call)
    }
}

impl Programs<'_> {
    /// yt-dlp, deaf to every configuration file and plugin on this PC.
    fn ytdlp(&self, proxy: Option<&str>) -> Call {
        let mut command = Command::from(sys::hidden_command(&self.ytdlp));
        command.args(["--ignore-config", "--no-plugin-dirs", "--encoding", "utf-8", "--color", "never", "--no-warnings"]);
        command.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
        let temp = TempFolder::new(&self.temp);
        command.env("TEMP", &temp.0).env("TMP", &temp.0);
        // It looks for helper programs in the folder where it runs, too. In this one is only what
        // the app has put there. In a download folder, one could have come with a download.
        if let Some(tools) = self.ytdlp.parent() {
            command.current_dir(tools);
        }
        // The proxy's address may hold a password, so it is not an argument: it reads this one
        // option as if it was in a configuration file.
        let input = proxy.map(|proxy| format!("--proxy {}\n", quoted(proxy)));
        if input.is_some() {
            command.args(["--config-locations", "-"]);
        }
        Call { command, input, temp: Some(temp) }
    }
}

/// `text` as one value in a configuration file of yt-dlp, which is read like a shell command.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// yt-dlp's arguments for the best streams of a page, which FFmpeg joins or converts.
fn best_streams(format: MediaFormat) -> Vec<String> {
    match format {
        MediaFormat::Mp3 => ["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"].map(str::to_owned).to_vec(),
        MediaFormat::Audio => whole_streams(format),
        _ => {
            let order = format!("{},vcodec:h264,acodec:aac", size_order(format));
            ["-f", "bv*+ba/b", "-S", &order, "--merge-output-format", "mp4/mkv"].map(str::to_owned).to_vec()
        }
    }
}

/// Which size of a video yt-dlp prefers: the largest up to the chosen one, or else the smallest
/// above it. For this it looks at the shorter side, so 1080p is right for an upright video, too.
/// (With a condition like `[height<=1080]` only the small versions of that would be left.)
fn size_order(format: MediaFormat) -> String {
    format.height().map_or_else(|| "res".to_owned(), |height| format!("res:{height}"))
}

/// yt-dlp's arguments for a stream that needs no FFmpeg: for a video, one that already has its
/// sound.
fn whole_streams(format: MediaFormat) -> Vec<String> {
    let choice = if format.is_audio() { "ba[ext=m4a]/ba/b" } else { "b" };
    let mut arguments = vec!["-f".to_owned(), choice.to_owned()];
    if format.height().is_some() {
        arguments.extend(["-S".to_owned(), size_order(format)]);
    }
    arguments
}

// ------------------------------------------------------------------ the process

/// A running program. When this is dropped it ends, together with every program it started.
struct Process {
    /// Dropped first, so that all of them end at once.
    tree: Option<ProcessTree>,
    child: Child,
    /// Dropped last, when nothing needs it any more.
    _temp: Option<TempFolder>,
}

impl Process {
    async fn start(Call { mut command, input, temp }: Call) -> Result<Self> {
        let failed = |e: io::Error| Error::Media(format!("yt-dlp could not be started: {e}"));
        if let Some(TempFolder(folder)) = &temp {
            tokio::fs::create_dir_all(folder).await.map_err(failed)?;
        }
        command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let child = command.spawn().map_err(failed)?;
        let mut process = Self { tree: ProcessTree::contain(&child), child, _temp: temp };
        if let (Some(input), Some(mut stdin)) = (input, process.child.stdin.take()) {
            // If it ends before it has read this, its other output says why.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
        Ok(process)
    }

    /// End it, and wait until it has let go of its files.
    async fn stop(mut self) {
        drop(self.tree.take());
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

/// A folder for the temporary files of one run of a program. It is deleted when this is dropped.
///
/// `yt-dlp.exe` unpacks itself into its temporary folder at every start, and deletes that when it
/// ends by itself, but not when it is stopped. So every pause would leave it in `%TEMP%`.
struct TempFolder(PathBuf);

impl TempFolder {
    /// Another one in `folder`. It does not exist yet.
    fn new(folder: &Path) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(folder.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string()))
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let folder = std::mem::take(&mut self.0);
        let delete = move || {
            // Programs that were ended a moment ago may still hold their files.
            for _ in 0..30 {
                match std::fs::remove_dir_all(&folder) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(100)),
                    _ => return,
                }
            }
        };
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(delete)),
            Err(_) => delete(),
        }
    }
}

/// Run a program to its end and collect what it writes: one byte more than `MAX_PAGE` at most,
/// and `MAX_ERRORS` of its errors.
async fn collect(call: Call) -> Result<Output> {
    let mut process = Process::start(call).await?;
    let (stdout, stderr) = (process.child.stdout.take(), process.child.stderr.take());
    let (stdout, stderr) = tokio::try_join!(read(stdout, MAX_PAGE + 1), read(stderr, MAX_ERRORS))?;
    Ok(Output { status: process.child.wait().await?, stdout, stderr })
}

/// Read what a program writes, at most `max` bytes of it.
async fn read(output: Option<impl AsyncRead + Unpin>, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(output) = output {
        output.take(max as u64).read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// Run a program to its end, and hand over every line it writes, also its errors, as it comes.
/// `cancel` ends it; then it has ended when this returns.
async fn follow(call: Call, cancel: &CancellationToken, mut on_line: impl FnMut(&str)) -> Result<ExitStatus> {
    let mut process = Process::start(call).await?;
    let mut output = pin!(stream::select(lines(process.child.stdout.take()), lines(process.child.stderr.take())));
    let end = unless_stopped(cancel, async {
        while let Some(line) = output.next().await {
            on_line(&line);
        }
        process.child.wait().await
    });
    match end.await {
        Ok(status) => Ok(status?),
        Err(stopped) => {
            process.stop().await;
            Err(stopped)
        }
    }
}

/// The lines a program writes, until it closes its output. Text that is not UTF-8 (FFmpeg may
/// write some) must not end the reading: the program could not go on without a reader.
fn lines(output: Option<impl AsyncRead + Unpin>) -> impl Stream<Item = String> {
    stream::unfold(output.map(BufReader::new), |output| async {
        let mut output = output?;
        let mut line = Vec::new();
        let length = output.read_until(b'\n', &mut line).await.ok()?;
        (length > 0).then(|| (String::from_utf8_lossy(&line).trim_end().to_owned(), Some(output)))
    })
}

// ------------------------------------------------------------------ the finished file

/// The file yt-dlp reported, if it really is in `folder`; otherwise the largest finished one
/// there.
fn finished_file(folder: &Path, reported: Option<&Path>) -> io::Result<Option<PathBuf>> {
    let folder = std::fs::canonicalize(folder)?;
    let reported = reported.and_then(|file| std::fs::canonicalize(file).ok());
    if let Some(file) = reported.filter(|file| file.parent() == Some(&folder) && file.is_file()) {
        return Ok(Some(file));
    }
    let finished = std::fs::read_dir(&folder)?.flatten().filter(|entry| is_finished(&entry.file_name().to_string_lossy()));
    let sizes = finished.filter_map(|entry| {
        let file = entry.metadata().ok().filter(Metadata::is_file)?;
        Some((file.len(), entry.path()))
    });
    Ok(sizes.max_by_key(|(size, _)| *size).map(|(_, path)| path))
}

/// Whether this is the name of a finished download, not of something in between.
fn is_finished(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let is_unfinished = [".part", ".ytdl"].iter().any(|end| name.ends_with(end)) || name.contains(".temp.");
    name.starts_with("media.") && !is_unfinished
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_choose_streams() {
        for (format, best, whole) in [
            (MediaFormat::Best, "-f bv*+ba/b -S res,vcodec:h264,acodec:aac --merge-output-format mp4/mkv", "-f b"),
            (MediaFormat::P720, "-f bv*+ba/b -S res:720,vcodec:h264,acodec:aac --merge-output-format mp4/mkv", "-f b -S res:720"),
            (MediaFormat::Audio, "-f ba[ext=m4a]/ba/b", "-f ba[ext=m4a]/ba/b"),
        ] {
            assert_eq!(best_streams(format).join(" "), best);
            assert_eq!(whole_streams(format).join(" "), whole);
        }
        assert_eq!(best_streams(MediaFormat::Mp3).join(" "), "-f ba/b -x --audio-format mp3 --audio-quality 0");
    }

    #[test]
    fn only_finished_files_in_the_folder_count() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("work");
        std::fs::create_dir(&folder).unwrap();
        let outside = dir.path().join("media.mp4");
        std::fs::write(&outside, b"somewhere else").unwrap();
        assert_eq!(finished_file(&folder, Some(&outside)).unwrap(), None);
        for (name, size) in [
            ("media.mp4", 5),
            ("media.mkv", 9),
            ("media.f251.webm.part", 99),
            ("media.mp4.ytdl", 99),
            ("media.temp.mp4", 99),
            ("other.mp4", 99),
        ] {
            std::fs::write(folder.join(name), vec![0; size]).unwrap();
        }
        std::fs::create_dir(folder.join("media.folder")).unwrap();
        let name = |reported: Option<&Path>| {
            let file = finished_file(&folder, reported).unwrap().unwrap();
            file.file_name().unwrap().to_str().unwrap().to_owned()
        };
        assert_eq!(name(Some(&folder.join("media.mp4"))), "media.mp4");
        assert_eq!(name(Some(&outside)), "media.mkv", "the largest instead");
        assert_eq!(name(Some(&folder.join("gone.mp4"))), "media.mkv");
        assert_eq!(name(None), "media.mkv");
    }

    #[tokio::test]
    async fn lines_of_any_kind_are_read() {
        let output = &b"one\r\ntwo\n\n\xff\xfe\nABDM-S 5\nlast"[..];
        let lines: Vec<String> = lines(Some(output)).collect().await;
        assert_eq!(lines, ["one", "two", "", "\u{fffd}\u{fffd}", "ABDM-S 5", "last"]);
    }

    #[tokio::test]
    async fn long_output_is_cut() {
        assert_eq!(read(Some(&b"12345"[..]), 9).await.unwrap(), b"12345");
        assert_eq!(read(Some(&b"12345"[..]), 3).await.unwrap(), b"123");
    }

    /// With Windows' own programs in the place of yt-dlp.
    #[cfg(windows)]
    mod processes {
        use super::*;
        use crate::media::tools::{FileHash, Installed};
        use std::time::Instant;

        fn system_program(name: &str) -> PathBuf {
            sys::system_dir().unwrap().join(name)
        }

        fn cmd(line: &str) -> Call {
            let mut command = Command::from(sys::hidden_command(system_program("cmd.exe")));
            command.args(["/d", "/c"]).raw_arg(line);
            Call { command, input: None, temp: None }
        }

        /// Tools with `tar.exe` in the place of yt-dlp.
        async fn tools(data: &Path) -> MediaTools {
            let tools = MediaTools::new(data);
            std::fs::create_dir_all(data.join("tools")).unwrap();
            std::fs::copy(system_program("tar.exe"), tools.path("yt-dlp.exe")).unwrap();
            let sha256 = crate::checksum::sha256(&tools.path("yt-dlp.exe")).unwrap();
            let hashes = vec![FileHash { file: "yt-dlp.exe".into(), sha256 }];
            tools.record(|state| state.ytdlp = Some(Installed { version: "1".into(), hashes })).await.unwrap();
            tools
        }

        #[tokio::test]
        async fn both_outputs_are_read_to_the_end() {
            let (mut lines, cancel) = (Vec::new(), CancellationToken::new());
            let command = cmd("echo one& echo two 1>&2& echo three& exit /b 3");
            let status = follow(command, &cancel, |line| lines.push(line.to_owned())).await.unwrap();
            assert_eq!(status.code(), Some(3));
            lines.sort();
            assert_eq!(lines, ["one", "three", "two"]);

            let output = collect(cmd("echo one& echo two 1>&2& exit /b 3")).await.unwrap();
            assert_eq!((output.stdout.trim_ascii(), output.stderr.trim_ascii()), (&b"one"[..], &b"two"[..]));
            assert_eq!(output.status.code(), Some(3));
        }

        #[tokio::test]
        async fn a_program_can_get_something_to_read() {
            // `more` writes what it reads. `echo` ends without reading it, which is fine as well.
            for (line, expected) in [("more", "a secret"), ("echo hello", "hello")] {
                let call = Call { input: Some("a secret\n".into()), ..cmd(line) };
                let output = timeout(Duration::from_secs(20), collect(call)).await.unwrap().unwrap();
                assert_eq!(output.stdout.trim_ascii(), expected.as_bytes());
            }
        }

        #[tokio::test]
        async fn stopping_ends_every_program() {
            let cancel = CancellationToken::new();
            let dir = tempfile::tempdir().unwrap();
            let written = dir.path().join("written.txt");
            // A program that has started another one, which would write a file two seconds later.
            let line = format!("cmd /d /c \"echo started& ping -n 3 127.0.0.1 >nul& echo x> \"{}\"\"", written.display());
            let begun = Instant::now();
            let stopped = follow(cmd(&line), &cancel, |line| {
                if line == "started" {
                    cancel.cancel();
                }
            });
            assert!(matches!(stopped.await, Err(Error::Cancelled)));
            assert!(begun.elapsed() < Duration::from_secs(2), "it waited for the program");
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert!(!written.exists());
        }

        /// Like yt-dlp, which unpacks itself when it starts.
        #[tokio::test]
        async fn what_a_stopped_program_has_unpacked_is_deleted() {
            let dir = tempfile::tempdir().unwrap();
            let temp = TempFolder::new(dir.path());
            let folder = temp.0.clone();
            let line = "echo x> \"%TEMP%\\library.dll\"& echo unpacked& ping -n 30 127.0.0.1 >nul";
            let mut call = Call { temp: Some(temp), ..cmd(line) };
            call.command.env("TEMP", &folder);
            let (cancel, mut was_there) = (CancellationToken::new(), false);
            let stopped = follow(call, &cancel, |line| {
                if line == "unpacked" {
                    was_there = folder.join("library.dll").exists();
                    cancel.cancel();
                }
            });
            assert!(matches!(stopped.await, Err(Error::Cancelled)));
            assert!(was_there);
            let begun = Instant::now();
            while folder.exists() {
                assert!(begun.elapsed() < Duration::from_secs(10), "it is still there");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        #[tokio::test]
        async fn yt_dlp_gets_exactly_these_arguments() {
            let dir = tempfile::tempdir().unwrap();
            let tools = tools(dir.path()).await;
            let programs = tools.programs().await.unwrap();
            let (progress, cancel) = (Progress::default(), CancellationToken::new());
            let job = |url, format, rate_limit| MediaJob {
                url,
                format,
                work_dir: dir.path(),
                rate_limit,
                proxy: Some(r#"http://me:se"cret\@proxy:8080"#),
                progress: &progress,
                cancel: &cancel,
            };
            let call = job("https://example.com/watch?v=1", MediaFormat::Best, 1000).call(&programs).unwrap();
            assert_eq!(call.command.as_std().get_current_dir(), programs.ytdlp.parent(), "never in the download folder");
            let arguments: Vec<&str> = call.command.as_std().get_args().map(|argument| argument.to_str().unwrap()).collect();
            let first = ["--ignore-config", "--no-plugin-dirs", "--encoding", "utf-8", "--color", "never", "--no-warnings"];
            assert_eq!(arguments[..7], first);
            // The password stays out of the arguments, which every program on the PC can see.
            assert_eq!(call.input.as_deref(), Some("--proxy \"http://me:se\\\"cret\\\\@proxy:8080\"\n"));
            assert_eq!(arguments[7..13], ["--config-locations", "-", "-f", "b", "--limit-rate", "1000"]);
            assert_eq!(arguments[13..19], ["--no-playlist", "--playlist-items", "1", "--no-simulate", "--no-mtime", "--continue"]);
            assert_eq!(arguments[19..29], REPORT_ARGUMENTS);
            assert_eq!(arguments[29..32], ["-o", "media.%(ext)s", "-P"]);
            // The address comes last, and can never be taken for an option.
            assert_eq!(arguments[32..], [dir.path().to_str().unwrap(), "--", "https://example.com/watch?v=1"]);

            let error = |url, format| job(url, format, 0).call(&programs).err().unwrap().to_string();
            assert!(error("--exec=calc", MediaFormat::P360).contains("link"));
            assert_eq!(error("https://example.com/", MediaFormat::Mp3), "MP3 needs FFmpeg (Settings → Video sites)");
            assert!(programs.ytdlp(None).input.is_none());
        }

        #[tokio::test]
        async fn a_program_that_fails_says_why() {
            let dir = tempfile::tempdir().unwrap();
            let tools = tools(dir.path()).await;
            // It does not know yt-dlp's arguments, and ends with a hint where to find its own.
            let error = tools.probe("https://example.com/", None).await.unwrap_err();
            assert!(matches!(&error, Error::Media(message) if message.contains("--help")), "{error}");
            assert!(matches!(tools.probe("file:///c:/x", None).await, Err(Error::InvalidLink(_))));
            assert!(tools.uninstall().await.is_ok(), "nothing runs any more");
            assert!(tools.probe("https://example.com/", None).await.unwrap_err().to_string().contains("not set up yet"));
        }
    }
}
