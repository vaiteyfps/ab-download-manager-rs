//! BitTorrent downloads (`.torrent` files and `magnet:` links) on top of librqbit.
//!
//! The download manager stays the source of truth: each torrent is a normal download item
//! (queues, speed display, virus scan, "when done" actions all apply). The torrent is added to
//! the librqbit session when the item starts and removed when it stops; on the next start the
//! pieces already on disk are verified and only the missing ones are fetched, so a crash or a
//! power cut never makes a torrent start over.
//!
//! Safety: librqbit rejects `..` and separators inside torrent paths; on top of that every path
//! component must already be a safe Windows file name (no drive prefixes such as `C:x`, no
//! `:stream` suffixes, no device names like `CON`, no trailing dots), and torrents with
//! symlink entries are refused, so a torrent can never write outside its folder.

use crate::{Error, Result};
#[cfg(feature = "torrent")]
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, Session, SessionOptions};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(feature = "torrent")]
use std::sync::Arc;
#[cfg(feature = "torrent")]
use std::time::Duration;

/// Largest `.torrent` file accepted.
pub const MAX_TORRENT_FILE: usize = 16 * 1024 * 1024;
#[cfg_attr(not(feature = "torrent"), allow(dead_code))]
const MAX_FILES: usize = 100_000;
#[cfg(feature = "torrent")]
/// How long to look for peers that can send a magnet link's metadata.
const METADATA_TIMEOUT: Duration = Duration::from_secs(120);

/// One file inside a torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentFile {
    /// Index used to select files (librqbit's file id).
    pub index: usize,
    /// Path inside the torrent, components joined with `/`.
    pub path: String,
    pub length: u64,
    /// BEP 47 padding: never written to disk, hidden in the UI.
    #[serde(default)]
    pub padding: bool,
}

/// What a torrent contains (shown before adding it).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentInfo {
    pub info_hash: String,
    pub name: String,
    pub files: Vec<TorrentFile>,
    pub total_length: u64,
}

impl TorrentInfo {
    /// Single-file torrents are saved straight into the folder, others into a sub-folder.
    pub fn is_single_file(&self) -> bool {
        self.files.iter().filter(|f| !f.padding).count() == 1 && !self.files[0].path.contains('/')
    }
}

/// A torrent kept with a download item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentItem {
    pub info_hash: String,
    /// The magnet link it came from, if any.
    #[serde(default)]
    pub magnet: Option<String>,
    pub files: Vec<TorrentFile>,
    /// Files to download (`None` = all).
    #[serde(default)]
    pub only_files: Option<Vec<usize>>,
    /// Saved straight into the folder (single file) or into a sub-folder named after the item.
    pub single_file: bool,
    /// Bytes uploaded to other peers, all sessions together.
    #[serde(default)]
    pub uploaded: u64,
    /// Bytes downloaded so far (shown while the torrent is not running).
    #[serde(default)]
    pub downloaded: u64,
    /// Has been handed to the BitTorrent session at least once (files on disk are its own).
    #[serde(default)]
    pub begun: bool,
}

impl TorrentItem {
    pub fn wanted(&self) -> impl Iterator<Item = &TorrentFile> {
        self.files.iter().filter(|f| !f.padding && self.only_files.as_ref().is_none_or(|o| o.contains(&f.index)))
    }
    pub fn wanted_length(&self) -> u64 {
        self.wanted().map(|f| f.length).sum()
    }
}

/// Torrent settings (Settings → Torrents).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TorrentSettings {
    /// TCP port for incoming peer connections; 0 = do not accept incoming connections.
    pub listen_port: u16,
    /// Find peers through the DHT (needed for most magnet links).
    pub dht: bool,
    /// Upload limit in bytes per second; 0 = unlimited.
    pub upload_limit: u64,
    /// Keep sharing a finished torrent until uploaded / size reaches this; 0 = stop at once.
    pub seed_ratio: f32,
    /// ... or until this many minutes have passed (whichever comes first); 0 = no time limit.
    pub seed_minutes: u32,
    /// Open `magnet:` links with this app (only when no other program handles them).
    pub magnet_links: bool,
}

impl Default for TorrentSettings {
    fn default() -> Self {
        Self { listen_port: 51413, dht: true, upload_limit: 0, seed_ratio: 1.0, seed_minutes: 60, magnet_links: true }
    }
}

impl TorrentSettings {
    pub fn sanitized(mut self) -> Self {
        if !self.seed_ratio.is_finite() || self.seed_ratio < 0.0 {
            self.seed_ratio = 0.0;
        }
        self.seed_ratio = self.seed_ratio.min(100.0);
        if self.listen_port != 0 && self.listen_port < 1024 {
            self.listen_port = Self::default().listen_port;
        }
        self
    }
}

/// Where a torrent comes from.
pub enum TorrentSource {
    Magnet(String),
    File(Vec<u8>),
}

/// `magnet:?xt=urn:btih:...` links only.
pub fn is_magnet(link: &str) -> bool {
    link.trim().get(..8).is_some_and(|s| s.eq_ignore_ascii_case("magnet:?"))
}

pub fn validate_magnet(link: &str) -> Result<String> {
    let link = link.trim();
    if !is_magnet(link) || link.len() > 64 * 1024 || link.chars().any(char::is_control) {
        return Err(Error::InvalidLink("not a magnet link".into()));
    }
    // It must name the torrent: a v1 info hash (40 hex or 32 base32 characters) or a v2 one.
    let named = link[8..].split('&').filter_map(|kv| kv.split_once('=')).any(|(k, v)| {
        let k = k.to_ascii_lowercase();
        let v = v.to_ascii_lowercase();
        (k == "xt" || k.starts_with("xt."))
            && match (v.strip_prefix("urn:btih:"), v.strip_prefix("urn:btmh:1220")) {
                (Some(h), _) => {
                    (h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                        || (h.len() == 32 && h.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)))
                }
                (_, Some(h)) => h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()),
                _ => false,
            }
    });
    if !named {
        return Err(Error::InvalidLink("the magnet link has no torrent hash".into()));
    }
    Ok(link.to_string())
}

#[cfg_attr(not(feature = "torrent"), allow(dead_code))]
/// Every path component must be a safe file name as it is: anything the sanitizer would
/// change (drive prefix, `:`, device name, trailing dot or space, control character...) is refused.
fn check_component(c: &str) -> Result<()> {
    if c.is_empty() || c == "." || c == ".." || crate::filename::sanitize_file_name(c) != c {
        return Err(Error::Torrent(format!("the torrent contains an unsafe file name ({c:?}); it was not added")));
    }
    Ok(())
}

#[cfg(feature = "torrent")]
pub(crate) fn torrent_error(e: impl std::fmt::Display) -> Error {
    Error::Torrent(e.to_string())
}

#[cfg(feature = "torrent")]
/// The librqbit session, created on first use (so nothing listens until a torrent is used).
pub(crate) struct TorrentEngine {
    data_dir: PathBuf,
    session: tokio::sync::OnceCell<Arc<Session>>,
}

#[cfg(feature = "torrent")]
impl TorrentEngine {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir, session: tokio::sync::OnceCell::new() }
    }

    pub fn started(&self) -> Option<&Arc<Session>> {
        self.session.get()
    }

    pub async fn session(&self, settings: &TorrentSettings, download_limit: u64) -> Result<Arc<Session>> {
        let s = self
            .session
            .get_or_try_init(|| async {
                let dht = settings.dht.then(|| librqbit::DhtSessionConfig {
                    bootstrap_addrs: None,
                    port: None,
                    persistence: Some(librqbit::dht::DhtPersistenceConfig {
                        dump_interval: None,
                        // Kept in the app's own data folder, nowhere else.
                        config_filename: Some(self.data_dir.join("torrent-dht.json")),
                    }),
                });
                let listen = (settings.listen_port != 0).then(|| ListenerOptions {
                    listen_addr: (std::net::Ipv6Addr::UNSPECIFIED, settings.listen_port).into(),
                    // No automatic router port forwarding.
                    enable_upnp_port_forwarding: false,
                    ..Default::default()
                });
                let opts = SessionOptions {
                    dht,
                    listen,
                    fastresume: false,
                    persistence: None,
                    // Do not announce downloads to the local network.
                    disable_local_service_discovery: true,
                    client_name_and_version: Some(format!("ABDM-RS/{}", env!("CARGO_PKG_VERSION"))),
                    ..Default::default()
                };
                let default_out = self.data_dir.join("torrent-tmp");
                Session::new_with_opts(default_out, opts).await.map_err(torrent_error)
            })
            .await?
            .clone();
        set_limits(&s, settings.upload_limit, download_limit);
        Ok(s)
    }

    /// Read a torrent's file list (for a magnet link this fetches the metadata from peers).
    /// Returns the info and the `.torrent` bytes to keep.
    pub async fn inspect(&self, settings: &TorrentSettings, source: TorrentSource) -> Result<(TorrentInfo, Vec<u8>)> {
        let session = self.session(settings, 0).await?;
        let add = match &source {
            TorrentSource::Magnet(m) => AddTorrent::Url(validate_magnet(m)?.into()),
            TorrentSource::File(b) if b.len() > MAX_TORRENT_FILE => return Err(Error::Torrent("the .torrent file is too large".into())),
            TorrentSource::File(b) => AddTorrent::TorrentFileBytes(b.clone().into()),
        };
        let opts = AddTorrentOptions { list_only: true, ..Default::default() };
        let resp = tokio::time::timeout(METADATA_TIMEOUT, session.add_torrent(add, Some(opts)))
            .await
            .map_err(|_| Error::Torrent("no peers sent the torrent's details in time; try again later".into()))?
            .map_err(torrent_error)?;
        let AddTorrentResponse::ListOnly(r) = resp else {
            return Err(Error::Torrent("unexpected response".into()));
        };
        let mut files = Vec::new();
        for (index, fd) in r.info.iter_file_details().enumerate() {
            if index >= MAX_FILES {
                return Err(Error::Torrent("the torrent has too many files".into()));
            }
            let attrs = fd.attrs();
            if fd.symlink_path.is_some() || attrs.symlink {
                return Err(Error::Torrent("the torrent contains links to other files; it was not added".into()));
            }
            let parts = fd.filename.to_vec();
            if !attrs.padding {
                for c in &parts {
                    check_component(c)?;
                }
            }
            files.push(TorrentFile { index, path: parts.join("/"), length: fd.len, padding: attrs.padding });
        }
        let raw_name = r.info.name().map(|n| n.into_owned()).unwrap_or_else(|| "torrent".into());
        let name = crate::filename::sanitize_file_name(&raw_name);
        let total_length = files.iter().filter(|f| !f.padding).map(|f| f.length).sum();
        Ok((TorrentInfo { info_hash: r.info_hash.as_string(), name, files, total_length }, r.torrent_bytes.to_vec()))
    }
}

#[cfg(feature = "torrent")]
fn set_limits(s: &Session, upload: u64, download: u64) {
    let to_limit = |v: u64| std::num::NonZeroU32::new(v.min(u32::MAX as u64) as u32);
    s.ratelimits.set_upload_bps(to_limit(upload));
    s.ratelimits.set_download_bps(to_limit(download));
}

/// Where a torrent's files go.
pub fn output_folder(folder: &Path, name: &str, single_file: bool) -> PathBuf {
    if single_file {
        folder.to_path_buf()
    } else {
        folder.join(name)
    }
}

/// The files of a torrent item on disk (wanted files only).
pub fn file_paths(item: &TorrentItem, out: &Path) -> Vec<PathBuf> {
    item.wanted().map(|f| f.path.split('/').fold(out.to_path_buf(), |p, c| p.join(c))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet_links() {
        let ok = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x";
        assert!(is_magnet(ok));
        assert!(validate_magnet(ok).is_ok());
        assert!(validate_magnet("https://example.com/x.torrent").is_err());
        assert!(validate_magnet("magnet:?dn=no-hash").is_err());
        assert!(validate_magnet("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567\n").is_ok());
    }

    #[test]
    fn unsafe_names_are_refused() {
        for bad in ["C:x", "a:stream", "CON", "nul.txt", "trailing.", "x\u{0}", "..", "."] {
            assert!(check_component(bad).is_err(), "{bad:?}");
        }
        for good in ["Movie (2020).mkv", "readme.txt", "Ünïcødé"] {
            assert!(check_component(good).is_ok(), "{good:?}");
        }
    }
}
