//! HLS (HTTP Live Streaming) video downloads.
//!
//! * Master playlists: the best variant with its audio muxed in is chosen (or the one the
//!   user picked); if every variant keeps audio in a separate rendition, that audio track is
//!   downloaded too and saved next to the video.
//! * Media playlists: MPEG-TS and fragmented-MP4 (`#EXT-X-MAP`) segments, byte ranges,
//!   AES-128 encryption (`#EXT-X-KEY`). DRM (`SAMPLE-AES`, FairPlay/Widevine key formats) and
//!   live streams (no `#EXT-X-ENDLIST`) are refused with a clear error.
//! * Segments download in parallel, are decrypted and stored one file each, so pause/resume
//!   keeps finished segments; at the end they are joined in order into one file.
//!
//! Hardening: playlists are size-limited and must start with `#EXTM3U`; every segment, key
//! and map URL must be http(s); counts are bounded; keys must be exactly 16 bytes; cookies
//! and credentials are only sent to the host the playlist came from.

use crate::http::{validate_link, RequestSpec};
use crate::speed::SpeedLimiter;
use crate::{Error, Result};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_PLAYLIST_BYTES: usize = 16 * 1024 * 1024;
const MAX_SEGMENTS: usize = 200_000;
const MAX_VARIANTS: usize = 500;
/// A single segment is held in memory while it is decrypted.
const MAX_SEGMENT_BYTES: usize = 512 * 1024 * 1024;

// ------------------------------------------------------------------ playlist model

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub uri: Url,
    pub bandwidth: u64,
    pub resolution: Option<String>,
    pub codecs: Option<String>,
    pub audio_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rendition {
    pub group: String,
    pub name: String,
    pub uri: Option<Url>,
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub uri: Url,
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Map {
    pub uri: Url,
    pub range: Option<(u64, u64)>,
    pub key: Option<Key>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub uri: Url,
    pub duration: f64,
    pub seq: u64,
    pub key: Option<Key>,
    /// (length, offset)
    pub range: Option<(u64, u64)>,
    /// Index into `MediaPlaylist::maps`.
    pub map: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaPlaylist {
    pub segments: Vec<Segment>,
    pub maps: Vec<Map>,
    pub ended: bool,
}

impl MediaPlaylist {
    pub fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.duration).sum()
    }
    /// File extension for the joined output.
    pub fn container(&self) -> &'static str {
        let fmp4 = !self.maps.is_empty()
            || self.segments.first().is_some_and(|s| {
                let p = s.uri.path().to_ascii_lowercase();
                p.ends_with(".m4s") || p.ends_with(".mp4") || p.ends_with(".cmfv")
            });
        if fmp4 {
            "mp4"
        } else {
            "ts"
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master { variants: Vec<Variant>, audio: Vec<Rendition> },
    Media(MediaPlaylist),
}

/// What the UI shows before a download starts.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct HlsInfo {
    pub variants: Vec<VariantInfo>,
    pub duration_secs: Option<f64>,
    pub container: String,
    pub encrypted: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct VariantInfo {
    pub uri: String,
    pub bandwidth: u64,
    pub resolution: Option<String>,
    pub label: String,
}

// ------------------------------------------------------------------ parsing

fn hls_err(msg: impl Into<String>) -> Error {
    Error::Hls(msg.into())
}

/// Parse `KEY=VALUE,KEY="quoted, value"` attribute lists.
fn attributes(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let Some((k, after)) = rest.split_once('=') else {
            break;
        };
        let key = k.trim().to_ascii_uppercase();
        let (value, next) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(end) => (q[..end].to_string(), q[end + 1..].trim_start_matches(',').trim_start()),
                None => (q.to_string(), ""),
            }
        } else {
            match after.find(',') {
                Some(c) => (after[..c].trim().to_string(), after[c + 1..].trim_start()),
                None => (after.trim().to_string(), ""),
            }
        };
        out.insert(key, value);
        rest = next;
    }
    out
}

fn resolve(base: &Url, uri: &str) -> Result<Url> {
    let u = base.join(uri.trim()).map_err(|e| hls_err(format!("bad URL {uri:?}: {e}")))?;
    validate_link(u.as_str()).map_err(|_| hls_err(format!("unsupported URL in playlist: {}", u.scheme())))
}

/// A range (length, start) from a playlist, whose end must be a real position too.
fn valid_range(len: u64, off: u64) -> Result<(u64, u64)> {
    match off.checked_add(len) {
        Some(end) if end <= i64::MAX as u64 => Ok((len, off)),
        _ => Err(hls_err("invalid byte range")),
    }
}

fn parse_range(s: &str) -> Option<(u64, Option<u64>)> {
    let (len, off) = match s.split_once('@') {
        Some((l, o)) => (l.trim().parse().ok()?, Some(o.trim().parse().ok()?)),
        None => (s.trim().parse().ok()?, None),
    };
    Some((len, off))
}

fn parse_iv(s: &str) -> Result<[u8; 16]> {
    let h = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    let bytes = hex::decode(format!("{h:0>32}")).map_err(|_| hls_err("invalid key IV"))?;
    bytes.try_into().map_err(|_| hls_err("invalid key IV length"))
}

fn parse_key(attrs: &HashMap<String, String>, base: &Url) -> Result<Option<Key>> {
    let method = attrs.get("METHOD").map(String::as_str).unwrap_or("NONE");
    match method {
        "NONE" => Ok(None),
        "AES-128" => {
            if let Some(f) = attrs.get("KEYFORMAT") {
                if f != "identity" {
                    return Err(hls_err("this stream is DRM-protected and cannot be downloaded"));
                }
            }
            let uri = attrs.get("URI").ok_or_else(|| hls_err("encryption key has no URI"))?;
            let uri = resolve(base, uri).map_err(|_| hls_err("this stream is DRM-protected and cannot be downloaded"))?;
            let iv = attrs.get("IV").map(|v| parse_iv(v)).transpose()?;
            Ok(Some(Key { uri, iv }))
        }
        _ => Err(hls_err("this stream is DRM-protected (SAMPLE-AES) and cannot be downloaded")),
    }
}

pub fn parse(text: &str, base: &Url) -> Result<Playlist> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(hls_err("not an HLS playlist"));
    }
    let mut variants = Vec::new();
    let mut audio = Vec::new();
    let mut pending_variant: Option<HashMap<String, String>> = None;

    let mut media = MediaPlaylist::default();
    let mut seq: u64 = 0;
    let mut key: Option<Key> = None;
    let mut map: Option<usize> = None;
    let mut duration: Option<f64> = None;
    let mut range: Option<(u64, Option<u64>)> = None;
    let mut last_range_end: HashMap<Url, u64> = HashMap::new();

    for line in lines {
        if let Some(rest) = line.strip_prefix('#') {
            let (tag, value) = rest.split_once(':').unwrap_or((rest, ""));
            match tag {
                "EXT-X-STREAM-INF" => pending_variant = Some(attributes(value)),
                "EXT-X-MEDIA" => {
                    let a = attributes(value);
                    if a.get("TYPE").map(String::as_str) == Some("AUDIO") {
                        audio.push(Rendition {
                            group: a.get("GROUP-ID").cloned().unwrap_or_default(),
                            name: a.get("NAME").cloned().unwrap_or_default(),
                            uri: a.get("URI").map(|u| resolve(base, u)).transpose()?,
                            default: a.get("DEFAULT").map(String::as_str) == Some("YES"),
                        });
                    }
                }
                "EXT-X-MEDIA-SEQUENCE" => seq = value.trim().parse().unwrap_or(0),
                "EXT-X-KEY" => key = parse_key(&attributes(value), base)?,
                "EXT-X-MAP" => {
                    let a = attributes(value);
                    let uri = resolve(base, a.get("URI").ok_or_else(|| hls_err("EXT-X-MAP without URI"))?)?;
                    let range = a.get("BYTERANGE").and_then(|r| parse_range(r));
                    let range = range.map(|(len, off)| valid_range(len, off.unwrap_or(0))).transpose()?;
                    media.maps.push(Map { uri, range, key: key.clone() });
                    map = Some(media.maps.len() - 1);
                }
                "EXTINF" => {
                    let d = value.split(',').next().unwrap_or("").trim();
                    duration = Some(d.parse::<f64>().ok().filter(|d| d.is_finite() && *d >= 0.0).unwrap_or(0.0));
                }
                "EXT-X-BYTERANGE" => range = parse_range(value),
                "EXT-X-ENDLIST" => media.ended = true,
                _ => {}
            }
            continue;
        }
        // A URI line.
        if let Some(attrs) = pending_variant.take() {
            if variants.len() >= MAX_VARIANTS {
                return Err(hls_err("too many variants"));
            }
            variants.push(Variant {
                uri: resolve(base, line)?,
                bandwidth: attrs.get("BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0),
                resolution: attrs.get("RESOLUTION").cloned(),
                codecs: attrs.get("CODECS").cloned(),
                audio_group: attrs.get("AUDIO").cloned(),
            });
            continue;
        }
        if media.segments.len() >= MAX_SEGMENTS {
            return Err(hls_err("too many segments"));
        }
        let uri = resolve(base, line)?;
        let range = match range.take() {
            Some((len, Some(off))) => Some(valid_range(len, off)?),
            Some((len, None)) => Some(valid_range(len, *last_range_end.get(&uri).unwrap_or(&0))?),
            None => None,
        };
        if let Some((len, off)) = range {
            last_range_end.insert(uri.clone(), off + len);
        }
        let seg_seq = seq.wrapping_add(media.segments.len() as u64);
        media.segments.push(Segment { uri, duration: duration.take().unwrap_or(0.0), seq: seg_seq, key: key.clone(), range, map });
    }
    if !variants.is_empty() {
        return Ok(Playlist::Master { variants, audio });
    }
    if media.segments.is_empty() {
        return Err(hls_err("the playlist has no segments"));
    }
    Ok(Playlist::Media(media))
}

// ------------------------------------------------------------------ fetching

/// Requests for URLs on another host than the playlist get no cookies / credentials.
fn scoped(spec: &RequestSpec, url: &Url) -> RequestSpec {
    let same = spec.url.host_str() == url.host_str() && spec.url.port_or_known_default() == url.port_or_known_default();
    let mut s = spec.clone();
    s.url = url.clone();
    if !same {
        s.headers.retain(|k, _| !crate::http::is_secret_header(k.as_str()));
        s.username = None;
        s.password = None;
    }
    s
}

async fn fetch_text(client: &reqwest::Client, spec: &RequestSpec, url: &Url) -> Result<(Url, String)> {
    let resp = scoped(spec, url).get(client, None).send().await?;
    if !resp.status().is_success() {
        return Err(Error::HttpStatus(resp.status().as_u16()));
    }
    let final_url = resp.url().clone();
    if resp.content_length().is_some_and(|l| l > MAX_PLAYLIST_BYTES as u64) {
        return Err(hls_err("playlist too large"));
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(c) = stream.next().await {
        body.extend_from_slice(&c?);
        if body.len() > MAX_PLAYLIST_BYTES {
            return Err(hls_err("playlist too large"));
        }
    }
    let text = String::from_utf8(body).map_err(|_| hls_err("playlist is not valid UTF-8"))?;
    Ok((final_url, text))
}

/// One media playlist to download into one output file.
#[derive(Debug, Clone)]
pub(crate) struct Track {
    pub media_url: Url,
    pub playlist: MediaPlaylist,
    /// Appended to the file stem (e.g. " (audio)"); empty for the main track.
    pub suffix: &'static str,
}

fn variant_label(v: &Variant) -> String {
    let kbps = v.bandwidth / 1000;
    match &v.resolution {
        Some(r) => {
            let h = r.split_once('x').map(|(_, h)| format!("{h}p")).unwrap_or_else(|| r.clone());
            format!("{h} ({kbps} kbps)")
        }
        None if kbps > 0 => format!("{kbps} kbps"),
        None => "Default".into(),
    }
}

fn has_muxed_audio(v: &Variant, audio: &[Rendition]) -> bool {
    match &v.audio_group {
        None => true,
        Some(g) => !audio.iter().any(|r| &r.group == g && r.uri.is_some()),
    }
}

/// Load the playlist at `spec.url` and work out what to download.
pub(crate) async fn plan(client: &reqwest::Client, spec: &RequestSpec, chosen: Option<&str>) -> Result<Vec<Track>> {
    let (url, text) = fetch_text(client, spec, &spec.url).await?;
    match parse(&text, &url)? {
        Playlist::Media(p) => Ok(vec![Track { media_url: url, playlist: p, suffix: "" }]),
        Playlist::Master { variants, audio } => {
            let pick = match chosen {
                Some(c) => {
                    variants.iter().find(|v| v.uri.as_str() == c).ok_or_else(|| hls_err("the chosen quality is no longer offered"))?
                }
                None => variants
                    .iter()
                    .filter(|v| has_muxed_audio(v, &audio))
                    .max_by_key(|v| v.bandwidth)
                    .or_else(|| variants.iter().max_by_key(|v| v.bandwidth))
                    .ok_or_else(|| hls_err("no playable variant"))?,
            };
            let mut tracks = vec![media_track(client, spec, &pick.uri, "").await?];
            if !has_muxed_audio(pick, &audio) {
                let group = pick.audio_group.as_deref().unwrap_or_default();
                let candidates: Vec<_> = audio.iter().filter(|r| r.group == group && r.uri.is_some()).collect();
                if let Some(r) = candidates.iter().find(|r| r.default).or(candidates.first()) {
                    tracks.push(media_track(client, spec, r.uri.as_ref().expect("filtered"), " (audio)").await?);
                }
            }
            Ok(tracks)
        }
    }
}

async fn media_track(client: &reqwest::Client, spec: &RequestSpec, url: &Url, suffix: &'static str) -> Result<Track> {
    let (url, text) = fetch_text(client, spec, url).await?;
    match parse(&text, &url)? {
        Playlist::Media(p) => Ok(Track { media_url: url, playlist: p, suffix }),
        Playlist::Master { .. } => Err(hls_err("nested master playlists are not supported")),
    }
}

/// Inspect a stream for the "new download" dialog.
pub(crate) async fn inspect(client: &reqwest::Client, spec: &RequestSpec) -> Result<HlsInfo> {
    let (url, text) = fetch_text(client, spec, &spec.url).await?;
    match parse(&text, &url)? {
        Playlist::Media(p) => Ok(HlsInfo {
            variants: Vec::new(),
            duration_secs: p.ended.then(|| p.duration()),
            container: p.container().into(),
            encrypted: p.segments.iter().any(|s| s.key.is_some()),
        }),
        Playlist::Master { mut variants, audio } => {
            variants.sort_by_key(|v| std::cmp::Reverse(v.bandwidth));
            let best = variants.iter().find(|v| has_muxed_audio(v, &audio)).or(variants.first()).cloned();
            let (duration, container, encrypted) = match &best {
                Some(v) => match media_track(client, spec, &v.uri, "").await {
                    Ok(t) => (
                        t.playlist.ended.then(|| t.playlist.duration()),
                        t.playlist.container().to_string(),
                        t.playlist.segments.iter().any(|s| s.key.is_some()),
                    ),
                    Err(_) => (None, "ts".to_string(), false),
                },
                None => (None, "ts".to_string(), false),
            };
            Ok(HlsInfo {
                variants: variants
                    .iter()
                    .map(|v| VariantInfo {
                        uri: v.uri.to_string(),
                        bandwidth: v.bandwidth,
                        resolution: v.resolution.clone(),
                        label: variant_label(v),
                    })
                    .collect(),
                duration_secs: duration,
                container,
                encrypted,
            })
        }
    }
}

// ------------------------------------------------------------------ downloading

#[derive(Debug, Default)]
pub(crate) struct HlsProgress {
    pub total: AtomicU32,
    pub done: AtomicU32,
    pub bytes: AtomicU64,
}

pub(crate) struct HlsContext {
    pub client: reqwest::Client,
    pub spec: RequestSpec,
    pub work_dir: PathBuf,
    pub global_limiter: Arc<SpeedLimiter>,
    pub item_limiter: Arc<SpeedLimiter>,
    pub cancel: CancellationToken,
    pub connections: u32,
    pub max_retries: u32,
    pub min_free_space: u64,
    pub shared: Arc<crate::job::JobShared>,
}

#[derive(Clone)]
enum Work {
    Map { track: usize, map: usize },
    Segment { track: usize, index: usize },
}

fn work_file(dir: &Path, w: &Work) -> PathBuf {
    match w {
        Work::Map { track, map } => dir.join(format!("t{track}-map{map}.seg")),
        Work::Segment { track, index } => dir.join(format!("t{track}-{index:07}.seg")),
    }
}

/// Describes the downloaded plan, so a resumed download never mixes segments of a
/// different playlist into the output.
fn plan_marker(tracks: &[Track]) -> String {
    tracks
        .iter()
        .map(|t| {
            let mut u = t.media_url.clone();
            u.set_query(None);
            format!("{u} {} {}\n", t.playlist.segments.len(), t.playlist.maps.len())
        })
        .collect()
}

/// Download every segment of every track into `ctx.work_dir`.
pub(crate) async fn download(ctx: Arc<HlsContext>, tracks: Arc<Vec<Track>>) -> Result<()> {
    for t in tracks.iter() {
        if !t.playlist.ended {
            return Err(hls_err("live streams are not supported (the playlist has no end)"));
        }
    }
    std::fs::create_dir_all(&ctx.work_dir)?;
    let marker_path = ctx.work_dir.join("plan.txt");
    let marker = plan_marker(&tracks);
    if std::fs::read_to_string(&marker_path).ok().as_deref() != Some(marker.as_str()) {
        // A different stream (or the playlist changed): start over.
        for e in std::fs::read_dir(&ctx.work_dir)?.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        std::fs::write(&marker_path, &marker)?;
    }

    let mut work = Vec::new();
    for (ti, t) in tracks.iter().enumerate() {
        work.extend((0..t.playlist.maps.len()).map(|m| Work::Map { track: ti, map: m }));
        work.extend((0..t.playlist.segments.len()).map(|i| Work::Segment { track: ti, index: i }));
    }
    ctx.shared.hls.total.store(work.len() as u32, Ordering::Relaxed);
    let (mut done, mut bytes) = (0u32, 0u64);
    for w in &work {
        if let Ok(m) = std::fs::metadata(work_file(&ctx.work_dir, w)) {
            done += 1;
            bytes += m.len();
        }
    }
    ctx.shared.hls.done.store(done, Ordering::Relaxed);
    ctx.shared.hls.bytes.store(bytes, Ordering::Relaxed);

    let work = Arc::new(work);
    let next = Arc::new(AtomicUsize::new(0));
    let keys: Arc<tokio::sync::Mutex<HashMap<Url, [u8; 16]>>> = Arc::default();
    let stop = ctx.cancel.child_token();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..ctx.connections.clamp(1, 16) {
        let (ctx, tracks, work, next, keys, stop) = (ctx.clone(), tracks.clone(), work.clone(), next.clone(), keys.clone(), stop.clone());
        set.spawn(async move {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(w) = work.get(i) else { return Ok(()) };
                let path = work_file(&ctx.work_dir, w);
                if path.exists() {
                    continue;
                }
                fetch_work(&ctx, &tracks, w, &path, &keys, &stop).await?;
            }
        });
    }
    let mut first_error = None;
    while let Some(r) = set.join_next().await {
        let r = r.unwrap_or_else(|e| Err(Error::Storage(format!("worker crashed: {e}"))));
        if let Err(e) = r {
            if first_error.is_none() && !matches!(e, Error::Cancelled) {
                first_error = Some(e);
                stop.cancel();
            }
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }
    if ctx.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

async fn fetch_work(
    ctx: &HlsContext,
    tracks: &[Track],
    w: &Work,
    path: &Path,
    keys: &tokio::sync::Mutex<HashMap<Url, [u8; 16]>>,
    stop: &CancellationToken,
) -> Result<()> {
    let (url, range, key, seq) = match w {
        Work::Map { track, map } => {
            let m = &tracks[*track].playlist.maps[*map];
            (&m.uri, m.range, m.key.as_ref(), 0)
        }
        Work::Segment { track, index } => {
            let s = &tracks[*track].playlist.segments[*index];
            (&s.uri, s.range, s.key.as_ref(), s.seq)
        }
    };
    let mut failures = 0u32;
    let mut data = loop {
        match fetch_bytes(ctx, url, range, stop).await {
            Ok(d) => break d,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) if e.is_transient() && failures < ctx.max_retries => {
                failures += 1;
                let backoff = Duration::from_millis((500u64 << failures.min(6)).min(30_000));
                tokio::select! {
                    _ = stop.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(backoff) => {}
                }
            }
            Err(e) => return Err(e),
        }
    };
    let received = data.len() as u64;
    if let Some(k) = key {
        let key_bytes = load_key(ctx, k, keys, stop).await?;
        let iv = k.iv.unwrap_or_else(|| (seq as u128).to_be_bytes());
        data = decrypt(&key_bytes, &iv, data)?;
    }
    if let Some(dir) = path.parent() {
        if let Some(avail) = crate::sys::free_space(dir) {
            if avail < ctx.min_free_space.saturating_add(data.len() as u64) {
                return Err(Error::DiskFull { needed: ctx.min_free_space + data.len() as u64, available: avail });
            }
        }
    }
    // Write under a temporary name: a segment file exists only when complete.
    let tmp = path.with_extension("part");
    {
        let mut f = tokio::fs::File::create(&tmp).await?;
        f.write_all(&data).await?;
        f.flush().await?;
        // On disk before the rename, so after a power cut a segment file is always complete.
        f.sync_all().await?;
    }
    tokio::fs::rename(&tmp, path).await?;
    // Count the stored (decrypted) size so the total matches the files on disk.
    if data.len() as u64 != received {
        let diff = data.len() as i64 - received as i64;
        if diff >= 0 {
            ctx.shared.hls.bytes.fetch_add(diff as u64, Ordering::Relaxed);
        } else {
            ctx.shared.hls.bytes.fetch_sub((-diff) as u64, Ordering::Relaxed);
        }
    }
    ctx.shared.hls.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

async fn fetch_bytes(ctx: &HlsContext, url: &Url, range: Option<(u64, u64)>, stop: &CancellationToken) -> Result<Vec<u8>> {
    ctx.shared.active_connections.fetch_add(1, Ordering::Relaxed);
    struct Guard<'a>(&'a std::sync::atomic::AtomicU32);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let _g = Guard(&ctx.shared.active_connections);
    let spec = scoped(&ctx.spec, url);
    let req = spec.get(&ctx.client, range.map(|(len, off)| (off, Some(off + len.max(1) - 1))));
    let resp = tokio::select! {
        _ = stop.cancelled() => return Err(Error::Cancelled),
        r = req.send() => r?,
    };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Error::HttpStatus(status));
    }
    // A server that ignores the range sends the whole resource; we cut our part out below.
    let full_body_for_range = range.is_some() && status == 200;
    let mut data = Vec::new();
    let mut stream = resp.bytes_stream();
    let mut counted = 0u64;
    let result: Result<()> = async {
        loop {
            let chunk = tokio::select! {
                _ = stop.cancelled() => return Err(Error::Cancelled),
                c = stream.next() => c,
            };
            let Some(chunk) = chunk else { return Ok(()) };
            let chunk = chunk?;
            tokio::select! {
                _ = stop.cancelled() => return Err(Error::Cancelled),
                _ = async {
                    ctx.global_limiter.acquire(chunk.len() as u64).await;
                    ctx.item_limiter.acquire(chunk.len() as u64).await;
                } => {}
            }
            data.extend_from_slice(&chunk);
            if data.len() > MAX_SEGMENT_BYTES {
                return Err(hls_err("segment too large"));
            }
            if !full_body_for_range {
                ctx.shared.hls.bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                counted += chunk.len() as u64;
            }
        }
    }
    .await;
    if let Err(e) = result {
        ctx.shared.hls.bytes.fetch_sub(counted, Ordering::Relaxed);
        return Err(e);
    }
    if full_body_for_range {
        let (len, off) = range.expect("checked");
        let (start, end) = (off as usize, (off + len) as usize);
        if end > data.len() {
            return Err(Error::RangeMismatch);
        }
        data = data[start..end].to_vec();
        ctx.shared.hls.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
    }
    Ok(data)
}

async fn load_key(
    ctx: &HlsContext,
    key: &Key,
    keys: &tokio::sync::Mutex<HashMap<Url, [u8; 16]>>,
    stop: &CancellationToken,
) -> Result<[u8; 16]> {
    let mut cache = keys.lock().await;
    if let Some(k) = cache.get(&key.uri) {
        return Ok(*k);
    }
    let spec = scoped(&ctx.spec, &key.uri);
    let load = async {
        let mut resp = spec.get(&ctx.client, None).send().await?;
        if !resp.status().is_success() {
            return Err(Error::HttpStatus(resp.status().as_u16()));
        }
        // A key is 16 bytes: do not let a server send anything longer into memory.
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() > 16 {
                break;
            }
        }
        <[u8; 16]>::try_from(body.as_slice()).map_err(|_| hls_err("invalid encryption key (expected 16 bytes)"))
    };
    let k = tokio::select! {
        _ = stop.cancelled() => return Err(Error::Cancelled),
        k = load => k?,
    };
    cache.insert(key.uri.clone(), k);
    Ok(k)
}

fn decrypt(key: &[u8; 16], iv: &[u8; 16], mut data: Vec<u8>) -> Result<Vec<u8>> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    let dec = cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into());
    let len = dec.decrypt_padded_mut::<Pkcs7>(&mut data).map_err(|_| hls_err("could not decrypt a segment (wrong key?)"))?.len();
    data.truncate(len);
    Ok(data)
}

/// Join the downloaded pieces of `track` (index `ti`) in order into `out`.
pub(crate) async fn join(work_dir: &Path, ti: usize, track: &Track, out: &Path) -> Result<u64> {
    let mut f = tokio::fs::OpenOptions::new().write(true).create_new(true).open(out).await?;
    let mut written = 0u64;
    let mut current_map = None;
    for (i, s) in track.playlist.segments.iter().enumerate() {
        if let Some(m) = s.map.filter(|_| s.map != current_map) {
            let bytes = tokio::fs::read(work_file(work_dir, &Work::Map { track: ti, map: m })).await?;
            f.write_all(&bytes).await?;
            written += bytes.len() as u64;
            current_map = s.map;
        }
        let bytes = tokio::fs::read(work_file(work_dir, &Work::Segment { track: ti, index: i })).await?;
        f.write_all(&bytes).await?;
        written += bytes.len() as u64;
    }
    f.flush().await?;
    f.sync_all().await?;
    Ok(written)
}

/// Is this link an HLS playlist (by its path)?
pub fn looks_like_hls(link: &str) -> bool {
    Url::parse(link).is_ok_and(|u| {
        let p = u.path().to_ascii_lowercase();
        p.ends_with(".m3u8") || p.ends_with(".m3u")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/video/master.m3u8?token=1").unwrap()
    }

    #[test]
    fn parses_master_with_audio_groups() {
        let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English, US\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\"\nlow/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\nhttps://other.example.net/hi.m3u8\n";
        let Playlist::Master { variants, audio } = parse(text, &base()).unwrap() else { panic!() };
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].uri.as_str(), "https://cdn.example.com/video/low/index.m3u8");
        assert_eq!(variants[0].codecs.as_deref(), Some("avc1.4d401e,mp4a.40.2"));
        assert_eq!(variants[1].audio_group.as_deref(), Some("aud"));
        assert_eq!(audio[0].name, "English, US");
        assert!(has_muxed_audio(&variants[0], &audio));
        assert!(!has_muxed_audio(&variants[1], &audio));
        assert_eq!(variant_label(&variants[1]), "1080p (5000 kbps)");
    }

    #[test]
    fn impossible_ranges_are_refused() {
        let max = u64::MAX;
        for bad in [
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:2@{max}\na.ts\n"),
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:{max}@{max}\na.ts\n"),
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:9@0\na.ts\n#EXTINF:1,\n#EXT-X-BYTERANGE:{max}\na.ts\n"),
            format!("#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"5@{max}\"\n#EXTINF:1,\na.ts\n"),
        ] {
            assert!(parse(&bad, &base()).is_err(), "{bad}");
        }
        // A huge sequence number is allowed (it only goes round).
        assert!(parse(&format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{max}\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n"), &base()).is_ok());
    }

    #[test]
    fn parses_media_with_keys_ranges_and_maps() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n\
            #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x000102030405060708090a0b0c0d0e0f\n\
            #EXTINF:6.0,\n#EXT-X-BYTERANGE:1000@720\nmain.mp4\n\
            #EXTINF:4.5,title\n#EXT-X-BYTERANGE:500\nmain.mp4\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nseg3.m4s\n#EXT-X-ENDLIST\n";
        let Playlist::Media(p) = parse(text, &base()).unwrap() else { panic!() };
        assert!(p.ended);
        assert_eq!(p.segments.len(), 3);
        assert_eq!(p.segments[0].seq, 7);
        assert_eq!(p.segments[0].range, Some((1000, 720)));
        assert_eq!(p.segments[1].range, Some((500, 1720)), "continues after the previous range");
        assert!(p.segments[0].key.as_ref().unwrap().iv.is_some());
        assert!(p.segments[2].key.is_none());
        assert_eq!(p.maps[0].range, Some((720, 0)));
        assert_eq!(p.segments[2].map, Some(0));
        assert_eq!(p.container(), "mp4");
        assert!((p.duration() - 12.5).abs() < 1e-9);
    }

    #[test]
    fn refuses_drm_bad_urls_and_garbage() {
        let drm = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n#EXTINF:1,\na.ts\n";
        assert!(parse(drm, &base()).unwrap_err().to_string().contains("DRM"));
        let widevine = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://k/\",KEYFORMAT=\"com.widevine\"\n#EXTINF:1,\na.ts\n";
        assert!(parse(widevine, &base()).unwrap_err().to_string().contains("DRM"));
        let file = "#EXTM3U\n#EXTINF:1,\nfile:///C:/Windows/win.ini\n";
        assert!(parse(file, &base()).is_err(), "local files are never read");
        assert!(parse("<html>", &base()).is_err());
        assert!(parse("#EXTM3U\n", &base()).is_err());
        let live = "#EXTM3U\n#EXTINF:1,\na.ts\n";
        let Playlist::Media(p) = parse(live, &base()).unwrap() else { panic!() };
        assert!(!p.ended);
        assert_eq!(p.container(), "ts");
    }

    #[test]
    fn decrypts_aes128_cbc() {
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        let key = [7u8; 16];
        let iv = 42u128.to_be_bytes();
        let plain = b"some MPEG-TS bytes that are not block aligned".to_vec();
        let enc = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&plain);
        assert_eq!(decrypt(&key, &iv, enc.clone()).unwrap(), plain);
        assert!(decrypt(&[8u8; 16], &iv, enc).is_err());
    }

    #[test]
    fn cookies_stay_on_the_playlist_host() {
        let mut h = std::collections::BTreeMap::new();
        h.insert("Cookie".to_string(), "sid=1".to_string());
        h.insert("Referer".to_string(), "https://site.example/".to_string());
        let spec = RequestSpec::new("https://cdn.example.com/v/master.m3u8", &h, Some("u"), Some("p"), None, None).unwrap();
        let same = scoped(&spec, &Url::parse("https://cdn.example.com/v/seg1.ts").unwrap());
        assert!(same.headers.contains_key("cookie") && same.username.is_some());
        let other = scoped(&spec, &Url::parse("https://evil.example.net/seg1.ts").unwrap());
        assert!(!other.headers.contains_key("cookie") && other.username.is_none() && other.password.is_none());
        assert!(other.headers.contains_key("referer"));
    }

    #[test]
    fn attribute_lists() {
        let a = attributes("BANDWIDTH=1,NAME=\"a, b\",URI=\"x.m3u8\",DEFAULT=YES");
        assert_eq!(a["NAME"], "a, b");
        assert_eq!(a["URI"], "x.m3u8");
        assert_eq!(a["DEFAULT"], "YES");
    }
}
