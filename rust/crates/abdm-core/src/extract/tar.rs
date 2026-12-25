//! Running Windows' `tar.exe`.

use super::left_out::LeftOut;
use crate::files;
use crate::sys::{self, ProcessTree};
use std::fs::File;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

const MAX_ENTRIES: usize = 100_000;
/// A longer list of names is refused (this holds about 100,000 long ones).
const MAX_LISTING: usize = 32 * 1024 * 1024;
/// Of what `tar.exe` has to complain about, this much is read.
const MAX_ERRORS: usize = 1024 * 1024;
const LIST_TIMEOUT: Duration = Duration::from_mins(2);
const EXTRACT_TIMEOUT: Duration = Duration::from_hours(2);
#[cfg(feature = "media")]
const PICK_TIMEOUT: Duration = Duration::from_mins(10);
const SPACE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// The names in an archive, but not those that `tar.exe` cannot read (it does not extract these
/// either). Fails if one of them is not safe to extract.
pub(crate) async fn list(archive: &Path) -> Result<Vec<String>, String> {
    let mut tar = Tar::start(archive, Task::List)?;
    let output = tar.child.stdout.take();
    let read = async {
        let listing = beginning(output, MAX_LISTING + 1).await;
        if listing.len() > MAX_LISTING { Err("the archive lists too many files".to_owned()) } else { Ok(listing) }
    };
    let work = async { tokio::try_join!(read, tar.finish()) };
    let (listing, _) = tokio::time::timeout(LIST_TIMEOUT, work).await.map_err(|_| "reading the archive took too long")??;

    let names: Vec<String> = String::from_utf8_lossy(&listing).lines().filter(|name| !name.is_empty()).map(str::to_owned).collect();
    if names.len() > MAX_ENTRIES {
        return Err(format!("the archive holds more than {MAX_ENTRIES} entries"));
    }
    names.iter().try_for_each(|name| check_name(name))?;
    Ok(names)
}

/// Extract an archive into a folder. Stops when `cancel` says so, or when less than
/// `min_free_space` bytes are left on the disk. Returns what could not be created.
pub(super) async fn extract(archive: &Path, into: &Path, min_free_space: u64, cancel: &CancellationToken) -> Result<LeftOut, String> {
    let mut tar = Tar::start(archive, Task::ExtractInto(into))?;
    let why = tokio::select! {
        biased;
        () = cancel.cancelled() => "stopped",
        () = disk_is_almost_full(into, min_free_space) => {
            "stopped: the disk is almost full (the archive unpacks to more than the free space)"
        }
        () = tokio::time::sleep(EXTRACT_TIMEOUT) => "extracting took too long",
        result = tar.finish() => return result,
    };
    tar.stop().await;
    Err(why.to_owned())
}

/// Extract only some files of an archive that we chose ourselves. `files` are their names in it;
/// the first `depth` folders of these are left out in the folder `into`. All of them are needed.
#[cfg(feature = "media")]
pub(crate) async fn pick(archive: &Path, files: &[String], depth: usize, into: &Path) -> Result<(), String> {
    let mut tar = Tar::start(archive, Task::Pick { files, depth, into })?;
    if let Ok(result) = tokio::time::timeout(PICK_TIMEOUT, tar.finish()).await {
        return result?.describe().map_or(Ok(()), Err);
    }
    tar.stop().await;
    Err("extracting took too long".to_owned())
}

/// What `tar.exe` can do with an archive.
#[derive(Debug, Clone, Copy)]
enum Task<'a> {
    List,
    ExtractInto(&'a Path),
    #[cfg(feature = "media")]
    Pick {
        files: &'a [String],
        depth: usize,
        into: &'a Path,
    },
}

/// A running `tar.exe`. It is ended when this is dropped.
struct Tar {
    child: Child,
    _tree: Option<ProcessTree>,
}

impl Tar {
    fn start(archive: &Path, task: Task<'_>) -> Result<Self, String> {
        let archive = File::open(archive).map_err(|e| format!("the archive could not be read: {e}"))?;
        let child = command(task)?.stdin(archive).spawn().map_err(|e| format!("tar.exe could not be started: {e}"))?;
        Ok(Self { _tree: ProcessTree::contain(&child), child })
    }

    /// Wait until it is done. Returns what it had to leave out. Fails if it could not read the
    /// archive.
    async fn finish(&mut self) -> Result<LeftOut, String> {
        let errors = beginning(self.child.stderr.take(), MAX_ERRORS);
        let (status, errors) = tokio::join!(self.child.wait(), errors);
        if status.map_err(|e| e.to_string())?.success() {
            return Ok(LeftOut::default());
        }
        let is_cut_off = errors.len() == MAX_ERRORS;
        let errors = String::from_utf8_lossy(&errors);
        let lines = if is_cut_off { errors.rsplit_once('\n').map_or("", |(lines, _)| lines) } else { &*errors };
        LeftOut::read(lines).ok_or_else(|| explain(&errors))
    }

    /// End it, and wait until it has let go of its files.
    async fn stop(&mut self) {
        let _ = self.child.kill().await;
    }
}

/// `tar.exe`, ready to read the archive that it gets as its input.
///
/// It could not open an archive or a folder with letters in its name that are not in the code
/// page of this PC (say, Japanese ones on an English PC). So it is given neither of these names:
/// the archive is already open, and the folder is the one it starts in.
fn command(task: Task<'_>) -> Result<Command, String> {
    let system = sys::system_dir().filter(|system| system.join("tar.exe").is_file());
    let system = system.ok_or("Windows' tar.exe was not found (it comes with Windows 10 1803 and later)")?;
    let mut command = Command::from(sys::hidden_command(system.join("tar.exe")));
    match task {
        Task::List => command.args(["-tf", "-"]).current_dir(&system).stdout(Stdio::piped()),
        Task::ExtractInto(folder) => command.args(["-xf", "-"]).current_dir(folder).stdout(Stdio::null()),
        #[cfg(feature = "media")]
        Task::Pick { files, depth, into } => {
            command.args(["-xf", "-", "--strip-components", &depth.to_string()]).args(files).current_dir(into).stdout(Stdio::null())
        }
    };
    // For a few rare kinds of compression it starts another program, which it looks for in the
    // folder it starts in (Windows' own, or a new and empty one) and in PATH. This way it can
    // only find programs that belong to Windows.
    command.env("PATH", system);
    command.stderr(Stdio::piped()).kill_on_drop(true);
    Ok(command)
}

/// Up to `max` bytes of what a program prints. After an error, what came before it still counts.
async fn beginning(output: Option<impl AsyncRead + Unpin>, max: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(output) = output {
        let _ = output.take(max as u64).read_to_end(&mut bytes).await;
    }
    bytes
}

/// Ends once less than `min_free` bytes are left on the disk with `folder`.
async fn disk_is_almost_full(folder: &Path, min_free: u64) {
    loop {
        let folder = folder.to_path_buf();
        let free = files::blocking(move || Ok(sys::free_space(&folder))).await;
        if matches!(free, Ok(Some(free)) if free < min_free) {
            return;
        }
        tokio::time::sleep(SPACE_CHECK_INTERVAL).await;
    }
}

/// Refuse names that could end up outside of the folder that is extracted to. A `:` in the
/// middle of a name cannot do that: `tar.exe` writes a `_` instead.
fn check_name(name: &str) -> Result<(), String> {
    let path = name.replace('\\', "/");
    let has_drive = |part: &str| matches!(part.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    if path.starts_with('/') || path.split('/').any(|part| part == ".." || has_drive(part)) {
        return Err(format!("the archive contains an unsafe path ({})", path.chars().take(120).collect::<String>()));
    }
    Ok(())
}

/// Why `tar.exe` failed, for the user.
fn explain(errors: &str) -> String {
    let lower = errors.to_ascii_lowercase();
    if ["encrypt", "crypto", "passphrase", "password"].iter().any(|word| lower.contains(word)) {
        return "the archive is password-protected".to_owned();
    }
    // The very last line often says only that there were errors.
    let says_why = |line: &&str| !line.is_empty() && !line.contains("Error exit delayed");
    let reason = errors.lines().map(str::trim).rfind(says_why).unwrap_or_default();
    let reason = reason.trim_start_matches("tar.exe: ").trim_start_matches("tar: ");
    if reason.is_empty() {
        "the archive could not be read (damaged or not supported)".to_owned()
    } else {
        format!("the archive could not be read: {}", reason.chars().take(200).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_lead_elsewhere_are_refused() {
        for name in ["folder/file.txt", "./a/b", "a..b/c", "man/File::Spec.3", "Part 1: the start.txt", "file.txt:stream"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        for name in ["../evil", "a/../../b", "/etc/passwd", "C:/Windows/x", "C:evil", "a\\..\\b", "\\\\server\\x", "./C:/x"] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn errors_are_explained() {
        for (errors, explanation) in [
            ("a\ntar.exe: Encrypted file is unsupported\n", "the archive is password-protected"),
            ("tar.exe: Couldn't read passphrase: No such file\r\n", "the archive is password-protected"),
            ("a.txt: Crypto codec not supported yet (ID: 0x6F10701)\r\n", "the archive is password-protected"),
            ("tar.exe: Unrecognized archive format\r\n\r\n", "the archive could not be read: Unrecognized archive format"),
            ("tar.exe: Seek error\r\ntar.exe: Error exit delayed from previous errors\r\n", "the archive could not be read: Seek error"),
            ("tar.exe: Error exit delayed from previous errors\r\n", "the archive could not be read (damaged or not supported)"),
            ("", "the archive could not be read (damaged or not supported)"),
        ] {
            assert_eq!(explain(errors), explanation, "{errors}");
        }
    }

    #[tokio::test]
    async fn only_the_beginning_of_long_output_is_kept() {
        assert_eq!(beginning(Some(&b"12345"[..]), 5).await, b"12345");
        assert_eq!(beginning(Some(&b"123456"[..]), 5).await, b"12345");
        assert_eq!(beginning(None::<&[u8]>, 5).await, b"");
    }

    #[test]
    fn only_programs_of_windows_can_be_started() {
        let Ok(list) = command(Task::List) else { return };
        let system = sys::system_dir().unwrap();
        assert_eq!(list.as_std().get_program(), system.join("tar.exe"));
        assert_eq!(list.as_std().get_current_dir(), Some(system.as_path()));
        let empty = Path::new("empty");
        let into_a_folder = [
            Task::ExtractInto(empty),
            #[cfg(feature = "media")]
            Task::Pick { files: &["a/b".into()], depth: 1, into: empty },
        ]
        .map(|task| command(task).unwrap());
        for command in &into_a_folder {
            assert_eq!(command.as_std().get_current_dir(), Some(empty));
        }
        for command in std::iter::once(&list).chain(&into_a_folder) {
            let path = command.as_std().get_envs().find(|(name, _)| *name == "PATH");
            assert_eq!(path.unwrap().1, Some(system.as_os_str()));
        }
    }

    #[tokio::test]
    async fn an_archive_that_is_gone_is_reported() {
        let why = list(&std::env::temp_dir().join("no such archive.zip")).await.unwrap_err();
        assert!(why.starts_with("the archive could not be read: "), "{why}");
    }
}
