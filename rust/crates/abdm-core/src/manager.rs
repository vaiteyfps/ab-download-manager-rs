//! The download manager: owns all downloads and queues, runs jobs, persists state.

use crate::filename::{sanitize_file_name, unique_name, validate_folder};
use crate::http::{self, RequestSpec};
use crate::job::{transfer, JobShared, TransferContext};
use crate::model::*;
use crate::scan::{ScanResult, Scanner};
use crate::speed::SpeedLimiter;
use crate::split::initial_parts;
use crate::storage::Storage;
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[cfg(feature = "media")]
mod media_jobs;

const TICK: Duration = Duration::from_millis(500);
const SPEED_WINDOW: Duration = Duration::from_secs(4);
const PERSIST_EVERY_TICKS: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerEvent {
    /// A download was added or changed (status, progress, name...).
    Changed(DownloadId),
    Removed(DownloadId),
    QueuesChanged,
    SettingsChanged,
    /// Every download has stopped and nothing is waiting in an active queue, after at least
    /// one download finished (the last one was not paused by the user).
    AllDone,
    /// The speed limit in force changed (settings or a speed schedule rule).
    SpeedLimitChanged,
}

struct Running {
    cancel: CancellationToken,
    shared: Arc<JobShared>,
    limiter: Arc<SpeedLimiter>,
    handle: Option<JoinHandle<()>>,
    samples: VecDeque<(Instant, u64)>,
}

struct Inner {
    settings: Settings,
    items: BTreeMap<DownloadId, DownloadItem>,
    queues: BTreeMap<QueueId, Queue>,
    running: HashMap<DownloadId, Running>,
    /// Progress of downloads that are not running (for display).
    saved_parts: HashMap<DownloadId, Vec<Part>>,
    /// Downloads the user paused: a running queue leaves them alone until the user starts
    /// them, or the queue, again.
    held: HashSet<DownloadId>,
    /// Downloads whose last start came from a queue.
    by_queue: HashSet<DownloadId>,
    next_id: DownloadId,
}

impl Inner {
    /// Would a queue start this download when it is its turn?
    fn can_wait(&self, id: DownloadId) -> bool {
        !self.held.contains(&id)
            && !self.running.contains_key(&id)
            && self.items.get(&id).is_some_and(|i| matches!(i.status, DownloadStatus::Added | DownloadStatus::Paused))
    }
}

pub struct DownloadManager {
    storage: Storage,
    client: std::sync::RwLock<reqwest::Client>,
    global_limiter: Arc<SpeedLimiter>,
    inner: Mutex<Inner>,
    /// Serializes writes of downloads.json/queues.json so a stale snapshot never wins.
    save_lock: Mutex<()>,
    /// A background save of the lists is waiting to run.
    save_queued: AtomicBool,
    /// Held while a download's progress file is written or deleted. Taken before `inner`,
    /// so the windows never wait for the disk.
    parts_lock: Mutex<()>,
    events: broadcast::Sender<ManagerEvent>,
    /// Runtime captured at `open`, so methods can be called from any thread (e.g. a UI thread).
    rt: tokio::runtime::Handle,
    /// Virus scanner for finished files (Microsoft Defender when installed).
    scanner: std::sync::RwLock<Option<Scanner>>,
    /// At most two scans at a time.
    scan_slots: tokio::sync::Semaphore,
    /// A download completed since the manager was last idle.
    completed_since_idle: AtomicBool,
    /// Downloads being added that start in a moment: until then this is not "all done".
    starting: AtomicUsize,
    /// A background save of download progress is running.
    persisting: AtomicBool,
    /// yt-dlp and FFmpeg for video sites.
    #[cfg(feature = "media")]
    media_tools: crate::media::MediaTools,
    /// The global speed limit in force (plain setting or a schedule rule).
    speed_now: Mutex<SpeedLimitNow>,
}

impl DownloadManager {
    /// Load state from `data_dir` and start the background ticker. Must run inside Tokio.
    pub fn open(data_dir: impl Into<PathBuf>) -> Result<Arc<Self>> {
        let storage = Storage::open(data_dir)?;
        #[cfg(feature = "media")]
        let media_tools = crate::media::MediaTools::new(storage.root());
        let settings = storage.load_settings()?.sanitized();
        let mut items: BTreeMap<_, _> = storage.load_downloads()?.into_iter().map(|i| (i.id, i)).collect();
        for item in items.values_mut() {
            // Anything that was running when the app stopped is now paused.
            if item.status == DownloadStatus::Downloading {
                item.status = DownloadStatus::Paused;
            }
        }
        let mut queues: BTreeMap<_, _> = storage.load_queues()?.into_iter().map(|q| (q.id, q)).collect();
        queues.entry(MAIN_QUEUE_ID).or_insert_with(|| Queue {
            id: MAIN_QUEUE_ID,
            name: "Main".into(),
            max_concurrent: 2,
            items: Vec::new(),
            active: false,
            schedule: Schedule::default(),
        });
        for q in queues.values_mut() {
            q.active = false;
            q.items.retain(|id| items.contains_key(id));
        }
        for item in items.values_mut() {
            if !queues.contains_key(&item.queue_id) {
                item.queue_id = MAIN_QUEUE_ID;
            }
            let q = queues.get_mut(&item.queue_id).expect("queue exists");
            if !q.items.contains(&item.id) {
                q.items.push(item.id);
            }
        }
        let next_id = items.keys().next_back().map_or(1, |k| k + 1);
        let saved_parts = items
            .values()
            .filter(|i| i.status != DownloadStatus::Completed)
            .filter_map(|i| storage.load_parts(i.id).ok().flatten().map(|p| (i.id, p)))
            .collect();
        let (events, _) = broadcast::channel(4096);
        let manager = Arc::new(Self {
            storage,
            client: std::sync::RwLock::new(http::build_client(&settings.proxy)?),
            global_limiter: Arc::new(SpeedLimiter::new(settings.global_speed_limit)),
            inner: Mutex::new(Inner {
                settings,
                items,
                queues,
                running: HashMap::new(),
                saved_parts,
                held: HashSet::new(),
                by_queue: HashSet::new(),
                next_id,
            }),
            save_lock: Mutex::new(()),
            save_queued: AtomicBool::new(false),
            parts_lock: Mutex::new(()),
            events,
            rt: tokio::runtime::Handle::current(),
            scanner: std::sync::RwLock::new(Scanner::defender()),
            scan_slots: tokio::sync::Semaphore::new(2),
            completed_since_idle: AtomicBool::new(false),
            starting: AtomicUsize::new(0),
            persisting: AtomicBool::new(false),
            #[cfg(feature = "media")]
            media_tools,
            speed_now: Mutex::new(SpeedLimitNow::default()),
        });
        manager.apply_speed_limit();
        manager.save_settings()?;
        manager.save_lists()?;
        manager.rt.spawn(ticker(Arc::downgrade(&manager)));
        Ok(manager)
    }

    fn client(&self) -> reqwest::Client {
        self.client.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn emit(&self, e: ManagerEvent) {
        let _ = self.events.send(e);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    pub fn data_dir(&self) -> &Path {
        self.storage.root()
    }

    /// Replace the virus scanner (`None` = files are reported as not scanned).
    pub fn set_virus_scanner(&self, scanner: Option<Scanner>) {
        *self.scanner.write().unwrap_or_else(|p| p.into_inner()) = scanner;
    }

    /// Nothing is downloading and no queue is waiting to start more.
    pub fn is_idle(&self) -> bool {
        let inner = self.lock();
        inner.running.is_empty() && !inner.queues.values().any(|q| q.active) && self.starting.load(Ordering::SeqCst) == 0
    }

    /// Say so when everything is finished. `finished`: the last download ended by itself
    /// (a pause does not count).
    fn announce_idle(&self, finished: bool) {
        if self.is_idle() && self.completed_since_idle.swap(false, Ordering::SeqCst) && finished {
            self.emit(ManagerEvent::AllDone);
        }
    }

    /// Run `add`, which starts downloads when `start` is set, without counting the moment
    /// before they start as "everything is finished".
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

    fn save_lists(&self) -> Result<()> {
        let _g = self.save_lock.lock().unwrap_or_else(|p| p.into_inner());
        let (items, queues) = {
            let inner = self.lock();
            (inner.items.values().cloned().collect::<Vec<_>>(), inner.queues.values().cloned().collect::<Vec<_>>())
        };
        self.storage.save_downloads(&items)?;
        self.storage.save_queues(&queues)
    }

    fn save_lists_logged(&self) {
        if let Err(e) = self.save_lists() {
            tracing::error!("failed to save download list: {e}");
        }
    }

    /// Save the lists right away, but on a background thread: the caller (often the window
    /// the user just clicked in) does not wait for the disk. Changes made meanwhile are
    /// saved together.
    fn save_soon(self: &Arc<Self>) {
        if self.save_queued.swap(true, Ordering::SeqCst) {
            return;
        }
        let m = self.clone();
        self.rt.spawn_blocking(move || {
            // Before the snapshot is taken: any later change asks for another save.
            m.save_queued.store(false, Ordering::SeqCst);
            m.save_lists_logged();
        });
    }

    fn lock_parts(&self) -> MutexGuard<'_, ()> {
        self.parts_lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save_settings(&self) -> Result<()> {
        let _g = self.save_lock.lock().unwrap_or_else(|p| p.into_inner());
        let s = self.lock().settings.clone();
        self.storage.save_settings(&s)
    }

    // ---------------------------------------------------------------- settings

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub fn update_settings(&self, settings: Settings) -> Result<Settings> {
        let settings = settings.sanitized();
        validate_folder(&settings.default_folder)?;
        if settings.proxy != self.lock().settings.proxy {
            // Validate first: an invalid proxy is reported and the old client stays in use.
            let client = http::build_client(&settings.proxy)?;
            *self.client.write().unwrap_or_else(|p| p.into_inner()) = client;
        }
        self.lock().settings = settings.clone();
        self.apply_speed_limit();
        self.save_settings()?;
        self.emit(ManagerEvent::SettingsChanged);
        Ok(settings)
    }

    /// Apply the global speed limit for the current local time (speed schedule).
    fn apply_speed_limit(&self) {
        let now = crate::sys::local_now();
        let settings = self.settings();
        let (limit, scheduled) = settings.speed_limit_at(now.weekday, now.minute);
        self.global_limiter.set_rate(limit);
        let new = SpeedLimitNow { limit, scheduled };
        let changed = {
            let mut s = self.speed_now.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::replace(&mut *s, new) != new
        };
        if changed {
            self.emit(ManagerEvent::SpeedLimitChanged);
        }
    }

    pub fn speed_limit_now(&self) -> SpeedLimitNow {
        *self.speed_now.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ---------------------------------------------------------------- queries

    pub fn list(&self) -> Vec<DownloadSnapshot> {
        let inner = self.lock();
        inner.items.values().map(|i| snapshot(&inner, i)).collect()
    }

    pub fn get(&self, id: DownloadId) -> Option<DownloadSnapshot> {
        let inner = self.lock();
        inner.items.get(&id).map(|i| snapshot(&inner, i))
    }

    pub fn item(&self, id: DownloadId) -> Option<DownloadItem> {
        self.lock().items.get(&id).cloned()
    }

    /// Earlier downloads of the same link (same address without its `#fragment`), newest first.
    pub fn find_duplicates(&self, link: &str) -> Vec<DuplicateInfo> {
        let Some(key) = link_key(link) else { return Vec::new() };
        let inner = self.lock();
        let mut found: Vec<DuplicateInfo> = inner
            .items
            .values()
            .filter(|i| link_key(&i.link).as_deref() == Some(key.as_str()))
            .map(|i| DuplicateInfo {
                id: i.id,
                name: i.name.clone(),
                status: i.status,
                date_added: i.date_added,
                complete_time: i.complete_time,
                file_exists: i.status == DownloadStatus::Completed && i.final_path().exists(),
            })
            .collect();
        found.sort_by_key(|d| std::cmp::Reverse(d.date_added));
        found
    }

    pub async fn probe(&self, req: &NewDownload) -> Result<ProbeInfo> {
        let ua = req.user_agent.clone().or_else(|| self.lock().settings.default_user_agent.clone());
        let spec = RequestSpec::new(
            &req.link,
            &req.headers,
            req.username.as_deref(),
            req.password.as_deref(),
            ua.as_deref(),
            req.download_page.as_deref(),
        )?;
        let client = self.client();
        let work = async {
            let wants_hls = req.kind == Some(DownloadKind::Hls) || (req.kind.is_none() && crate::hls::looks_like_hls(&req.link));
            let mut info = if wants_hls { None } else { Some(http::probe(&client, &spec).await?) };
            // Servers often label playlists only by content type.
            let is_hls = wants_hls
                || (req.kind.is_none()
                    && info.as_ref().and_then(|i| i.content_type.as_deref()).is_some_and(|t| t.to_ascii_lowercase().contains("mpegurl")));
            if is_hls {
                let hls = crate::hls::inspect(&client, &spec).await?;
                let stem = crate::filename::from_url(&req.link)
                    .map(|n| n.rsplit_once('.').map_or(n.clone(), |(s, _)| s.to_string()))
                    .unwrap_or_else(|| "video".into());
                info = Some(ProbeInfo {
                    final_url: spec.url.to_string(),
                    suggested_name: sanitize_file_name(&format!("{stem}.{}", hls.container)),
                    content_length: None,
                    resume_support: true,
                    etag: None,
                    last_modified: None,
                    content_type: Some("application/vnd.apple.mpegurl".into()),
                    hls: Some(hls),
                });
            }
            info.ok_or_else(|| Error::Hls("no response".into()))
        };
        tokio::time::timeout(Duration::from_secs(30), work).await.map_err(|_| Error::Io(std::io::ErrorKind::TimedOut.into()))?
    }

    // ---------------------------------------------------------------- add / control

    pub fn add(self: &Arc<Self>, req: NewDownload) -> Result<DownloadId> {
        let start = req.start;
        self.while_starting(start, || {
            let id = self.insert(req)?;
            self.save_lists()?;
            self.emit(ManagerEvent::Changed(id));
            if start {
                self.start(id)?;
            }
            Ok(id)
        })
    }

    /// Add many downloads with a single save (hundreds of links at once).
    pub fn add_all(self: &Arc<Self>, reqs: Vec<NewDownload>) -> Vec<Result<DownloadId>> {
        self.while_starting(reqs.iter().any(|r| r.start), || {
            let added: Vec<(bool, Result<DownloadId>)> = reqs.into_iter().map(|r| (r.start, self.insert(r))).collect();
            self.save_lists_logged();
            added
                .into_iter()
                .map(|(start, r)| {
                    let id = r?;
                    self.emit(ManagerEvent::Changed(id));
                    if start {
                        self.start(id)?;
                    }
                    Ok(id)
                })
                .collect()
        })
    }

    /// Check a request and put it on the list (not saved or started yet).
    fn insert(&self, req: NewDownload) -> Result<DownloadId> {
        if req.kind == Some(DownloadKind::Media) || req.media_format.is_some() {
            return self.insert_media(req);
        }
        // Validates scheme, header names/values and the referer before anything is stored.
        RequestSpec::new(&req.link, &req.headers, req.username.as_deref(), req.password.as_deref(), req.user_agent.as_deref(), None)?;
        if let Some(c) = &req.checksum {
            parse_checksum(c)?;
        }
        let link = http::validate_link(&req.link)?.to_string();
        let kind = req.kind.unwrap_or(if crate::hls::looks_like_hls(&link) { DownloadKind::Hls } else { DownloadKind::Http });
        let hls_variant = match (&req.hls_variant, kind) {
            (Some(v), DownloadKind::Hls) if !v.is_empty() => Some(http::validate_link(v)?.to_string()),
            _ => None,
        };
        if kind == DownloadKind::Hls && req.checksum.is_some() {
            return Err(Error::InvalidArgument("checksums are not supported for video streams".into()));
        }
        let mut inner = self.lock();
        let auto_folder = req.folder.is_none();
        let queue_id = req.queue_id.unwrap_or(MAIN_QUEUE_ID);
        if !inner.queues.contains_key(&queue_id) {
            return Err(Error::QueueNotFound(queue_id));
        }
        let name_is_fixed = req.name.as_deref().is_some_and(|n| !n.trim().is_empty());
        let raw_name = req.name.clone().filter(|n| !n.trim().is_empty()).or_else(|| crate::filename::from_url(&link)).unwrap_or_default();
        let name = sanitize_file_name(&raw_name);
        let folder = match &req.folder {
            Some(f) => validate_folder(f)?,
            None => inner.settings.auto_folder_for(&name),
        };
        let name = unique_name(&folder, &name, &|n| name_taken(&inner, &folder, n, None));
        let id = inner.next_id;
        inner.next_id += 1;
        let item = DownloadItem {
            id,
            link,
            headers: req.headers,
            username: req.username.filter(|u| !u.is_empty()),
            password: req.password.filter(|p| !p.is_empty()),
            download_page: req.download_page.filter(|p| http::validate_link(p).is_ok()),
            user_agent: req.user_agent,
            folder,
            name,
            name_is_fixed,
            auto_folder,
            kind,
            hls_variant,
            hls_progress: None,
            content_length: req.content_length,
            resume_support: None,
            server_etag: None,
            server_last_modified: None,
            date_added: now_millis(),
            start_time: None,
            last_try: None,
            complete_time: None,
            status: DownloadStatus::Added,
            error: None,
            error_code: None,
            received: false,
            connections: req.connections.map(|c| c.clamp(1, MAX_CONNECTIONS)),
            speed_limit: req.speed_limit,
            checksum: req.checksum,
            queue_id,
            scan: None,
            media: None,
            extract: req.extract,
            extracted: None,
        };
        inner.items.insert(id, item);
        inner.queues.get_mut(&queue_id).expect("checked").items.push(id);
        Ok(id)
    }

    pub fn start(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        self.start_for(id, None)
    }

    /// Start a download for the user, or for a queue whose turn it is.
    fn start_for(self: &Arc<Self>, id: DownloadId, queue: Option<QueueId>) -> Result<()> {
        {
            let mut inner = self.lock();
            if let Some(q) = queue {
                // Checked again under this lock: the user may have paused it, or stopped the
                // queue, since the queue picked it.
                if !inner.can_wait(id) || !inner.queues.get(&q).is_some_and(|q| q.active) {
                    return Ok(());
                }
                inner.by_queue.insert(id);
            } else {
                inner.held.remove(&id);
                if inner.running.contains_key(&id) {
                    return Ok(());
                }
                inner.by_queue.remove(&id);
            }
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            if item.status == DownloadStatus::Completed && item.final_path().exists() {
                return Ok(());
            }
            item.status = DownloadStatus::Downloading;
            item.error = None;
            item.error_code = None;
            item.complete_time = None;
            item.scan = None;
            item.start_time.get_or_insert_with(now_millis);
            item.last_try = Some(now_millis());
            let limiter = Arc::new(SpeedLimiter::new(item.speed_limit));
            let cancel = CancellationToken::new();
            inner.running.insert(id, Running { cancel, shared: Arc::default(), limiter, handle: None, samples: VecDeque::new() });
            let me = self.clone();
            let handle = self.rt.spawn(async move { me.run(id).await });
            if let Some(r) = inner.running.get_mut(&id) {
                r.handle = Some(handle);
            }
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    pub fn pause(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        {
            let mut inner = self.lock();
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            if item.status == DownloadStatus::Added {
                item.status = DownloadStatus::Paused;
            }
            inner.held.insert(id);
            if let Some(r) = inner.running.get(&id) {
                // The job reports the change once it has stopped.
                r.cancel.cancel();
                return Ok(());
            }
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// Throw away what was downloaded so far and download the file again from the start (it
    /// changed on the server, or what arrived was damaged).
    pub async fn restart(self: &Arc<Self>, id: DownloadId) -> Result<()> {
        self.hold(id)?;
        self.stop_and_wait(id).await;
        let item = {
            let _parts = self.lock_parts();
            let mut inner = self.lock();
            if inner.running.contains_key(&id) {
                return Err(Error::InvalidArgument("the download is still busy; try again in a moment".into()));
            }
            inner.saved_parts.remove(&id);
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            if item.status == DownloadStatus::Completed {
                return Err(Error::InvalidArgument("the download is finished".into()));
            }
            let before = item.clone();
            item.content_length = None;
            item.server_etag = None;
            item.server_last_modified = None;
            item.hls_progress = None;
            item.received = false;
            if let Some(m) = item.media.as_mut() {
                (m.downloaded, m.total) = (0, None);
            }
            drop(inner);
            let _ = self.storage.delete_parts(id);
            before
        };
        remove_partial_files(&item);
        self.start(id)
    }

    /// Keep the queues from starting this download.
    fn hold(&self, id: DownloadId) -> Result<()> {
        let mut inner = self.lock();
        if !inner.items.contains_key(&id) {
            return Err(Error::NotFound(id));
        }
        inner.held.insert(id);
        Ok(())
    }

    /// Pause (if needed) and wait for the job to stop.
    async fn stop_and_wait(&self, id: DownloadId) {
        let handle = {
            let mut inner = self.lock();
            match inner.running.get_mut(&id) {
                Some(r) => {
                    r.cancel.cancel();
                    r.handle.take()
                }
                None => None,
            }
        };
        if let Some(h) = handle {
            let _ = tokio::time::timeout(Duration::from_secs(15), h).await;
        }
    }

    /// Remove a download. With `delete_file`, its partial or finished file is deleted too.
    pub async fn remove(self: &Arc<Self>, id: DownloadId, delete_file: bool) -> Result<()> {
        self.hold(id)?;
        self.stop_and_wait(id).await;
        let item = {
            let _parts = self.lock_parts();
            let item = {
                let mut inner = self.lock();
                if let Some(r) = inner.running.remove(&id) {
                    // It did not stop in time, or was started meanwhile: it must not go on
                    // without being on the list.
                    r.cancel.cancel();
                }
                inner.saved_parts.remove(&id);
                inner.held.remove(&id);
                inner.by_queue.remove(&id);
                for q in inner.queues.values_mut() {
                    q.items.retain(|x| *x != id);
                }
                inner.items.remove(&id).ok_or(Error::NotFound(id))?
            };
            let _ = self.storage.delete_parts(id);
            item
        };
        remove_partial_files(&item);
        // The whole file is there too when a threat was found in it or it was being checked.
        if delete_file && (item.status == DownloadStatus::Completed || item.received) {
            remove_if_exists(&item.final_path());
        }
        self.save_lists()?;
        self.emit(ManagerEvent::Removed(id));
        self.queue_tick(item.queue_id);
        Ok(())
    }

    pub fn set_speed_limit(self: &Arc<Self>, id: DownloadId, bytes_per_sec: u64) -> Result<()> {
        {
            let mut inner = self.lock();
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            item.speed_limit = bytes_per_sec;
            if let Some(r) = inner.running.get(&id) {
                r.limiter.set_rate(bytes_per_sec);
            }
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// Change the connection count; applies the next time the download starts.
    pub fn set_connections(self: &Arc<Self>, id: DownloadId, connections: u32) -> Result<()> {
        {
            let mut inner = self.lock();
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            item.connections = Some(connections.clamp(1, MAX_CONNECTIONS));
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    /// Stop every download and every queue.
    pub fn pause_all(&self) {
        let waiting: Vec<DownloadId> = {
            let mut inner = self.lock();
            // Queues first, or they would start the next download as soon as one stops.
            let mut waiting = Vec::new();
            for q in inner.queues.values_mut().filter(|q| q.active) {
                q.active = false;
                waiting.extend(q.items.iter().copied());
            }
            for r in inner.running.values() {
                r.cancel.cancel();
            }
            waiting
        };
        self.emit(ManagerEvent::QueuesChanged);
        for id in waiting {
            self.emit(ManagerEvent::Changed(id));
        }
    }

    /// Pause everything, wait for jobs to save their state, and stop.
    pub async fn shutdown(&self) {
        self.pause_all();
        // All of them are stopping already; wait for each to save its progress.
        let ids: Vec<_> = self.lock().running.keys().copied().collect();
        futures_util::future::join_all(ids.into_iter().map(|id| self.stop_and_wait(id))).await;
        self.save_lists_logged();
    }

    // ---------------------------------------------------------------- queues

    pub fn queues(&self) -> Vec<Queue> {
        self.lock().queues.values().cloned().collect()
    }

    pub fn create_queue(&self, name: &str, max_concurrent: u32) -> Result<QueueId> {
        let name = name.trim();
        if name.is_empty() || name.len() > 100 {
            return Err(Error::InvalidArgument("queue name must be 1-100 characters".into()));
        }
        let id = {
            let mut inner = self.lock();
            let id = inner.queues.keys().next_back().map_or(1, |k| k + 1);
            inner.queues.insert(
                id,
                Queue {
                    id,
                    name: name.into(),
                    max_concurrent: max_concurrent.clamp(1, 32),
                    items: vec![],
                    active: false,
                    schedule: Schedule::default(),
                },
            );
            id
        };
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        Ok(id)
    }

    pub fn update_queue(&self, id: QueueId, name: &str, max_concurrent: u32) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.len() > 100 {
            return Err(Error::InvalidArgument("queue name must be 1-100 characters".into()));
        }
        {
            let mut inner = self.lock();
            let q = inner.queues.get_mut(&id).ok_or(Error::QueueNotFound(id))?;
            q.name = name.into();
            q.max_concurrent = max_concurrent.clamp(1, 32);
        }
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        Ok(())
    }

    /// Set when a queue starts / stops by itself.
    pub fn set_queue_schedule(&self, id: QueueId, schedule: Schedule) -> Result<()> {
        {
            let mut inner = self.lock();
            let q = inner.queues.get_mut(&id).ok_or(Error::QueueNotFound(id))?;
            q.schedule = schedule.sanitized();
        }
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        Ok(())
    }

    /// Apply queue schedules for one local minute (the ticker calls this once per minute).
    pub fn apply_schedule(self: &Arc<Self>, weekday: u8, minute: u32) {
        let (start, stop): (Vec<_>, Vec<_>) = {
            let inner = self.lock();
            let start = inner.queues.values().filter(|q| !q.active && q.schedule.starts_at(weekday, minute)).map(|q| q.id).collect();
            let stop = inner.queues.values().filter(|q| q.active && q.schedule.stops_at(weekday, minute)).map(|q| q.id).collect();
            (start, stop)
        };
        for id in stop {
            tracing::info!("schedule: stopping queue {id}");
            let _ = self.stop_queue(id);
        }
        for id in start {
            tracing::info!("schedule: starting queue {id}");
            let _ = self.start_queue(id);
        }
    }

    /// Delete a queue; its downloads move to the main queue.
    pub fn delete_queue(&self, id: QueueId) -> Result<()> {
        if id == MAIN_QUEUE_ID {
            return Err(Error::InvalidArgument("the main queue cannot be deleted".into()));
        }
        let moved = {
            let mut inner = self.lock();
            let q = inner.queues.remove(&id).ok_or(Error::QueueNotFound(id))?;
            for item_id in &q.items {
                if let Some(i) = inner.items.get_mut(item_id) {
                    i.queue_id = MAIN_QUEUE_ID;
                }
            }
            inner.queues.get_mut(&MAIN_QUEUE_ID).expect("main").items.extend(q.items.iter().copied());
            q.items
        };
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        for i in moved {
            self.emit(ManagerEvent::Changed(i));
        }
        Ok(())
    }

    pub fn move_to_queue(&self, id: DownloadId, queue: QueueId) -> Result<()> {
        {
            let mut inner = self.lock();
            if !inner.queues.contains_key(&queue) {
                return Err(Error::QueueNotFound(queue));
            }
            let item = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            item.queue_id = queue;
            for q in inner.queues.values_mut() {
                q.items.retain(|x| *x != id);
            }
            inner.queues.get_mut(&queue).expect("checked").items.push(id);
        }
        self.save_lists()?;
        self.emit(ManagerEvent::QueuesChanged);
        self.emit(ManagerEvent::Changed(id));
        Ok(())
    }

    pub fn start_queue(self: &Arc<Self>, id: QueueId) -> Result<()> {
        let items = {
            let mut inner = self.lock();
            let q = inner.queues.get_mut(&id).ok_or(Error::QueueNotFound(id))?;
            q.active = true;
            let items = q.items.clone();
            // Starting the queue takes the ones that were paused before back in.
            for i in &items {
                inner.held.remove(i);
            }
            items
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.queue_tick(id);
        self.emit_waiting(&items);
        Ok(())
    }

    pub fn stop_queue(&self, id: QueueId) -> Result<()> {
        let items = {
            let mut inner = self.lock();
            let q = inner.queues.get_mut(&id).ok_or(Error::QueueNotFound(id))?;
            q.active = false;
            let items = q.items.clone();
            for i in &items {
                if let Some(r) = inner.running.get(i) {
                    r.cancel.cancel();
                }
            }
            items
        };
        self.emit(ManagerEvent::QueuesChanged);
        self.emit_waiting(&items);
        Ok(())
    }

    /// A queue started or stopped: its waiting downloads look different now.
    fn emit_waiting(&self, items: &[DownloadId]) {
        let waiting: Vec<DownloadId> = {
            let inner = self.lock();
            items.iter().copied().filter(|i| inner.can_wait(*i)).collect()
        };
        for id in waiting {
            self.emit(ManagerEvent::Changed(id));
        }
    }

    /// Start waiting downloads of an active queue up to its concurrency limit.
    fn queue_tick(self: &Arc<Self>, id: QueueId) {
        let to_start: Vec<DownloadId> = {
            let mut inner = self.lock();
            let Some(q) = inner.queues.get(&id) else {
                return;
            };
            if !q.active {
                return;
            }
            let running = q.items.iter().filter(|i| inner.running.contains_key(i)).count();
            let free = (q.max_concurrent as usize).saturating_sub(running);
            let waiting: Vec<_> = q.items.iter().copied().filter(|i| inner.can_wait(*i)).collect();
            if running == 0 && waiting.is_empty() {
                inner.queues.get_mut(&id).expect("exists").active = false;
                drop(inner);
                self.emit(ManagerEvent::QueuesChanged);
                return;
            }
            waiting.into_iter().take(free).collect()
        };
        for i in to_start {
            if let Err(e) = self.start_for(i, Some(id)) {
                tracing::warn!("queue {id}: could not start download {i}: {e}");
            }
        }
    }

    // ---------------------------------------------------------------- job

    async fn run(self: Arc<Self>, id: DownloadId) {
        let result = self.clone().execute(id).await;
        if result.is_err() {
            // Stopped or failed: get the received bytes onto the disk before the progress
            // that describes them is saved below.
            let temp = self.lock().items.get(&id).filter(|i| i.kind == DownloadKind::Http).map(DownloadItem::temp_path);
            if let Some(temp) = temp {
                let _ = tokio::task::spawn_blocking(move || sync_file(&temp)).await;
            }
        }
        let queue_id = {
            // The progress is on the disk before the download can be started again, and a
            // periodic save that is under way cannot put an older state over it. The disk
            // work happens before `inner` is locked, so nobody else waits for it.
            let _parts = self.lock_parts();
            let parts = {
                let inner = self.lock();
                if !inner.items.contains_key(&id) {
                    return;
                }
                inner.running.get(&id).map(|r| r.shared.parts()).unwrap_or_default()
            };
            if result.is_ok() {
                let _ = self.storage.delete_parts(id);
            } else if !parts.is_empty() {
                if let Err(e) = self.storage.save_parts(id, &parts) {
                    tracing::error!("failed to save progress of {id}: {e}");
                }
            }
            let mut inner = self.lock();
            inner.running.remove(&id);
            if result.is_ok() {
                inner.saved_parts.remove(&id);
            } else if !parts.is_empty() {
                inner.saved_parts.insert(id, parts);
            }
            let Some(item) = inner.items.get_mut(&id) else {
                return;
            };
            match &result {
                Ok(()) => {
                    item.status = DownloadStatus::Completed;
                    item.complete_time = Some(now_millis());
                    item.error = None;
                    item.error_code = None;
                    item.received = false;
                }
                Err(Error::Cancelled) => item.status = DownloadStatus::Paused,
                Err(e) => {
                    tracing::warn!("download {id} failed: {e}");
                    item.status = DownloadStatus::Error;
                    item.error = Some(e.to_string());
                    item.error_code = Some(e.code().into());
                }
            }
            item.queue_id
        };
        let finished = !matches!(result, Err(Error::Cancelled));
        if result.is_ok() {
            self.completed_since_idle.store(true, Ordering::SeqCst);
        }
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        self.queue_tick(queue_id);
        self.announce_idle(finished);
    }

    async fn execute(self: Arc<Self>, id: DownloadId) -> Result<()> {
        let (item, settings, cancel, shared, limiter) = {
            let inner = self.lock();
            let item = inner.items.get(&id).cloned().ok_or(Error::NotFound(id))?;
            let r = inner.running.get(&id).ok_or(Error::Cancelled)?;
            (item, inner.settings.clone(), r.cancel.clone(), r.shared.clone(), r.limiter.clone())
        };
        if item.kind == DownloadKind::Media {
            return self.execute_media(id, item, settings, cancel, shared).await;
        }
        let ua = item.user_agent.clone().or(settings.default_user_agent.clone());
        let spec = RequestSpec::new(
            &item.link,
            &item.headers,
            item.username.as_deref(),
            item.password.as_deref(),
            ua.as_deref(),
            item.download_page.as_deref(),
        )?;
        if item.kind == DownloadKind::Hls {
            return self.execute_hls(id, item, settings, cancel, shared, limiter, spec).await;
        }
        if item.received {
            // Everything had arrived when the app was closed: only the checks are left.
            let size = std::fs::metadata(item.final_path()).map(|m| m.len()).ok();
            if size.is_some() && size == item.content_length {
                return self.check_and_extract(id, &item, &settings, &shared, &cancel, &item.link).await;
            }
            if let Some(it) = self.lock().items.get_mut(&id) {
                it.received = false;
            }
        }

        let client = self.client();
        let info = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            r = http::probe(&client, &spec) => r?,
        };

        let stored = self.storage.load_parts(id)?;
        let mut temp = item.temp_path();
        let has_progress = temp.exists() && stored.as_ref().is_some_and(|p| p.iter().any(|x| x.current > x.from));
        if has_progress {
            let length_changed = item.content_length.is_some() && item.content_length != info.content_length;
            let etag_changed = matches!((&item.server_etag, &info.etag), (Some(a), Some(b)) if a != b);
            if length_changed || etag_changed {
                return Err(Error::FileChanged);
            }
        }

        // Record what the server told us; adopt its file name if the user did not pick one.
        let item = {
            let mut inner = self.lock();
            let taken_check = |inner: &Inner, folder: &Path, n: &str| name_taken(inner, folder, n, Some(id));
            let fresh = !has_progress && !temp.exists();
            // An automatically chosen folder follows the real file type (category folders).
            let new_folder = (fresh && item.auto_folder).then(|| {
                let name = if item.name_is_fixed { &item.name } else { &info.suggested_name };
                settings.auto_folder_for(name)
            });
            let folder = new_folder.clone().unwrap_or_else(|| item.folder.clone());
            let new_name =
                (!item.name_is_fixed && fresh).then(|| unique_name(&folder, &info.suggested_name, &|n| taken_check(&inner, &folder, n)));
            let it = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            it.content_length = info.content_length;
            it.resume_support = Some(info.resume_support);
            it.server_etag = info.etag.clone();
            it.server_last_modified = info.last_modified.clone();
            if let Some(f) = new_folder {
                it.folder = f;
            }
            if let Some(n) = new_name {
                it.name = n;
            }
            it.clone()
        };
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        temp = item.temp_path();

        std::fs::create_dir_all(&item.folder)?;
        let connections = item.connections.unwrap_or(settings.default_connections).clamp(1, MAX_CONNECTIONS);
        let resumable = info.resume_support;
        let parts = match stored {
            Some(p) if resumable && temp.exists() && parts_are_valid(&p, info.content_length) => {
                if let Some(len) = info.content_length {
                    let have = std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0);
                    ensure_space(&item.folder, len.saturating_sub(have), settings.min_free_space)?;
                }
                p
            }
            _ => {
                // Remove any stale temp file, then create a brand-new one: `create_new` never
                // follows a link someone may have planted at that path.
                remove_if_exists(&temp);
                if let Some(len) = info.content_length {
                    ensure_space(&item.folder, len, settings.min_free_space)?;
                }
                let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
                if let (true, Some(len)) = (settings.preallocate, info.content_length) {
                    f.set_len(len)?;
                }
                initial_parts(info.content_length, resumable, connections, settings.min_part_size)
            }
        };
        shared.set_parts(parts);
        if let Err(e) = self.storage.save_parts(id, &shared.parts()) {
            tracing::warn!("could not save parts for {id}: {e}");
        }

        let ctx = Arc::new(TransferContext {
            client: self.client(),
            spec,
            temp_path: temp.clone(),
            global_limiter: self.global_limiter.clone(),
            item_limiter: limiter,
            cancel: cancel.clone(),
            connections,
            min_part_size: settings.min_part_size,
            max_retries: settings.max_retries,
            dynamic_parts: settings.dynamic_part_creation,
            resumable,
            validator: http::if_range_validator(info.etag.as_deref(), info.last_modified.as_deref()),
            expected_total: info.content_length,
            min_free_space: info.content_length.is_none().then_some(settings.min_free_space),
        });
        transfer(ctx, shared.clone()).await?;

        // Verify and move into place.
        let written: u64 = shared.parts().iter().map(Part::downloaded).sum();
        if let Some(len) = info.content_length {
            if written != len {
                return Err(Error::SizeMismatch { expected: len, got: written });
            }
        } else {
            // Unknown length and no preallocation: trim to exactly what was received.
            std::fs::OpenOptions::new().write(true).open(&temp)?.set_len(written)?;
        }
        if let Some(c) = &item.checksum {
            verify_checksum(&temp, c).await?;
        }
        if settings.mark_of_the_web {
            mark_of_the_web(&temp, &info.final_url, item.download_page.as_deref());
        }
        // Move into place without ever replacing an existing file; if a file with that name
        // appeared meanwhile, pick the next free name.
        let mut final_name = item.name.clone();
        let mut attempts = 0;
        loop {
            match move_no_clobber(&temp, &item.folder.join(&final_name)) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 20 => {
                    attempts += 1;
                    let inner = self.lock();
                    final_name = unique_name(&item.folder, &item.name, &|n| name_taken(&inner, &item.folder, n, Some(id)));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let item = {
            let mut inner = self.lock();
            let it = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            it.name = final_name;
            it.content_length = Some(written);
            it.received = true;
            // The download is done: don't keep session cookies or passwords on disk.
            it.password = None;
            it.headers.retain(|k, _| !http::is_secret_header(k));
            it.clone()
        };
        self.save_soon();
        self.check_and_extract(id, &item, &settings, &shared, &cancel, &info.final_url).await
    }

    /// The last steps, once the whole file is in its place: the virus scan and extracting.
    async fn check_and_extract(
        &self,
        id: DownloadId,
        item: &DownloadItem,
        settings: &Settings,
        shared: &JobShared,
        cancel: &CancellationToken,
        url: &str,
    ) -> Result<()> {
        let path = item.final_path();
        self.scan_files(id, settings, shared, std::slice::from_ref(&path)).await?;
        if settings.extracts(item.extract, &item.name) {
            self.extract_archive(id, settings, shared, &path, cancel, url, item.download_page.as_deref()).await;
        }
        Ok(())
    }
}

/// Flush a file's data from the system cache to the disk.
fn sync_file(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(path)?.sync_data()
}

/// Builds without the `media` feature (the browser helper, tools) refuse video sites.
#[cfg(not(feature = "media"))]
impl DownloadManager {
    fn insert_media(&self, _req: NewDownload) -> Result<DownloadId> {
        Err(Error::Media("this build has no video-site support".into()))
    }
    async fn execute_media(
        self: Arc<Self>,
        _id: DownloadId,
        _item: DownloadItem,
        _settings: Settings,
        _cancel: CancellationToken,
        _shared: Arc<JobShared>,
    ) -> Result<()> {
        Err(Error::Media("this build has no video-site support".into()))
    }
}

/// Fail early instead of filling the disk: `needed` more bytes plus a safety margin must fit.
fn ensure_space(folder: &Path, needed: u64, margin: u64) -> Result<()> {
    if let Some(available) = crate::sys::free_space(folder) {
        let needed = needed.saturating_add(margin);
        if available < needed {
            return Err(Error::DiskFull { needed, available });
        }
    }
    Ok(())
}

/// Rename `from` to `to`, failing with `AlreadyExists` instead of replacing `to`.
/// (`std::fs::rename` silently overwrites on Windows.)
pub(crate) fn move_no_clobber(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            let _ = std::fs::remove_file(from);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        // File systems without hard links (FAT32/exFAT USB drives, some network shares).
        Err(_) => {
            if to.exists() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
    }
}

/// Tag the file as downloaded from the internet (the `Zone.Identifier` stream browsers write),
/// so Windows SmartScreen and Office Protected View check it before it is opened.
/// Credentials and query strings are left out of the recorded URLs.
fn mark_of_the_web(path: &Path, url: &str, referrer: Option<&str>) {
    if !cfg!(windows) {
        return;
    }
    let mut content = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
    if let Some(r) = referrer.and_then(http::redacted_url) {
        content.push_str(&format!("ReferrerUrl={r}\r\n"));
    }
    if let Some(h) = http::redacted_url(url) {
        content.push_str(&format!("HostUrl={h}\r\n"));
    }
    let mut ads = path.as_os_str().to_owned();
    ads.push(":Zone.Identifier");
    if let Err(e) = std::fs::write(PathBuf::from(ads), content) {
        // Not supported on FAT32/exFAT; the download itself is fine.
        tracing::debug!("could not write Mark-of-the-Web for {}: {e}", path.display());
    }
}

impl DownloadManager {
    #[allow(clippy::too_many_arguments)]
    async fn execute_hls(
        self: Arc<Self>,
        id: DownloadId,
        item: DownloadItem,
        settings: Settings,
        cancel: CancellationToken,
        shared: Arc<JobShared>,
        limiter: Arc<SpeedLimiter>,
        spec: RequestSpec,
    ) -> Result<()> {
        let client = self.client();
        let tracks = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            r = crate::hls::plan(&client, &spec, item.hls_variant.as_deref()) => r?,
        };
        let container = tracks[0].playlist.container();
        let work_dir = hls_work_dir(&item);
        let fresh = !work_dir.exists();

        // Name: "<stem>.ts" / "<stem>.mp4" (a playlist name is never kept).
        let item = {
            let mut inner = self.lock();
            let current_ext = Path::new(&item.name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
            let wrong_ext = !matches!(current_ext.as_deref(), Some("ts" | "mp4" | "m4v" | "mkv"));
            let new_folder = (fresh && item.auto_folder).then(|| settings.auto_folder_for(&format!("x.{container}")));
            let folder = new_folder.clone().unwrap_or_else(|| item.folder.clone());
            let new_name = (fresh && wrong_ext).then(|| {
                let stem = item.name.rsplit_once('.').map_or(item.name.as_str(), |(s, _)| s);
                let candidate = sanitize_file_name(&format!("{stem}.{container}"));
                unique_name(&folder, &candidate, &|n| name_taken(&inner, &folder, n, Some(id)))
            });
            let it = inner.items.get_mut(&id).ok_or(Error::NotFound(id))?;
            it.resume_support = Some(true);
            if let Some(f) = new_folder {
                it.folder = f;
            }
            if let Some(n) = new_name {
                it.name = n;
            }
            it.clone()
        };
        self.save_soon();
        self.emit(ManagerEvent::Changed(id));
        std::fs::create_dir_all(&item.folder)?;
        // `hls_work_dir` depends only on folder + id, so moving folders above is safe.
        let work_dir = hls_work_dir(&item);

        let tracks = Arc::new(tracks);
        let ctx = Arc::new(crate::hls::HlsContext {
            client,
            spec,
            work_dir: work_dir.clone(),
            global_limiter: self.global_limiter.clone(),
            item_limiter: limiter,
            cancel: cancel.clone(),
            connections: item.connections.unwrap_or(settings.default_connections).clamp(1, MAX_CONNECTIONS),
            max_retries: settings.max_retries,
            min_free_space: settings.min_free_space,
            shared: shared.clone(),
        });
        let result = crate::hls::download(ctx, tracks.clone()).await;
        self.record_hls_progress(id, &shared);
        result?;

        // Join each track into its own file and move it into place.
        let stored: u64 = std::fs::read_dir(&work_dir)?.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
        ensure_space(&item.folder, stored, settings.min_free_space)?;
        let mut total = 0u64;
        let mut main_name = item.name.clone();
        let mut outputs = Vec::new();
        for (ti, track) in tracks.iter().enumerate() {
            let stem = item.name.rsplit_once('.').map_or(item.name.as_str(), |(s, _)| s);
            let wanted = if track.suffix.is_empty() {
                item.name.clone()
            } else {
                sanitize_file_name(&format!("{stem}{}.{}", track.suffix, track.playlist.container()))
            };
            let temp = item.folder.join(format!("{wanted}.abdm-part"));
            remove_if_exists(&temp);
            total += crate::hls::join(&work_dir, ti, track, &temp).await?;
            if settings.mark_of_the_web {
                mark_of_the_web(&temp, track.media_url.as_ref(), item.download_page.as_deref());
            }
            let mut name = wanted.clone();
            let mut attempts = 0;
            loop {
                match move_no_clobber(&temp, &item.folder.join(&name)) {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 20 => {
                        attempts += 1;
                        let inner = self.lock();
                        name = unique_name(&item.folder, &wanted, &|n| name_taken(&inner, &item.folder, n, Some(id)));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            outputs.push(item.folder.join(&name));
            if ti == 0 {
                main_name = name;
            }
        }
        let _ = std::fs::remove_dir_all(&work_dir);
        if let Some(it) = self.lock().items.get_mut(&id) {
            it.name = main_name;
            it.content_length = Some(total);
            it.password = None;
            it.headers.retain(|k, _| !http::is_secret_header(k));
        }
        self.scan_files(id, &settings, &shared, &outputs).await
    }

    /// Virus-scan the finished files. A threat fails the download; a file that could not be
    /// scanned still completes (the reason is shown with it).
    async fn scan_files(&self, id: DownloadId, settings: &Settings, shared: &JobShared, files: &[PathBuf]) -> Result<()> {
        let Some(result) = self.scan_paths(id, settings, shared, files).await else { return Ok(()) };
        if let Some(it) = self.lock().items.get_mut(&id) {
            it.scan = Some(result.clone());
        }
        match result {
            ScanResult::Clean => Ok(()),
            ScanResult::NotScanned(why) => {
                tracing::warn!("download {id} was not virus-scanned: {why}");
                Ok(())
            }
            ScanResult::Threat(name) => {
                // Defender usually quarantines the file within moments.
                for _ in 0..10 {
                    if files.iter().all(|f| !f.exists()) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let kept = files.iter().any(|f| f.exists());
                Err(Error::Threat(format!(
                    "Microsoft Defender found a threat in this file ({name}). {}",
                    if kept {
                        "The file is still in the folder: delete it unless you are sure it is safe."
                    } else {
                        "Defender removed the file."
                    }
                )))
            }
        }
    }

    /// Scan files or folders; `None` when scanning is turned off.
    async fn scan_paths(&self, id: DownloadId, settings: &Settings, shared: &JobShared, files: &[PathBuf]) -> Option<ScanResult> {
        if !settings.scan_downloads {
            return None;
        }
        let scanner = self.scanner.read().unwrap_or_else(|p| p.into_inner()).clone();
        let result = match scanner {
            None => ScanResult::NotScanned("Microsoft Defender is not available on this PC".into()),
            Some(scanner) => {
                shared.scanning.store(true, Ordering::Relaxed);
                self.emit(ManagerEvent::Changed(id));
                let _slot = self.scan_slots.acquire().await;
                let mut result = ScanResult::Clean;
                for f in files {
                    match scanner.scan(f).await {
                        ScanResult::Clean => {}
                        threat @ ScanResult::Threat(_) => {
                            result = threat;
                            break;
                        }
                        other => result = other,
                    }
                }
                shared.scanning.store(false, Ordering::Relaxed);
                result
            }
        };
        Some(result)
    }

    /// Extract a finished archive next to it (see `crate::extract`). Never fails the download:
    /// the outcome is recorded with it.
    #[allow(clippy::too_many_arguments)]
    async fn extract_archive(
        &self,
        id: DownloadId,
        settings: &Settings,
        shared: &JobShared,
        archive: &Path,
        cancel: &CancellationToken,
        url: &str,
        referrer: Option<&str>,
    ) {
        shared.extracting.store(true, Ordering::Relaxed);
        self.emit(ManagerEvent::Changed(id));
        let motw = settings.mark_of_the_web;
        let mark = |f: &Path| {
            if motw {
                mark_of_the_web(f, url, referrer);
            }
        };
        let outcome = match crate::extract::unpack(archive, id, settings.min_free_space, cancel, &mark).await {
            Err(e) => Err(e),
            Ok(extraction) => {
                let temp = extraction.temp().to_path_buf();
                match self.scan_paths(id, settings, shared, &[temp]).await {
                    Some(ScanResult::Threat(name)) => {
                        drop(extraction);
                        Err(format!("Microsoft Defender found a threat in the extracted files ({name}); they were deleted"))
                    }
                    _ => extraction.place(),
                }
            }
        };
        shared.extracting.store(false, Ordering::Relaxed);
        let result = match outcome {
            Ok(path) => {
                if settings.extract.delete_archive {
                    remove_if_exists(archive);
                }
                crate::extract::ExtractResult::Extracted(path)
            }
            Err(e) => {
                tracing::warn!("download {id}: not extracted: {e}");
                crate::extract::ExtractResult::Failed(e)
            }
        };
        if let Some(it) = self.lock().items.get_mut(&id) {
            it.extracted = Some(result);
        }
    }

    fn record_hls_progress(&self, id: DownloadId, shared: &JobShared) {
        let done = shared.hls.done.load(std::sync::atomic::Ordering::Relaxed);
        let total = shared.hls.total.load(std::sync::atomic::Ordering::Relaxed);
        let bytes = shared.hls.bytes.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(it) = self.lock().items.get_mut(&id) {
            it.hls_progress = (total > 0).then_some((done, total, bytes));
            it.content_length = None;
        }
    }
}

/// Where a video-site download is assembled.
fn media_work_dir(item: &DownloadItem) -> PathBuf {
    item.folder.join(format!(".abdm-media-{}", item.id))
}

/// A comparable form of a link: http(s) without the `#fragment`.
fn link_key(link: &str) -> Option<String> {
    let mut url = url::Url::parse(link.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    Some(url.to_string())
}

/// Where the segments of an HLS download are kept until they are joined.
fn hls_work_dir(item: &DownloadItem) -> PathBuf {
    item.folder.join(format!(".abdm-hls-{}", item.id))
}

/// Delete everything an unfinished download left in its folder.
fn remove_partial_files(item: &DownloadItem) {
    remove_if_exists(&item.temp_path());
    let _ = std::fs::remove_dir_all(hls_work_dir(item));
    let _ = std::fs::remove_dir_all(media_work_dir(item));
    let _ = std::fs::remove_dir_all(crate::extract::work_dir(&item.folder, item.id));
}

fn name_taken(inner: &Inner, folder: &Path, name: &str, except: Option<DownloadId>) -> bool {
    inner.items.values().any(|i| Some(i.id) != except && i.folder == folder && i.name.eq_ignore_ascii_case(name))
}

fn remove_if_exists(p: &Path) {
    if let Err(e) = std::fs::remove_file(p) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("could not delete {}: {e}", p.display());
        }
    }
}

/// Stored parts must exactly tile `0..len` with sane cursors, or we start over.
fn parts_are_valid(parts: &[Part], len: Option<u64>) -> bool {
    let Some(len) = len else { return false };
    let mut sorted = parts.to_vec();
    sorted.sort_by_key(|p| p.from);
    let mut expected = 0u64;
    for p in &sorted {
        let Some(to) = p.to else { return false };
        if p.from != expected || to < p.from || p.current < p.from || p.current > to + 1 {
            return false;
        }
        expected = to + 1;
    }
    expected == len && !sorted.is_empty()
}

fn snapshot(inner: &Inner, item: &DownloadItem) -> DownloadSnapshot {
    let running = inner.running.get(&item.id);
    let mut segments = item.hls_progress.map(|(d, t, _)| (d, t));
    let (downloaded, speed, active, parts) = match running {
        Some(r) => {
            let parts = r.shared.parts_busy();
            if item.kind == DownloadKind::Hls {
                let total = r.shared.hls.total.load(std::sync::atomic::Ordering::Relaxed);
                if total > 0 {
                    segments = Some((r.shared.hls.done.load(std::sync::atomic::Ordering::Relaxed), total));
                }
            }
            let speed = match (r.samples.front(), r.samples.back()) {
                (Some(a), Some(b)) if b.0 > a.0 => ((b.1.saturating_sub(a.1)) as f64 / (b.0 - a.0).as_secs_f64()) as u64,
                _ => 0,
            };
            (r.shared.downloaded(), speed, r.shared.active_connections.load(std::sync::atomic::Ordering::Relaxed), parts)
        }
        None if item.status == DownloadStatus::Completed => (item.content_length.unwrap_or(0), 0, 0, Vec::new()),
        None => {
            let parts: Vec<(Part, bool)> =
                inner.saved_parts.get(&item.id).map(|v| v.iter().map(|p| (*p, false)).collect()).unwrap_or_default();
            (
                parts.iter().map(|(p, _)| p.downloaded()).sum::<u64>()
                    + item.hls_progress.map_or(0, |p| p.2)
                    + item.media.as_ref().map_or(0, |m| m.downloaded),
                0,
                0,
                parts,
            )
        }
    };
    // Video sites: the expected size is known only while yt-dlp runs (or from the last run).
    let content_length = match (item.kind, running) {
        (DownloadKind::Media, Some(r)) if item.status != DownloadStatus::Completed => {
            Some(r.shared.media.total.load(Ordering::Relaxed)).filter(|t| *t > 0).or(item.content_length)
        }
        (DownloadKind::Media, None) if item.status != DownloadStatus::Completed => item.media.as_ref().and_then(|m| m.total),
        _ => item.content_length,
    };
    let eta_seconds = match (content_length, speed) {
        (Some(len), s) if s > 0 => Some(len.saturating_sub(downloaded) / s),
        // HLS: estimate the total from the average size of the finished pieces.
        (None, s) if s > 0 => match segments {
            Some((done, total)) if done > 0 && done < total => {
                let estimate = downloaded / done as u64 * total as u64;
                Some(estimate.saturating_sub(downloaded) / s)
            }
            _ => None,
        },
        _ => None,
    };
    let (fractions, parts_busy) = match content_length {
        Some(len) if len > 0 => parts
            .iter()
            .filter_map(|(p, busy)| {
                let to = p.to?;
                Some(((p.from as f32 / len as f32, (to + 1) as f32 / len as f32, p.current as f32 / len as f32), *busy))
            })
            .unzip(),
        _ => (Vec::new(), Vec::new()),
    };
    DownloadSnapshot {
        id: item.id,
        name: item.name.clone(),
        folder: item.folder.clone(),
        link: item.link.clone(),
        status: item.status,
        error: item.error.clone(),
        error_code: item.error_code.clone(),
        queued: inner.can_wait(item.id) && inner.queues.get(&item.queue_id).is_some_and(|q| q.active),
        by_queue: inner.by_queue.contains(&item.id),
        content_length,
        kind: item.kind,
        segments: if item.status == DownloadStatus::Completed { None } else { segments },
        downloaded,
        speed,
        eta_seconds,
        resume_support: item.resume_support,
        connections: item.connections.unwrap_or(inner.settings.default_connections),
        active_connections: active,
        speed_limit: item.speed_limit,
        queue_id: item.queue_id,
        date_added: item.date_added,
        complete_time: item.complete_time,
        last_try: item.last_try.or(item.start_time).unwrap_or(item.date_added),
        parts: fractions,
        parts_busy,
        scan: item.scan.clone(),
        scanning: running.is_some_and(|r| r.shared.scanning.load(Ordering::Relaxed)),
        extracting: running.is_some_and(|r| r.shared.extracting.load(Ordering::Relaxed)),
        extract: item.kind == DownloadKind::Http && inner.settings.extracts(item.extract, &item.name),
        extracted: item.extracted.clone(),
        media_format: item.media.as_ref().map(|m| m.format),
        processing: running.is_some_and(|r| r.shared.media.processing.load(Ordering::Relaxed)),
    }
}

async fn ticker(weak: Weak<DownloadManager>) {
    let mut interval = tokio::time::interval(TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut n: u32 = 0;
    let mut last_minute = crate::sys::local_now();
    loop {
        interval.tick().await;
        let Some(m) = weak.upgrade() else { return };
        // Queue schedules: run every local minute that passed since the last check (a
        // short sleep / busy system can skip a tick), but not hours after a long sleep.
        let now_minute = crate::sys::local_now();
        if now_minute != last_minute {
            let steps = now_minute.minutes_since(&last_minute);
            if (1..=5).contains(&steps) {
                for back in (0..steps).rev() {
                    let t = now_minute.minus_minutes(back);
                    m.apply_schedule(t.weekday, t.minute);
                }
            }
            m.apply_speed_limit();
            last_minute = now_minute;
        }
        n = n.wrapping_add(1);
        let persist = n.is_multiple_of(PERSIST_EVERY_TICKS);
        let mut to_save = Vec::new();
        let persist_now;
        let awake;
        let ids: Vec<DownloadId> = {
            let mut inner = m.lock();
            awake = inner.settings.prevent_sleep && !inner.running.is_empty();
            let now = Instant::now();
            for (id, r) in inner.running.iter_mut() {
                r.samples.push_back((now, r.shared.downloaded()));
                while r.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > SPEED_WINDOW) {
                    r.samples.pop_front();
                }
                if persist {
                    let parts = r.shared.parts();
                    if !parts.is_empty() {
                        to_save.push((*id, r.shared.clone(), parts));
                    }
                }
            }
            let to_save: Vec<_> = to_save
                .into_iter()
                .filter_map(|(id, shared, parts)| inner.items.get(&id).map(|i| (id, shared, i.temp_path(), parts)))
                .collect();
            persist_now = to_save;
            inner.running.keys().copied().collect()
        };
        if awake && persist {
            crate::sys::keep_awake();
        }
        if !persist_now.is_empty() && !m.persisting.swap(true, Ordering::SeqCst) {
            let m2 = m.clone();
            m.rt.spawn_blocking(move || {
                for (id, shared, temp, parts) in persist_now {
                    // Bytes first, then the record of them: after a power cut or a crash the
                    // saved progress never claims data that is not really on the disk.
                    if let Err(e) = sync_file(&temp) {
                        tracing::debug!("could not flush {}: {e}", temp.display());
                        continue;
                    }
                    // Only while that same run is still going: a finished, paused or restarted
                    // download has already saved newer progress itself.
                    let _parts = m2.lock_parts();
                    let current = m2.lock().running.get(&id).is_some_and(|r| Arc::ptr_eq(&r.shared, &shared));
                    if current {
                        if let Err(e) = m2.storage.save_parts(id, &parts) {
                            tracing::warn!("could not save progress of {id}: {e}");
                        }
                    }
                }
                m2.persisting.store(false, Ordering::SeqCst);
            });
        }
        for id in ids {
            m.emit(ManagerEvent::Changed(id));
        }
    }
}

// ---------------------------------------------------------------- checksums

enum Algo {
    Sha256,
    Sha512,
}

fn parse_checksum(s: &str) -> Result<(Algo, String)> {
    let (algo, hex) = s.trim().split_once(':').ok_or_else(|| Error::BadChecksum(s.into()))?;
    let hex = hex.trim().to_ascii_lowercase();
    let (algo, len) = match algo.trim().to_ascii_lowercase().as_str() {
        "sha256" | "sha-256" => (Algo::Sha256, 64),
        "sha512" | "sha-512" => (Algo::Sha512, 128),
        _ => return Err(Error::BadChecksum(s.into())),
    };
    if hex.len() != len || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::BadChecksum(s.into()));
    }
    Ok((algo, hex))
}

async fn verify_checksum(path: &Path, spec: &str) -> Result<()> {
    use sha2::Digest;
    use std::io::Read;
    let (algo, expected) = parse_checksum(spec)?;
    let path = path.to_path_buf();
    let got = tokio::task::spawn_blocking(move || -> Result<String> {
        let mut f = std::fs::File::open(&path)?;
        let mut buf = vec![0u8; 1 << 20];
        macro_rules! digest {
            ($h:expr) => {{
                let mut h = $h;
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    h.update(&buf[..n]);
                }
                hex::encode(h.finalize())
            }};
        }
        Ok(match algo {
            Algo::Sha256 => digest!(sha2::Sha256::new()),
            Algo::Sha512 => digest!(sha2::Sha512::new()),
        })
    })
    .await
    .map_err(|e| Error::Storage(e.to_string()))??;
    if got != expected {
        return Err(Error::ChecksumMismatch { expected, got });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_parts() {
        let ok = vec![Part { from: 0, to: Some(9), current: 5 }, Part { from: 10, to: Some(19), current: 20 }];
        assert!(parts_are_valid(&ok, Some(20)));
        assert!(!parts_are_valid(&ok, Some(21)));
        let gap = vec![Part::new(0, Some(9)), Part::new(11, Some(19))];
        assert!(!parts_are_valid(&gap, Some(20)));
        let bad_cursor = vec![Part { from: 0, to: Some(9), current: 11 }];
        assert!(!parts_are_valid(&bad_cursor, Some(10)));
        assert!(!parts_are_valid(&[Part::new(0, None)], None));
    }

    #[test]
    fn checksum_formats() {
        assert!(parse_checksum(&format!("sha256:{}", "a".repeat(64))).is_ok());
        assert!(parse_checksum(&format!("SHA-512:{}", "B".repeat(128))).is_ok());
        assert!(parse_checksum("md5:abc").is_err());
        assert!(parse_checksum(&format!("sha256:{}", "z".repeat(64))).is_err());
    }
}
