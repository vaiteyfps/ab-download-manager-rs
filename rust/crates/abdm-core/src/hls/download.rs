//! Downloading the pieces of a stream, and joining them.

use super::crypt::{Block, Cipher, Keys};
use super::playlist::Source;
use super::work::{self, Piece};
use super::{Track, error};
use crate::http::{RequestSpec, read_limited, send};
use crate::progress::Progress;
use crate::retry::persistently;
use crate::speed::SpeedLimits;
use crate::sync::lock;
use crate::{Error, Result, files};
use reqwest::{Client, StatusCode};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

/// More would not make a stream faster.
const MAX_CONNECTIONS: u32 = 16;
/// A piece is held in memory until it is decrypted, and so are those of all the other connections.
/// Usual ones have a few megabytes.
const MAX_PIECE_BYTES: usize = 64 * 1024 * 1024;
/// Of a server that ignores ranges, this much is received to find a piece in the whole file.
const MAX_RECEIVED_BYTES: u64 = 512 * 1024 * 1024;
const KEY_BYTES: usize = size_of::<Block>();
/// Pieces are joined in steps of this size.
const COPY_BUFFER: usize = 256 * 1024;

/// The download of a stream.
#[derive(Debug)]
pub(crate) struct HlsJob {
    /// The client for all requests.
    pub(crate) client: Client,
    /// The request for the stream's link. Its cookies and sign-in only go to that server.
    pub(crate) request: RequestSpec,
    /// Where the pieces are until they are joined.
    pub(crate) work_dir: PathBuf,
    /// The speed limits to obey.
    pub(crate) limits: SpeedLimits,
    /// Cancelled when the user pauses the download.
    pub(crate) cancel: CancellationToken,
    /// How many pieces are downloaded side by side.
    pub(crate) connections: u32,
    /// How often a piece is tried again after passing errors.
    pub(crate) max_retries: u32,
    /// Stop when the free disk space would drop below this many bytes.
    pub(crate) min_free_space: u64,
    /// How far the download is.
    pub(crate) progress: Arc<Progress>,
}

/// What the connections of a job share.
struct Shared {
    tracks: Arc<[Track]>,
    /// The pieces that nobody has begun with.
    missing: Mutex<std::vec::IntoIter<Piece>>,
    keys: Keys,
    /// Cancelled when the download is paused, and when one of the connections fails.
    stop: CancellationToken,
}

impl HlsJob {
    /// Download every piece that is missing in the work folder. Fails with
    /// [`Error::Cancelled`] when the user pauses.
    pub(crate) async fn download(self: &Arc<Self>, tracks: &Arc<[Track]>) -> Result<()> {
        if tracks.iter().any(|track| !track.playlist.ended) {
            return Err(error("live streams are not supported (the playlist has no end)"));
        }
        let shared = Arc::new(Shared {
            tracks: Arc::clone(tracks),
            missing: Mutex::new(self.missing_pieces(tracks).await?.into_iter()),
            keys: Keys::default(),
            stop: self.cancel.child_token(),
        });
        let mut connections = JoinSet::new();
        for _ in 0..self.connections.clamp(1, MAX_CONNECTIONS) {
            let (job, shared) = (Arc::clone(self), Arc::clone(&shared));
            connections.spawn(async move { job.fetch_all(&shared).await });
        }
        let mut failure = None;
        while let Some(result) = connections.join_next().await {
            match result.unwrap_or_else(|e| Err(Error::Storage(format!("worker crashed: {e}")))) {
                Ok(()) | Err(Error::Cancelled) => {}
                Err(e) => {
                    shared.stop.cancel();
                    failure.get_or_insert(e);
                }
            }
        }
        match failure {
            Some(e) => Err(e),
            None if self.cancel.is_cancelled() => Err(Error::Cancelled),
            None => Ok(()),
        }
    }

    /// Get the work folder ready, and take over what is there.
    async fn missing_pieces(&self, tracks: &Arc<[Track]>) -> Result<Vec<Piece>> {
        let (folder, tracks) = (self.work_dir.clone(), Arc::clone(tracks));
        let inventory = files::blocking(move || work::open(&folder, &tracks)).await?;
        self.progress.update(|live| live.stream = inventory.progress);
        Ok(inventory.missing)
    }

    /// What one connection does: get one piece after the other until none is left.
    async fn fetch_all(&self, shared: &Shared) -> Result<()> {
        loop {
            let next = lock(&shared.missing).next();
            let Some(piece) = next else { return Ok(()) };
            self.fetch(piece, shared).await?;
        }
    }

    /// Get one piece into its file. Pausing stops the transfer; what is there completely is
    /// still written.
    async fn fetch(&self, piece: Piece, shared: &Shared) -> Result<()> {
        let source = piece.source(&shared.tracks);
        let cipher = match &source.encryption {
            Some(encryption) => {
                let url = &encryption.key_url;
                let load = || persistently(&shared.stop, self.max_retries, || self.load_key(url));
                let key = shared.keys.get(url, load).await?;
                Some(Cipher { key, iv: encryption.iv })
            }
            None => None,
        };
        let Received { data, count } = persistently(&shared.stop, self.max_retries, || self.receive(source)).await?;
        if is_web_page(&data) {
            return Err(error("the server sent a web page instead of a part of the video; the link may have expired"));
        }
        let (file, min_free_space) = (piece.file(&self.work_dir), self.min_free_space);
        let size = files::blocking(move || Ok(store(data, cipher.as_ref(), &file, min_free_space))).await??;
        count.finish(size);
        Ok(())
    }

    async fn load_key(&self, url: &Url) -> Result<Block> {
        let response = send(&self.client, self.request.for_url(url).get(&self.client)).await?;
        if !response.status().is_success() {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
        let key = read_limited(response, KEY_BYTES).await?.and_then(|body| body.try_into().ok());
        key.ok_or_else(|| error("invalid encryption key (expected 16 bytes)"))
    }

    async fn receive(&self, source: &Source) -> Result<Received<'_>> {
        let _connected = self.progress.connected();
        let request = self.request.for_url(&source.url);
        let request = match source.range {
            Some(range) => request.get_range(&self.client, range.start(), Some(range.last())),
            None => request.get(&self.client),
        };
        let mut response = send(&self.client, request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        // A server that ignores the range sends the whole file: only our part of it is kept.
        let wanted = source.range.filter(|_| status == StatusCode::OK);
        let mut received = Received { data: Vec::new(), count: PieceCount::new(&self.progress) };
        let mut position = 0;
        while let Some(chunk) = response.chunk().await? {
            self.limits.acquire(chunk.len()).await;
            received.add(wanted.map_or(&*chunk, |range| range.cut(&chunk, position)));
            position += chunk.len() as u64;
            if received.data.len() > MAX_PIECE_BYTES || position > MAX_RECEIVED_BYTES {
                return Err(error("segment too large"));
            }
            if wanted.is_some_and(|range| position >= range.end()) {
                break;
            }
        }
        if wanted.is_some_and(|range| position < range.end()) {
            return Err(Error::RangeMismatch);
        }
        // It may also send less of a range than it was asked for. A hole in the video is not wanted.
        if source.range.is_some_and(|range| range.end() - range.start() != received.data.len() as u64) {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        Ok(received)
    }

    /// Join the pieces of `track`, the one with this index, into the temp file `to`, replacing
    /// what a crash may have left there. Returns the size of the file; after a failure, there
    /// is none.
    pub(crate) async fn join(&self, index: usize, track: &Track, to: &Path) -> Result<u64> {
        let pieces = work::in_order(index, &track.playlist);
        let (folder, to) = (self.work_dir.clone(), to.to_path_buf());
        files::blocking(move || {
            files::remove_if_exists(&to);
            let mut output = File::create_new(&to)?;
            let joined = append(&pieces, &folder, &mut output);
            drop(output);
            if joined.is_err() {
                files::remove_if_exists(&to);
            }
            joined
        })
        .await
    }
}

/// Write the files of `pieces` to `output`, one after the other. Returns the number of bytes.
fn append(pieces: &[Piece], folder: &Path, output: &mut File) -> io::Result<u64> {
    let mut size = 0;
    for piece in pieces {
        let input = File::open(piece.file(folder))?;
        size += io::copy(&mut BufReader::with_capacity(COPY_BUFFER, input), output)?;
    }
    output.sync_all()?;
    Ok(size)
}

/// The bytes of a piece.
struct Received<'a> {
    data: Vec<u8>,
    count: PieceCount<'a>,
}

impl Received<'_> {
    fn add(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        self.count.set(self.data.len() as u64);
    }
}

/// Counts the bytes of a piece in the progress while they arrive, and takes them back if the
/// piece does not get finished.
struct PieceCount<'a> {
    progress: &'a Progress,
    bytes: u64,
}

impl<'a> PieceCount<'a> {
    fn new(progress: &'a Progress) -> Self {
        Self { progress, bytes: 0 }
    }

    fn set(&mut self, bytes: u64) {
        let before = std::mem::replace(&mut self.bytes, bytes);
        self.progress.update(|live| live.stream.bytes = live.stream.bytes.saturating_sub(before) + bytes);
    }

    /// The piece is complete, and its file has this size: nothing to take back any more.
    fn finish(mut self, size: u64) {
        let counted = std::mem::take(&mut self.bytes);
        self.progress.update(|live| {
            live.stream.bytes = live.stream.bytes.saturating_sub(counted) + size;
            live.stream.segments_done += 1;
        });
    }
}

impl Drop for PieceCount<'_> {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// Some sites answer with a page ("your session has expired") as if it was what was asked for.
/// It must not end up in the middle of the video.
fn is_web_page(data: &[u8]) -> bool {
    let start = data.trim_ascii_start();
    let begins = |tag: &str| start.get(..tag.len()).is_some_and(|start| start.eq_ignore_ascii_case(tag.as_bytes()));
    begins("<!doctype html") || begins("<html")
}

/// Decrypt a piece and write it to its file. Returns the size of the file.
fn store(mut data: Vec<u8>, cipher: Option<&Cipher>, file: &Path, min_free_space: u64) -> Result<u64> {
    if let Some(cipher) = cipher {
        cipher.decrypt(&mut data)?;
    }
    let size = data.len() as u64;
    if let Some(folder) = file.parent() {
        files::ensure_space(folder, size, min_free_space)?;
    }
    // The file only gets its name when it is complete and on the disk, so even after a power
    // cut a piece that has a file can be trusted.
    let unfinished = file.with_extension("part");
    let mut output = File::create(&unfinished)?;
    output.write_all(&data)?;
    output.sync_all()?;
    drop(output);
    std::fs::rename(&unfinished, file)?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::super::playlist::{Playlist, parse};
    use super::super::test_server::{Server, client, request};
    use super::*;
    use crate::model::StreamProgress;
    use crate::speed::SpeedLimiter;
    use aes::Aes128;
    use aes::cipher::block_padding::Pkcs7;
    use aes::cipher::{BlockEncryptMut, KeyIvInit};

    fn job(url: &Url, folder: &Path) -> Arc<HlsJob> {
        let unlimited = || Arc::new(SpeedLimiter::new(0));
        Arc::new(HlsJob {
            client: client(),
            request: request(url),
            work_dir: folder.join("work"),
            limits: SpeedLimits { global: unlimited(), own: unlimited() },
            cancel: CancellationToken::new(),
            connections: 3,
            max_retries: 2,
            min_free_space: 0,
            progress: Arc::default(),
        })
    }

    fn tracks(playlist: &str, base: &Url) -> Arc<[Track]> {
        let Playlist::Media(playlist) = parse(playlist, base).unwrap() else { panic!("a master playlist") };
        [Track { suffix: "", url: base.clone(), playlist }].into()
    }

    /// Ten thousand bytes, of which no two parts look alike.
    fn content() -> Vec<u8> {
        (0..5000u16).flat_map(u16::to_be_bytes).collect()
    }

    const RANGES: &str = "#EXTM3U\n#EXT-X-MAP:URI=\"video\",BYTERANGE=\"100@0\"\n\
        #EXT-X-BYTERANGE:4000@100\nvideo\n#EXT-X-BYTERANGE:5900\nvideo\n#EXT-X-ENDLIST\n";

    #[tokio::test]
    async fn ranges_of_one_file_become_that_file() {
        for ignores_ranges in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let url = Server { files: vec![("video", content())], ignores_ranges, ..Server::default() }.start().await;
            let (job, tracks) = (job(&url, dir.path()), tracks(RANGES, &url));
            job.download(&tracks).await.unwrap();
            assert_eq!(job.progress.live().stream, StreamProgress { segments_done: 3, segments: 3, bytes: 10_000 });
            assert_eq!(job.progress.connections(), 0);
            let output = dir.path().join("video.mp4");
            assert_eq!(job.join(0, &tracks[0], &output).await.unwrap(), 10_000);
            assert!(std::fs::read(&output).unwrap() == content(), "ignores_ranges: {ignores_ranges}");
        }
    }

    #[tokio::test]
    async fn joining_leaves_a_whole_file_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let url = Url::parse("https://x.com/v.m3u8").unwrap();
        let (job, tracks) = (job(&url, dir.path()), tracks("#EXTM3U\ns0\ns1\n#EXT-X-ENDLIST\n", &url));
        let output = dir.path().join("video.ts.abdm-part");
        std::fs::create_dir(&job.work_dir).unwrap();
        std::fs::write(job.work_dir.join("t0-0000000.seg"), b"Hello, ").unwrap();
        assert!(job.join(0, &tracks[0], &output).await.is_err(), "a piece is missing");
        assert!(!output.exists());

        std::fs::write(job.work_dir.join("t0-0000001.seg"), b"world").unwrap();
        std::fs::write(&output, b"left by a crash while joining").unwrap();
        assert_eq!(job.join(0, &tracks[0], &output).await.unwrap(), 12);
        assert_eq!(std::fs::read(&output).unwrap(), b"Hello, world");
    }

    #[tokio::test]
    async fn a_file_that_is_too_short_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let short = content()[..9999].to_vec();
        let url = Server { files: vec![("video", short)], ignores_ranges: true, ..Server::default() }.start().await;
        let job = job(&url, dir.path());
        assert!(matches!(job.download(&tracks(RANGES, &url)).await, Err(Error::RangeMismatch)));
        // What counts as downloaded is exactly what is there.
        let stream = job.progress.live().stream;
        let pieces: Vec<u64> = std::fs::read_dir(&job.work_dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "seg"))
            .map(|entry| entry.metadata().unwrap().len())
            .collect();
        assert_eq!((stream.segments_done as usize, stream.bytes), (pieces.len(), pieces.iter().sum()));
        assert!(stream.segments_done < stream.segments);
    }

    #[tokio::test]
    async fn a_piece_that_is_too_large_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let url = Server { files: vec![("s0", vec![0; MAX_PIECE_BYTES + 1])], ..Server::default() }.start().await;
        let error = job(&url, dir.path()).download(&tracks("#EXTM3U\ns0\n#EXT-X-ENDLIST\n", &url)).await.unwrap_err();
        assert_eq!(error.to_string(), "segment too large");
    }

    #[tokio::test]
    async fn encrypted_segments_and_a_busy_server() {
        let dir = tempfile::tempdir().unwrap();
        let key: [u8; 16] = rand::random();
        let encrypt = |plain: &[u8], number: u128| {
            cbc::Encryptor::<Aes128>::new(&key.into(), &number.to_be_bytes().into()).encrypt_padded_vec_mut::<Pkcs7>(plain)
        };
        let files = vec![("key", key.to_vec()), ("s0", encrypt(b"Hello, ", 7)), ("s1", encrypt(b"world", 8))];
        let url = Server { files, busy_at_first: true, ..Server::default() }.start().await;
        let tracks = tracks("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\ns0\ns1\n#EXT-X-ENDLIST\n", &url);
        let job = job(&url, dir.path());
        job.download(&tracks).await.unwrap();
        assert_eq!(job.progress.live().stream, StreamProgress { segments_done: 2, segments: 2, bytes: 12 });
        let output = dir.path().join("video.ts");
        job.join(0, &tracks[0], &output).await.unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"Hello, world");
    }

    #[tokio::test]
    async fn bad_keys_are_refused() {
        for (key, message) in [
            (vec![9; 15], "invalid encryption key (expected 16 bytes)"),
            (vec![9; 17], "invalid encryption key (expected 16 bytes)"),
            (vec![1; 16], "could not decrypt a segment (wrong key?)"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let url = Server { files: vec![("key", key), ("s0", vec![5; 20])], ..Server::default() }.start().await;
            let job = job(&url, dir.path());
            let result = job.download(&tracks("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\ns0\n#EXT-X-ENDLIST\n", &url)).await;
            assert_eq!(result.unwrap_err().to_string(), message);
            assert_eq!(job.progress.live().stream, StreamProgress { segments_done: 0, segments: 1, bytes: 0 });
        }
    }

    #[tokio::test]
    async fn a_web_page_is_no_part_of_a_video() {
        assert!(is_web_page(b"\r\n<HTML lang=en>") && !is_web_page(b"<ht") && !is_web_page(b"G<html>"));
        let dir = tempfile::tempdir().unwrap();
        let files = vec![("s0", vec![0]), ("s1", b"<!DOCTYPE html><title>Expired</title>".to_vec())];
        let url = Server { files, ..Server::default() }.start().await;
        let job = job(&url, dir.path());
        let failure = job.download(&tracks("#EXTM3U\ns0\ns1\n#EXT-X-ENDLIST\n", &url)).await.unwrap_err();
        assert!(failure.to_string().contains("a web page instead"), "{failure}");
        assert!(!job.work_dir.join("t0-0000001.seg").exists());
    }

    #[tokio::test]
    async fn pausing_and_live_streams() {
        let dir = tempfile::tempdir().unwrap();
        let url = Server { files: vec![("s0", vec![0])], ..Server::default() }.start().await;
        let job = job(&url, dir.path());
        let live = job.download(&tracks("#EXTM3U\ns0\n", &url)).await.unwrap_err();
        assert!(live.to_string().contains("live streams are not supported"));
        assert!(!job.work_dir.exists());
        job.cancel.cancel();
        assert!(matches!(job.download(&tracks("#EXTM3U\ns0\n#EXT-X-ENDLIST\n", &url)).await, Err(Error::Cancelled)));
        assert_eq!(job.progress.live().stream.segments_done, 0);
    }
}
