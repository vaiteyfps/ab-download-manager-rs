//! Downloading a file over HTTP.

use super::Run;
use crate::checksum::Checksum;
use crate::files;
use crate::http::{self, RequestSpec};
use crate::model::{DownloadItem, Part, ProbeInfo, Settings};
use crate::retry::{persistently, unless_stopped};
use crate::transfer::{Transfer, cover, initial_parts};
use crate::{Error, Result, sys};
use reqwest::Client;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::{Arc, Mutex};
use url::Url;

impl Run {
    pub(super) async fn download_file(&mut self) -> Result<()> {
        let request = self.request()?;
        // A server that has sent parts of this file before refuses them now for another reason.
        let or_whole = self.item.resume_support != Some(true);
        let ask = || http::probe(&self.client, &request, or_whole);
        let mut info = persistently(&self.cancel, self.settings.max_retries, ask).await?;
        self.refuse_a_page(&request, &info).await?;
        let saved = self.saved_parts(&request, &info).await?;
        let is_new = saved.is_none();
        self.record(&info).await?;
        let mut result = self.transfer(&request, &info, saved).await;
        if is_new && info.resume_support && self.has_no_ranges(&result) {
            // The server only claims to have them. Get the file in one piece, as browsers do.
            info.resume_support = false;
            self.record(&info).await?;
            result = self.transfer(&request, &info, None).await;
        }
        result?;
        let size = self.verify(info.content_length.filter(|_| info.resume_support)).await?;
        self.arrived(&self.item.temp_path(), None, size).await?;
        self.finish(self.origin(info.final_url)).await
    }

    /// A link that has expired often leads to a web page, to sign in or with an advertisement. That
    /// is not saved under the name of a film or an archive.
    async fn refuse_a_page(&self, request: &RequestSpec, info: &ProbeInfo) -> Result<()> {
        let is_page = info.content_type.as_deref().is_some_and(|kind| kind.to_ascii_lowercase().contains("html"));
        if !is_page || !is_never_a_page(&self.settings, &self.item.name) {
            return Ok(());
        }
        // Some servers call every file a page, so look at it.
        let beginning = unless_stopped(&self.cancel, beginning_of(&self.client, request)).await??;
        if begins_like_a_page(&beginning) { Err(Error::WebPage) } else { Ok(()) }
    }

    /// The saved progress, if there is any and the server could go on with it. Fails if that is not
    /// possible this time: what is there is only thrown away when the user says so.
    async fn saved_parts(&mut self, request: &RequestSpec, info: &ProbeInfo) -> Result<Option<Vec<Part>>> {
        let (manager, id, temp) = (Arc::clone(&self.manager), self.id, self.item.temp_path());
        let parts = files::blocking(move || Ok(if temp.exists() { manager.storage.load_parts(id) } else { Ok(None) })).await??;
        let has_progress = parts.as_ref().is_some_and(|parts| parts.iter().any(|part| part.downloaded() > 0));
        if !has_progress || self.item.resume_support == Some(false) {
            return Ok(None);
        }
        if self.item.renewed {
            // Another server marks and dates the same file in its own way. So its content decides.
            if !info.resume_support {
                return Err(Error::ResumeNotSupported);
            }
            if self.item.content_length != info.content_length || !self.is_same_file(request, info, parts.as_deref()).await? {
                return Err(Error::FileChanged);
            }
            self.change(|item| item.renewed = false)?;
            return Ok(parts);
        }
        if is_another_version(&self.item, info) {
            return Err(Error::FileChanged);
        }
        if info.resume_support { Ok(parts) } else { Err(Error::ResumeNotSupported) }
    }

    /// Whether what has arrived already is also at the new address: samples of it are compared.
    async fn is_same_file(&self, request: &RequestSpec, info: &ProbeInfo, parts: Option<&[Part]>) -> Result<bool> {
        let address = Url::parse(&info.final_url).map_or_else(|_| request.clone(), |address| request.for_url(&address));
        for (from, length) in samples(parts.unwrap_or_default()) {
            let temp = self.item.temp_path();
            let ours = files::blocking(move || read_at(&temp, from, length)).await?;
            let ask = || async {
                let response = http::send(&self.client, address.get_range(&self.client, from, Some(from + length as u64 - 1))).await?;
                match response.status().as_u16() {
                    206 => http::read_limited(response, length).await,
                    200 => Err(Error::ResumeNotSupported),
                    status => Err(Error::HttpStatus(status)),
                }
            };
            if persistently(&self.cancel, self.settings.max_retries, ask).await?.as_ref() != Some(&ours) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Keep what the server said about the file. A new download also takes the name the server
    /// gives it (unless the user chose one), and moves to the folder for that kind of file.
    async fn record(&mut self, info: &ProbeInfo) -> Result<()> {
        let (manager, id, info, settings) = (Arc::clone(&self.manager), self.id, info.clone(), self.settings.clone());
        let old = self.item.clone();
        self.item = files::blocking(move || {
            let new = !old.temp_path().exists();
            let wanted = if old.name_is_fixed { &old.name } else { &info.suggested_name };
            let folder = if new && old.auto_folder { settings.auto_folder_for(wanted) } else { old.folder.clone() };
            // Also a name the user chose may be taken by now, or in the folder it goes to.
            let names = manager.names();
            let name = if new { names.free(&folder, wanted, Some(id)) } else { old.name.clone() };
            let is_moved = (&name, &folder) != (&old.name, &old.folder);
            let item = manager.change_item(id, |item| {
                item.content_length = info.content_length;
                item.resume_support = Some(info.resume_support);
                item.server_etag = info.etag;
                item.server_last_modified = info.last_modified;
                item.folder = folder;
                item.name = name;
            });
            if is_moved {
                // Saved before there is a file with this name: after a crash, nobody would know whose it is.
                manager.save_lists_or_log();
            }
            Ok(item)
        })
        .await??;
        Ok(())
    }

    /// Get everything that is missing into the temp file.
    async fn transfer(&self, request: &RequestSpec, info: &ProbeInfo, saved: Option<Vec<Part>>) -> Result<()> {
        let (parts, reserved) = self.prepare(info, saved).await?;
        self.progress.parts.set(parts);
        let address = match Url::parse(&info.final_url) {
            Ok(address) if info.resume_support => request.for_url(&address),
            _ => request.clone(),
        };
        let transfer = Arc::new(Transfer {
            client: self.client.clone(),
            link: request.clone(),
            address: Mutex::new(address),
            file: self.item.temp_path(),
            size: info.content_length.filter(|_| info.resume_support),
            resumable: info.resume_support,
            reserved,
            validator: info.validator(),
            connections: self.connections(),
            split: self.settings.dynamic_part_creation.then_some(self.settings.min_part_size),
            max_retries: self.settings.max_retries,
            min_free_space: self.settings.min_free_space,
            limits: self.limits.clone(),
            cancel: self.cancel.clone(),
            progress: Arc::clone(&self.progress),
        });
        transfer.run().await
    }

    /// Get the temp file ready. Returns what there is to do, and whether the space for all of it is
    /// taken already.
    async fn prepare(&self, info: &ProbeInfo, saved: Option<Vec<Part>>) -> Result<(Vec<Part>, bool)> {
        let (manager, id, item, settings) = (Arc::clone(&self.manager), self.id, self.item.clone(), self.settings.clone());
        // Without ranges, a file can be made anew for each request: the size is only an estimate.
        let (size, estimate) = (info.content_length.filter(|_| info.resume_support), info.content_length.unwrap_or(0));
        let new = initial_parts(size, info.resume_support, self.connections(), settings.min_part_size);
        let get_ready = move || {
            let parts = if let Some(parts) = prepare(&item, &settings, size, saved)? {
                parts
            } else {
                start_over(&item, &settings, size, estimate, || manager.storage.save_parts(id, &new))?;
                new
            };
            let taken = sys::allocated_size(&item.temp_path());
            Ok((parts, size.is_some() && taken >= size))
        };
        files::blocking(move || Ok(get_ready())).await?
    }

    /// Whether the server refused every range but the one from the very beginning.
    fn has_no_ranges(&self, result: &Result<()>) -> bool {
        let is_refused = matches!(result, Err(Error::RangeMismatch | Error::ResumeNotSupported | Error::FileChanged));
        is_refused && self.progress.parts.list().iter().all(|part| part.from == 0 || part.downloaded() == 0)
    }

    /// Make sure that the whole file is there, flushed to the disk, and the one the user expects.
    /// Returns its size.
    async fn verify(&self, expected: Option<u64>) -> Result<u64> {
        let got = self.progress.parts.downloaded();
        if let Some(expected) = expected.filter(|expected| *expected != got) {
            return Err(Error::SizeMismatch { expected, got });
        }
        let temp = self.item.temp_path();
        let file = temp.clone();
        let length = files::blocking(move || complete(&file, got)).await?;
        if length < got {
            // Somebody else has cut it off.
            return Err(Error::SizeMismatch { expected: got, got: length });
        }
        if let Some(checksum) = &self.item.checksum {
            checksum.parse::<Checksum>()?.verify(&temp).await?;
        }
        Ok(got)
    }
}

/// Bring a file of which `size` bytes have arrived into its last state, on the disk. Returns the
/// length it had.
fn complete(temp: &Path, size: u64) -> io::Result<u64> {
    let file = OpenOptions::new().write(true).open(temp)?;
    let length = file.metadata()?.len();
    if length > size {
        // An earlier attempt has left more than this one received.
        file.set_len(size)?;
    }
    // Nothing is missing any more, so it can be a file like any other.
    sys::set_sparse(&file, false);
    file.sync_all()?;
    Ok(length)
}

/// Pieces of what has arrived, to compare them: the beginning and the end of up to eight parts, spread
/// over the whole file. Where each begins, and how long it is.
fn samples(parts: &[Part]) -> Vec<(u64, usize)> {
    const SAMPLE: u64 = 32 * 1024;
    const PARTS: usize = 8;
    let begun: Vec<&Part> = parts.iter().filter(|part| part.downloaded() > 0).collect();
    let step = begun.len().div_ceil(PARTS).max(1);
    let ends = |part: &&Part| {
        let length = part.downloaded().min(SAMPLE);
        let (first, last) = ((part.from, length as usize), (part.current - length, length as usize));
        std::iter::once(first).chain((last != first).then_some(last))
    };
    begun.iter().step_by(step).flat_map(ends).collect()
}

fn read_at(file: &Path, from: u64, length: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(file)?;
    file.seek(io::SeekFrom::Start(from))?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Whether the server has another version of the file than the one that was begun. The same mark
/// says "no", whatever the dates are.
fn is_another_version(begun: &DownloadItem, now: &ProbeInfo) -> bool {
    let differ = |old: &Option<String>, new: &Option<String>| old.is_some() && new.is_some() && old != new;
    let same_mark = begun.server_etag.is_some() && begun.server_etag == now.etag;
    (begun.content_length.is_some() && begun.content_length != now.content_length)
        || differ(&begun.server_etag, &now.etag)
        || (!same_mark && differ(&begun.server_last_modified, &now.last_modified))
}

/// Whether a file with this name is clearly something else than a web page.
fn is_never_a_page(settings: &Settings, name: &str) -> bool {
    const TEXTS: [&str; 4] = ["txt", "csv", "md", "svg"];
    let extension = Path::new(name).extension().unwrap_or_default();
    settings.category_of(name).is_some() && !TEXTS.iter().any(|text| extension.eq_ignore_ascii_case(text))
}

/// The first few hundred bytes a link leads to.
async fn beginning_of(client: &Client, request: &RequestSpec) -> Result<Vec<u8>> {
    let mut response = http::send(client, request.get(client)).await?;
    let mut beginning = Vec::new();
    while beginning.len() < 512
        && let Some(chunk) = response.chunk().await?
    {
        beginning.extend_from_slice(&chunk);
    }
    Ok(beginning)
}

fn begins_like_a_page(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    let text = text.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    ["<!doctype html", "<html", "<head", "<body", "<script", "<title", "<meta", "<!--"].iter().any(|tag| text.starts_with(tag))
}

/// The saved parts, if the temp file is there and holds everything that was recorded, and if there
/// is space for the rest.
fn prepare(item: &DownloadItem, settings: &Settings, size: Option<u64>, saved: Option<Vec<Part>>) -> Result<Option<Vec<Part>>> {
    std::fs::create_dir_all(&item.folder)?;
    let temp = item.temp_path();
    let (Some(parts), Some(size)) = (saved, size) else { return Ok(None) };
    if !is_usable(&temp, &parts, size) {
        return Ok(None);
    }
    let missing = size.saturating_sub(sys::allocated_size(&temp).unwrap_or(0));
    files::ensure_space(&item.folder, missing, settings.min_free_space)?;
    Ok(Some(parts))
}

/// Make a new, empty temp file. `size` is that of the file if it is certain, `estimate` what the
/// server says. `record` saves the new progress. That comes first, and nothing is touched if it
/// fails: after a crash, the old progress must never describe the new file.
fn start_over(
    item: &DownloadItem,
    settings: &Settings,
    size: Option<u64>,
    estimate: u64,
    record: impl FnOnce() -> Result<()>,
) -> Result<()> {
    record()?;
    let temp = item.temp_path();
    // `create_new` never follows a link that someone may have put there.
    files::remove_if_exists(&temp);
    files::ensure_space(&item.folder, estimate, settings.min_free_space)?;
    let file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    // The connections write at several places of the file. If the space is reserved, Windows first
    // fills everything before these places with zeros, which takes long and writes it twice. In a
    // sparse file, what is not written yet takes no space.
    if let Some(size) = size
        && (settings.preallocate || sys::set_sparse(&file, true))
    {
        file.set_len(size)?;
    }
    Ok(())
}

/// Whether the temp file holds everything that was recorded.
fn is_usable(temp: &Path, parts: &[Part], size: u64) -> bool {
    let recorded = parts.iter().filter(|part| part.downloaded() > 0).map(|part| part.current).max().unwrap_or(0);
    cover(parts, size) && temp.metadata().is_ok_and(|file| (recorded..=size).contains(&file.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DownloadKind;

    fn item(folder: &Path) -> DownloadItem {
        DownloadItem::new(1, DownloadKind::Http, "https://x.com/a".into(), folder.join("new"), "a".into())
    }

    #[test]
    fn a_temp_file_is_only_used_if_everything_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { min_free_space: 0, ..Settings::default() };
        let item = item(dir.path());
        let half = vec![Part { from: 0, to: Some(99), current: 50 }];
        let usable = |size| prepare(&item, &settings, Some(size), Some(half.clone())).unwrap();

        assert_eq!(usable(100), None, "there is no temp file yet");
        start_over(&item, &settings, Some(100), 100, || Ok(())).unwrap();
        assert_eq!(usable(100), Some(half.clone()));
        assert_eq!(usable(200), None, "another size");
        std::fs::write(item.temp_path(), [1; 49]).unwrap();
        assert_eq!(usable(100), None, "a byte is missing");
        assert_eq!(prepare(&item, &settings, None, Some(half.clone())).unwrap(), None, "the server cannot go on with it");
        assert!(start_over(&item, &settings, Some(100), 100, || Err(Error::WebPage)).is_err());
        assert_eq!(std::fs::read(item.temp_path()).unwrap(), [1; 49], "the old file stays if the new progress cannot be saved");
    }

    #[test]
    fn space_is_only_reserved_if_that_is_wanted() {
        const SIZE: u64 = 64 * 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let item = item(dir.path());
        std::fs::create_dir(&item.folder).unwrap();
        for preallocate in [false, true] {
            let settings = Settings { min_free_space: 0, preallocate, ..Settings::default() };
            start_over(&item, &settings, Some(SIZE), SIZE, || Ok(())).unwrap();
            let length = item.temp_path().metadata().unwrap().len();
            // Not every disk can do it: then the file grows while it is written.
            assert!(length == SIZE || (!preallocate && length == 0));
            if let Some(taken) = sys::allocated_size(&item.temp_path()) {
                assert_eq!(taken >= SIZE, preallocate, "{taken} bytes are taken");
            }
        }
        // Once it is complete, it is a file like any other.
        std::fs::write(item.temp_path(), [7; 1000]).unwrap();
        assert_eq!(complete(&item.temp_path(), 900).unwrap(), 1000);
        assert_eq!(std::fs::read(item.temp_path()).unwrap(), [7; 900]);
    }

    #[test]
    fn versions() {
        let begun = |etag: Option<&str>, date: Option<&str>| DownloadItem {
            content_length: Some(10),
            server_etag: etag.map(str::to_owned),
            server_last_modified: date.map(str::to_owned),
            ..item(Path::new("C:\\x"))
        };
        let now = |size, etag: Option<&str>, date: Option<&str>| ProbeInfo {
            final_url: String::new(),
            suggested_name: String::new(),
            content_length: Some(size),
            resume_support: true,
            etag: etag.map(str::to_owned),
            last_modified: date.map(str::to_owned),
            content_type: None,
            hls: None,
        };
        let (monday, tuesday) = (Some("Mon, 21 Dec 2026 10:00:00 GMT"), Some("Tue, 22 Dec 2026 10:00:00 GMT"));
        for (begun, now, other) in [
            (begun(None, None), now(10, None, None), false),
            (begun(None, None), now(11, None, None), true),
            (begun(None, monday), now(10, None, monday), false),
            (begun(None, monday), now(10, None, tuesday), true),
            (begun(Some("a"), monday), now(10, Some("a"), tuesday), false),
            (begun(Some("a"), monday), now(10, Some("b"), monday), true),
            (begun(None, monday), now(10, Some("b"), None), false),
        ] {
            assert_eq!(is_another_version(&begun, &now), other, "{:?} {now:?}", (begun.server_etag, begun.server_last_modified));
        }
    }

    #[test]
    fn pages_are_known_by_name_and_content() {
        let settings = Settings::default();
        assert!(["film.mkv", "Setup.EXE", "a.zip", "a.pdf"].iter().all(|name| is_never_a_page(&settings, name)));
        assert!(!["watch", "index.html", "get.php", "readme.md", "list.txt"].iter().any(|name| is_never_a_page(&settings, name)));
        assert!(begins_like_a_page("\u{feff}\n <!DOCTYPE html><html>".as_bytes()));
        assert!(!begins_like_a_page(b"PK\x03\x04<html>") && !begins_like_a_page(b""));
    }
}
