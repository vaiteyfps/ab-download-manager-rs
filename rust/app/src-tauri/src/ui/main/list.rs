//! The list of downloads: which ones it shows, in which order, and which of them are selected.

use super::super::generated::{Chip, DownloadRow, DownloadState, Glyph, Shelf};
use super::super::{failures, file_kind, status, text};
use crate::ui::generated::FileKind;
use abdm_core::scan::ScanResult;
use abdm_core::sys;
use abdm_core::{Category, DownloadId, DownloadSnapshot, DownloadStatus, Queue, QueueId, Settings};
use slint::SharedString;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// What the downloads are sorted by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SortBy {
    /// When it was finished, or tried last. The list has a heading for each day then.
    #[default]
    Date,
    Name,
    Size,
    Progress,
    TimeLeft,
    Speed,
    Site,
}

impl SortBy {
    pub(super) const ALL: [Self; 7] = [Self::Date, Self::Name, Self::Size, Self::Progress, Self::TimeLeft, Self::Speed, Self::Site];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Date => "Date",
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
            Self::Date => one.date.cmp(&other.date),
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
    /// When it was finished, or tried last.
    date: i64,
    /// The heading of its day, and its date under that.
    heading: SharedString,
    date_there: SharedString,
    /// It has finished a moment ago, and shows that before it goes to its place among the others.
    is_finishing: bool,
    /// It has just gone to that place, and comes in softly there.
    is_settling: bool,
    /// How it looks while it is not selected.
    row: DownloadRow,
}

impl Entry {
    fn new(download: DownloadSnapshot) -> Self {
        let date = date(&download);
        let (heading, date_there) = text::heading(date);
        Self {
            name: download.name.to_lowercase(),
            site: text::host(&download.link),
            date,
            heading: heading.into(),
            date_there: date_there.into(),
            is_finishing: false,
            is_settling: false,
            row: row(&download, false),
            download,
        }
    }

    fn is_done(&self) -> bool {
        self.download.status == DownloadStatus::Completed && !self.is_finishing
    }

    /// Whether it belongs above all days: something goes on with it, or it was left unfinished today.
    /// So it stays where it is when it is paused.
    fn is_now(&self) -> bool {
        match self.row.state {
            _ if self.is_finishing => true,
            DownloadState::Running | DownloadState::Busy | DownloadState::Queued => true,
            DownloadState::Done => false,
            DownloadState::Waiting | DownloadState::Paused | DownloadState::Failed => self.heading == TODAY,
        }
    }
}

/// The headings of the list by day that this file has to know.
const NOW: &str = "Now";
const TODAY: &str = "Today";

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
    /// What stays selected while the mouse is dragged over the rows.
    kept: HashSet<DownloadId>,
}

/// What the menu "Select" chooses from the downloads that are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    All,
    None,
    /// Everything that is not selected now.
    Others,
    /// Everything of the same kind as what is selected, or from the same site.
    SameKind,
    SameSite,
    Finished,
    Unfinished,
}

impl Pick {
    pub(super) const ALL: [Self; 7] =
        [Self::All, Self::None, Self::Others, Self::SameKind, Self::SameSite, Self::Finished, Self::Unfinished];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::None => "None",
            Self::Others => "All others instead",
            Self::SameKind => "Same file type",
            Self::SameSite => "Same website",
            Self::Finished => "All finished",
            Self::Unfinished => "All unfinished",
        }
    }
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
            kept: HashSet::new(),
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

    /// Can the visible rows and their order stay unchanged for this batch?
    pub(super) fn progress_only(&self, changes: &[DownloadSnapshot]) -> bool {
        !changes.is_empty()
            && changes.len() <= 32
            && self.day == today()
            && matches!(self.view.sort, SortBy::Date | SortBy::Name | SortBy::Site)
            && changes.iter().all(|d| {
                self.downloads.get(&d.id).is_some_and(|entry| {
                    let old = &entry.download;
                    entry.row.state == DownloadState::Running
                        && status::state(d) == DownloadState::Running
                        && old.name == d.name
                        && old.link == d.link
                        && old.folder == d.folder
                        && old.queue_id == d.queue_id
                        && entry.date == date(d)
                })
            })
    }

    /// A speed tick cannot change group headings, selection, filters or the sort key here.
    pub(super) fn update_progress(&mut self, d: DownloadSnapshot) -> Option<DownloadRow> {
        let entry = self.downloads.get_mut(&d.id)?;
        entry.row = row(&d, false);
        entry.download = d;
        Some(entry.row.clone())
    }

    /// Returns the downloads that have just finished. They stay where they are, for the moment of
    /// finishing, until [`List::settle`] is called.
    pub(super) fn downloads_changed(&mut self, changed: Vec<DownloadSnapshot>, removed: &[DownloadId]) -> Vec<DownloadId> {
        let mut finished = Vec::new();
        for download in changed {
            let id = download.id;
            let mut entry = Entry::new(download);
            if entry.row.state == DownloadState::Done
                && let Some(before) = self.downloads.get(&id)
            {
                let has_just_finished = matches!(before.row.state, DownloadState::Running | DownloadState::Busy);
                entry.is_finishing = before.is_finishing || has_just_finished;
                if has_just_finished {
                    finished.push(id);
                }
            }
            self.downloads.insert(id, entry);
        }
        for id in removed {
            self.downloads.remove(id);
            self.selected.remove(id);
        }
        self.arrange();
        finished
    }

    /// The moment of finishing is over: these downloads go to their place among the finished ones.
    pub(super) fn settle(&mut self, finished: &[DownloadId]) {
        for id in finished {
            if let Some(entry) = self.downloads.get_mut(id) {
                entry.is_finishing = false;
                entry.is_settling = true;
            }
        }
        self.arrange();
    }

    /// They are there. From now on they are like all others.
    pub(super) fn end_settling(&mut self, finished: &[DownloadId]) {
        for id in finished {
            if let Some(entry) = self.downloads.get_mut(id) {
                entry.is_settling = false;
            }
        }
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

    fn is_on_shelf(&self, entry: &Entry) -> bool {
        match self.view.shelf {
            Shelf::All => true,
            Shelf::Done => entry.is_done(),
            Shelf::Active | Shelf::Queues => !entry.is_done(),
        }
    }

    fn passes(&self, entry: &Entry, filter: &Filter) -> bool {
        self.is_on_shelf(entry)
            && match filter {
                Filter::None => true,
                Filter::Category(name) => self.category_of(&entry.download).is_some_and(|category| category.name == *name),
                Filter::Queue(id) => entry.download.queue_id == *id,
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
        let mut shown: Vec<&Entry> = self.downloads.values().filter(|entry| self.passes(entry, filter) && self.is_found(entry)).collect();
        shown.sort_by(|a, b| {
            let order = sort.compare(a, b).then(a.download.id.cmp(&b.download.id));
            let order = if *ascending { order } else { order.reverse() };
            // What is going on is on top of the days, whichever way they go.
            if *sort == SortBy::Date { b.is_now().cmp(&a.is_now()).then(order) } else { order }
        });
        self.order = shown.into_iter().map(|entry| entry.download.id).collect();
    }

    /// What was "Today" is "Yesterday" after midnight.
    fn renew_dates(&mut self) {
        let today = today();
        if std::mem::replace(&mut self.day, today) != today {
            for entry in self.downloads.values_mut() {
                *entry = Entry { is_finishing: entry.is_finishing, ..Entry::new(entry.download.clone()) };
            }
        }
    }

    /// How many downloads there are behind each chip. Every download is looked at once, and not once for
    /// each chip.
    fn counts(&self) -> HashMap<Filter, usize> {
        let mut counts = HashMap::new();
        for download in self.downloads.values().filter(|entry| self.is_on_shelf(entry)).map(|entry| &entry.download) {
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
        let entries = self.order.iter().filter_map(|id| self.downloads.get(id));
        let is_by_day = self.view.sort == SortBy::Date;
        // What an entry is under, if the list has headings. Finished ones under the same heading are joined.
        let heading = |entry: &Entry| match entry {
            _ if !is_by_day => SharedString::default(),
            entry if entry.is_now() => NOW.into(),
            entry => entry.heading.clone(),
        };
        let mut rows: Vec<(DownloadId, DownloadRow)> = Vec::with_capacity(self.order.len());
        let mut above: Option<(SharedString, bool)> = None;
        for entry in entries {
            let id = entry.download.id;
            let (heading, joined) = (heading(entry), entry.is_done());
            let is_new_day = above.as_ref().is_none_or(|(above, _)| *above != heading);
            let is_first = is_new_day || !joined || !above.as_ref().is_some_and(|(_, joined)| *joined);
            if is_first && let Some((_, row)) = rows.last_mut() {
                row.last = true;
            }
            let date = if is_by_day && !entry.is_now() { &entry.date_there } else { &entry.row.date };
            rows.push((
                id,
                DownloadRow {
                    selected: self.selected.contains(&id),
                    heading: if is_new_day { heading.clone() } else { SharedString::default() },
                    joined,
                    finishing: entry.is_finishing,
                    settling: entry.is_settling,
                    first: is_first,
                    date: date.clone(),
                    ..entry.row.clone()
                },
            ));
            above = Some((heading, joined));
        }
        if let Some((_, row)) = rows.last_mut() {
            row.last = true;
        }
        rows
    }

    // ---------------------------------------------------------------- the selection

    /// The selected downloads, from the top.
    pub(super) fn selected(&self) -> Vec<DownloadId> {
        if self.selected.is_empty() {
            return Vec::new();
        }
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

    pub(super) fn pick(&mut self, pick: Pick) {
        let of_selected = |what: fn(&Entry) -> String| -> HashSet<String> {
            self.selected.iter().filter_map(|id| self.downloads.get(id)).map(what).collect()
        };
        let kind = |entry: &Entry| format!("{:?}", entry.row.kind);
        let site = |entry: &Entry| entry.site.clone();
        let (kinds, sites) = (of_selected(kind), of_selected(site));
        let fits = |id: &DownloadId| {
            self.downloads.get(id).is_some_and(|entry| match pick {
                Pick::All => true,
                Pick::None => false,
                Pick::Others => !self.selected.contains(id),
                Pick::SameKind => kinds.contains(&kind(entry)),
                Pick::SameSite => sites.contains(&site(entry)),
                Pick::Finished => entry.download.status == DownloadStatus::Completed,
                Pick::Unfinished => entry.download.status != DownloadStatus::Completed,
            })
        };
        self.selected = self.order.iter().copied().filter(fits).collect();
    }

    /// What all selected downloads have in common, if it is the same for all of them.
    pub(super) fn in_common<T: PartialEq>(&self, what: impl Fn(&DownloadSnapshot) -> T) -> Option<T> {
        let mut all = self.selected.iter().filter_map(|id| self.get(*id)).map(what);
        let first = all.next()?;
        all.all(|other| other == first).then_some(first)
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
        self.kept = if keys.control { self.selected.clone() } else { HashSet::new() };
    }

    /// The mouse was pressed below the last row.
    pub(super) fn press_nothing(&mut self, keys: Keys) {
        if !keys.control && !keys.shift {
            self.selected.clear();
        }
        self.anchor = None;
        self.kept = self.selected.clone();
    }

    /// The mouse is dragged from where it was pressed to this row: everything between is selected, and no
    /// more when it comes back. Returns whether that changed something.
    pub(super) fn drag(&mut self, row: i32) -> bool {
        let Some(last) = self.order.len().checked_sub(1) else { return false };
        let to = usize::try_from(row).unwrap_or(0);
        let from = self.anchor.and_then(|anchor| self.row_of(anchor));
        let mut selected = self.kept.clone();
        // From below the last row, it only begins once it gets to that one.
        if from.is_some() || to <= last {
            let (from, to) = (from.unwrap_or(last), to.min(last));
            selected.extend(self.order.get(from.min(to)..=from.max(to)).unwrap_or_default());
        }
        let has_changed = selected != self.selected;
        self.selected = selected;
        has_changed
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

    /// How many rows above or below the selection the next page is, for a list this high (in logical pixels).
    pub(super) fn page(&self, height: f32, down: bool) -> isize {
        let from = self.anchor.and_then(|anchor| self.row_of(anchor)).unwrap_or(0);
        let mut left = height;
        let mut fits = |id: &&DownloadId| {
            left -= if self.downloads.get(*id).is_some_and(Entry::is_done) { ROW_HEIGHT } else { CARD_HEIGHT };
            left >= 0.0
        };
        let (above, below) = self.order.split_at(from.min(self.order.len()));
        let count = if down { below.iter().take_while(&mut fits).count() } else { above.iter().rev().take_while(&mut fits).count() };
        let count = isize::try_from(count.max(1)).unwrap_or(isize::MAX);
        if down { count } else { -count }
    }

    fn range_to(&self, row: usize) -> Vec<DownloadId> {
        let from = self.anchor.and_then(|anchor| self.row_of(anchor)).unwrap_or(row);
        self.order.get(from.min(row)..=from.max(row)).unwrap_or_default().to_vec()
    }
}

/// About how high a card and a joined row are (see downloads.slint), in logical pixels.
const CARD_HEIGHT: f32 = 88.0;
const ROW_HEIGHT: f32 = 56.0;

/// When a download was finished, or tried last.
fn date(download: &DownloadSnapshot) -> i64 {
    download.complete_time.filter(|_| status::state(download) == DownloadState::Done).unwrap_or(download.last_try)
}

/// Year, month and day.
type Day = (i64, u32, u32);

fn today() -> Day {
    let now = sys::local_date_time(sys::now_millis());
    (now.year, now.month, now.day)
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
    let kind = file_kind::of_download(download);
    DownloadRow {
        id: i32::try_from(download.id).unwrap_or(-1),
        name: download.name.as_str().into(),
        kind,
        state,
        progress: status::progress(download).unwrap_or(-1.0),
        percent: status::percent(download).unwrap_or_default().into(),
        status: status::words(download).into(),
        amount: status::whole(download).into(),
        eta: download.eta_seconds.map_or_default(text::left).into(),
        detail: details.join("  ·  ").into(),
        rate: if state == DownloadState::Running { text::rate(download.speed).into() } else { SharedString::default() },
        date: text::date(date(download)).into(),
        selected,
        has_preview: state == DownloadState::Done && matches!(kind, FileKind::Picture | FileKind::Video),
        ..DownloadRow::default()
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
    fn progress_in_a_large_list_preserves_layout_and_falls_back_for_new_sort_keys() {
        let mut list = list(&vec!["movie.mp4"; 10_000]);
        let mut d = list.get(6789).unwrap().clone();
        d.status = DownloadStatus::Downloading;
        list.downloads_changed(vec![d.clone()], &[]);
        list.select_only(d.id);
        let index = list.row_of(d.id);
        d.speed = 1234;
        assert!(list.progress_only(&[d.clone()]));
        list.update_progress(d.clone()).unwrap();
        assert_eq!(list.row_of(d.id), index);
        assert_eq!(list.selected(), [d.id]);
        list.sort_by(SortBy::Speed);
        assert!(!list.progress_only(&[d]));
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
        list.downloads.get_mut(&1).unwrap().date_there = "09:99".into();
        list.arrange();
        assert_eq!(list.rows()[0].1.date, "09:99");
        list.day = (1999, 12, 31);
        list.arrange();
        assert_ne!(list.rows()[0].1.date, "09:99");
    }

    /// The heading, name and place in its block of each row: "Today|a.zip|first".
    fn blocks(list: &List) -> Vec<String> {
        let place = |row: &DownloadRow| match (row.joined, row.first, row.last) {
            (false, ..) => "card",
            (_, true, true) => "alone",
            (_, true, _) => "first",
            (_, _, true) => "last",
            _ => "middle",
        };
        list.rows().into_iter().map(|(_, row)| format!("{}|{}|{}", row.heading, row.name, place(&row))).collect()
    }

    #[test]
    fn the_list_has_a_heading_for_each_day() {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        let now = sys::now_millis();
        let with = |id, name: &str, status, date| DownloadSnapshot { id, name: name.into(), status, last_try: date, ..download() };
        let downloads = vec![
            with(1, "old", DownloadStatus::Completed, now - DAY),
            with(2, "stopped", DownloadStatus::Paused, now - DAY + 1),
            with(3, "b", DownloadStatus::Completed, now - 1),
            with(4, "a", DownloadStatus::Completed, now),
            with(5, "runs", DownloadStatus::Downloading, now - 9 * DAY),
            with(6, "failed", DownloadStatus::Error, now),
        ];
        let mut list = List::new(View::default(), downloads, Vec::new(), &Settings::default());
        let expected = ["Now|failed|card", "|runs|card", "Today|a|first", "|b|last", "Yesterday|stopped|card", "|old|alone"];
        assert_eq!(blocks(&list), expected);
        list.sort_by(SortBy::Date);
        let expected = ["Now|runs|card", "|failed|card", "Yesterday|old|alone", "|stopped|card", "Today|b|first", "|a|last"];
        assert_eq!(blocks(&list), expected, "the oldest first");
        list.sort_by(SortBy::Name);
        assert_eq!(blocks(&list), ["|a|first", "|b|last", "|failed|card", "|old|alone", "|runs|card", "|stopped|card"]);
    }

    #[test]
    fn a_finished_download_stays_for_a_moment() {
        let now = sys::now_millis();
        let at = |id, status| DownloadSnapshot { id, name: format!("{id}"), status, last_try: now, ..download() };
        let running = vec![at(1, DownloadStatus::Downloading), at(2, DownloadStatus::Downloading), at(3, DownloadStatus::Completed)];
        let mut list = List::new(View::default(), running, Vec::new(), &Settings::default());
        list.show_shelf(Shelf::Active);
        assert_eq!(list.downloads_changed(vec![at(2, DownloadStatus::Completed)], &[]), [2]);
        assert_eq!(blocks(&list), ["Now|2|card", "|1|card"], "it is where it was");
        assert!(list.rows()[0].1.finishing);
        assert!(list.downloads_changed(vec![at(2, DownloadStatus::Completed)], &[]).is_empty(), "it finishes once");
        assert!(list.rows()[0].1.finishing);
        list.settle(&[2, 77]);
        assert_eq!(blocks(&list), ["Now|1|card"]);
        list.show_shelf(Shelf::All);
        assert_eq!(blocks(&list), ["Now|1|card", "Today|3|first", "|2|last"]);
        assert!(!list.rows()[2].1.finishing && list.rows()[2].1.settling);
        list.end_settling(&[2, 77]);
        assert!(!list.rows()[2].1.settling);
    }

    #[test]
    fn a_page_is_as_long_as_its_rows() {
        let now = sys::now_millis();
        let status = |id| if id > 10 { DownloadStatus::Paused } else { DownloadStatus::Completed };
        let downloads = (1..=20).map(|id| DownloadSnapshot { id, status: status(id), last_try: now, ..download() }).collect();
        let mut list = List::new(View::default(), downloads, Vec::new(), &Settings::default());
        assert_eq!(list.page(450.0, true), 5, "cards");
        list.press(15, Keys::default());
        assert_eq!((list.page(450.0, true), list.page(450.0, false)), (5, -6), "lower rows, and some of each");
        assert_eq!(list.page(10.0, false), -1);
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
    fn selecting_by_dragging() {
        let mut list = list(&["a", "b", "c", "d", "e"]);
        let rows = |list: &List| list.selected().into_iter().filter_map(|id| list.row_of(id)).collect::<Vec<_>>();
        let (plain, control) = (Keys::default(), Keys { control: true, shift: false });
        list.press(1, plain);
        assert!(list.drag(3));
        assert_eq!(rows(&list), [1, 2, 3]);
        assert!(!list.drag(3), "the same row again");
        assert!(list.drag(2));
        assert_eq!(rows(&list), [1, 2], "it shrinks when the mouse comes back");
        list.drag(-4);
        assert_eq!(rows(&list), [0, 1], "also to the other side, and above the list");
        list.drag(99);
        assert_eq!(rows(&list), [1, 2, 3, 4]);
        // With Ctrl, what was selected stays.
        list.press(0, plain);
        list.press(3, control);
        list.drag(4);
        assert_eq!(rows(&list), [0, 3, 4]);
        // From the empty place below.
        list.press_nothing(plain);
        list.drag(7);
        assert_eq!(rows(&list), [0; 0]);
        list.drag(3);
        assert_eq!(rows(&list), [3, 4]);
        // The menu of one of them is about all of them.
        list.press_right(4);
        assert_eq!(rows(&list), [3, 4]);
        // What the drag began at is gone.
        list.press(2, plain);
        let gone = list.at(2).unwrap();
        list.downloads_changed(Vec::new(), &[gone]);
        list.drag(3);
        assert_eq!(rows(&list), [3]);
    }

    #[test]
    fn the_menu_selects_by_what_downloads_have_in_common() {
        let mut downloads = files(&["a.zip", "b.mp4", "c.zip", "d.mp4"]);
        downloads[1].link = "https://other.example.org/b".into();
        downloads[2].status = DownloadStatus::Completed;
        let mut list =
            List::new(View { sort: SortBy::Name, ascending: true, ..View::default() }, downloads, Vec::new(), &Settings::default());
        let mut picked = |pick| {
            list.press(0, Keys::default());
            list.pick(pick);
            list.selected().into_iter().filter_map(|id| list.row_of(id)).collect::<Vec<_>>()
        };
        assert_eq!(
            Pick::ALL.map(&mut picked),
            [vec![0, 1, 2, 3], vec![], vec![1, 2, 3], vec![0, 2], vec![0, 2, 3], vec![2], vec![0, 1, 3]]
        );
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
