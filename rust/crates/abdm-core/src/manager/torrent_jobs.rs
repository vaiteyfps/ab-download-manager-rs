//! Torrent downloads inside the download manager: adding, running, seeding, removing.

use super::*;
use crate::torrent::{self, torrent_error, TorrentInfo, TorrentItem, TorrentSource};
use futures_util::StreamExt;
use librqbit::api::TorrentIdOrHash;
use librqbit::{AddTorrent, AddTorrentOptions, ManagedTorrent, Session};

/// Torrents read by `inspect_torrent` and not added yet (newest last).
const MAX_INSPECTED: usize = 32;

fn peers_of(stats: &librqbit::TorrentStats) -> u32 {
    // Live peer count (librqbit exposes it through its serialized stats).
    serde_json::to_value(stats).ok().and_then(|v| v["live"]["snapshot"]["peer_stats"]["live"].as_u64()).unwrap_or(0) as u32
}

fn speed_bytes(mib_per_sec: f64) -> u64 {
    (mib_per_sec.max(0.0) * 1024.0 * 1024.0) as u64
}

impl DownloadManager {
    /// Read a torrent's name and files before adding it. For a magnet link the details come
    /// from other peers, which can take a while.
    pub async fn inspect_torrent(&self, source: TorrentSource) -> Result<TorrentInfo> {
        let magnet = match &source {
            TorrentSource::Magnet(m) => Some(torrent::validate_magnet(m)?),
            TorrentSource::File(_) => None,
        };
        let settings = self.settings();
        let (info, bytes) = self.torrents.inspect(&settings.torrent, source).await?;
        let mut cache = self.inspected.lock().unwrap_or_else(|p| p.into_inner());
        cache.retain(|(i, ..)| i.info_hash != info.info_hash);
        cache.push_back((info.clone(), bytes, magnet));
        while cache.len() > MAX_INSPECTED {
            cache.pop_front();
        }
        Ok(info)
    }

    /// Download a `.torrent` file from a web link (size-limited) and read it.
    pub async fn inspect_torrent_url(&self, link: &str) -> Result<TorrentInfo> {
        let ua = self.lock().settings.default_user_agent.clone();
        let spec = RequestSpec::new(link, &BTreeMap::new(), None, None, ua.as_deref(), None)?;
        let resp = spec.get(&self.client(), None).send().await?;
        if !resp.status().is_success() {
            return Err(Error::HttpStatus(resp.status().as_u16()));
        }
        if resp.content_length().is_some_and(|l| l > torrent::MAX_TORRENT_FILE as u64) {
            return Err(Error::Torrent("the .torrent file is too large".into()));
        }
        let mut body = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk?);
            if body.len() > torrent::MAX_TORRENT_FILE {
                return Err(Error::Torrent("the .torrent file is too large".into()));
            }
        }
        self.inspect_torrent(TorrentSource::File(body)).await
    }

    pub(super) fn add_torrent(self: &Arc<Self>, req: NewDownload) -> Result<DownloadId> {
        let hash = req.torrent.clone().ok_or_else(|| Error::InvalidArgument("open the torrent or magnet link first".into()))?;
        let (info, bytes, magnet) = self
            .inspected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(i, ..)| i.info_hash == hash)
            .cloned()
            .ok_or_else(|| Error::InvalidArgument("open the torrent or magnet link again".into()))?;
        let selectable = info.files.iter().filter(|f| !f.padding).count();
        let only_files = match &req.torrent_files {
            None => None,
            Some(sel) => {
                let mut sel: Vec<usize> = sel.iter().copied().filter(|i| info.files.get(*i).is_some_and(|f| !f.padding)).collect();
                sel.sort_unstable();
                sel.dedup();
                if sel.is_empty() {
                    return Err(Error::InvalidArgument("choose at least one file".into()));
                }
                (sel.len() < selectable).then_some(sel)
            }
        };
        let single_file = info.is_single_file();
        self.storage.save_torrent(&info.info_hash, &bytes)?;
        let id = {
            let mut inner = self.lock();
            if inner.items.values().any(|i| i.torrent.as_ref().is_some_and(|t| t.info_hash == info.info_hash)) {
                return Err(Error::InvalidArgument("this torrent is already in the list".into()));
            }
            let queue_id = req.queue_id.unwrap_or(MAIN_QUEUE_ID);
            if !inner.queues.contains_key(&queue_id) {
                return Err(Error::QueueNotFound(queue_id));
            }
            // A single file keeps the name inside the torrent; several go into a folder.
            let raw = if single_file {
                info.files.iter().find(|f| !f.padding).map(|f| f.path.clone()).unwrap_or_default()
            } else {
                req.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| info.name.clone())
            };
            let name = sanitize_file_name(&raw);
            let folder = match &req.folder {
                Some(f) => validate_folder(f)?,
                None => inner.settings.auto_folder_for(&name),
            };
            if single_file && folder.join(&name).exists() {
                return Err(Error::InvalidArgument(format!("\"{name}\" already exists in that folder; choose another folder")));
            }
            let name = if single_file { name } else { unique_name(&folder, &name, &|n| name_taken(&inner, &folder, n, None)) };
            let t = TorrentItem {
                info_hash: info.info_hash.clone(),
                magnet: magnet.clone(),
                files: info.files.clone(),
                only_files,
                single_file,
                uploaded: 0,
                downloaded: 0,
                begun: false,
            };
            let link = magnet.unwrap_or_else(|| {
                let dn = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC);
                format!("magnet:?xt=urn:btih:{}&dn={dn}", info.info_hash)
            });
            let id = inner.next_id;
            inner.next_id += 1;
            let item = DownloadItem {
                id,
                link,
                headers: BTreeMap::new(),
                username: None,
                password: None,
                download_page: None,
                user_agent: None,
                folder,
                name,
                name_is_fixed: true,
                auto_folder: false,
                kind: DownloadKind::Torrent,
                hls_variant: None,
                hls_progress: None,
                content_length: Some(t.wanted_length()),
                resume_support: Some(true),
                server_etag: None,
                server_last_modified: None,
                date_added: now_millis(),
                start_time: None,
                complete_time: None,
                status: DownloadStatus::Added,
                error: None,
                connections: None,
                speed_limit: req.speed_limit,
                checksum: None,
                queue_id,
                scan: None,
                torrent: Some(t),
                media: None,
                extract: Some(false),
                extracted: None,
            };
            inner.items.insert(id, item);
            inner.queues.get_mut(&queue_id).expect("checked").items.push(id);
            id
        };
        self.save_lists()?;
        self.emit(ManagerEvent::Changed(id));
        if req.start {
            self.start(id)?;
        }
        Ok(id)
    }

    pub(super) async fn execute_torrent(
        self: Arc<Self>,
        id: DownloadId,
        item: DownloadItem,
        settings: Settings,
        cancel: CancellationToken,
        shared: Arc<JobShared>,
    ) -> Result<()> {
        let t = item.torrent.clone().ok_or_else(|| Error::Torrent("the torrent details are missing".into()))?;
        let bytes = self
            .storage
            .load_torrent(&t.info_hash)?
            .ok_or_else(|| Error::Torrent("the saved torrent file is missing; add the torrent again".into()))?;
        let out = torrent::output_folder(&item.folder, &item.name, t.single_file);
        let files = torrent::file_paths(&t, &out);
        if !t.begun {
            // Never write into files that were already there before this torrent.
            let existing = if t.single_file { files.iter().any(|f| f.exists()) } else { out.exists() };
            if existing {
                return Err(Error::Torrent(format!(
                    "{} already exists; choose another folder",
                    out.join(if t.single_file { &item.name } else { "" }).display()
                )));
            }
        }
        std::fs::create_dir_all(&out)?;
        let have: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        ensure_space(&item.folder, t.wanted_length().saturating_sub(have), settings.min_free_space)?;

        let session = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            s = self.torrents.session(&settings.torrent, self.speed_limit_now().limit) => s?,
        };
        let opts = AddTorrentOptions {
            // Resume: librqbit checks the pieces already on disk and keeps the good ones.
            overwrite: true,
            only_files: t.only_files.clone(),
            output_folder: Some(out.to_string_lossy().into_owned()),
            ratelimits: librqbit::limits::LimitsConfig {
                upload_bps: None,
                download_bps: std::num::NonZeroU32::new(item.speed_limit.min(u32::MAX as u64) as u32),
            },
            ..Default::default()
        };
        let added = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            r = session.add_torrent(AddTorrent::TorrentFileBytes(bytes.into()), Some(opts)) => r.map_err(torrent_error)?,
        };
        let handle = added.into_handle().ok_or_else(|| Error::Torrent("the torrent could not be started".into()))?;
        if let Some(it) = self.lock().items.get_mut(&id) {
            if let Some(tt) = it.torrent.as_mut() {
                tt.begun = true;
            }
        }
        self.save_lists_logged();

        let result = loop {
            let stats = handle.stats();
            let p = &shared.torrent;
            p.checking.store(matches!(stats.state, librqbit::TorrentStatsState::Initializing { .. }), Ordering::Relaxed);
            p.bytes.store(stats.progress_bytes, Ordering::Relaxed);
            p.uploaded.store(stats.uploaded_bytes, Ordering::Relaxed);
            p.peers.store(peers_of(&stats), Ordering::Relaxed);
            let (down, up) = stats.live.as_ref().map_or((0, 0), |l| (speed_bytes(l.download_speed.mbps), speed_bytes(l.upload_speed.mbps)));
            p.download_speed.store(down, Ordering::Relaxed);
            p.upload_speed.store(up, Ordering::Relaxed);
            if let Some(e) = stats.error {
                break Err(Error::Torrent(e));
            }
            if stats.total_bytes > 0 {
                if let Some(it) = self.lock().items.get_mut(&id) {
                    it.content_length = Some(stats.total_bytes);
                }
            }
            if stats.finished {
                break Ok(());
            }
            tokio::select! {
                _ = cancel.cancelled() => break Err(Error::Cancelled),
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        };
        // Remember the totals (shown while stopped; uploads add up across sessions).
        let uploaded_before = t.uploaded;
        let stats = handle.stats();
        if let Some(tt) = self.lock().items.get_mut(&id).and_then(|it| it.torrent.as_mut()) {
            tt.downloaded = stats.progress_bytes;
            tt.uploaded = uploaded_before + stats.uploaded_bytes;
        }
        if let Err(e) = result {
            let _ = session.delete(TorrentIdOrHash::Id(handle.id()), false).await;
            return Err(e);
        }
        if settings.mark_of_the_web {
            for f in &files {
                mark_of_the_web(f, "", None);
            }
        }
        let scan_target = if t.single_file { files.clone() } else { vec![out.clone()] };
        if let Err(e) = self.scan_files(id, &settings, &shared, &scan_target).await {
            let _ = session.delete(TorrentIdOrHash::Id(handle.id()), false).await;
            return Err(e);
        }
        self.start_seeding(id, session, handle, &settings.torrent, uploaded_before);
        Ok(())
    }

    /// Keep sharing a finished torrent until the ratio or time limit, then let it go.
    fn start_seeding(
        self: &Arc<Self>,
        id: DownloadId,
        session: Arc<Session>,
        handle: Arc<ManagedTorrent>,
        settings: &torrent::TorrentSettings,
        uploaded_before: u64,
    ) {
        let torrent_id = handle.id();
        if settings.seed_ratio <= 0.0 {
            self.rt.spawn(async move {
                let _ = session.delete(TorrentIdOrHash::Id(torrent_id), false).await;
            });
            return;
        }
        self.lock().seeding.insert(id, Seeding { torrent_id, peers: 0, upload_speed: 0 });
        let (ratio, minutes) = (settings.seed_ratio as f64, settings.seed_minutes);
        let weak = Arc::downgrade(self);
        self.rt.spawn(async move {
            let started = Instant::now();
            let mut n: u32 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let Some(m) = weak.upgrade() else { break };
                let stats = handle.stats();
                let uploaded = uploaded_before + stats.uploaded_bytes;
                let size = stats.total_bytes.max(1);
                let up = stats.live.as_ref().map_or(0, |l| speed_bytes(l.upload_speed.mbps));
                {
                    let mut inner = m.lock();
                    let Some(s) = inner.seeding.get_mut(&id) else { break }; // removed meanwhile
                    s.peers = peers_of(&stats);
                    s.upload_speed = up;
                    if let Some(tt) = inner.items.get_mut(&id).and_then(|it| it.torrent.as_mut()) {
                        tt.uploaded = uploaded;
                    }
                }
                m.emit(ManagerEvent::Changed(id));
                n += 1;
                if n.is_multiple_of(12) {
                    m.save_lists_logged();
                }
                let ratio_reached = uploaded as f64 >= ratio * size as f64;
                let time_up = minutes > 0 && started.elapsed() >= Duration::from_secs(minutes as u64 * 60);
                if ratio_reached || time_up || stats.error.is_some() {
                    break;
                }
            }
            if let Some(m) = weak.upgrade() {
                let ours = m.lock().seeding.remove(&id).is_some();
                if ours {
                    let _ = session.delete(TorrentIdOrHash::Id(torrent_id), false).await;
                }
                m.save_lists_logged();
                m.emit(ManagerEvent::Changed(id));
            }
        });
    }

    /// Stop sharing a torrent (before its item is removed).
    pub(super) async fn stop_seeding(&self, id: DownloadId) {
        let seeding = self.lock().seeding.remove(&id);
        if let (Some(s), Some(session)) = (seeding, self.torrents.started()) {
            let _ = session.delete(TorrentIdOrHash::Id(s.torrent_id), false).await;
        }
    }

    /// Delete a removed torrent's files (only its own wanted files and the folders that
    /// become empty) and its saved metadata when nothing else uses it.
    pub(super) fn delete_torrent_files(&self, item: &DownloadItem, delete_files: bool) {
        let Some(t) = &item.torrent else { return };
        if delete_files {
            let out = torrent::output_folder(&item.folder, &item.name, t.single_file);
            for f in torrent::file_paths(t, &out) {
                remove_if_exists(&f);
                // Empty folders inside the torrent's own folder.
                let mut dir = f.parent().map(Path::to_path_buf);
                while let Some(d) = dir {
                    if t.single_file || !d.starts_with(&out) || std::fs::remove_dir(&d).is_err() {
                        break;
                    }
                    if d == out {
                        break;
                    }
                    dir = d.parent().map(Path::to_path_buf);
                }
            }
        }
        if !self.lock().items.values().any(|i| i.torrent.as_ref().is_some_and(|x| x.info_hash == t.info_hash)) {
            self.storage.delete_torrent(&t.info_hash);
        }
    }

    /// Apply new speed limits to a running BitTorrent session.
    pub(super) fn update_torrent_limits(&self, settings: &Settings, download_limit: u64) {
        if let Some(s) = self.torrents.started() {
            let to_limit = |v: u64| std::num::NonZeroU32::new(v.min(u32::MAX as u64) as u32);
            s.ratelimits.set_upload_bps(to_limit(settings.torrent.upload_limit));
            s.ratelimits.set_download_bps(to_limit(download_limit));
        }
    }
}
