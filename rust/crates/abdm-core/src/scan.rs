//! Virus scanning of finished downloads with Microsoft Defender's command-line scanner
//! (`MpCmdRun.exe -Scan -ScanType 3 -File <path>`). It needs no administrator rights, and
//! Defender handles anything it finds (quarantine) according to the PC's own policy.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest a single scan may take before the file is reported as not scanned.
const SCAN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum ScanResult {
    Clean,
    /// The scanner reported a threat (its name, when it gave one).
    Threat(String),
    /// The file could not be scanned (scanner missing, another antivirus active, timeout...).
    NotScanned(String),
}

/// A command-line scanner: `program args... <file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scanner {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl Scanner {
    /// Microsoft Defender, if it is installed. Only Defender's own protected folders are
    /// searched (they are writable by the system alone), never `PATH`.
    pub fn defender() -> Option<Self> {
        let program = find_defender()?;
        Some(Self { program, args: ["-Scan", "-ScanType", "3", "-File"].map(OsString::from).to_vec() })
    }

    pub async fn scan(&self, file: &Path) -> ScanResult {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.args)
            .arg(file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return ScanResult::NotScanned(format!("the virus scanner could not be started: {e}")),
        };
        match tokio::time::timeout(SCAN_TIMEOUT, child.wait_with_output()).await {
            Err(_) => ScanResult::NotScanned("the virus scan took too long".into()),
            Ok(Err(e)) => ScanResult::NotScanned(format!("the virus scan failed: {e}")),
            Ok(Ok(out)) => interpret(out.status.code(), &String::from_utf8_lossy(&out.stdout)),
        }
    }
}

/// Map `MpCmdRun` results: exit code 0 = no threats, 2 = threats found, anything else = the
/// scan did not run (for example because another antivirus product is active).
pub fn interpret(code: Option<i32>, output: &str) -> ScanResult {
    match code {
        Some(0) => ScanResult::Clean,
        Some(2) => ScanResult::Threat(threat_name(output).unwrap_or_else(|| "unknown threat".into())),
        Some(c) => ScanResult::NotScanned(format!("Microsoft Defender could not scan the file (code {:#x})", c as u32)),
        None => ScanResult::NotScanned("the virus scan was interrupted".into()),
    }
}

/// The first `Threat : <name>` line of the scanner's report, cleaned up for display.
fn threat_name(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() != "Threat" {
            return None;
        }
        let name: String = value.trim().chars().filter(|c| !c.is_control()).take(120).collect();
        (!name.is_empty()).then_some(name)
    })
}

#[cfg(windows)]
fn find_defender() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(data) = std::env::var_os("ProgramData") {
        let platform = PathBuf::from(data).join(r"Microsoft\Windows Defender\Platform");
        // Platform\<version>\: the newest version is the one Defender currently uses.
        let mut versions: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(&platform)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let v: Vec<u64> =
                    name.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
                (!v.is_empty()).then(|| (v, e.path().join("MpCmdRun.exe")))
            })
            .collect();
        versions.sort();
        candidates.extend(versions.into_iter().rev().map(|(_, p)| p));
        candidates.push(platform.join(r"CurrentVersion\MpCmdRun.exe"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join(r"Windows Defender\MpCmdRun.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(not(windows))]
fn find_defender() -> Option<PathBuf> {
    None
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
        assert!(matches!(interpret(Some(-2147024894), ""), ScanResult::NotScanned(m) if m.contains("0x80070002")));
        assert!(matches!(interpret(None, ""), ScanResult::NotScanned(_)));
    }

    /// Scans a harmless file with the real Microsoft Defender (run with `--ignored`).
    #[tokio::test]
    #[ignore]
    async fn real_defender_reports_clean_file() {
        let Some(s) = Scanner::defender() else { return };
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("hello world.txt");
        std::fs::write(&f, b"hello world").unwrap();
        assert_eq!(s.scan(&f).await, ScanResult::Clean);
    }
}
