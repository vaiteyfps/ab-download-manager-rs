//! "Add download" (one link, in AB Download Manager's look) and the list of links to add
//! (several).

use super::{fmt, icons, manager, shared, strings, BatchRow, BatchWindow, FileInfoWindow};
use crate::IncomingItem;
use abdm_core::media::{MediaFormat, MediaInfo};
use abdm_core::{DownloadKind, NewDownload, ProbeInfo, QueueId, MAX_CONNECTIONS};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// At most this many "Add download" windows at once.
const MAX_OPEN: usize = 6;
/// Most links taken from one batch.
const MAX_BATCH: usize = 500;
/// Most folders offered under the folder field.
const MAX_FOLDERS: usize = 20;

/// What the Quality list offers.
#[derive(Clone)]
enum Choice {
    /// HLS: the best stream, or one variant (its address).
    Variant(Option<String>),
    Media(MediaFormat),
}

/// A line under the name field: a note, a warning or an error.
const NOTE: i32 = 0;
const WARNING: i32 = 3;
const ERROR: i32 = 4;

struct Info {
    win: FileInfoWindow,
    item: IncomingItem,
    probe: Option<ProbeInfo>,
    media: Option<MediaInfo>,
    choices: Vec<Choice>,
    /// The folder and name the window last filled in itself (anything else was typed or
    /// chosen, and is kept).
    auto_folder: String,
    auto_name: String,
    /// What the window says about the link (text, kind) and the "already in your list"
    /// warning; the more serious one shows.
    note: (String, i32),
    dup: String,
    seq: u64,
    timer: slint::Timer,
}

thread_local! {
    static INFOS: RefCell<HashMap<u32, Info>> = RefCell::default();
    static NEXT: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
    static BATCH: RefCell<Option<Batch>> = const { RefCell::new(None) };
}

fn with<R>(key: u32, f: impl FnOnce(&mut Info) -> R) -> Option<R> {
    INFOS.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.get_mut(&key).map(f)))
}

pub fn retheme() {
    INFOS.with(|m| {
        if let Ok(m) = m.try_borrow() {
            for i in m.values() {
                super::themed(&i.win);
                super::abdm_title_bar(&i.win);
            }
        }
    });
    BATCH.with(|b| {
        if let Ok(b) = b.try_borrow() {
            if let Some(b) = b.as_ref() {
                super::themed(&b.win);
                super::title_bar(b.win.window());
            }
        }
    });
}

/// Links that arrived from the browser (or an `abdm://` link).
pub fn incoming(mut items: Vec<IncomingItem>, on_top: bool) {
    match items.len() {
        0 => {}
        1 => open(items.remove(0), on_top),
        _ => open_batch(items, on_top),
    }
}

/// A single link copied to the clipboard, if there is one.
fn clipboard_link() -> Option<String> {
    crate::clipboard::read_any().map(|t| t.trim().to_string()).filter(|t| crate::is_web_link(t) && !t.contains(char::is_whitespace))
}

/// Add URL: a link from the clipboard is filled in.
pub fn open_new(link: Option<String>) {
    let link = link.or_else(clipboard_link);
    open(IncomingItem { link: link.unwrap_or_default(), kind: "http".into(), ..Default::default() }, false);
}

/// Tasks → Add links from the clipboard: every web link in the copied text.
pub fn from_clipboard() {
    let text = crate::clipboard::read_any().unwrap_or_default();
    let mut seen = HashSet::new();
    let items: Vec<IncomingItem> = text
        .split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>')
        .map(|t| t.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '\'')))
        .filter(|t| crate::is_web_link(t) && seen.insert(t.to_string()))
        .take(MAX_BATCH)
        .map(|t| IncomingItem { link: t.to_string(), kind: "http".into(), ..Default::default() })
        .collect();
    if items.is_empty() {
        super::dialogs::message("Add links from the clipboard", "The clipboard has no http:// or https:// links.");
    } else {
        incoming(items, false);
    }
}

fn queue_list() -> (Vec<QueueId>, Vec<String>) {
    manager().queues().into_iter().map(|q| (q.id, q.name)).unzip()
}

/// The folders offered under the folder field: where recent downloads went, then the
/// download folder and its category folders.
fn folder_choices() -> Vec<String> {
    let mgr = manager();
    let s = mgr.settings();
    let mut list = mgr.list();
    list.sort_unstable_by_key(|d| std::cmp::Reverse(d.date_added));
    let recent = list.into_iter().map(|d| d.folder);
    let categories = s.categories.iter().filter(|_| s.category_subfolders).map(|c| s.default_folder.join(&c.name));
    let mut seen = HashSet::new();
    recent
        .chain(std::iter::once(s.default_folder.clone()))
        .chain(categories)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty() && seen.insert(p.to_lowercase()))
        .take(MAX_FOLDERS)
        .collect()
}

/// "Add download" for one link.
pub fn open(item: IncomingItem, on_top: bool) {
    if INFOS.with(|m| m.borrow().len()) >= MAX_OPEN {
        return;
    }
    let win = match FileInfoWindow::new() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open Add download: {e}");
            return;
        }
    };
    super::themed(&win);
    let key = NEXT.with(|n| {
        let k = n.get();
        n.set(k.wrapping_add(1).max(1));
        k
    });
    let (_, queue_names) = queue_list();
    win.set_on_top(on_top);
    win.set_queues(strings(queue_names));
    win.set_folders(strings(folder_choices()));
    win.set_url(shared(item.link.as_str()));
    let name = item
        .suggested_name
        .clone()
        .map(|n| abdm_core::filename::sanitize_file_name(&n))
        .or_else(|| abdm_core::filename::from_url(&item.link))
        .unwrap_or_default();
    wire(&win, key);
    let info = Info {
        win: win.clone_strong(),
        item,
        probe: None,
        media: None,
        choices: Vec::new(),
        auto_folder: String::new(),
        auto_name: String::new(),
        note: (String::new(), NOTE),
        dup: String::new(),
        seq: 0,
        timer: slint::Timer::default(),
    };
    INFOS.with(|m| m.borrow_mut().insert(key, info));
    with(key, |i| {
        i.set_name(&name);
        i.check_duplicates();
    });
    // ABDM's window is 500 × 220 with its title bar.
    super::place(win.window(), 500.0, 220.0);
    super::show_front(win.window());
    super::abdm_title_bar(&win);
    probe(key);
}

fn close(key: u32) {
    let info = INFOS.with(|m| m.borrow_mut().remove(&key));
    if let Some(i) = info {
        i.timer.stop();
        let _ = i.win.hide();
        super::later(move || drop(i));
    }
}

impl Info {
    /// Fill in the file name, unless the user typed one.
    fn set_name(&mut self, name: &str) {
        if self.win.get_name().as_str() != self.auto_name {
            return;
        }
        self.win.set_name(shared(name));
        self.auto_name = name.to_string();
        self.name_changed();
    }

    fn typed_name(&self) -> bool {
        self.win.get_name().as_str() != self.auto_name
    }

    /// The name changed: the type icon follows it, and so does the folder (the category's)
    /// unless the user chose one.
    fn name_changed(&mut self) {
        let name = self.win.get_name().trim().to_string();
        if self.win.get_folder().as_str() == self.auto_folder {
            let folder = manager().settings().auto_folder_for(&name).to_string_lossy().into_owned();
            self.win.set_folder(shared(folder.as_str()));
            self.auto_folder = folder;
        }
        self.win.set_kind(if self.media.is_some() { 3 } else { fmt::file_kind(&name) });
        self.sync_extract();
    }

    fn sync_extract(&self) {
        let name = self.win.get_name();
        let show =
            self.media.is_none() && self.probe.as_ref().is_none_or(|p| p.hls.is_none()) && abdm_core::extract::is_archive(name.trim());
        if show && !self.win.get_show_extract() {
            self.win.set_extract(manager().settings().extract.enabled);
        }
        self.win.set_show_extract(show);
    }

    fn note(&mut self, text: impl Into<String>, kind: i32) {
        self.note = (text.into(), kind);
        self.show_message();
    }

    /// One line under the name: an error or warning about the link first, then "already
    /// in your list", then a note.
    fn show_message(&self) {
        let (text, kind) =
            if self.note.1 >= WARNING || self.dup.is_empty() { (self.note.0.as_str(), self.note.1) } else { (self.dup.as_str(), WARNING) };
        self.win.set_message(shared(text));
        self.win.set_message_kind(kind);
    }

    fn check_duplicates(&mut self) {
        let link = self.win.get_url().trim().to_string();
        let dups = if crate::is_web_link(&link) { manager().find_duplicates(&link) } else { Vec::new() };
        self.dup = match dups.first() {
            None => String::new(),
            Some(d) => {
                let when = match d.complete_time {
                    Some(t) => format!("finished {}", fmt::ago(t)),
                    None => format!("added {}", fmt::ago(d.date_added)),
                };
                let file = match (d.status, d.file_exists) {
                    (abdm_core::DownloadStatus::Completed, true) => ", the file is still there",
                    (abdm_core::DownloadStatus::Completed, false) => ", the file was moved or deleted",
                    _ => "",
                };
                let more = if dups.len() > 1 { format!(" (+{} more)", dups.len() - 1) } else { String::new() };
                format!("Already in your list as \"{}\", {when}{file}{more}", d.name)
            }
        };
        self.show_message();
    }

    fn clear_found(&mut self) {
        self.probe = None;
        self.media = None;
        self.choices.clear();
        self.win.set_show_quality(false);
        self.win.set_show_setup(false);
        self.win.set_checked(false);
        self.win.set_resume(0);
        self.win.set_size_text(shared(""));
        self.note = (String::new(), NOTE);
    }

    /// Options from the settings button.
    fn options(&self) -> Result<(Option<u32>, u64), String> {
        let c = self.win.get_connections();
        let connections = match c.trim() {
            "" => None,
            t => match t.parse::<u32>() {
                Ok(n) if (1..=MAX_CONNECTIONS).contains(&n) => Some(n),
                _ => return Err(format!("Connections: enter a number from 1 to {MAX_CONNECTIONS}, or leave it empty.")),
            },
        };
        let limit = if self.win.get_limit_on() {
            match fmt::number(&self.win.get_limit_kb()) {
                Some(kb) if kb > 0 => kb.saturating_mul(1024),
                _ => return Err("Speed limit: enter the speed in KB/s, for example 500.".into()),
            }
        } else {
            0
        };
        Ok((connections, limit))
    }

    fn request(&self, start: bool, queue: Option<QueueId>) -> Result<NewDownload, String> {
        let link = self.win.get_url().trim().to_string();
        if !crate::is_web_link(&link) {
            return Err("Enter an http:// or https:// link.".into());
        }
        let folder = PathBuf::from(self.win.get_folder().trim());
        if !folder.is_absolute() {
            return Err("The location needs a full path, like C:\\Downloads.".into());
        }
        let name = Some(self.win.get_name().trim().to_string()).filter(|n| !n.is_empty());
        let (connections, speed_limit) = self.options()?;
        let choice = self.choices.get(self.win.get_quality().max(0) as usize).cloned();
        let same_link = link == self.item.link;
        let mut req = NewDownload {
            link,
            headers: if same_link { self.item.headers.clone() } else { Default::default() },
            download_page: if same_link { self.item.download_page.clone() } else { None },
            folder: Some(folder),
            queue_id: queue,
            start,
            connections,
            speed_limit,
            ..Default::default()
        };
        if let Some(m) = &self.media {
            req.kind = Some(DownloadKind::Media);
            req.media_format = Some(match choice {
                Some(Choice::Media(f)) => f,
                _ => MediaFormat::Best,
            });
            req.media_title = Some(m.title.clone());
            // The name follows the title and format unless the user typed one.
            req.name = if self.typed_name() { name } else { None };
            return Ok(req);
        }
        let hls = self.probe.as_ref().is_some_and(|p| p.hls.is_some()) || (same_link && self.item.kind == "hls");
        req.name = Some(name.ok_or("Enter a name for the file.")?);
        req.content_length = self.probe.as_ref().and_then(|p| p.content_length);
        req.kind = Some(if hls { DownloadKind::Hls } else { DownloadKind::Http });
        req.hls_variant = match choice {
            Some(Choice::Variant(v)) if hls => v,
            _ => None,
        };
        req.extract = self.win.get_show_extract().then(|| self.win.get_extract());
        Ok(req)
    }
}

/// Check the link: size, name, resume support, or a video on a web page.
fn probe(key: u32) {
    let Some((link, seq, req)) = with(key, |i| {
        i.seq += 1;
        i.clear_found();
        i.check_duplicates();
        let link = i.win.get_url().trim().to_string();
        let req = NewDownload {
            link: link.clone(),
            headers: if link == i.item.link { i.item.headers.clone() } else { Default::default() },
            download_page: i.item.download_page.clone(),
            kind: (i.item.kind == "hls" && link == i.item.link).then_some(DownloadKind::Hls),
            ..Default::default()
        };
        (link, i.seq, req)
    }) else {
        return;
    };
    if !crate::is_web_link(&link) {
        with(key, |i| {
            i.win.set_loading(false);
            i.win.set_can_start(false);
            if link.is_empty() {
                i.note("", NOTE);
            } else {
                i.note("Link is not valid: use an http:// or https:// link.", ERROR);
            }
        });
        return;
    }
    with(key, |i| {
        i.win.set_loading(true);
        i.win.set_can_start(true);
    });
    let mgr = manager();
    super::run(async move { mgr.probe(&req).await.map_err(|e| e.to_string()) }, move |r| {
        let current = with(key, |i| i.seq == seq).unwrap_or(false);
        if !current {
            return;
        }
        match r {
            Ok(p) => {
                let page = p.hls.is_none() && p.content_type.as_deref().is_some_and(|t| t.to_ascii_lowercase().contains("text/html"));
                if page {
                    look_for_video(key, seq, "This link is a web page, not a file.");
                    return;
                }
                with(key, |i| found_file(i, p));
            }
            Err(e) => {
                // Some video sites refuse plain requests; yt-dlp may still read them.
                let file_like = abdm_core::filename::from_url(&link)
                    .and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
                    .is_some_and(|e| matches!(e.as_str(), "zip" | "exe" | "msi" | "iso" | "7z" | "rar" | "pdf" | "mp4" | "mkv" | "mp3"));
                if !file_like && manager().media_tools_status().ready() {
                    look_for_video(key, seq, &format!("Could not check the link: {e}."));
                } else {
                    with(key, |i| {
                        i.win.set_loading(false);
                        i.note(format!("Could not check the link: {e}"), ERROR);
                    });
                }
            }
        }
    });
}

fn found_file(i: &mut Info, p: ProbeInfo) {
    i.set_name(&p.suggested_name);
    i.win.set_loading(false);
    i.win.set_checked(true);
    if let Some(h) = &p.hls {
        i.win.set_size_text(shared(h.duration_secs.map(fmt::duration).unwrap_or_else(|| "unknown".into())));
        // Video streams resume piece by piece.
        i.win.set_resume(1);
        let enc = if h.encrypted { ", AES-128 encrypted" } else { "" };
        i.note(format!("Video stream (HLS), {}{enc}", h.container.to_uppercase()), NOTE);
        if h.variants.len() >= 2 {
            let mut labels = vec!["Best available".to_string()];
            let mut choices = vec![Choice::Variant(None)];
            for v in &h.variants {
                labels.push(v.label.clone());
                choices.push(Choice::Variant(Some(v.uri.clone())));
            }
            i.choices = choices;
            i.win.set_qualities(strings(labels));
            i.win.set_quality(0);
            i.win.set_show_quality(true);
        }
    } else {
        i.win.set_size_text(shared(p.content_length.map(fmt::size).unwrap_or_else(|| "unknown".into())));
        i.win.set_resume(if p.resume_support { 1 } else { 2 });
    }
    i.probe = Some(p);
    i.name_changed();
}

/// A web page: ask yt-dlp what video it has (after setting it up, if needed).
fn look_for_video(key: u32, seq: u64, why: &str) {
    let mgr = manager();
    if !mgr.media_tools_status().ready() {
        with(key, |i| {
            i.win.set_loading(false);
            i.win.set_show_setup(true);
            i.note(format!("{why} To save videos from pages like this:"), WARNING);
        });
        return;
    }
    let link = with(key, |i| i.win.get_url().trim().to_string()).unwrap_or_default();
    let why = why.to_string();
    super::run(async move { mgr.probe_media(&link).await.map_err(|e| e.to_string()) }, move |r| {
        with(key, |i| {
            if i.seq != seq {
                return;
            }
            i.win.set_loading(false);
            match r {
                Ok(m) => found_video(i, m),
                Err(e) => i.note(format!("{why} No video was found on it: {e}"), ERROR),
            }
        });
    });
}

const HEIGHTS: [(u32, MediaFormat, &str); 6] = [
    (2160, MediaFormat::P2160, "2160p (4K)"),
    (1440, MediaFormat::P1440, "1440p (2K)"),
    (1080, MediaFormat::P1080, "1080p (Full HD)"),
    (720, MediaFormat::P720, "720p (HD)"),
    (480, MediaFormat::P480, "480p"),
    (360, MediaFormat::P360, "360p"),
];

fn found_video(i: &mut Info, m: MediaInfo) {
    let max = m.heights.iter().copied().max().unwrap_or(0);
    let mut labels = vec![if max > 0 { format!("Best quality ({max}p)") } else { "Best quality".into() }];
    let mut choices = vec![Choice::Media(MediaFormat::Best)];
    for (h, f, label) in HEIGHTS {
        if max >= h {
            labels.push(label.into());
            choices.push(Choice::Media(f));
        }
    }
    if m.has_audio || max > 0 {
        labels.push("Audio only (M4A)".into());
        choices.push(Choice::Media(MediaFormat::Audio));
        labels.push("Audio only (MP3)".into());
        choices.push(Choice::Media(MediaFormat::Mp3));
    }
    i.choices = choices;
    i.win.set_qualities(strings(labels));
    i.win.set_quality(0);
    i.win.set_show_quality(true);
    i.win.set_show_setup(false);
    i.win.set_checked(true);
    i.win.set_resume(0);
    i.win.set_size_text(shared(match (max, m.duration) {
        (h, _) if h > 0 => format!("{h}p"),
        (_, Some(d)) => fmt::duration(d),
        _ => "video".into(),
    }));
    let meta: Vec<String> = [
        Some(m.site.clone()).filter(|s| !s.is_empty()),
        m.uploader.clone(),
        m.duration.map(fmt::duration),
        m.playlist.then(|| {
            format!(
                "playlist of {} videos: the first one is downloaded",
                m.playlist_count.map(|c| c.to_string()).unwrap_or_else(|| "several".into())
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    i.note(if meta.is_empty() { String::new() } else { format!("Video: {}", meta.join(", ")) }, NOTE);
    let title = abdm_core::filename::sanitize_file_name(&m.title);
    i.media = Some(m);
    i.set_name(&format!("{title}.mp4"));
    i.name_changed();
}

fn wire(win: &FileInfoWindow, key: u32) {
    win.window().on_close_requested(move || {
        close(key);
        CloseRequestResponse::HideWindow
    });
    win.on_cancel(move || close(key));
    win.on_url_edited(move |_| {
        with(key, |i| {
            i.timer.start(slint::TimerMode::SingleShot, Duration::from_millis(500), move || probe(key));
        });
    });
    win.on_name_edited(move |_| {
        with(key, |i| i.name_changed());
    });
    win.on_folder_edited(|_| {});
    win.on_folder_chosen(|_| {});
    win.on_paste(move || {
        let link = clipboard_link();
        let pasted = with(key, |i| match link {
            Some(l) => {
                i.win.set_url(shared(l.as_str()));
                true
            }
            None => {
                i.note("The clipboard has no http:// or https:// link.", WARNING);
                false
            }
        });
        if pasted == Some(true) {
            probe(key);
        }
    });
    win.on_refresh(move || probe(key));
    win.on_quality_chosen(move |q| {
        with(key, |i| {
            if let Some(Choice::Media(f)) = i.choices.get(q.max(0) as usize).cloned() {
                if let Some(m) = &i.media {
                    let name = format!("{}.{}", abdm_core::filename::sanitize_file_name(&m.title), f.likely_extension());
                    i.set_name(&name);
                }
            }
        });
    });
    win.on_browse(move || {
        let Some((window, current)) = with(key, |i| (i.win.as_weak(), i.win.get_folder().to_string())) else { return };
        let Some(w) = window.upgrade() else { return };
        super::pick_folder(w.window(), &current, move |folder| {
            with(key, |i| i.win.set_folder(shared(folder.to_string_lossy().as_ref())));
        });
    });
    win.on_setup(move || setup_tools(key));
    win.on_start(move || submit(key, true, None));
    // Add: into a queue (or none), without starting.
    win.on_later(move |q| {
        let (ids, _) = queue_list();
        let queue = usize::try_from(q).ok().and_then(|q| ids.get(q).copied());
        submit(key, false, queue);
    });
}

fn submit(key: u32, start: bool, queue: Option<QueueId>) {
    let Some(req) = with(key, |i| i.request(start, queue)) else { return };
    let req = match req {
        Ok(r) => r,
        Err(e) => {
            with(key, |i| i.note(e, ERROR));
            return;
        }
    };
    let mgr = manager();
    match mgr.add(req) {
        Ok(id) => {
            close(key);
            super::main_win::select(id);
            if start && mgr.settings().app.progress_window {
                super::progress::open(id);
            }
        }
        Err(e) => {
            with(key, |i| i.note(e.to_string(), ERROR));
        }
    }
}

/// Download and install yt-dlp and FFmpeg (verified), showing progress in the window.
fn setup_tools(key: u32) {
    with(key, |i| {
        i.win.set_show_setup(false);
        i.win.set_loading(true);
        i.note("Setting up video downloads…", NOTE);
    });
    let mgr = manager();
    let progress = move |what: &str, got: u64, total: Option<u64>| {
        let text = match total {
            Some(t) if t > 0 => format!("Downloading {what}… {}% of {}", got * 100 / t, fmt::size(t)),
            _ => format!("Downloading {what}… {}", fmt::size(got)),
        };
        super::post(move || {
            with(key, |i| i.note(text, NOTE));
        });
    };
    super::run(
        async move {
            let p = progress;
            mgr.install_media_tools(&p).await.map_err(|e| e.to_string())
        },
        move |r| match r {
            Ok(_) => probe(key),
            Err(e) => {
                with(key, |i| {
                    i.win.set_loading(false);
                    i.win.set_show_setup(true);
                    i.note(format!("Could not set up video downloads: {e}"), ERROR);
                });
            }
        },
    );
}

// ------------------------------------------------------------------ several links

struct Batch {
    win: BatchWindow,
    items: Vec<IncomingItem>,
    rows: Rc<VecModel<BatchRow>>,
}

fn with_batch<R>(f: impl FnOnce(&mut Batch) -> R) -> Option<R> {
    BATCH.with(|b| b.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

fn open_batch(items: Vec<IncomingItem>, on_top: bool) {
    // A second batch while one is open: add its links to the list.
    if with_batch(|b| {
        for it in items.iter().take(MAX_BATCH.saturating_sub(b.items.len())) {
            b.rows.push(batch_row(it));
            b.items.push(it.clone());
        }
        b.sync();
        super::show_front(b.win.window());
    })
    .is_some()
    {
        return;
    }
    let win = match BatchWindow::new() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open the link list: {e}");
            return;
        }
    };
    super::themed(&win);
    let items: Vec<IncomingItem> = items.into_iter().take(MAX_BATCH).collect();
    let rows = Rc::new(VecModel::from(items.iter().map(batch_row).collect::<Vec<_>>()));
    win.set_rows(ModelRc::from(rows.clone()));
    win.set_on_top(on_top);
    win.set_folder(shared(manager().settings().default_folder.to_string_lossy().as_ref()));
    let (_, names) = queue_list();
    win.set_queues(strings(names));
    win.set_queue(0);
    wire_batch(&win);
    super::place(win.window(), 640.0, 520.0);
    BATCH.with(|b| *b.borrow_mut() = Some(Batch { win: win.clone_strong(), items, rows }));
    with_batch(|b| b.sync());
    super::show_front(win.window());
}

fn batch_row(it: &IncomingItem) -> BatchRow {
    let name = it.suggested_name.clone().or_else(|| abdm_core::filename::from_url(&it.link)).unwrap_or_else(|| "download".into());
    // Links downloaded before start unticked.
    let before = manager().find_duplicates(&it.link);
    BatchRow {
        checked: before.is_empty(),
        name: shared(if before.is_empty() { name.clone() } else { format!("{name}  (downloaded before)") }),
        link: shared(it.link.as_str()),
        icon: icons::for_name(&name),
    }
}

impl Batch {
    fn sync(&self) {
        let n = self.rows.iter().filter(|r| r.checked).count();
        self.win.set_checked_count(n as i32);
        self.win.set_heading(shared(format!("{} links · {n} selected", self.rows.row_count())));
    }
}

fn close_batch() {
    let b = BATCH.with(|b| b.borrow_mut().take());
    if let Some(b) = b {
        let _ = b.win.hide();
        super::later(move || drop(b));
    }
}

fn wire_batch(win: &BatchWindow) {
    win.window().on_close_requested(|| {
        close_batch();
        CloseRequestResponse::HideWindow
    });
    win.on_cancel(close_batch);
    win.on_toggle(|i| {
        with_batch(|b| {
            if let Some(mut r) = b.rows.row_data(i.max(0) as usize) {
                r.checked = !r.checked;
                b.rows.set_row_data(i as usize, r);
            }
            b.sync();
        });
    });
    win.on_all(|on| {
        with_batch(|b| {
            for i in 0..b.rows.row_count() {
                if let Some(mut r) = b.rows.row_data(i) {
                    if r.checked != on {
                        r.checked = on;
                        b.rows.set_row_data(i, r);
                    }
                }
            }
            b.sync();
        });
    });
    win.on_browse(|| {
        let Some((w, current)) = with_batch(|b| (b.win.as_weak(), b.win.get_folder().to_string())) else { return };
        let Some(w) = w.upgrade() else { return };
        super::pick_folder(w.window(), &current, |folder| {
            with_batch(|b| b.win.set_folder(shared(folder.to_string_lossy().as_ref())));
        });
    });
    win.on_add(|start| {
        let Some(result) = with_batch(|b| {
            let folder = PathBuf::from(b.win.get_folder().trim());
            if !folder.is_absolute() {
                return Err("Choose a folder (a full path, like C:\\Downloads).".to_string());
            }
            let (ids, _) = queue_list();
            let queue = ids.get(b.win.get_queue().max(0) as usize).copied();
            let chosen: Vec<&IncomingItem> = b.rows.iter().zip(&b.items).filter(|(row, _)| row.checked).map(|(_, it)| it).collect();
            let requests = chosen
                .iter()
                .map(|it| NewDownload {
                    link: it.link.clone(),
                    headers: it.headers.clone(),
                    download_page: it.download_page.clone(),
                    name: it.suggested_name.clone(),
                    folder: Some(folder.clone()),
                    queue_id: queue,
                    start,
                    kind: crate::kind_of(&it.kind),
                    ..Default::default()
                })
                .collect();
            let mut errors = Vec::new();
            let mut first = None;
            for (r, it) in manager().add_all(requests).into_iter().zip(&chosen) {
                match r {
                    Ok(id) => {
                        first.get_or_insert(id);
                    }
                    Err(e) => errors.push(format!("{}: {e}", it.link)),
                }
            }
            if errors.is_empty() {
                Ok(first)
            } else {
                Err(errors.join("\n"))
            }
        }) else {
            return;
        };
        match result {
            Ok(first) => {
                close_batch();
                if let Some(id) = first {
                    super::main_win::select(id);
                }
            }
            Err(e) => {
                with_batch(|b| b.win.set_error(shared(e)));
            }
        }
    });
}
