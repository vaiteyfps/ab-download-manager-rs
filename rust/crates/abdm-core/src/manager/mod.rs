//! The download manager: it owns all downloads and queues, runs them and saves their state.

mod add;
mod control;
mod queues;
mod run;
mod save;
#[cfg(feature = "media")]
mod sites;
mod snapshot;
mod state;
mod ticker;

use crate::filename::{unique_name, validate_folder};
use crate::model::{DownloadId, DownloadItem, DownloadSnapshot, DownloadStatus, Settings, SpeedLimitNow};
use crate::scan::Scanner;
use crate::speed::SpeedLimiter;
use crate::storage::Storage;
use crate::sync::{lock, read, write};
use crate::{Result, files, http, sys};
use state::State;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use tokio::sync::{Semaphore, broadcast};
use url::Url;

/// How many events can wait for a slow receiver before it misses some.
const EVENTS: usize = 4096;
/// Virus scans at the same time.
const SCANS: usize = 2;

/// Something changed; everyone who shows it should look again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerEvent {
    /// A download was added, or something about it changed (status, progress, name...).
    Changed(DownloadId),
    /// A download was removed.
    Removed(DownloadId),
    /// A queue was added, changed, removed, started or stopped.
    QueuesChanged,
    /// The settings changed.
    SettingsChanged,
    /// Everything is finished: nothing runs and nothing waits in a running queue, at least one
    /// download finished since that was last so, and the last one was not paused by the user.
    AllDone,
    /// Another speed limit is in force (the setting, or a rule of the speed schedule).
    SpeedLimitChanged,
}

/// Owns all downloads and queues. Its methods can be called from any thread.
///
/// Where more than one of its locks is needed, they are taken in this order: `saving`,
/// `saving_parts` or `naming` first, `state` last. Nothing waits for the disk or the network
/// while it holds `state`, because the windows need that one to show anything.
pub struct DownloadManager {
    state: Mutex<State>,
    storage: Storage,
    /// The runtime that was there when the manager was opened.
    runtime: tokio::runtime::Handle,
    events: broadcast::Sender<ManagerEvent>,
    client: RwLock<reqwest::Client>,
    global_limiter: Arc<SpeedLimiter>,
    /// The limit for all downloads together that is in force.
    speed_limit_now: Mutex<SpeedLimitNow>,
    scanner: RwLock<Option<Scanner>>,
    scans: Semaphore,
    #[cfg(feature = "media")]
    media_tools: crate::media::MediaTools,

    /// Held while the lists and settings are written, so that an older state never replaces a
    /// newer one.
    saving: Mutex<()>,
    /// The lists will be saved in a moment.
    save_requested: AtomicBool,
    /// Held while a download's progress is written or deleted.
    saving_parts: Mutex<()>,
    /// The regular save of all progress is under way.
    saving_all_parts: AtomicBool,
    /// Held while a free file name is chosen and given to a download.
    naming: Mutex<()>,

    /// A download has finished since nothing was running the last time.
    finished_since_idle: AtomicBool,
    /// Downloads that are being added and will start in a moment.
    starting: AtomicUsize,
}

impl fmt::Debug for DownloadManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadManager").field("data_dir", &self.data_dir()).finish_non_exhaustive()
    }
}

impl DownloadManager {
    /// Read everything from the data folder and get ready. Must be called inside a Tokio
    /// runtime, which then does the work.
    pub fn open(data_dir: impl Into<PathBuf>) -> Result<Arc<Self>> {
        let storage = Storage::open(data_dir)?;
        let settings = storage.load_settings()?.sanitized();
        let manager = Arc::new(Self {
            runtime: tokio::runtime::Handle::current(),
            events: broadcast::channel(EVENTS).0,
            client: RwLock::new(http::build_client(&settings.proxy)?),
            global_limiter: Arc::new(SpeedLimiter::new(settings.global_speed_limit)),
            speed_limit_now: Mutex::default(),
            scanner: RwLock::new(Scanner::defender()),
            scans: Semaphore::new(SCANS),
            #[cfg(feature = "media")]
            media_tools: crate::media::MediaTools::new(storage.root()),
            state: Mutex::new(State::load(&storage, settings)?),
            storage,
            saving: Mutex::new(()),
            save_requested: AtomicBool::new(false),
            saving_parts: Mutex::new(()),
            saving_all_parts: AtomicBool::new(false),
            naming: Mutex::new(()),
            finished_since_idle: AtomicBool::new(false),
            starting: AtomicUsize::new(0),
        });
        manager.apply_speed_limit();
        manager.save_settings()?;
        if manager.take_sign_ins_out_of_links() {
            // The save after this one makes it the backup: no password stays there either.
            manager.save_lists()?;
        }
        manager.save_lists()?;
        manager.runtime.spawn(ticker::run(Arc::downgrade(&manager)));
        Ok(manager)
    }

    /// Until 0.10.0, the user name and password in a link like `https://me:secret@host/` stayed
    /// there, where everybody who gets hold of the list can read them. Returns whether there were
    /// any.
    fn take_sign_ins_out_of_links(&self) -> bool {
        let mut found = false;
        for item in self.state().items.values_mut() {
            found |= take_sign_in_out(item);
        }
        found
    }

    /// The one-time changes that settings from an older version, or from a first start, need:
    /// downloads are sorted into category folders, which are created if they do not exist. The
    /// app calls this once, right after [`Self::open`].
    pub fn upgrade(&self) -> Result<()> {
        let folders = {
            let settings = &mut self.state().settings;
            if !settings.upgrade() {
                return Ok(());
            }
            settings.download_folders()
        };
        create_folders(&folders);
        self.save_settings()
    }

    // -------------------------------------------------------------- events

    /// Hear about every change from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    fn emit(&self, event: ManagerEvent) {
        // Nobody may be listening.
        let _ = self.events.send(event);
    }

    /// Nothing is downloading, and no queue is waiting to start more.
    pub fn is_idle(&self) -> bool {
        self.state().is_idle() && self.starting.load(Ordering::SeqCst) == 0
    }

    /// Say so when everything is finished. `finished`: the last download ended by itself (a
    /// pause does not count).
    fn announce_idle(&self, finished: bool) {
        if self.is_idle() && self.finished_since_idle.swap(false, Ordering::SeqCst) && finished {
            self.emit(ManagerEvent::AllDone);
        }
    }

    // -------------------------------------------------------------- settings

    /// The settings.
    pub fn settings(&self) -> Settings {
        self.state().settings.clone()
    }

    /// Change the settings. Returns them with every value in its allowed range.
    pub fn update_settings(&self, settings: Settings) -> Result<Settings> {
        let settings = settings.sanitized();
        validate_folder(&settings.default_folder)?;
        let old = self.settings();
        if settings.proxy != old.proxy {
            // A proxy that cannot be used is reported, and the old one stays.
            *write(&self.client) = http::build_client(&settings.proxy)?;
        }
        let known = old.download_folders();
        let new_folders: Vec<_> = settings.download_folders().into_iter().filter(|f| !known.contains(f)).collect();
        self.state().settings = settings.clone();
        if !new_folders.is_empty() {
            self.runtime.spawn_blocking(move || create_folders(&new_folders));
        }
        self.apply_speed_limit();
        self.save_settings()?;
        self.emit(ManagerEvent::SettingsChanged);
        Ok(settings)
    }

    /// Let the files of a category go to `folder` from now on.
    pub fn set_category_folder(&self, category: &str, folder: &Path) -> Result<()> {
        let folder = validate_folder(folder)?;
        let mut settings = self.settings();
        let standard = settings.default_folder.join(category);
        for category in settings.categories.iter_mut().filter(|c| c.name == category) {
            category.folder = Some(folder.clone()).filter(|folder| *folder != standard);
        }
        self.update_settings(settings).map(drop)
    }

    /// Bring the speed limit in line with the settings and the time.
    fn apply_speed_limit(&self) {
        let now = sys::local_now();
        let (limit, scheduled) = self.state().settings.speed_limit_at(now.weekday, now.minute);
        self.global_limiter.set_rate(limit);
        let new = SpeedLimitNow { limit, scheduled };
        if std::mem::replace(&mut *lock(&self.speed_limit_now), new) != new {
            self.emit(ManagerEvent::SpeedLimitChanged);
        }
    }

    /// The speed limit for all downloads together that is in force.
    pub fn speed_limit_now(&self) -> SpeedLimitNow {
        *lock(&self.speed_limit_now)
    }

    /// Use another virus scanner; with `None`, files are reported as not scanned.
    pub fn set_virus_scanner(&self, scanner: Option<Scanner>) {
        *write(&self.scanner) = scanner;
    }

    // -------------------------------------------------------------- looking

    /// The folder with the app's data.
    pub fn data_dir(&self) -> &Path {
        self.storage.root()
    }

    /// Every download, as it is right now.
    pub fn list(&self) -> Vec<DownloadSnapshot> {
        self.state().snapshots()
    }

    /// One download, as it is right now.
    pub fn get(&self, id: DownloadId) -> Option<DownloadSnapshot> {
        self.state().snapshot(id)
    }

    /// One download, as it is saved.
    pub fn item(&self, id: DownloadId) -> Option<DownloadItem> {
        self.state().items.get(&id).cloned()
    }

    // -------------------------------------------------------------- for the other parts

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn client(&self) -> reqwest::Client {
        read(&self.client).clone()
    }

    /// The right to choose a file name. Keep it until the name is on the list.
    fn names(&self) -> Names<'_> {
        Names { _naming: lock(&self.naming), manager: self }
    }
}

/// Names are chosen by one at a time, so that two downloads never get the same one. The disk
/// is asked for each, which is why this is not done while `state` is held.
struct Names<'a> {
    manager: &'a DownloadManager,
    _naming: MutexGuard<'a, ()>,
}

impl Names<'_> {
    /// `name` or, if a file in `folder` or another download has it, `name (1)` and so on.
    fn free(&self, folder: &Path, name: &str, own: Option<DownloadId>) -> String {
        let taken = self.manager.state().names_in(folder, own);
        unique_name(folder, name, &|name| taken.contains(&name.to_ascii_lowercase()))
    }

    /// Move a finished file into `folder` as `name` or, if such a file is there by now, under
    /// the next free name. Nothing is ever replaced.
    fn place(&self, file: &Path, folder: &Path, name: &str, own: DownloadId) -> Result<String> {
        const ATTEMPTS: usize = 20;
        let taken = self.manager.state().names_in(folder, Some(own)).contains(&name.to_ascii_lowercase());
        let mut free = if taken { self.free(folder, name, Some(own)) } else { name.to_owned() };
        for _ in 0..ATTEMPTS {
            match files::move_no_clobber(file, &folder.join(&free)) {
                Ok(()) => return Ok(free),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => free = self.free(folder, name, Some(own)),
                Err(e) => return Err(e.into()),
            }
        }
        Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into())
    }
}

/// Keep the sign-in in the link of a saved download apart from it. Returns whether there was one.
fn take_sign_in_out(item: &mut DownloadItem) -> bool {
    let Ok(mut link) = Url::parse(&item.link) else { return false };
    let Some((username, password)) = http::take_sign_in(&mut link) else { return false };
    item.link = link.into();
    if item.username.is_none() && item.password.is_none() {
        item.username = Some(username).filter(|username| !username.is_empty());
        // Once a download has finished, nobody needs its password any more.
        item.password = password.filter(|_| item.status != DownloadStatus::Completed);
    }
    true
}

/// Create the folders that do not exist yet.
fn create_folders(folders: &[PathBuf]) {
    for folder in folders {
        if let Err(e) = std::fs::create_dir_all(folder) {
            tracing::warn!("could not create {}: {e}", folder.display());
        }
    }
}
