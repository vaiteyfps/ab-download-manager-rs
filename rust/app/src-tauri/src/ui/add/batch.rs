//! "Add downloads": many links at once, for the user to pick from.

use super::{Layer, MAX_LINKS, calling, form, target};
use crate::app::app;
use crate::incoming::Incoming;
use crate::ui::generated::{BatchWindow, Destination, LinkRow};
use crate::ui::window::{self, Entrance, Place};
use crate::ui::{blocking, file_kind, spawn, text, texts};
use abdm_core::{NewDownload, QueueId, filename, http};
use abdm_integration::LeftOut;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// So many problems fit into the window.
const MAX_PROBLEMS: usize = 3;

thread_local! {
    static OPEN: RefCell<Option<Rc<Batch>>> = const { RefCell::new(None) };
}

struct Batch {
    window: BatchWindow,
    /// One for each row of the window.
    links: RefCell<Vec<Incoming>>,
    rows: Rc<VecModel<LinkRow>>,
    /// How many links have come and are not in the list.
    left_out: Cell<LeftOut>,
    /// The queues in the window's list.
    queues: Vec<QueueId>,
}

/// Show links to pick from, below those that are shown already.
/// `left_out` says how many are missing among them.
pub(super) fn open(links: Vec<Incoming>, left_out: LeftOut, layer: Layer) {
    spawn(async move {
        // For each link this goes through all downloads, and looks for the file on the disk.
        let find = move || Ok::<_, Infallible>(links.into_iter().map(with_past).collect::<Vec<_>>());
        let Ok(links) = blocking(find).await else { return };
        match OPEN.with_borrow(Clone::clone) {
            Some(batch) => {
                batch.take_in(links, left_out);
                if layer == Layer::OnTop {
                    batch.window.set_on_top(true);
                }
                window::bring_to_front(&batch.window);
            }
            None => create(links, left_out, layer),
        }
    });
}

/// Whether a link was downloaded before.
fn with_past(link: Incoming) -> (Incoming, bool) {
    let is_known = !app().manager.find_duplicates(&link.link).is_empty();
    (link, is_known)
}

fn create(links: Vec<(Incoming, bool)>, left_out: LeftOut, layer: Layer) {
    let Some(window) = window::create::<BatchWindow>(Entrance::InFront) else { return };
    let manager = &app().manager;
    let (settings, queues) = (manager.settings(), manager.queues());
    window.set_on_top(layer == Layer::OnTop);
    window.set_can_sort(settings.category_subfolders);
    window.set_folder(settings.default_folder.to_string_lossy().as_ref().into());
    window.set_queues(texts(queues.iter().map(|queue| queue.name.as_str())));
    let rows = Rc::new(VecModel::default());
    window.set_links(ModelRc::from(Rc::clone(&rows)));
    let queues = queues.into_iter().map(|queue| queue.id).collect();
    let batch = Rc::new(Batch { window, links: RefCell::default(), rows, left_out: Cell::default(), queues });
    batch.wire();
    batch.take_in(links, left_out);
    window::show(&batch.window, Place::Centre { after: 0 }, 640.0, 554.0);
    OPEN.set(Some(batch));
}

impl Batch {
    fn wire(self: &Rc<Self>) {
        let window = &self.window;
        let batch = Rc::downgrade(self);
        window.on_toggle(move |index| {
            if let (Some(batch), Ok(index)) = (batch.upgrade(), usize::try_from(index)) {
                change_row(&batch.rows, index, |row| row.chosen = !row.chosen);
                batch.count();
            }
        });
        let batch = Rc::downgrade(self);
        window.on_choose_all(move |chosen| {
            let Some(batch) = batch.upgrade() else { return };
            for index in 0..batch.rows.row_count() {
                change_row(&batch.rows, index, |row| row.chosen = chosen);
            }
            batch.count();
        });
        window.on_browse(calling(self, |batch| spawn(Rc::clone(batch).browse())));
        window.on_add(calling(self, |batch| batch.add(|request| request)));
        window.on_download(calling(self, |batch| batch.add(|request| NewDownload { start: true, ..request })));
        window.on_cancel(calling(self, |batch| batch.close()));
        let close = calling(self, |batch| batch.close());
        window.window().on_close_requested(move || {
            close();
            CloseRequestResponse::KeepWindowShown
        });
    }

    fn close(&self) {
        OPEN.take();
        window::close(self.window.clone_strong());
    }

    /// Add links to the list, as far as there is room. One that is there already does not come a
    /// second time. `left_out` says how many did not even get here.
    fn take_in(&self, links: Vec<(Incoming, bool)>, left_out: LeftOut) {
        let LeftOut { mut unusable, mut too_many } = self.left_out.get();
        (unusable, too_many) = (unusable + left_out.unusable, too_many + left_out.too_many);
        let mut all = self.links.borrow_mut();
        for (link, is_known) in links {
            if all.iter().any(|other| other.link == link.link) {
                unusable += 1;
            } else if all.len() >= MAX_LINKS {
                too_many += 1;
            } else {
                self.rows.push(row(&link, is_known));
                all.push(link);
            }
        }
        let left_out = LeftOut { unusable, too_many };
        self.left_out.set(left_out);
        self.window.set_left_out(in_words(left_out).into());
        self.count();
    }

    fn count(&self) {
        let count = self.rows.iter().filter(|row| row.chosen).count();
        self.window.set_chosen_count(i32::try_from(count).unwrap_or(i32::MAX));
    }

    async fn browse(self: Rc<Self>) {
        let start = PathBuf::from(self.window.get_folder().trim());
        if let Some(folder) = window::choose_folder(self.window.window(), &start).await {
            self.window.set_folder(folder.to_string_lossy().as_ref().into());
        }
    }

    /// Put the chosen links on the list. `finish` says what becomes of them there.
    fn add(self: &Rc<Self>, finish: fn(NewDownload) -> NewDownload) {
        let (indexes, requests): (Vec<usize>, Vec<NewDownload>) = match self.requests() {
            Ok(requests) => requests.into_iter().map(|(index, request)| (index, finish(request))).unzip(),
            Err(problem) => return self.window.set_problem(problem.into()),
        };
        self.window.set_can_add(false);
        self.window.set_problem(SharedString::new());
        let shown = self.rows.row_count();
        let batch = Rc::downgrade(self);
        spawn(async move {
            let added = blocking(move || add_to_list(requests)).await;
            let Some(batch) = batch.upgrade() else { return };
            match added {
                Ok(added) => batch.added(shown, indexes.into_iter().zip(added)),
                Err(problem) => batch.go_on(&problem),
            }
        });
    }

    /// A request for each chosen link, with the number of its row.
    fn requests(&self) -> Result<Vec<(usize, NewDownload)>, String> {
        let window = &self.window;
        let is_sorted = window.get_can_sort() && window.get_destination() == Destination::ByType;
        let folder = if is_sorted { None } else { Some(target::checked(Path::new(window.get_folder().trim()))?) };
        let queue_id = usize::try_from(window.get_queue()).ok().and_then(|index| self.queues.get(index)).copied();
        let can_read_videos = app().manager.media_tools_status().ready();
        let request = |link: &Incoming| {
            let download = form::video_if_known(link.clone().into_download(), can_read_videos);
            NewDownload { folder: folder.clone(), queue_id, ..download }
        };
        let links = self.links.borrow();
        let chosen = self.rows.iter().zip(&*links).enumerate().filter(|(_, (row, _))| row.chosen);
        Ok(chosen.map(|(index, (_, link))| (index, request(link))).collect())
    }

    /// Close the window, unless something could not be added, or more links have come since there
    /// were `shown` of them.
    fn added<T>(&self, shown: usize, results: impl Iterator<Item = (usize, abdm_core::Result<T>)>) {
        let mut problems = Vec::new();
        for (index, result) in results {
            match result {
                Ok(_) => change_row(&self.rows, index, |row| (row.chosen, row.known) = (false, true)),
                Err(e) => problems.push(format!("{}: {e}", self.rows.row_data(index).unwrap_or_default().link)),
            }
        }
        if problems.is_empty() && self.rows.row_count() == shown {
            return self.close();
        }
        self.count();
        self.go_on(&in_short(&problems));
    }

    /// The user can choose again. `problem` says what went wrong, if something did.
    fn go_on(&self, problem: &str) {
        self.window.set_can_add(true);
        self.window.set_problem(problem.into());
    }
}

/// Add downloads, if the folder that was chosen for all of them can be used.
fn add_to_list(requests: Vec<NewDownload>) -> Result<Vec<abdm_core::Result<abdm_core::DownloadId>>, String> {
    if let Some(folder) = requests.first().and_then(|request| request.folder.as_deref()) {
        target::make_ready(folder)?;
    }
    Ok(app().manager.add_all(requests))
}

/// Links that were downloaded before are not chosen at first. The name is the one that the file
/// would get: others can make a program look like a document.
fn row(link: &Incoming, is_known: bool) -> LinkRow {
    let name = link.suggested_name.clone().or_else(|| filename::from_url(&link.link)).unwrap_or_default();
    let name = filename::sanitize_file_name(&name);
    let address = http::without_sign_in(&link.link);
    LinkRow { chosen: !is_known, kind: file_kind::of_name(&name), name: name.into(), link: address.into(), known: is_known }
}

fn change_row(rows: &VecModel<LinkRow>, index: usize, change: impl FnOnce(&mut LinkRow)) {
    if let Some(before) = rows.row_data(index) {
        let mut row = before.clone();
        change(&mut row);
        if row != before {
            rows.set_row_data(index, row);
        }
    }
}

/// What is not in the list, and why.
fn in_words(LeftOut { unusable, too_many }: LeftOut) -> String {
    let count = unusable + too_many;
    let links = format!("{} {} left out", text::count(count, "link"), if count == 1 { "was" } else { "were" });
    match (unusable, too_many) {
        (0, 0) => String::new(),
        (1, 0) => format!("{links}: it cannot be used or was there twice."),
        (_, 0) => format!("{links}: they cannot be used or were there twice."),
        (0, _) => format!("{links}: the list has room for {MAX_LINKS}."),
        _ => format!("{links}: some cannot be used or were there twice, and the list has room for {MAX_LINKS}."),
    }
}

/// The first few problems, and how many more there are.
fn in_short(problems: &[String]) -> String {
    let mut lines: Vec<String> = problems.iter().take(MAX_PROBLEMS).cloned().collect();
    if problems.len() > MAX_PROBLEMS {
        lines.push(format!("… and {} more", problems.len() - MAX_PROBLEMS));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::generated::FileKind;

    #[test]
    fn the_list_says_what_is_not_in_it() {
        let words = |unusable, too_many| in_words(LeftOut { unusable, too_many });
        assert_eq!(words(0, 0), "");
        assert_eq!(words(1, 0), "1 link was left out: it cannot be used or was there twice.");
        assert_eq!(words(3, 0), "3 links were left out: they cannot be used or were there twice.");
        assert_eq!(words(0, 1), "1 link was left out: the list has room for 500.");
        assert_eq!(words(2, 300), "302 links were left out: some cannot be used or were there twice, and the list has room for 500.");
    }

    #[test]
    fn known_links_are_not_chosen() {
        let link = Incoming::link("https://example.com/files/movie.mkv?x=1");
        let new = row(&link, false);
        assert_eq!((new.name.as_str(), new.kind, new.chosen, new.known), ("movie.mkv", FileKind::Video, true, false));
        let old = row(&link, true);
        assert_eq!((old.chosen, old.known), (false, true));
        let named = Incoming { suggested_name: Some("My film.mp3".into()), ..link };
        assert_eq!((row(&named, false).name.as_str(), row(&named, false).kind), ("My film.mp3", FileKind::Music));
        assert_eq!(row(&Incoming::link("https://example.com"), false).name, "download");
    }

    #[test]
    fn links_show_what_they_are() {
        let link = Incoming::link("https://me:secret@example.com/get?id=1");
        let disguised = row(&Incoming { suggested_name: Some("Invoice \u{202E}fdp.exe".into()), ..link }, false);
        assert_eq!((disguised.name.as_str(), disguised.kind), ("Invoice _fdp.exe", FileKind::Program));
        assert_eq!(disguised.link, "https://example.com/get?id=1");
    }

    #[test]
    fn rows_are_changed_one_by_one() {
        let rows = VecModel::from(vec![
            row(&Incoming::link("https://example.com/a"), false),
            row(&Incoming::link("https://example.com/b"), false),
        ]);
        change_row(&rows, 1, |row| row.chosen = false);
        change_row(&rows, 7, |row| row.chosen = false);
        assert_eq!(rows.iter().map(|row| row.chosen).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn many_problems_are_told_in_short() {
        let problems: Vec<String> = (1..=5).map(|number| number.to_string()).collect();
        assert_eq!(in_short(&problems[..2]), "1\n2");
        assert_eq!(in_short(&problems), "1\n2\n3\n… and 2 more");
    }
}
