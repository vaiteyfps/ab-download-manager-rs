//! Checking finished downloads with Microsoft Defender's command-line scanner
//! (`MpCmdRun.exe -Scan -ScanType 3 -File <path>`). It needs no administrator rights, and
//! Defender deals with anything it finds (quarantine) as the PC is set up to.

use crate::sys::{self, ProcessTree};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::process::Command;

/// The longest a scan may take before the file is reported as not scanned.
const TIMEOUT: Duration = Duration::from_mins(15);
const MAX_THREAT_NAME: usize = 120;

/// What the virus scan of a file said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum ScanResult {
    /// Nothing was found.
    Clean,
    /// A threat was found (its name, when the scanner gave one).
    Threat(String),
    /// The file could not be scanned, and why (no scanner, another antivirus is active...).
    NotScanned(String),
}

/// A command-line virus scanner: `program args... <file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scanner {
    /// The scanner itself.
    pub program: PathBuf,
    /// What it is told before the file's path.
    pub args: Vec<OsString>,
}

impl Scanner {
    /// Microsoft Defender, if it is installed. It is only looked for in its own folders, which
    /// Windows protects, and never in `PATH`.
    pub fn defender() -> Option<Self> {
        Some(Self { program: find_defender()?, args: ["-Scan", "-ScanType", "3", "-File"].map(OsString::from).to_vec() })
    }

    /// Scan a file, or a folder and everything in it.
    pub async fn scan(&self, path: &Path) -> ScanResult {
        match self.run(path).await {
            Ok(output) => interpret(output.status.code(), &String::from_utf8_lossy(&output.stdout)),
            Err(why) => ScanResult::NotScanned(why),
        }
    }

    async fn run(&self, path: &Path) -> Result<Output, String> {
        let mut command = Command::from(sys::hidden_command(&self.program));
        command.args(&self.args).arg(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let child = command.spawn().map_err(|e| format!("the virus scanner could not be started: {e}"))?;
        let _tree = ProcessTree::contain(&child);
        match tokio::time::timeout(TIMEOUT, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| format!("the virus scan failed: {e}")),
            Err(_) => Err("the virus scan took too long".to_owned()),
        }
    }
}

/// What an exit code of `MpCmdRun` means. 0 is no threat. 2 is a threat, but also a scan that
/// did not work (because Defender is turned off or cannot see the file, for example), which only
/// the report tells apart. With anything else the scan did not run.
fn interpret(code: Option<i32>, report: &str) -> ScanResult {
    match code {
        Some(0) => ScanResult::Clean,
        Some(2) => match (threat_name(report), failure_code(report)) {
            (Some(name), _) => ScanResult::Threat(name),
            (None, Some(failure)) => ScanResult::NotScanned(explain(failure)),
            // Better safe than sorry: it said "threat", and nothing that speaks against it.
            (None, None) => ScanResult::Threat("unknown threat".to_owned()),
        },
        Some(code) => ScanResult::NotScanned(explain(code.cast_unsigned())),
        None => ScanResult::NotScanned("the virus scan was interrupted".to_owned()),
    }
}

/// Why Defender did not scan a file.
fn explain(code: u32) -> String {
    match code {
        0x8007_0002 | 0x8007_0003 | 0x8050_8023 => "Microsoft Defender did not find the file".to_owned(),
        0x8001_06ba | 0x8007_0422 => "Microsoft Defender is turned off".to_owned(),
        _ => format!("Microsoft Defender could not scan the file (code {code:#x})"),
    }
}

/// The code in the line `CmdTool: Failed with hr = 0x80508023. Check ...` of the scanner's report.
/// The name of the scanned file can never be at the beginning of a line.
fn failure_code(report: &str) -> Option<u32> {
    let code = report.lines().find_map(|line| line.trim_start().strip_prefix("CmdTool: Failed with hr = 0x"))?;
    let digits = code.split(|c: char| !c.is_ascii_hexdigit()).next()?;
    u32::from_str_radix(digits, 16).ok()
}

/// The first `Threat : <name>` in the scanner's report, made fit to be shown.
fn threat_name(report: &str) -> Option<String> {
    report
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.trim() == "Threat")
        .map(|(_, name)| name.trim().chars().filter(|c| !c.is_control()).take(MAX_THREAT_NAME).collect::<String>())
        .find(|name| !name.is_empty())
}

/// Defender updates itself into `Platform\<version>`; the version that came with Windows is in
/// `Program Files`.
fn find_defender() -> Option<PathBuf> {
    let folder = |variable: &str, path: &str| std::env::var_os(variable).map(|base| PathBuf::from(base).join(path));
    let platform = folder("ProgramData", r"Microsoft\Windows Defender\Platform");
    let updates = platform.as_deref().map_or_default(newest_first);
    let current = platform.map(|platform| platform.join("CurrentVersion"));
    let original = folder("ProgramFiles", "Windows Defender");
    updates.into_iter().chain(current).chain(original).map(|folder| folder.join("MpCmdRun.exe")).find(|program| program.is_file())
}

/// The folders in `platform` that are named after a version (`4.18.26110.6-0`), the newest
/// first: it is the one Defender uses.
fn newest_first(platform: &Path) -> Vec<PathBuf> {
    let version = |folder: &Path| -> Vec<u64> {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        name.split(|c: char| !c.is_ascii_digit()).filter_map(|number| number.parse().ok()).collect()
    };
    let mut folders: Vec<_> = std::fs::read_dir(platform)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| (version(&entry.path()), entry.path()))
        .filter(|(version, _)| !version.is_empty())
        .collect();
    folders.sort();
    folders.into_iter().rev().map(|(_, folder)| folder).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_scanner_results() {
        assert_eq!(interpret(Some(0), "Scanning x found no threats."), ScanResult::Clean);
        let report = "Scanning C:\\x\\eicar.com found 1 threats.\n\n<===LIST OF DETECTED THREATS===>\n\
                      ----- Threat information -----\nThreat                  : Virus:DOS/EICAR_Test_File\n Resources : 1 total\n";
        assert_eq!(interpret(Some(2), report), ScanResult::Threat("Virus:DOS/EICAR_Test_File".into()));
        assert_eq!(interpret(Some(2), "garbage"), ScanResult::Threat("unknown threat".into()));
        assert!(matches!(interpret(Some(-2_147_467_259), ""), ScanResult::NotScanned(why) if why.contains("0x80004005")));
        assert!(matches!(interpret(None, ""), ScanResult::NotScanned(_)));
    }

    #[test]
    fn a_scan_that_does_not_work_is_not_a_threat() {
        let failed =
            |code: &str| format!("Scan starting...\nCmdTool: Failed with hr = {code}. Check C:\\Temp\\MpCmdRun.log for more information\n");
        let not_scanned = |why: &str| ScanResult::NotScanned(why.into());
        assert_eq!(interpret(Some(2), &failed("0x80508023")), not_scanned("Microsoft Defender did not find the file"));
        assert_eq!(interpret(Some(2), &failed("0x800106ba")), not_scanned("Microsoft Defender is turned off"));
        assert_eq!(interpret(Some(2), &failed("0x80004005")), not_scanned("Microsoft Defender could not scan the file (code 0x80004005)"));
        // A threat counts, whatever else went wrong.
        let both = format!("Threat                  : Virus:DOS/EICAR_Test_File\n{}", failed("0x80508023"));
        assert_eq!(interpret(Some(2), &both), ScanResult::Threat("Virus:DOS/EICAR_Test_File".into()));
        // The name of a file cannot pretend that the scan did not work.
        let name = "Scanning C:\\x\\CmdTool: Failed with hr = 0x80508023.exe found 1 threats.";
        assert_eq!(interpret(Some(2), name), ScanResult::Threat("unknown threat".into()));
    }

    #[test]
    fn results_are_saved_as_before() {
        for (result, saved) in [
            (ScanResult::Clean, r#"{"result":"clean"}"#),
            (ScanResult::Threat("x".into()), r#"{"result":"threat","detail":"x"}"#),
            (ScanResult::NotScanned("y".into()), r#"{"result":"not_scanned","detail":"y"}"#),
        ] {
            assert_eq!(serde_json::to_string(&result).unwrap(), saved);
            assert_eq!(serde_json::from_str::<ScanResult>(saved).unwrap(), result);
        }
    }

    #[test]
    fn the_newest_defender_is_used() {
        let dir = tempfile::tempdir().unwrap();
        for version in ["4.18.9.1-0", "4.18.26110.6-0", "4.18.2511.12-0", "Backup"] {
            std::fs::create_dir(dir.path().join(version)).unwrap();
        }
        let names: Vec<_> = newest_first(dir.path()).iter().map(|f| f.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["4.18.26110.6-0", "4.18.2511.12-0", "4.18.9.1-0"]);
        assert_eq!(newest_first(&dir.path().join("missing")), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn a_missing_scanner_is_reported() {
        let scanner = Scanner { program: std::env::temp_dir().join("no-such-scanner.exe"), args: Vec::new() };
        assert!(matches!(scanner.scan(Path::new("x")).await, ScanResult::NotScanned(why) if why.contains("could not be started")));
    }

    #[tokio::test]
    #[ignore = "needs Microsoft Defender"]
    async fn real_defender_reports_clean_file() {
        let Some(scanner) = Scanner::defender() else { return };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello world.txt");
        std::fs::write(&file, b"hello world").unwrap();
        assert_eq!(scanner.scan(&file).await, ScanResult::Clean);
    }
}
