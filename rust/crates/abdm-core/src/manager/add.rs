//! Looking at links, and putting downloads on the list.

use super::{DownloadManager, ManagerEvent};
use crate::checksum::Checksum;
use crate::filename::{from_url, sanitize_file_name, validate_folder};
use crate::http::{RequestSpec, take_sign_in, validate_link};
use crate::model::{
    DownloadId, DownloadItem, DownloadKind, DownloadStatus, DuplicateInfo, MAIN_QUEUE_ID, MAX_CONNECTIONS, NewDownload, ProbeInfo,
};
use crate::{Error, Result, hls, http};
use reqwest::Client;
use std::cmp::Reverse;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use url::Url;

/// How long a server may take to say something about a link.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

impl DownloadManager {
    // -------------------------------------------------------------- looking at links

    /// Ask the server about a link: its name, size and so on.
    pub async fn probe(&self, request: &NewDownload) -> Result<ProbeInfo> {
        let default_agent = self.state().settings.default_user_agent.clone();
        let spec = RequestSpec::new(&request.link, &request.headers)?
            .sign_in(request.username.as_deref(), request.password.as_deref())
            .user_agent(request.user_agent.as_deref().or(default_agent.as_deref()))?
            .referer(request.download_page.as_deref());
        let client = self.client();
        let answer = tokio::time::timeout(PROBE_TIMEOUT, Box::pin(ask(&client, &spec, request.kind))).await;
        answer.map_err(|_| Error::Io(io::ErrorKind::TimedOut.into()))?
    }

    /// Earlier downloads of the same link, the newest first.
    pub fn find_duplicates(&self, link: &str) -> Vec<DuplicateInfo> {
        let Some(link) = comparable(link) else {
            return Vec::new();
        };
        let mut same: Vec<DownloadItem> = {
            let state = self.state();
            state.items.values().filter(|item| comparable(&item.link).as_ref() == Some(&link)).cloned().collect()
        };
        same.sort_by_key(|item| Reverse(item.date_added));
        let info = |item: DownloadItem| DuplicateInfo {
            id: item.id,
            status: item.status,
            date_added: item.date_added,
            complete_time: item.complete_time,
            file_exists: item.status == DownloadStatus::Completed && item.final_path().exists(),
            name: item.name,
        };
        same.into_iter().map(info).collect()
    }

    // -------------------------------------------------------------- adding

    /// Put a download on the list, and start it if the request says so.
    pub fn add(self: &Arc<Self>, request: NewDownload) -> Result<DownloadId> {
        let start = request.start;
        self.while_starting(start, || {
            let id = self.insert(request)?;
            self.save_lists()?;
            self.added(id, start)
        })
    }

    /// Put many downloads on the list and save it once. Those that are to start take turns in their
    /// queue: hundreds at the same time would help nobody.
    pub fn add_all(self: &Arc<Self>, requests: Vec<NewDownload>) -> Vec<Result<DownloadId>> {
        self.while_starting(requests.iter().any(|request| request.start), || {
            let mut to_start = Vec::new();
            let mut insert = |request: NewDownload| {
                let start = request.start;
                let id = self.insert(request)?;
                to_start.extend(start.then_some(id));
                Ok(id)
            };
            let added: Vec<Result<DownloadId>> = requests.into_iter().map(&mut insert).collect();
            self.save_lists_or_log();
            self.emit_changed(added.iter().flatten().copied());
            self.start_in_turn(&to_start);
            added
        })
    }

    fn added(self: &Arc<Self>, id: DownloadId, start: bool) -> Result<DownloadId> {
        self.emit(ManagerEvent::Changed(id));
        if start {
            self.start(id)?;
        }
        Ok(id)
    }

    /// Run `add`, which starts downloads if `start` is set, without taking the moment before
    /// they start for "everything is finished".
    fn while_starting<T>(&self, start: bool, add: impl FnOnce() -> T) -> T {
        if !start {
            return add();
        }
        self.starting.fetch_add(1, Ordering::SeqCst);
        let result = add();
        self.starting.fetch_sub(1, Ordering::SeqCst);
        self.announce_idle(true);
        result
    }

    /// Check a request and put it on the list; it is not saved or started yet.
    fn insert(&self, request: NewDownload) -> Result<DownloadId> {
        let folder = request.folder.as_deref().map(validate_folder).transpose()?;
        let mut item = new_item(request)?;
        item.auto_folder = folder.is_none();
        item.folder = folder.unwrap_or_else(|| self.state().settings.auto_folder_for(&item.name));
        let names = self.names();
        item.name = names.free(&item.folder, &item.name, None);
        self.state().insert(item)
    }
}

/// The download that a request asks for. It has no id and no folder yet.
fn new_item(request: NewDownload) -> Result<DownloadItem> {
    if request.kind == Some(DownloadKind::Media) || request.media_format.is_some() {
        return new_site_item(request);
    }
    // This checks everything that will be sent, before any of it is saved. It also takes a user name
    // and password out of the link. Apart from it, they are encrypted, and forgotten in the end.
    let RequestSpec { url: link, sign_in, .. } = RequestSpec::new(&request.link, &request.headers)?
        .sign_in(request.username.as_deref(), request.password.as_deref())
        .user_agent(request.user_agent.as_deref())?;
    let (username, password) = sign_in.unzip();
    let kind = request.kind.unwrap_or(if hls::looks_like_hls(link.as_str()) { DownloadKind::Hls } else { DownloadKind::Http });
    let variant = request.hls_variant.filter(|variant| kind == DownloadKind::Hls && !variant.is_empty());
    if let Some(checksum) = &request.checksum {
        checksum.parse::<Checksum>()?;
        if kind == DownloadKind::Hls {
            return Err(Error::InvalidArgument("checksums are not supported for video streams".into()));
        }
    }
    let chosen_name = request.name.filter(|name| !name.trim().is_empty());
    let name_is_fixed = chosen_name.is_some();
    let name = sanitize_file_name(&chosen_name.or_else(|| from_url(link.as_str())).unwrap_or_default());
    Ok(DownloadItem {
        headers: request.headers,
        username: username.filter(|username| !username.is_empty()),
        password: password.flatten().filter(|password| !password.is_empty()),
        download_page: request.download_page.filter(|page| validate_link(page).is_ok()),
        user_agent: request.user_agent,
        name_is_fixed,
        hls_variant: variant.map(|variant| validate_link(&variant)).transpose()?.map(String::from),
        content_length: request.content_length,
        connections: request.connections.map(|count| count.clamp(1, MAX_CONNECTIONS)),
        speed_limit: request.speed_limit,
        checksum: request.checksum,
        queue_id: request.queue_id.unwrap_or(MAIN_QUEUE_ID),
        extract: request.extract,
        ..DownloadItem::new(0, kind, link.into(), PathBuf::new(), name)
    })
}

/// A video or its sound from a web page. yt-dlp makes its own requests, so there are no
/// headers, and FFmpeg needs a name with the right extension.
#[cfg(feature = "media")]
fn new_site_item(request: NewDownload) -> Result<DownloadItem> {
    let mut link = validate_link(&request.link)?;
    let (username, password) = take_sign_in(&mut link).unzip();
    let format = request.media_format.unwrap_or_default();
    // If nobody has looked at the page yet, its title is asked for when the download starts.
    let title = request.media_title.filter(|title| !title.trim().is_empty()).unwrap_or_default();
    let stem = if title.is_empty() { "video" } else { &title };
    let chosen_name = request.name.filter(|name| !name.trim().is_empty());
    let name_is_fixed = chosen_name.is_some();
    let name = sanitize_file_name(&chosen_name.unwrap_or_else(|| format!("{stem}.{}", format.likely_extension())));
    Ok(DownloadItem {
        username,
        password: password.flatten(),
        name_is_fixed,
        resume_support: Some(true),
        speed_limit: request.speed_limit,
        queue_id: request.queue_id.unwrap_or(MAIN_QUEUE_ID),
        media: Some(crate::media::MediaItem { format, title, downloaded: 0, total: None }),
        extract: Some(false),
        ..DownloadItem::new(0, DownloadKind::Media, link.into(), PathBuf::new(), name)
    })
}

#[cfg(not(feature = "media"))]
fn new_site_item(_: NewDownload) -> Result<DownloadItem> {
    Err(Error::Media("this build has no video-site support".into()))
}

/// A link that can be compared: without its `#fragment`, and without a sign-in, as it is saved.
fn comparable(link: &str) -> Option<Url> {
    let mut link = validate_link(link).ok()?;
    link.set_fragment(None);
    take_sign_in(&mut link);
    Some(link)
}

async fn ask(client: &Client, request: &RequestSpec, kind: Option<DownloadKind>) -> Result<ProbeInfo> {
    if kind == Some(DownloadKind::Hls) || (kind.is_none() && hls::looks_like_hls(request.url.as_str())) {
        return ask_about_stream(client, request).await;
    }
    let info = http::probe(client, request, true).await?;
    // Some servers tell only by the content type that a link is a playlist.
    let is_playlist = info.content_type.as_deref().is_some_and(|content| content.to_ascii_lowercase().contains("mpegurl"));
    if kind.is_none() && is_playlist { ask_about_stream(client, request).await } else { Ok(info) }
}

async fn ask_about_stream(client: &Client, request: &RequestSpec) -> Result<ProbeInfo> {
    let stream = hls::inspect(client, request).await?;
    let name = from_url(request.url.as_str()).unwrap_or_else(|| "video".into());
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
    Ok(ProbeInfo {
        final_url: request.url.to_string(),
        suggested_name: sanitize_file_name(&format!("{stem}.{}", stream.container)),
        content_length: None,
        resume_support: true,
        etag: None,
        last_modified: None,
        content_type: Some("application/vnd.apple.mpegurl".into()),
        hls: Some(stream),
    })
}
