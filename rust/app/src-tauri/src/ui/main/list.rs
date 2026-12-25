//! The list of downloads: which ones it shows, in which order, and which of them are selected.

use super::super::generated::{Chip, DownloadRow, DownloadState, Glyph, Shelf};
use super::super::{failures, file_kind, status, text};
use crate::ui::generated::FileKind;
use abdm_core::scan::ScanResult;
use abdm_core::sys;
use abdm_core::{Category, DownloadId, DownloadSnapshot, DownloadStatus, Queue, QueueId, Settings};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// What the downloads are sorted by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SortBy {
    #[default]
    LastTry,
    Name,
    Size,
    Progress,
    TimeLeft,
    Speed,
    Site,
}

impl SortBy {
    pub(super) const ALL: [Self; 7] = [Self::LastTry, Self::Name, Self::Size, Self::Progress, Self::TimeLeft, Self::Speed, Self::Site];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::LastTry => "Last try",
            Self::Name => "Name",
            Self::Size => "Size",
            Self::Progress => "Progress",
            Self::TimeLeft => "Time left",
            Self::Speed => "Speed",
            Self::Site => "Site",
        }
    }

    /// Names go from A to Z at first. Of everything else, the most interesting is the most.
    fn starts_ascending(self) -> bool {
        matches!(self, Self::Name | Self::Site | Self::TimeLeft)
    }

    fn compare(self, one: &Entry, other: &Entry) -> Ordering {
        let (a, b) = (&one.download, &other.download);
        let size = |download: &DownloadSnapshot| download.content_length.unwrap_or(download.downloaded);
        let progress = |download: &DownloadSnapshot| status::progress(download).unwrap_or(-1.0);
        let left = |download: &DownloadSnapshot| download.eta_seconds.unwrap_or(u64::MAX);
        match self {
            Self::LastTry => a.last_try.cmp(&b.last_try),
            Self::Name => one.name.cmp(&other.name),
            Self::Size => size(a).cmp(&size(b)),
            Self::Progress => progress(a).total_cmp(&progress(b)),
            Self::TimeLeft => left(a).cmp(&left(b)),
            Self::Speed => a.speed.cmp(&b.speed),
            Self::Site => one.site.cmp(&other.site),
        }
    }
}

/// What the chips above the list choose from the shelf.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
enum Filter {
    #[default]
    None,
    /// The category with this name.
    Category(String),
    Queue(QueueId),
}

/// Which downloads the list shows, and how. It stays the same when the window is closed and
/// opened again.
#[derive(Debug, Clone, Default)]
pub(super) struct View {
    pub(super) shelf: Shelf,
    filter: Filter,
    pub(super) sort: SortBy,
    pub(super) ascending: bool,
}

/// Where the selection goes when a row is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Keys {
    pub(super) control: bool,
    pub(super) shift: bool,
}

/// A download, with what is asked about it all the time. Working that out for every download each time
/// one of them reports would stop the window for a moment, if there are thousands.
struct Entry {
    download: DownloadSnapshot,
    /// Its name in lower case, to sort and to search by.
    name: String,
    /// The site it comes from.
    site: String,
    /// How it looks while it is not selected.
    row: DownloadRow,
}

impl Entry {
    fn new(download: DownloadSnapshot) -> Self {
        Self { name: download.name.to_lowercase(), site: text::host(&download.link), row: row(&download, false), download }
    }
}

pub(super) struct List {
    pub(super) view: View,
    search: String,
    downloads: HashMap<DownloadId, Entry>,
    /// The day the rows were made on. They say "Today" and "Yesterday".
    day: Day,
    queues: Vec<Queue>,
    categories: Vec<Category>,
    /// What is shown, from the top.
    order: Vec<DownloadId>,
    selected: HashSet<DownloadId>,
    /// Where a selection with the shift key begins, and where the arrow keys are.
    anchor: Option<DownloadId>,
}

impl List {
    pub(super) fn new(view: View, downloads: Vec<DownloadSnapshot>, queues: Vec<Queue>, settings: &Settings) -> Self {
        let mut list = Self {
            view,
            search: String::new(),
            downloads: downloads.into_iter().map(|download| (download.id, Entry::new(download))).collect(),
            day: today(),
            queues,
            categories: settings.categories.clone(),
            order: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
        };
        list.arrange();
        list
    }

    // ---------------------------------------------------------------- what there is

    pub(super) fn all(&self) -> impl Iterator<Item = &DownloadSnapshot> {
        self.downloads.values().map(|entry| &entry.download)
    }

    pub(super) fn get(&self, id: DownloadId) -> Option<&DownloadSnapshot> {
        self.downloads.get(&id).map(|entry| &entry.download)
    }

    /// The download that is shown in a row.
    pub(super) fn at(&self, row: usize) -> Option<DownloadId> {
        self.order.get(row).copied()
    }

    pub(super) fn queues(&self) -> &[Queue] {
        &self.queues
    }

    pub(super) fn downloads_changed(&mut self, changed: Vec<DownloadSnapshot>, removed: &[DownloadId]) {
        self.downloads.extend(changed.into_iter().map(|download| (download.id, Entry::new(download))));
        for id in removed {
            self.downloads.remove(id);
            self.selected.remove(id);
        }
        self.arrange();
    }

    pub(super) fn queues_changed(&mut self, queues: Vec<Queue>) {
        self.queues = queues;
        if let Filter::Queue(id) = self.view.filter
            && !self.queues.iter().any(|queue| queue.id == id)
        {
            self.view.filter = Filter::None;
        }
        self.arrange();
    }

    pub(super) fn settings_changed(&mut self, settings: &Settings) {
        self.categories.clone_from(&settings.categories);
        if let Filter::Category(name) = &self.view.filter
            && !self.categories.iter().any(|category| category.name == *name)
        {
            self.view.filter = Filter::None;
        }
        self.arrange();
    }

    // ---------------------------------------------------------------- what is shown

    pub(super) fn show_shelf(&mut self, chosen: Shelf) {
        self.view.shelf = chosen;
        self.view.filter = Filter::None;
        self.selected.clear();
        self.arrange();
    }

    /// Show what the chip at `index` stands for.
    pub(super) fn show_chip(&mut self, index: usize) {
        if let Some((filter, _)) = self.filters().into_iter().nth(index) {
            self.view.filter = filter;
            self.selected.clear();
            self.arrange();
        }
    }

    pub(super) fn search(&mut self, text: &str) {
        self.search = text.trim().to_lowercase();
        self.arrange();
    }

    pub(super) fn is_searching(&self) -> bool {
        !self.search.is_empty()
    }

    /// Sort by something else, or turn the order around.
    pub(super) fn sort_by(&mut self, sort: SortBy) {
        self.view.ascending = if self.view.sort == sort { !self.view.ascending } else { sort.starts_ascending() };
        self.view.sort = sort;
        self.arrange();
    }

    pub(super) fn title(&self) -> String {
        let place = match self.view.shelf {
            Shelf::All => "All downloads",
            Shelf::Active => "Active",
            Shelf::Done => "Done",
            Shelf::Queues => "Queues",
        };
        match &self.view.filter {
            Filter::None => place.to_owned(),
            Filter::Category(name) if self.view.shelf == Shelf::All => name.clone(),
            Filter::Category(name) => format!("{place}: {name}"),
            Filter::Queue(id) => self.queues.iter().find(|queue| queue.id == *id).map_or_default(|queue| queue.name.clone()),
        }
    }

    /// The queue that "Start queue" is about: the one that is shown, or else the first one.
    pub(super) fn current_queue(&self) -> Option<&Queue> {
        let shown = match self.view.filter {
            Filter::Queue(id) => self.queues.iter().find(|queue| queue.id == id),
            _ => None,
        };
        shown.or_else(|| self.queues.first())
    }

    fn is_on_shelf(&self, download: &DownloadSnapshot) -> bool {
        let is_done = download.status == DownloadStatus::Completed;
        match self.view.shelf {
            Shelf::All => true,
            Shelf::Done => is_done,
            Shelf::Active | Shelf::Queues => !is_done,
        }
    }

    fn passes(&self, download: &DownloadSnapshot, filter: &Filter) -> bool {
        self.is_on_shelf(download)
            && match filter {
                Filter::None => true,
                Filter::Category(name) => self.category_of(download).is_some_and(|category| category.name == *name),
                Filter::Queue(id) => download.queue_id == *id,
            }
    }

    fn category_of(&self, download: &DownloadSnapshot) -> Option<&Category> {
        let (_, extension) = download.name.rsplit_once('.')?;
        self.categories.iter().find(|category| category.extensions.iter().any(|known| known.eq_ignore_ascii_case(extension)))
    }

    fn is_found(&self, entry: &Entry) -> bool {
        let contains = |text: &str| text.to_lowercase().contains(&self.search);
        self.search.is_empty()
            || entry.name.contains(&self.search)
            || contains(&entry.download.link)
            || contains(&entry.download.folder.to_string_lossy())
    }

    fn arrange(&mut self) {
        self.renew_dates();
        let View { filter, sort, ascending, .. } = &self.view;
        let mut shown: Vec<&Entry> =
            self.downloads.values().filter(|entry| self.passes(&entry.download, filter) && self.is_found(entry)).collect();
        shown.sort_by(|a, b| {
            let order = sort.compare(a, b).then(a.download.id.cmp(&b.download.id));
            if *ascending { order } else { order.reverse() }
        });
        self.order = shown.into_iter().map(|entry| entry.download.id).collect();
    }

    /// What was "Today" is "Yesterday" after midnight.
    fn renew_dates(&mut self) {
        let today = today();
        if std::mem::replace(&mut self.day, today) != today {
            for entry in self.downloads.values_mut() {
                entry.row = row(&entry.download, false);
            }
        }
    }

    /// How many downloads there are behind each chip. Every download is looked at once, and not once for
    /// each chip.
    fn counts(&self) -> HashMap<Filter, usize> {
        let mut counts = HashMap::new();
        for download in self.all().filter(|download| self.is_on_shelf(download)) {
            let own = match self.view.shelf {
                Shelf::Queues => Some(Filter::Queue(download.queue_id)),
                _ => self.category_of(download).map(|category| Filter::Category(category.name.clone())),
            };
            for filter in own.into_iter().chain([Filter::None]) {
                *counts.entry(filter).or_default() += 1;
            }
        }
        counts
    }

    /// The filters that the chips offer, and how each of them looks.
    fn filters(&self) -> Vec<(Filter, Chip)> {
        let counts = self.counts();
        let chip = |filter: Filter, title: &str, glyph, running| {
            let chip = Chip {
                title: title.into(),
                glyph,
                count: i32::try_from(counts.get(&filter).copied().unwrap_or(0)).unwrap_or(i32::MAX),
                selected: self.view.filter == filter,
                running,
            };
            (filter, chip)
        };
        if self.view.shelf == Shelf::Queues {
            let queues = self.queues.iter().map(|queue| {
                let glyph = if queue.active { Glyph::ListPlay } else { Glyph::Layers };
                chip(Filter::Queue(queue.id), &queue.name, glyph, queue.active)
            });
            return [chip(Filter::None, "All queues", Glyph::None, false)].into_iter().chain(queues).collect();
        }
        let categories = self
            .categories
            .iter()
            .map(|category| {
                chip(Filter::Category(category.name.clone()), &category.name, kind_glyph(file_kind::of_category(category)), false)
            })
            // A category with nothing in it is only in the way.
            .filter(|(_, chip)| chip.count > 0 || chip.selected);
        [chip(Filter::None, "All types", Glyph::None, false)].into_iter().chain(categories).collect()
    }

    pub(super) fn chips(&self) -> Vec<Chip> {
        self.filters().into_iter().map(|(_, chip)| chip).collect()
    }

    /// The downloads that are shown, with their rows.
    pub(super) fn rows(&self) -> Vec<(DownloadId, DownloadRow)> {
        let row = |id: &DownloadId| {
            let row = self.downloads.get(id)?.row.clone();
            Some((*id, DownloadRow { selected: self.selected.contains(id), ..row }))
        };
        self.order.iter().filter_map(row).collect()
    }

    // ---------------------------------------------------------------- the selection

    /// The selected downloads, from the top.
    pub(super) fn selected(&self) -> Vec<DownloadId> {
        self.order.iter().copied().filter(|id| self.selected.contains(id)).collect()
    }

    pub(super) fn select_only(&mut self, id: DownloadId) {
        self.selected = HashSet::from([id]);
        self.anchor = Some(id);
    }

    pub(super) fn select_all(&mut self) {
        self.selected = self.order.iter().copied().collect();
    }

    pub(super) fn select_none(&mut self) {
        self.selected.clear();
    }

    /// The row where a download is shown.
    pub(super) fn row_of(&self, id: DownloadId) -> Option<usize> {
        self.order.iter().position(|shown| *shown == id)
    }

    pub(super) fn press(&mut self, row: usize, keys: Keys) {
        let Some(&id) = self.order.get(row) else { return };
        match keys {
            Keys { shift: true, control } => {
                let range = self.range_to(row);
                if !control {
                    self.selected.clear();
                }
                self.selected.extend(range);
            }
            Keys { control: true, .. } => {
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
                self.anchor = Some(id);
            }
            Keys { .. } => self.select_only(id),
        }
    }

    /// The menu of a row is about it alone, unless it belongs to the selection.
    pub(super) fn press_right(&mut self, row: usize) {
        if let Some(&id) = self.order.get(row)
            && !self.selected.contains(&id)
        {
            self.select_only(id);
        }
    }

    /// Move `by` rows up or down from where the selection is. With `extend` it grows. Returns the
    /// row it gets to.
    pub(super) fn move_by(&mut self, by: isize, extend: bool) -> Option<usize> {
        let last = self.order.len().checked_sub(1)?;
        let row = match self.anchor.and_then(|anchor| self.row_of(anchor)) {
            Some(row) => row.saturating_add_signed(by).min(last),
            None if by < 0 => last,
            None => 0,
        };
        let &id = self.order.get(row)?;
        if extend {
            // It grows from its other end, whichever that is.
            let ends = self.selected().into_iter().filter_map(|id| self.row_of(id)).collect::<Vec<_>>();
            let from = match (ends.first(), ends.last(), self.anchor.and_then(|anchor| self.row_of(anchor))) {
                (Some(first), Some(last), Some(anchor)) if *last == anchor => *first,
                (Some(_), Some(last), _) => *last,
                _ => row,
            };
            self.selected = self.order.get(from.min(row)..=from.max(row)).unwrap_or_default().iter().copied().collect();
            self.anchor = Some(id);
        } else {
            self.select_only(id);
        }
        Some(row)
    }

    fn range_to(&self, row: usize) -> Vec<DownloadId> {
        let from = self.anchor.and_then(|anchor| self.row_of(anchor)).unwrap_or(row);
        self.order.get(from.min(row)..=from.max(row)).unwrap_or_default().to_vec()
    }
}

/// Year, month and day.
type Day = (i64, u32, u32);

fn today() -> Day {
    let now = sys::local_date_time(sys::now_millis());
    (now.year, now.month, now.day)
}

/// By how many rows the downloads in view have moved when the list changed. `before` says in which row each
/// of them was, `now` where it is. What most of them say counts, because some may have moved themselves.
pub(super) fn shift(before: &[(DownloadId, usize)], now: impl Fn(DownloadId) -> Option<usize>) -> isize {
    let moves: Vec<isize> = before.iter().filter_map(|(id, row)| now(*id)?.checked_signed_diff(*row)).collect();
    let votes = |by: &isize| moves.iter().filter(|other| *other == by).count();
    // Among equals it is the last one, which is the first one in view.
    moves.iter().rev().copied().max_by_key(votes).unwrap_or(0)
}

pub(super) fn kind_glyph(kind: FileKind) -> Glyph {
    match kind {
        FileKind::Archive => Glyph::Archive,
        FileKind::Program => Glyph::Program,
        FileKind::Video => Glyph::Film,
        FileKind::Music => Glyph::Music,
        FileKind::Picture => Glyph::Picture,
        FileKind::Document => Glyph::Document,
        FileKind::Other => Glyph::Tag,
    }
}

/// How a download looks in the list.
pub(super) fn row(download: &DownloadSnapshot, selected: bool) -> DownloadRow {
    let state = status::state(download);
    let mut details = Vec::new();
    match state {
        DownloadState::Failed => details.push(match &download.scan {
            Some(ScanResult::Threat(threat)) => threat.clone(),
            _ => failures::explain(download).title.to_owned(),
        }),
        DownloadState::Done => {
            details.push(status::amount(download));
            details.push(status::origin(download));
            if status::is_extracted(download) {
                details.push("Extracted".into());
            }
        }
        _ => {
            details.push(status::amount(download));
            if state == DownloadState::Running {
                details.extend(download.eta_seconds.map(text::left));
            }
        }
    }
    details.retain(|detail| !detail.is_empty());
    let date = download.complete_time.filter(|_| state == DownloadState::Done).unwrap_or(download.last_try);
    DownloadRow {
        name: download.name.as_str().into(),
        kind: file_kind::of_download(download),
        state,
        progress: status::progress(download).unwrap_or(-1.0),
        percent: status::percent(download).unwrap_or_default().into(),
        status: status::words(download).into(),
        detail: details.join("  ·  ").into(),
        rate: if state == DownloadState::Running { text::rate(download.speed).into() } else { slint::SharedString::default() },
        date: text::date(date).into(),
        selected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    fn files(names: &[&str]) -> Vec<DownloadSnapshot> {
        let ids = 1..;
        ids.zip(names).map(|(id, name)| DownloadSnapshot { id, name: (*name).into(), last_try: id as i64, ..download() }).collect()
    }

    fn list(names: &[&str]) -> List {
        List::new(View::default(), files(names), vec![Queue::new(0, "Main", 1), Queue::new(5, "Night", 1)], &Settings::default())
    }

    fn names(list: &List) -> Vec<String> {
        list.rows().into_iter().map(|(_, row)| row.name.into()).collect()
    }

    #[test]
    fn the_newest_is_on_top_and_the_order_can_be_changed() {
        let mut list = list(&["b.zip", "A.mp4", "c.pdf"]);
        assert_eq!(names(&list), ["c.pdf", "A.mp4", "b.zip"]);
        list.sort_by(SortBy::Name);
        assert_eq!(names(&list), ["A.mp4", "b.zip", "c.pdf"]);
        list.sort_by(SortBy::Name);
        assert_eq!(names(&list), ["c.pdf", "b.zip", "A.mp4"]);
    }

    #[test]
    fn chips_choose_a_category_or_a_queue() {
        let mut list = list(&["b.zip", "a.mp4", "c.zip", "unknown"]);
        let titles = |list: &List| list.chips().into_iter().map(|chip| (chip.title.to_string(), chip.count)).collect::<Vec<_>>();
        assert_eq!(titles(&list), [("All types".into(), 4), ("Compressed".into(), 2), ("Video".into(), 1)]);
        list.show_chip(1);
        assert_eq!((names(&list), list.title()), (vec!["c.zip".into(), "b.zip".into()], "Compressed".into()));
        list.show_shelf(Shelf::Queues);
        assert_eq!(titles(&list), [("All queues".into(), 4), ("Main".into(), 4), ("Night".into(), 0)]);
        list.show_chip(2);
        assert_eq!((list.rows().len(), list.current_queue().map(|queue| queue.id)), (0, Some(5)));
        // The queue is deleted while it is shown.
        list.queues_changed(vec![Queue::new(0, "Main", 1)]);
        assert_eq!((list.rows().len(), list.current_queue().map(|queue| queue.id)), (4, Some(0)));
    }

    #[test]
    fn a_row_changes_with_its_download_and_with_the_day() {
        let mut list = list(&["a.zip", "b.zip"]);
        let shown =
            |list: &List| list.rows().into_iter().map(|(_, row)| (row.name.to_string(), row.status.to_string())).collect::<Vec<_>>();
        list.downloads_changed(vec![DownloadSnapshot { status: DownloadStatus::Paused, ..files(&["c.zip"]).remove(0) }], &[]);
        assert_eq!(shown(&list), [("b.zip".into(), "Not started".into()), ("c.zip".into(), "Paused".into())]);
        list.search("C.Z");
        assert_eq!(names(&list), ["c.zip"], "it is found by its new name");
        // At midnight the rows are made anew.
        list.downloads.get_mut(&1).unwrap().row.date = "Today".into();
        list.arrange();
        assert_eq!(list.rows()[0].1.date, "Today");
        list.day = (1999, 12, 31);
        list.arrange();
        assert_ne!(list.rows()[0].1.date, "Today");
    }

    #[test]
    fn the_downloads_in_view_say_how_far_the_list_has_moved() {
        let now = |order: &[DownloadId]| {
            let order = order.to_vec();
            move |id| order.iter().position(|other| *other == id)
        };
        let before = [(7, 3), (6, 4), (5, 5), (4, 6), (3, 7)];
        assert_eq!(shift(&before, now(&[9, 8, 1, 7, 6, 5, 4, 3])), 0);
        assert_eq!(shift(&before, now(&[10, 9, 8, 1, 7, 6, 5, 4, 3])), 1, "one came in above");
        assert_eq!(shift(&before, now(&[6, 9, 8, 1, 7, 5, 4, 3])), 0, "one went to the top, and most of the others stay");
        assert_eq!(shift(&before, now(&[1, 7, 6, 5, 4, 3])), -2, "two above are gone");
        assert_eq!(shift(&before[..2], now(&[6, 9, 8, 1, 7])), 1, "the first one in view decides");
        assert_eq!(shift(&before, now(&[1])), 0);
    }

    #[test]
    fn shelves_and_search() {
        let mut downloads = files(&["one.zip", "two.zip"]);
        downloads[0].status = DownloadStatus::Completed;
        downloads[1].link = "https://mirror.example.org/x".into();
        let mut list = List::new(View::default(), downloads, Vec::new(), &Settings::default());
        list.show_shelf(Shelf::Done);
        assert_eq!(names(&list), ["one.zip"]);
        list.show_shelf(Shelf::Active);
        assert_eq!(names(&list), ["two.zip"]);
        list.show_shelf(Shelf::All);
        for (search, found) in
            [("ONE", vec!["one.zip"]), ("mirror", vec!["two.zip"]), ("nothing", vec![]), ("", vec!["two.zip", "one.zip"])]
        {
            list.search(search);
            assert_eq!(names(&list), found, "{search}");
        }
    }

    #[test]
    fn a_failed_download_says_why() {
        let failed = DownloadSnapshot { status: DownloadStatus::Error, ..download() };
        let shown = |download: &DownloadSnapshot| (row(download, false).status, row(download, false).detail);
        assert_eq!(shown(&failed), ("Failed".into(), "Something Went Wrong".into()));
        let threat = DownloadSnapshot { scan: Some(ScanResult::Threat("EICAR".into())), ..failed };
        assert_eq!(shown(&threat), ("Threat found".into(), "EICAR".into()));
    }

    #[test]
    fn selecting_with_the_mouse() {
        let mut list = list(&["a", "b", "c", "d"]);
        let rows = |list: &List| list.selected().into_iter().filter_map(|id| list.row_of(id)).collect::<Vec<_>>();
        let (plain, control, shift) = (Keys::default(), Keys { control: true, shift: false }, Keys { control: false, shift: true });
        list.press(1, plain);
        assert_eq!(rows(&list), [1]);
        list.press(3, shift);
        assert_eq!(rows(&list), [1, 2, 3]);
        list.press(0, shift);
        assert_eq!(rows(&list), [0, 1], "a range always begins where the last plain press was");
        list.press(3, control);
        list.press(0, control);
        assert_eq!(rows(&list), [1, 3]);
        list.press_right(3);
        assert_eq!(rows(&list), [1, 3], "it belongs to the selection");
        list.press_right(2);
        assert_eq!(rows(&list), [2]);
        list.press(9, plain);
        assert_eq!(rows(&list), [2]);
    }

    #[test]
    fn selecting_with_the_keyboard() {
        let mut list = list(&["a", "b", "c", "d"]);
        let rows = |list: &List| list.selected().into_iter().filter_map(|id| list.row_of(id)).collect::<Vec<_>>();
        assert_eq!((list.move_by(1, false), rows(&list)), (Some(0), vec![0]));
        assert_eq!((list.move_by(1, true), rows(&list)), (Some(1), vec![0, 1]));
        assert_eq!((list.move_by(5, true), rows(&list)), (Some(3), vec![0, 1, 2, 3]));
        assert_eq!((list.move_by(-1, true), rows(&list)), (Some(2), vec![0, 1, 2]));
        assert_eq!((list.move_by(-1, false), rows(&list)), (Some(1), vec![1]));
        assert_eq!((list.move_by(-1, true), list.move_by(1, true), rows(&list)), (Some(0), Some(1), vec![1]));
        list.downloads_changed(Vec::new(), &[1, 2, 3, 4]);
        assert_eq!((list.move_by(1, false), rows(&list)), (None, vec![]));
    }
}
