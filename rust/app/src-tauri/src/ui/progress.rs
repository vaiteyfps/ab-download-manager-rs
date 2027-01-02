//! The progress window of a download. The "Download Completed" window takes its place when the
//! download is finished.

use super::generated::{InfoRow, Piece, PieceRow, PieceState, ProgressWindow, Tone};
use super::speeds::Speeds;
use super::window::{self, Entrance, Place};
use super::{actions, background, ended, failures, spawn, status, text, texts};
use crate::app::app;
use crate::power::PowerAction;
use crate::prefs;
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{Activity, DownloadId, DownloadKind, DownloadSnapshot, DownloadStatus, PartProgress, Settings};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// So many of these windows can be open.
const MAX_OPEN: usize = 8;
/// The graph shows this many seconds (`LiveView` in ui/compact/progress.slint).
const GRAPH_SECONDS: u32 = 30;
/// The speed limit that is suggested, in KB/s.
const USUAL_LIMIT: u64 = 500;

/// What the PC can do when all downloads are finished, in the order of the window's list.
const WHEN_DONE: [(PowerAction, &str); 4] = [
    (PowerAction::Nothing, "Do nothing"),
    (PowerAction::Sleep, "Sleep"),
    (PowerAction::Hibernate, "Hibernate"),
    (PowerAction::ShutDown, "Shut down"),
];

thread_local! {
    static OPEN: RefCell<HashMap<DownloadId, Rc<Progress>>> = RefCell::default();
}

struct Progress {
    window: ProgressWindow,
    /// The speed limit that the window shows, in bytes per second.
    limit: Rc<Cell<u64>>,
    info: Rc<VecModel<InfoRow>>,
    pieces: Rc<VecModel<Piece>>,
    piece_rows: Rc<VecModel<PieceRow>>,
    speeds: RefCell<Speeds>,
    /// Adds to `speeds` each second.
    seconds: Timer,
}

/// Show the progress of a download that is not finished.
pub(super) fn open(id: DownloadId) {
    if is_open(id) {
        with(id, |progress| window::bring_to_front(&progress.window));
        return;
    }
    let others = OPEN.with_borrow(HashMap::len);
    if others >= MAX_OPEN {
        return;
    }
    // A small file may be there already.
    let Some(download) = app().manager.get(id).filter(|download| download.status != DownloadStatus::Completed) else { return };
    let Some(progress) = Progress::new(&download) else { return };
    window::show(&progress.window, Place::Centre { after: others }, 450.0, 285.0);
    progress.seconds.start(TimerMode::Repeated, Duration::from_secs(1), move || with(id, |progress| progress.tick(id)));
    OPEN.with_borrow_mut(|open| open.insert(id, Rc::new(progress)));
}

pub(super) fn is_open(id: DownloadId) -> bool {
    OPEN.with_borrow(|open| open.contains_key(&id))
}

/// Close the window of a download. The download goes on.
pub(super) fn close(id: DownloadId) {
    let closed = OPEN.with_borrow_mut(|open| open.remove(&id));
    if let Some(progress) = closed {
        window::close(progress.window.clone_strong());
    }
}

/// What the PC does when all downloads are finished was chosen somewhere, or it is done.
pub(super) fn when_done_changed(action: PowerAction) {
    for progress in all() {
        progress.window.set_when_done(index_of(action));
    }
}

/// The settings were changed here or in another window.
pub(super) fn settings_changed(settings: &Settings) {
    for progress in all() {
        progress.window.set_show_completed(settings.app.complete_window);
    }
}

fn all() -> Vec<Rc<Progress>> {
    OPEN.with_borrow(|open| open.values().cloned().collect())
}

/// The window of a finished download stays until [`ended::tell`] has taken over.
pub(super) fn downloads_changed(changed: &[DownloadSnapshot], removed: &[DownloadId]) {
    for id in removed {
        close(*id);
    }
    for download in changed {
        with(download.id, |progress| progress.show(download));
    }
}

fn with(id: DownloadId, action: impl FnOnce(&Progress)) {
    let progress = OPEN.with_borrow(|open| open.get(&id).cloned());
    if let Some(progress) = progress {
        action(&progress);
    }
}

fn index_of(action: PowerAction) -> i32 {
    WHEN_DONE.iter().position(|(other, _)| *other == action).and_then(|index| i32::try_from(index).ok()).unwrap_or(0)
}

// ---------------------------------------------------------------- the window

impl Progress {
    fn new(download: &DownloadSnapshot) -> Option<Self> {
        let window = window::create::<ProgressWindow>(Entrance::InFront)?;
        window.set_show_completed(app().manager.settings().app.complete_window);
        window.set_when_done_options(texts(WHEN_DONE.map(|(_, name)| name)));
        window.set_when_done(index_of(app().power.when_done()));
        show_limit(&window, download.speed_limit);
        let limit = Rc::new(Cell::new(download.speed_limit));
        wire(&window, download.id, &limit);

        let progress = Self {
            window,
            limit,
            info: Rc::default(),
            pieces: Rc::default(),
            piece_rows: Rc::default(),
            speeds: RefCell::new(Speeds::from_rest(GRAPH_SECONDS)),
            seconds: Timer::default(),
        };
        progress.window.set_info(ModelRc::from(Rc::clone(&progress.info)));
        progress.window.set_pieces(ModelRc::from(Rc::clone(&progress.pieces)));
        progress.window.set_piece_rows(ModelRc::from(Rc::clone(&progress.piece_rows)));
        progress.show(download);
        // The curve has a beginning at once.
        if download.status == DownloadStatus::Downloading {
            progress.add(download.speed);
        }
        Some(progress)
    }

    /// Another second is over. The curve stands still while nothing is being received.
    fn tick(&self, id: DownloadId) {
        if let Some(download) = app().manager.get(id).filter(is_receiving) {
            self.add(download.speed);
        }
    }

    fn add(&self, speed: u64) {
        let mut speeds = self.speeds.borrow_mut();
        speeds.add(speed);
        let graph = speeds.graph();
        self.window.set_graph_line(graph.line.into());
        self.window.set_graph_area(graph.area.into());
        self.window.set_graph_top(graph.top);
        self.window.set_graph_newest(graph.newest);
        self.window.set_graph_head(speeds.now() as f32);
    }

    fn show(&self, download: &DownloadSnapshot) {
        let window = &self.window;
        let is_running = download.status == DownloadStatus::Downloading;
        let has_failed = download.status == DownloadStatus::Error;
        window.set_caption(caption(download).into());
        window.set_progress(status::progress(download).unwrap_or(-1.0));
        window.set_state(status::state(download));
        window.set_running(is_running);
        window.set_can_toggle(download.status != DownloadStatus::Completed && download.activity == Activity::Receiving);
        window.set_loses_progress(is_running && download.resume_support == Some(false));
        window.set_no_pieces(no_pieces(download).into());
        window.set_problem(if has_failed { failures::explain(download).title.into() } else { SharedString::new() });
        update(&self.info, info(download));
        let states: Vec<PieceState> = download.parts.iter().map(|part| state_of(part, is_receiving(download))).collect();
        update(&self.pieces, pieces(download, &states));
        update(&self.piece_rows, piece_rows(download, &states));
        self.follow_limit(download.id);
    }

    /// The limit can be changed in the main window as well.
    fn follow_limit(&self, id: DownloadId) {
        // The news are a moment old. They must not bring back an older limit while the user types.
        let Some(limit) = app().manager.item(id).map(|item| item.speed_limit) else { return };
        if self.limit.replace(limit) != limit {
            show_limit(&self.window, limit);
        }
    }
}

/// Show a speed limit in bytes per second; 0 = none.
fn show_limit(window: &ProgressWindow, limit: u64) {
    let kilobytes = Some(limit / 1024).filter(|limit| *limit > 0);
    window.set_limited(kilobytes.is_some());
    window.set_limit(kilobytes.unwrap_or(USUAL_LIMIT).to_string().into());
}

fn wire(window: &ProgressWindow, id: DownloadId, limit: &Rc<Cell<u64>>) {
    window.window().on_close_requested(move || {
        close(id);
        CloseRequestResponse::KeepWindowShown
    });
    window.on_dismiss(move || close(id));
    window.on_toggle(move || match app().manager.get(id) {
        Some(download) if download.status == DownloadStatus::Downloading => actions::pause(&[id]),
        _ => actions::start(&[id]),
    });
    window.on_explain(move || ended::explain_failure(id));
    let shown = Rc::clone(limit);
    window.on_limit_changed(calling(window, move |window| {
        let problem = match set_limit(id, window.get_limited().then(|| window.get_limit()).as_deref()) {
            Ok(limit) => {
                shown.set(limit);
                String::new()
            }
            Err(problem) => problem,
        };
        window.set_limit_problem(problem.into());
    }));
    window.on_show_completed_changed(calling(window, |window| {
        let show = window.get_show_completed();
        spawn(async move {
            if let Err(e) = background(prefs::change(move |settings| settings.app.complete_window = show)).await {
                tracing::warn!("the choice was not saved: {e}");
            }
        });
    }));
    window.on_when_done_chosen(calling(window, |window| {
        let chosen = usize::try_from(window.get_when_done()).ok().and_then(|index| WHEN_DONE.get(index));
        app().power.set_when_done(chosen.map_or_default(|(action, _)| *action));
    }));
}

/// A callback that calls `action` with the window it belongs to.
fn calling(window: &ProgressWindow, action: impl Fn(&ProgressWindow) + 'static) -> impl Fn() + 'static {
    let window: Weak<ProgressWindow> = window.as_weak();
    move || {
        if let Some(window) = window.upgrade() {
            action(&window);
        }
    }
}

/// Limit the speed of a download to so many KB/s, as the user has typed it. `None` = no limit.
/// Returns the limit in bytes per second.
fn set_limit(id: DownloadId, limit: Option<&str>) -> Result<u64, String> {
    let kilobytes = match limit.map(text::parse_number) {
        None => 0,
        Some(Some(kilobytes)) if kilobytes > 0 => kilobytes,
        Some(_) => return Err("Enter the speed in KB/s, for example 500.".into()),
    };
    let limit = kilobytes.saturating_mul(1024);
    app().manager.set_speed_limit(id, limit).map_err(|e| e.to_string())?;
    Ok(limit)
}

// ---------------------------------------------------------------- what it shows

/// Bring a list in line with `rows`. What stays the same is not touched, so that the window can
/// move from the old values to the new ones.
fn update<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for (index, row) in rows.into_iter().enumerate() {
        match model.row_data(index) {
            Some(before) if before == row => {}
            Some(_) => model.set_row_data(index, row),
            None => model.push(row),
        }
    }
}

/// The title of the window: "39%-name".
fn caption(download: &DownloadSnapshot) -> String {
    match status::progress(download) {
        Some(progress) => format!("{}%-{}", (progress * 100.0) as u32, download.name),
        None => download.name.clone(),
    }
}

/// Where the download stands, in the words of the original app.
fn words(download: &DownloadSnapshot) -> &'static str {
    match (download.status, download.activity) {
        (DownloadStatus::Downloading, Activity::Scanning) => "Scanning for viruses",
        (DownloadStatus::Downloading | DownloadStatus::Completed, Activity::Extracting) => "Extracting",
        (DownloadStatus::Downloading, Activity::Converting) => "Converting",
        (DownloadStatus::Downloading, Activity::Receiving) if download.downloaded == 0 && download.speed == 0 => "Resuming",
        (DownloadStatus::Downloading, Activity::Receiving) => "Downloading",
        (DownloadStatus::Completed, _) => "Finished",
        (DownloadStatus::Error, _) => "Error",
        (DownloadStatus::Paused, _) => "Paused",
        (DownloadStatus::Added, _) => "IDLE",
    }
}

fn info(download: &DownloadSnapshot) -> Vec<InfoRow> {
    let row = |title: &str, text: String, tone| InfoRow { title: title.into(), text: text.into(), tone };
    let plain = |title, text| row(title, text, Tone::Plain);
    let is_running = download.status == DownloadStatus::Downloading;
    let failure = download.failure.as_ref().filter(|_| download.status == DownloadStatus::Error);
    let received = text::size(download.downloaded);

    let mut rows = vec![plain("Name", download.name.clone()), plain("Status", words(download).into())];
    if let Some(failure) = failure {
        rows.push(row("Error", failure.message.clone(), Tone::Bad));
    }
    rows.push(plain("Size", download.content_length.map_or_else(|| "unknown".into(), text::size)));
    rows.push(plain(
        "Downloaded",
        match download.segments {
            Some(segments) => format!("{received} ({} of {} pieces)", segments.done, segments.total),
            None => received,
        },
    ));
    rows.push(plain("Speed", text::rate(if is_running { download.speed } else { 0 })));
    if failure.is_none() {
        // Otherwise it is empty, and the reason above takes its room.
        rows.push(plain("Remaining Time", download.eta_seconds.filter(|_| is_running).map_or_default(text::left)));
    }
    let (can_resume, tone) = match download.resume_support {
        Some(true) => ("Yes", Tone::Good),
        Some(false) => ("No", Tone::Bad),
        None => ("Unknown", Tone::Plain),
    };
    rows.push(row("Resume Support", can_resume.into(), tone));
    match &download.scan {
        Some(ScanResult::Threat(threat)) => rows.push(row("Virus Scan", format!("Threat found: {threat}"), Tone::Bad)),
        Some(ScanResult::Clean) => rows.push(row("Virus Scan", "No threats found".into(), Tone::Good)),
        Some(ScanResult::NotScanned(_)) | None => {}
    }
    match &download.extracted {
        Some(ExtractResult::Extracted(place)) => rows.push(plain("Extracted To", place.display().to_string())),
        Some(ExtractResult::Failed(why)) => rows.push(row("Extract", format!("Failed: {why}"), Tone::Bad)),
        None => {}
    }
    rows
}

fn is_receiving(download: &DownloadSnapshot) -> bool {
    download.status == DownloadStatus::Downloading && download.activity == Activity::Receiving
}

fn state_of(part: &PartProgress, is_receiving: bool) -> PieceState {
    let has_begun = part.current > part.from;
    match (is_receiving, part.busy) {
        _ if part.current >= part.to => PieceState::Finished,
        (true, true) if has_begun => PieceState::Receiving,
        (true, true) => PieceState::Connecting,
        (false, _) if has_begun => PieceState::Disconnected,
        _ => PieceState::Idle,
    }
}

fn pieces(download: &DownloadSnapshot, states: &[PieceState]) -> Vec<Piece> {
    let piece = |(part, state): (&PartProgress, &PieceState)| Piece { from: part.from, current: part.current, state: *state };
    download.parts.iter().zip(states).map(piece).collect()
}

/// Why there are no pieces to show, when there are none.
fn no_pieces(download: &DownloadSnapshot) -> &'static str {
    match download.kind {
        DownloadKind::Hls => "A stream comes in many small pieces, one after the other.",
        DownloadKind::Media => "yt-dlp fetches this video. It does not say how it goes about it.",
        DownloadKind::Http if is_receiving(download) && download.downloaded > 0 => {
            "The server does not say how large the file is. So it comes in one piece."
        }
        DownloadKind::Http => "Nothing is being received at the moment.",
    }
}

/// The pieces that somebody works on or, once the download has stopped, has worked on.
fn piece_rows(download: &DownloadSnapshot, states: &[PieceState]) -> Vec<PieceRow> {
    let size = download.content_length.unwrap_or(0) as f64;
    let bytes = |fraction: f32| text::size((f64::from(fraction.max(0.0)) * size) as u64);
    let fastest = download.parts.iter().map(|part| part.rate).max().unwrap_or(0).max(1);
    let is_shown = |state: &PieceState| matches!(state, PieceState::Receiving | PieceState::Connecting | PieceState::Disconnected);
    (1..)
        .zip(download.parts.iter().zip(states))
        .filter(|(_, (_, state))| is_shown(state))
        .map(|(number, (part, state))| PieceRow {
            number,
            state: *state,
            rate: if part.busy { text::rate(part.rate).into() } else { SharedString::default() },
            share: part.rate as f32 / fastest as f32,
            received: bytes(part.current - part.from).into(),
            size: if size > 0.0 { bytes(part.to - part.from) } else { "Unknown".into() }.into(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;
    use abdm_core::{Failure, FailureKind, SegmentProgress};

    fn running() -> DownloadSnapshot {
        let part = |from, to, current, busy| PartProgress { from, to, current, busy, rate: if busy { 1024 } else { 0 } };
        DownloadSnapshot {
            name: "film.mp4".into(),
            status: DownloadStatus::Downloading,
            content_length: Some(4096),
            downloaded: 1600,
            speed: 1024,
            eta_seconds: Some(142),
            resume_support: Some(true),
            parts: vec![
                part(0.0, 0.25, 0.25, false),
                part(0.25, 0.5, 0.375, true),
                part(0.5, 0.75, 0.5, true),
                part(0.75, 1.0, 0.75, false),
            ],
            ..download()
        }
    }

    fn text_of(download: &DownloadSnapshot, title: &str) -> Option<(String, Tone)> {
        info(download).into_iter().find(|row| row.title == title).map(|row| (row.text.into(), row.tone))
    }

    #[test]
    fn the_title_tells_the_progress() {
        assert_eq!(caption(&running()), "39%-film.mp4");
        assert_eq!(caption(&DownloadSnapshot { content_length: None, ..running() }), "film.mp4");
    }

    #[test]
    fn states_have_the_words_of_the_original() {
        let at = |status, activity| DownloadSnapshot { status, activity, ..running() };
        for (download, expected) in [
            (running(), "Downloading"),
            (DownloadSnapshot { downloaded: 0, speed: 0, ..running() }, "Resuming"),
            (at(DownloadStatus::Downloading, Activity::Converting), "Converting"),
            (at(DownloadStatus::Downloading, Activity::Scanning), "Scanning for viruses"),
            (at(DownloadStatus::Downloading, Activity::Extracting), "Extracting"),
            (at(DownloadStatus::Completed, Activity::Extracting), "Extracting"),
            (at(DownloadStatus::Completed, Activity::Receiving), "Finished"),
            (at(DownloadStatus::Error, Activity::Receiving), "Error"),
            (at(DownloadStatus::Paused, Activity::Receiving), "Paused"),
            (at(DownloadStatus::Added, Activity::Receiving), "IDLE"),
        ] {
            assert_eq!(words(&download), expected);
        }
    }

    #[test]
    fn facts_about_a_running_download() {
        let titles: Vec<String> = info(&running()).into_iter().map(|row| row.title.into()).collect();
        assert_eq!(titles, ["Name", "Status", "Size", "Downloaded", "Speed", "Remaining Time", "Resume Support"]);
        for (title, text, tone) in [
            ("Size", "4 KB", Tone::Plain),
            ("Downloaded", "1.56 KB", Tone::Plain),
            ("Speed", "1 KB/s", Tone::Plain),
            ("Remaining Time", "2 m 22 s left", Tone::Plain),
            ("Resume Support", "Yes", Tone::Good),
        ] {
            assert_eq!(text_of(&running(), title), Some((text.to_owned(), tone)));
        }
        let stream = DownloadSnapshot { content_length: None, segments: Some(SegmentProgress { done: 3, total: 10 }), ..running() };
        assert_eq!(text_of(&stream, "Size").unwrap().0, "unknown");
        assert_eq!(text_of(&stream, "Downloaded").unwrap().0, "1.56 KB (3 of 10 pieces)");
    }

    #[test]
    fn facts_about_a_download_that_stopped() {
        let failure = Some(Failure { kind: FailureKind::Forbidden, message: "HTTP 403".into() });
        let failed = DownloadSnapshot { status: DownloadStatus::Error, failure, resume_support: Some(false), ..running() };
        assert_eq!(info(&failed)[2].title, "Error", "right after the status");
        assert_eq!(text_of(&failed, "Error"), Some(("HTTP 403".into(), Tone::Bad)));
        assert_eq!(text_of(&failed, "Speed").unwrap().0, "0 B/s");
        assert_eq!(text_of(&failed, "Resume Support"), Some(("No".into(), Tone::Bad)));
        assert_eq!(info(&failed).len(), info(&running()).len(), "they fit into the window without scrolling");

        let scan = Some(ScanResult::Threat("EICAR".into()));
        let extracted = Some(ExtractResult::Failed("it is damaged".into()));
        let checked = DownloadSnapshot { scan, extracted, resume_support: None, ..running() };
        assert_eq!(text_of(&checked, "Virus Scan"), Some(("Threat found: EICAR".into(), Tone::Bad)));
        assert_eq!(text_of(&checked, "Extract"), Some(("Failed: it is damaged".into(), Tone::Bad)));
        assert_eq!(text_of(&checked, "Resume Support"), Some(("Unknown".into(), Tone::Plain)));
    }

    #[test]
    fn pieces_have_a_state() {
        let states = |is_receiving| running().parts.iter().map(|part| state_of(part, is_receiving)).collect::<Vec<_>>();
        assert_eq!(states(true), [PieceState::Finished, PieceState::Receiving, PieceState::Connecting, PieceState::Idle]);
        assert_eq!(states(false), [PieceState::Finished, PieceState::Disconnected, PieceState::Idle, PieceState::Idle]);

        // The table has only those that somebody works on.
        let rows = piece_rows(&running(), &states(true));
        let first = PieceRow {
            number: 2,
            state: PieceState::Receiving,
            received: "512 B".into(),
            size: "1 KB".into(),
            rate: text::rate(1024).into(),
            share: 1.0,
        };
        assert_eq!((rows.len(), &rows[0], rows[1].number), (2, &first, 3));
    }

    #[test]
    fn a_file_of_unknown_size_comes_in_one_piece() {
        let unknown = DownloadSnapshot { content_length: None, parts: Vec::new(), ..running() };
        assert!(no_pieces(&unknown).contains("one piece"));
        for stopped in
            [DownloadSnapshot { downloaded: 0, ..unknown.clone() }, DownloadSnapshot { status: DownloadStatus::Paused, ..unknown }]
        {
            assert!(no_pieces(&stopped).starts_with("Nothing"));
        }
    }

    #[test]
    fn lists_are_changed_in_place() {
        let model = VecModel::from(vec![1, 2, 3]);
        for rows in [vec![1, 5], vec![1, 5, 6, 7], vec![]] {
            update(&model, rows.clone());
            assert_eq!(model.iter().collect::<Vec<i32>>(), rows);
        }
    }
}
