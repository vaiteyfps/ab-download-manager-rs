//! Native-messaging host for the AB Download Manager browser extension.
//!
//! The extension first talks to the app over HTTP on localhost. When the app is not running
//! that fails, and the extension falls back to native messaging: the browser starts this
//! small program (registered as `com.abdownloadmanager`) and exchanges length-prefixed JSON
//! messages with it over stdin/stdout. For an `add` request we start the app in the
//! background if needed and hand the links to it over its local API, authenticated with
//! the app's API key.
//!
//! Only the official extension may use it: browsers enforce the manifest's allowed origins,
//! and we also check the caller identity the browser passes on the command line.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const CHROME_ORIGIN: &str = "chrome-extension://bbobopahenonfdgjgaleledndnnfhooj/";
pub const FIREFOX_ID: &str = "firefox-integration@abdownloadmanager.com";
const APP_IDENTIFIER: &str = "dev.abdm-rs.app";
/// Firefox's limit for messages to the host; Chrome allows more but we never need it.
const MAX_IN: usize = 4 * 1024 * 1024;
/// Chrome's limit for messages from the host.
const MAX_OUT: usize = 1024 * 1024;
const APP_START_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
struct Message {
    id: String,
    content: Content,
}

#[derive(Serialize, Deserialize)]
struct Content {
    action: Option<String>,
    #[serde(rename = "isError", default)]
    is_error: bool,
    #[serde(default)]
    payload: String,
}

#[derive(Serialize)]
struct Reply<'a> {
    id: &'a str,
    content: Content,
}

#[derive(Serialize)]
struct ErrorPayload {
    #[serde(rename = "errorType")]
    error_type: Option<String>,
    message: String,
}

fn ok(payload: &str) -> Content {
    Content { action: None, is_error: false, payload: payload.into() }
}

fn error(message: impl Into<String>) -> Content {
    let p = ErrorPayload { error_type: None, message: message.into() };
    Content { action: None, is_error: true, payload: serde_json::to_string(&p).unwrap_or_default() }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Chrome/Edge pass the caller's origin as the first argument; Firefox passes the manifest
    // path and then the add-on id.
    if !args.iter().any(|a| a == CHROME_ORIGIN || a == FIREFOX_ID) {
        eprintln!("This program is started by your browser for the AB Download Manager extension.");
        std::process::exit(2);
    }
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    loop {
        let raw = match read_message(&mut stdin) {
            Ok(Some(m)) => m,
            Ok(None) => return, // the browser closed the connection
            Err(e) => {
                let _ = write_message(&mut stdout, "N_error", error(e));
                return;
            }
        };
        let (id, content) = match serde_json::from_slice::<Message>(&raw) {
            Ok(m) => {
                let c = handle(&m.content);
                (m.id, c)
            }
            Err(e) => ("N_error".to_string(), error(format!("invalid message: {e}"))),
        };
        if write_message(&mut stdout, &id, content).is_err() {
            return;
        }
    }
}

fn handle(req: &Content) -> Content {
    match req.action.as_deref() {
        Some("ping") => ok("true"),
        Some("add") => match add(&req.payload) {
            Ok(()) => ok("true"),
            Err(e) => error(e),
        },
        Some(other) => error(format!("Handler for '{other}' not found")),
        None => error("missing action"),
    }
}

fn add(payload: &str) -> Result<(), String> {
    // Must be a JSON object (the same body the extension sends to POST /add).
    let v: serde_json::Value = serde_json::from_str(payload).map_err(|e| format!("invalid add request: {e}"))?;
    if !v.is_object() {
        return Err("invalid add request".into());
    }
    let cfg = AppConfig::load()?;
    if !cfg.enabled {
        return Err("browser integration is turned off in AB Download Manager".into());
    }
    if !verify_app(&cfg)? {
        start_app()?;
        let deadline = Instant::now() + APP_START_TIMEOUT;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            // The app writes its settings (and maybe a new key) on first start.
            let cfg = AppConfig::load().unwrap_or_else(|_| cfg.clone());
            if verify_app(&cfg)? {
                break;
            }
            if Instant::now() > deadline {
                return Err("AB Download Manager did not start in time".into());
            }
        }
    }
    let cfg = AppConfig::load()?;
    // Verified again right before sending the key and the browser's cookies.
    if !verify_app(&cfg)? {
        return Err("AB Download Manager stopped".into());
    }
    let (status, msg) = request(&cfg, "/add", payload, &[], true).map_err(|e| e.to_string())?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("the app refused the request (HTTP {status}): {msg}"))
    }
}

/// Whether the real app is listening: `Ok(false)` if nothing is, an error if some other
/// program is on the port (it cannot prove it knows our API key, so it gets no data).
fn verify_app(cfg: &AppConfig) -> Result<bool, String> {
    if cfg.api_key.is_empty() {
        return Ok(false); // first start: the app creates its key
    }
    let challenge = hex::encode(rand::random::<[u8; 32]>());
    let resp = match request_raw(cfg, "/ping", "{}", &[("X-Abdm-Challenge", &challenge)], false) {
        Ok(r) => r,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::TimedOut) => return Ok(false),
        Err(e) => return Err(format!("could not reach AB Download Manager: {e}")),
    };
    let expected = key_proof(&cfg.api_key, &challenge);
    let proof = resp
        .split("\r\n\r\n")
        .next()
        .unwrap_or("")
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("x-abdm-proof"))
        .map(|(_, v)| v.trim().to_string());
    match proof {
        Some(p) if constant_time_eq(p.as_bytes(), expected.as_bytes()) => Ok(true),
        _ => Err(format!(
            "another program is using port {} and could not prove it is AB Download Manager; nothing was sent to it",
            cfg.port
        )),
    }
}

/// Same construction as `abdm_integration::key_proof`.
fn key_proof(key: &str, challenge: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    h.update([0]);
    h.update(challenge.as_bytes());
    h.update([0]);
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Clone)]
struct AppConfig {
    enabled: bool,
    port: u16,
    api_key: String,
}

impl AppConfig {
    fn data_dir() -> Result<PathBuf, String> {
        if let Some(d) = std::env::var_os("ABDM_RS_DATA_DIR") {
            return Ok(PathBuf::from(d));
        }
        let appdata = std::env::var_os("APPDATA").ok_or("APPDATA is not set")?;
        Ok(PathBuf::from(appdata).join(APP_IDENTIFIER))
    }

    fn load() -> Result<Self, String> {
        let path = Self::data_dir()?.join("settings.json");
        let s = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice::<abdm_core::Settings>(&b).map_err(|e| format!("settings: {e}"))?,
            Err(_) => abdm_core::Settings::default(), // first run: the app will create them
        };
        Ok(Self {
            enabled: s.integration.enabled,
            port: s.integration.port,
            api_key: abdm_core::sys::unprotect(&s.integration.api_key),
        })
    }
}

/// POST to the app; returns the status code and the response body.
fn request(cfg: &AppConfig, path: &str, body: &str, extra: &[(&str, &str)], with_key: bool) -> std::io::Result<(u16, String)> {
    let text = request_raw(cfg, path, body, extra, with_key)?;
    let status = text.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or(std::io::ErrorKind::InvalidData)?;
    Ok((status, text.split("\r\n\r\n").nth(1).unwrap_or("").trim().to_string()))
}

/// Minimal HTTP/1.1 POST on the loopback interface; returns the raw response.
fn request_raw(cfg: &AppConfig, path: &str, body: &str, extra: &[(&str, &str)], with_key: bool) -> std::io::Result<String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], cfg.port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        cfg.port,
        body.len()
    );
    if with_key {
        let key: String = cfg.api_key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        head.push_str(&format!("X-Api-Key: {key}\r\n"));
    }
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    let mut resp = Vec::new();
    s.take(64 * 1024).read_to_end(&mut resp)?;
    Ok(String::from_utf8_lossy(&resp).into_owned())
}

/// Start the app (installed next to this program) without showing its window.
fn start_app() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app = exe.with_file_name(if cfg!(windows) { "abdm-app.exe" } else { "abdm-app" });
    if !app.is_file() {
        return Err(format!("AB Download Manager not found at {}", app.display()));
    }
    let mut cmd = std::process::Command::new(&app);
    cmd.arg("--background")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // Browsers run hosts in a job that is killed with them; the app must outlive us.
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        if cmd.spawn().is_ok() {
            return Ok(());
        }
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("could not start AB Download Manager: {e}"))
}

fn read_message(r: &mut impl Read) -> Result<Option<Vec<u8>>, String> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let len = u32::from_ne_bytes(len) as usize;
    if len == 0 || len > MAX_IN {
        return Err(format!("invalid message size {len}"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(Some(buf))
}

fn write_message(w: &mut impl Write, id: &str, content: Content) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(&Reply { id, content })?;
    if bytes.len() > MAX_OUT {
        bytes = serde_json::to_vec(&Reply { id, content: error("reply too large") })?;
    }
    w.write_all(&(bytes.len() as u32).to_ne_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}
