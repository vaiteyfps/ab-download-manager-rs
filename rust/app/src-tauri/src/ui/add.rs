//! "Download File Info" (one link, IDM style) and the list of links to add (several).

use super::{fmt, icons, manager, shared, strings, BatchRow, BatchWindow, FileInfoWindow};
use crate::IncomingItem;
use abdm_core::media::{MediaFormat, MediaInfo};
use abdm_core::{DownloadKind, NewDownload, ProbeInfo, QueueId};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// At most this many "Download File Info" windows at once.
const MAX_OPEN: usize = 6;
/// Most links taken from one batch.
const MAX_BATCH: usize = 500;

/// What the Quality list offers.
#[derive(Clone)]
enum Choice {
    /// HLS: the best stream, or one variant (its address).
    Variant(Option<String>),
    Media(MediaFormat),
}

struct Info {
    win: FileInfoWindow,
    item: IncomingItem,
    probe: Option<ProbeInfo>,
    media: Option<MediaInfo>,
    choices: Vec<Choice>,
    /// The Save As text the window last filled in itself (anything else was typed).
    auto_path: String,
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
                super::title_bar(i.win.window());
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

/// Add URL: a link from the clipboard is filled in, like IDM.
pub fn open_new(link: Option<String>) {
    let link = link.or_else(|| {
        crate::clipboard::read_any().map(|t| t.trim().to_string()).filter(|t| crate::is_web_link(t) && !t.contains(char::is_whitespace))
    });
    open(IncomingItem { link: link.unwrap_or_default(), kind: "http".into(), ..Default::default() }, false);
}

/// Tasks → Add links from the clipboard: every web link in the copied text.
pub fn from_clipboard() {
    let text = crate::clipboard::read_any().unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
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

fn category_names() -> Vec<String> {
    std::iter::once("General".to_string()).chain(manager().settings().categories.into_iter().map(|c| c.name)).collect()
}

/// The folder a file goes to for a category (index into `category_names`).
fn folder_for(category: usize) -> PathBuf {
    let s = manager().settings();
    match s.categories.get(category.wrapping_sub(1)) {
        Some(c) if s.category_subfolders => s.default_folder.join(&c.name),
        _ => s.default_folder,
    }
}

fn category_index(name: &str) -> usize {
    let s = manager().settings();
    s.category_of(name).and_then(|c| s.categories.iter().position(|x| x.name == c.name)).map(|i| i + 1).unwrap_or(0)
}

/// Download File Info for one link.
pub fn open(item: IncomingItem, on_top: bool) {
    if INFOS.with(|m| m.borrow().len()) >= MAX_OPEN {
        return;
    }
    let win = match FileInfoWindow::new() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("cannot open Download File Info: {e}");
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
    win.set_categories(strings(category_names()));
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
        auto_path: String::new(),
        seq: 0,
        timer: slint::Timer::default(),
    };
    INFOS.with(|m| m.borrow_mut().insert(key, info));
    with(key, |i| {
        i.set_name(&name);
        i.check_duplicates();
    });
    super::place(win.window(), 620.0, win.get_content_height().max(300.0));
    super::show_front(win.window());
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
    /// Fill in the file name: the category follows it, and so does the folder unless the
    /// user typed a path.
    fn set_name(&mut self, name: &str) {
        let current = self.win.get_save_as().to_string();
        if !self.auto_path.is_empty() && current != self.auto_path {
            return;
        }
        let cat = if name.is_empty() { 0 } else { category_index(name) };
        self.win.set_category(cat as i32);
        let path = folder_for(cat).join(if name.is_empty() { "" } else { name }).to_string_lossy().into_owned();
        self.win.set_save_as(shared(path.as_str()));
        self.auto_path = path;
        self.win.set_file_icon(if name.is_empty() { icons::for_name("x.bin") } else { icons::for_name(name) });
        self.win.set_heading(shared(if name.is_empty() { "Download File Info".to_string() } else { name.to_string() }));
        self.sync_extract();
    }

    fn typed_path(&self) -> bool {
        self.win.get_save_as().as_str() != self.auto_path
    }

    fn sync_extract(&self) {
        let name = Path::new(self.win.get_save_as().as_str()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let show = self.media.is_none() && self.probe.as_ref().is_none_or(|p| p.hls.is_none()) && abdm_core::extract::is_archive(&name);
        if show && !self.win.get_show_extract() {
            self.win.set_extract(manager().settings().extract.enabled);
        }
        self.win.set_show_extract(show);
    }

    fn info(&self, text: impl Into<String>, kind: i32) {
        self.win.set_info(shared(text.into()));
        self.win.set_info_kind(kind);
    }

    fn check_duplicates(&self) {
        let link = self.win.get_url().trim().to_string();
        let dups = if crate::is_web_link(&link) { manager().find_duplicates(&link) } else { Vec::new() };
        let text = match dups.first() {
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
                format!("Already in your list: \"{}\", {when}{file}{more}", d.name)
            }
        };
        self.win.set_dup_text(shared(text));
    }

    fn clear_found(&mut self) {
        self.probe = None;
        self.media = None;
        self.choices.clear();
        self.win.set_show_quality(false);
        self.win.set_show_setup(false);
        self.win.set_subheading(shared(""));
    }

    fn request(&self, start: bool, queue: Option<QueueId>) -> Result<NewDownload, String> {
        let link = self.win.get_url().trim().to_string();
        if !crate::is_web_link(&link) {
            return Err("Enter an http:// or https:// link.".into());
        }
        let path = PathBuf::from(self.win.get_save_as().trim());
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.trim().is_empty());
        let folder = path
            .parent()
            .map(Path::to_path_buf)
            .filter(|f| f.is_absolute())
            .ok_or("Save As needs a full path, like C:\\Downloads\\file.zip")?;
        let choice = self.choices.get(self.win.get_quality().max(0) as usize).cloned();
        let same_link = link == self.item.link;
        let mut req = NewDownload {
            link,
            headers: if same_link { self.item.headers.clone() } else { Default::default() },
            download_page: if same_link { self.item.download_page.clone() } else { None },
            folder: Some(folder),
            queue_id: queue,
            start,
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
            req.name = if self.typed_path() { name } else { None };
            return Ok(req);
        }
        let hls = self.probe.as_ref().is_some_and(|p| p.hls.is_some()) || (same_link && self.item.kind == "hls");
        req.name = Some(name.ok_or("Enter a file name in Save As.")?);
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
            i.info(if link.is_empty() { "Paste a link to check it." } else { "Use an http:// or https:// link." }, 0);
            i.win.set_can_start(false);
        });
        return;
    }
    with(key, |i| {
        i.info("Checking link…", 1);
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
                    with(key, |i| i.info(format!("Could not check the link: {e}"), 4));
                }
            }
        }
    });
}

fn found_file(i: &mut Info, p: ProbeInfo) {
    i.set_name(&p.suggested_name);
    let size = p.content_length.map(fmt::bytes).unwrap_or_else(|| "unknown size".into());
    i.win.set_subheading(shared(fmt::host_of(&p.final_url)));
    if let Some(h) = &p.hls {
        let len = h.duration_secs.map(fmt::duration).unwrap_or_else(|| "unknown length".into());
        let enc = if h.encrypted { " · AES-128 encrypted" } else { "" };
        i.info(format!("Video stream (HLS) · {len} · {}{enc}", h.container.to_uppercase()), 2);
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
        let resume = if p.resume_support { "resumable, several connections" } else { "not resumable (one connection)" };
        let kind = p.content_type.as_deref().map(|t| format!(" · {t}")).unwrap_or_default();
        i.info(format!("{size} · {resume}{kind}"), 2);
    }
    i.probe = Some(p);
    i.sync_extract();
}

/// A web page: ask yt-dlp what video it has (after setting it up, if needed).
fn look_for_video(key: u32, seq: u64, why: &str) {
    let mgr = manager();
    if !mgr.media_tools_status().ready() {
        with(key, |i| {
            i.info(format!("{why} Set up video downloads to save videos from pages like this."), 3);
            i.win.set_show_setup(true);
        });
        return;
    }
    with(key, |i| i.info("Looking for a video on this page…", 1));
    let link = with(key, |i| i.win.get_url().trim().to_string()).unwrap_or_default();
    let why = why.to_string();
    super::run(async move { mgr.probe_media(&link).await.map_err(|e| e.to_string()) }, move |r| {
        with(key, |i| {
            if i.seq != seq {
                return;
            }
            match r {
                Ok(m) => found_video(i, m),
                Err(e) => i.info(format!("{why} No video was found on it: {e}"), 4),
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
    i.win.set_subheading(shared(meta.join(" · ")));
    i.info(
        if max > 0 {
            format!("Video found · up to {max}p{}", m.duration.map(|d| format!(" · {}", fmt::duration(d))).unwrap_or_default())
        } else {
            "Media found".into()
        },
        2,
    );
    let title = abdm_core::filename::sanitize_file_name(&m.title);
    i.media = Some(m);
    i.set_name(&format!("{title}.mp4"));
    i.win.set_file_icon(icons::video());
    i.sync_extract();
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
    win.on_category_chosen(move |c| {
        with(key, |i| {
            let path = PathBuf::from(i.win.get_save_as().as_str());
            let name = path.file_name().map(|n| n.to_owned()).unwrap_or_default();
            let new = folder_for(c.max(0) as usize).join(name).to_string_lossy().into_owned();
            i.win.set_save_as(shared(new.as_str()));
            i.auto_path = new;
        });
    });
    win.on_quality_chosen(move |q| {
        with(key, |i| {
            if let Some(Choice::Media(f)) = i.choices.get(q.max(0) as usize).cloned() {
                if !i.typed_path() {
                    if let Some(m) = &i.media {
                        let name = format!("{}.{}", abdm_core::filename::sanitize_file_name(&m.title), f.likely_extension());
                        i.set_name(&name);
                    }
                }
            }
        });
    });
    win.on_browse(move || {
        let Some((window, current)) = with(key, |i| (i.win.as_weak(), i.win.get_save_as().to_string())) else { return };
        let Some(w) = window.upgrade() else { return };
        super::pick_folder(w.window(), &current, move |folder| {
            with(key, |i| {
                let name = Path::new(i.win.get_save_as().as_str()).file_name().map(|n| n.to_owned()).unwrap_or_default();
                i.win.set_save_as(shared(folder.join(name).to_string_lossy().as_ref()));
            });
        });
    });
    win.on_setup(move || setup_tools(key));
    win.on_start(move || submit(key, true, None));
    win.on_later(move |q| {
        let (ids, _) = queue_list();
        submit(key, false, ids.get(q.max(0) as usize).copied());
    });
}

fn submit(key: u32, start: bool, queue: Option<QueueId>) {
    let Some(req) = with(key, |i| i.request(start, queue)) else { return };
    let req = match req {
        Ok(r) => r,
        Err(e) => {
            with(key, |i| i.info(e, 4));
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
            with(key, |i| i.info(e.to_string(), 4));
        }
    }
}

/// Download and install yt-dlp and FFmpeg (verified), showing progress in the window.
fn setup_tools(key: u32) {
    with(key, |i| {
        i.win.set_show_setup(false);
        i.info("Setting up video downloads…", 1);
    });
    let mgr = manager();
    let progress = move |what: &str, got: u64, total: Option<u64>| {
        let text = match total {
            Some(t) if t > 0 => format!("Downloading {what}… {}% of {}", got * 100 / t, fmt::bytes(t)),
            _ => format!("Downloading {what}… {}", fmt::bytes(got)),
        };
        super::post(move || {
            with(key, |i| i.info(text, 1));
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
                    i.info(format!("Could not set up video downloads: {e}"), 4);
                    i.win.set_show_setup(true);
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
            let mgr = manager();
            let mut errors = Vec::new();
            let mut first = None;
            for (row, it) in b.rows.iter().zip(&b.items) {
                if !row.checked {
                    continue;
                }
                let r = mgr.add(NewDownload {
                    link: it.link.clone(),
                    headers: it.headers.clone(),
                    download_page: it.download_page.clone(),
                    name: it.suggested_name.clone(),
                    folder: Some(folder.clone()),
                    queue_id: queue,
                    start,
                    kind: crate::kind_of(&it.kind),
                    ..Default::default()
                });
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
