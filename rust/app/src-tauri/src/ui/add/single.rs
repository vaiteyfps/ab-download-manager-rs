//! "Add download": one link, what it leads to, and where the file goes.

use super::form::{self, Options};
use super::lookup::{self, Failure, Found, Summary};
use super::quality::{Quality, Source};
use super::target::{self, Folder, Name};
use super::{Layer, Opener, batch, calling, copied_link, words};
use crate::app::app;
use crate::incoming::{Incoming, is_web_link};
use crate::ui::generated::{AddWindow, FileKind, FolderRow, Lookup, ResumeSupport, Tone};
use crate::ui::window::{self, Entrance, Place};
use crate::ui::{background, blocking, file_kind, list, progress, spawn, text, texts};
use abdm_core::{DownloadId, DownloadKind, NewDownload, QueueId, extract, filename};
use slint::{CloseRequestResponse, ComponentHandle, SharedString, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// So many of these windows can be open.
const MAX_OPEN: usize = 6;
/// A link is looked at when nothing was typed for this long.
const TYPING_PAUSE: Duration = Duration::from_millis(500);
/// The same for a password, which should not be sent before it is complete.
const PASSWORD_PAUSE: Duration = Duration::from_millis(1500);
/// A window that comes up by itself does not start a download for this long: Enter may have been
/// meant for the program the user was typing in.
const GRACE: Duration = Duration::from_millis(500);
/// So many characters of a folder fit into the list of folders.
const FOLDER_LENGTH: usize = 56;

thread_local! {
    static OPEN: RefCell<Vec<Rc<Dialog>>> = const { RefCell::new(Vec::new()) };
}

/// What becomes of a download when it is on the list.
type Finish = Box<dyn FnOnce(NewDownload) -> NewDownload>;

struct Dialog {
    window: AddWindow,
    source: Incoming,
    /// The queues in the window's list.
    queues: Vec<QueueId>,
    name: RefCell<Name>,
    folder: RefCell<Folder>,
    found: RefCell<Option<Found>>,
    /// The qualities in the window's list.
    qualities: RefCell<Vec<Quality>>,
    note: RefCell<(Tone, String)>,
    already_there: RefCell<Option<String>>,
    /// Why the download was not added.
    problem: RefCell<String>,
    /// What the user has chosen while nobody knew yet what the link leads to.
    waiting: RefCell<Option<Finish>>,
    /// The link that was looked at last.
    looked_at: RefCell<String>,
    /// Goes up with each look. What an older one brings does not count any more.
    look: Cell<u32>,
    typing: Timer,
    is_adding: Cell<bool>,
    /// When it came up, if it did so by itself.
    came_up: Option<Instant>,
}

pub(super) fn open(source: Incoming, layer: Layer, opener: Opener) {
    let source = Incoming { link: source.link.trim().to_owned(), ..source };
    let others = OPEN.with_borrow(Vec::len);
    if others >= MAX_OPEN {
        // No link gets lost: the next ones are collected in one window.
        if !source.link.is_empty() {
            batch::open(vec![source], layer);
        }
        return;
    }
    let Some(window) = window::create::<AddWindow>(Entrance::InFront) else { return };
    window.set_on_top(layer == Layer::OnTop);
    let dialog = Rc::new(Dialog::new(window, source, opener));
    dialog.wire();
    dialog.look();
    window::show(&dialog.window, Place::Centre { after: others }, 500.0, 220.0);
    OPEN.with_borrow_mut(|open| open.push(dialog));
}

// ---------------------------------------------------------------- the window

impl Dialog {
    fn new(window: AddWindow, source: Incoming, opener: Opener) -> Self {
        let manager = &app().manager;
        let queues = manager.queues();
        window.set_queues(texts(queues.iter().map(|queue| queue.name.as_str())));
        let folders = target::suggestions(manager.list(), &manager.settings());
        window.set_folders(list(
            folders.into_iter().map(|path| FolderRow { text: text::middle(&path, FOLDER_LENGTH).into(), path: path.into() }),
        ));
        window.set_link(source.link.as_str().into());
        let mut name = Name::default();
        match &source.suggested_name {
            Some(suggested) => name.learn(filename::sanitize_file_name(suggested)),
            None => name.guess(name_in(&source.link)),
        }
        let dialog = Self {
            window,
            queues: queues.into_iter().map(|queue| queue.id).collect(),
            name: RefCell::new(name),
            folder: RefCell::default(),
            found: RefCell::default(),
            qualities: RefCell::default(),
            note: RefCell::default(),
            already_there: RefCell::default(),
            problem: RefCell::default(),
            waiting: RefCell::default(),
            looked_at: RefCell::new(source.link.clone()),
            look: Cell::default(),
            typing: Timer::default(),
            is_adding: Cell::default(),
            came_up: (opener == Opener::Others).then(Instant::now),
            source,
        };
        dialog.show_name();
        dialog
    }

    fn wire(self: &Rc<Self>) {
        let window = &self.window;
        window.on_link_edited(calling(self, |dialog| dialog.look_after(TYPING_PAUSE)));
        window.on_name_edited(calling(self, |dialog| {
            dialog.name.borrow_mut().edit(&dialog.window.get_name());
            dialog.follow_name();
            dialog.stop_complaining();
        }));
        window.on_folder_edited(calling(self, |dialog| dialog.choose_folder()));
        window.on_quality_chosen(calling(self, |dialog| dialog.follow_quality()));
        window.on_sign_in_edited(calling(self, |dialog| {
            // What was found without a password does not need one.
            if dialog.found.borrow().is_none() {
                dialog.look_after(PASSWORD_PAUSE);
            }
        }));
        window.on_paste(calling(self, Self::paste));
        window.on_browse(calling(self, |dialog| spawn(Rc::clone(dialog).browse())));
        window.on_look_again(calling(self, Self::look));
        window.on_set_up(calling(self, Self::set_up));
        window.on_download(calling(self, |dialog| {
            if !is_too_early(dialog.came_up.map(|then| then.elapsed())) {
                dialog.add(|request| NewDownload { start: true, ..request });
            }
        }));
        window.on_add_without_queue(calling(self, |dialog| dialog.add(|request| request)));
        let dialog = Rc::downgrade(self);
        window.on_add_to_queue(move |index| {
            let Some(dialog) = dialog.upgrade() else { return };
            let queue_id = usize::try_from(index).ok().and_then(|index| dialog.queues.get(index)).copied();
            dialog.add(move |request| NewDownload { queue_id, ..request });
        });
        window.on_cancel(calling(self, Self::close));
        let close = calling(self, Self::close);
        window.window().on_close_requested(move || {
            close();
            CloseRequestResponse::KeepWindowShown
        });
    }

    fn close(self: &Rc<Self>) {
        self.typing.stop();
        OPEN.with_borrow_mut(|open| open.retain(|other| !Rc::ptr_eq(other, self)));
        window::close(self.window.clone_strong());
    }

    fn paste(self: &Rc<Self>) {
        match copied_link() {
            Some(link) => {
                self.window.set_link(link.into());
                self.look();
            }
            None => self.say(Tone::Caution, "The clipboard has no http:// or https:// link."),
        }
    }

    async fn browse(self: Rc<Self>) {
        let start = PathBuf::from(self.window.get_folder().trim());
        if let Some(folder) = window::choose_folder(self.window.window(), &start).await {
            self.window.set_folder(shown(&folder));
            self.choose_folder();
        }
    }

    // ------------------------------------------------------------ the name and what follows it

    /// Suggest another name.
    fn suggest(&self, change: impl FnOnce(&mut Name)) {
        change(&mut self.name.borrow_mut());
        self.show_name();
    }

    fn show_name(&self) {
        if let Some(name) = self.name.borrow().suggestion() {
            self.window.set_name(name.into());
        }
        self.follow_name();
    }

    /// The folder, the icon and the offer to extract go with the name.
    fn follow_name(&self) {
        let name = self.name.borrow().current().to_owned();
        let settings = app().manager.settings();
        self.folder.borrow_mut().follow(&name, &settings);
        if let Some(folder) = self.folder.borrow().suggestion() {
            self.window.set_folder(shown(folder));
        }
        self.offer_to_remember();

        let found = self.found.borrow();
        let kind = match (file_kind::of_name(&name), &*found) {
            (FileKind::Other, Some(Found::Video(_))) => FileKind::Video,
            (kind, _) => kind,
        };
        self.window.set_kind(kind);
        let can_extract = extract::is_archive(&name) && found.as_ref().is_none_or(Found::is_plain_file);
        if can_extract && !self.window.get_can_extract() {
            self.window.set_extract(settings.extract.enabled);
        }
        self.window.set_can_extract(can_extract);
    }

    fn choose_folder(&self) {
        self.folder.borrow_mut().choose(&self.window.get_folder());
        self.offer_to_remember();
        self.stop_complaining();
    }

    /// Offer to remember a folder that is not the one for this category.
    fn offer_to_remember(&self) {
        let folder = self.folder.borrow();
        let category = folder.to_remember().map_or("", |(category, _)| category);
        if self.window.get_category() != category {
            self.window.set_category(category.into());
            self.window.set_remember_folder(false);
        }
    }

    // ------------------------------------------------------------ looking at the link

    fn link(&self) -> String {
        self.window.get_link().trim().to_owned()
    }

    /// Look at the link once nothing was typed for a moment.
    fn look_after(self: &Rc<Self>, pause: Duration) {
        self.typing.start(TimerMode::SingleShot, pause, calling(self, Self::look));
    }

    /// Find out what the link leads to.
    fn look(self: &Rc<Self>) {
        let look = self.forget();
        let link = self.link();
        if self.looked_at.replace(link.clone()) != link {
            self.suggest(|name| name.guess(name_in(&link)));
        }
        let is_valid = is_web_link(&link);
        self.window.set_can_add(is_valid);
        if !is_valid {
            if !link.is_empty() {
                self.say(Tone::Bad, "Link is not valid: use an http:// or https:// link.");
            }
            return;
        }
        self.window.set_lookup(Lookup::Running);
        self.look_in_list(link.clone(), look);
        let question = self.question(&link);
        let dialog = Rc::downgrade(self);
        spawn(async move {
            let answer = match question {
                Ok(question) => lookup::look_up(question).await,
                Err(problem) => Err(Failure::Other(problem)),
            };
            if let Some(dialog) = Self::still(&dialog, look) {
                dialog.show_answer(answer);
            }
        });
    }

    /// Forget what is known about the link. Returns the number of the look that begins with this.
    fn forget(&self) -> u32 {
        self.typing.stop();
        self.found.take();
        self.qualities.take();
        self.already_there.take();
        self.problem.take();
        self.waiting.take();
        self.window.set_lookup(Lookup::Nothing);
        self.window.set_size(SharedString::new());
        self.window.set_resume(ResumeSupport::Unknown);
        self.window.set_qualities(texts::<&str>([]));
        self.window.set_offers_setup(false);
        self.window.set_can_sign_in(true);
        self.window.set_can_check(true);
        self.say(Tone::Plain, "");
        self.look.set(self.look.get().wrapping_add(1));
        self.look.get()
    }

    /// The dialog, if it is still there and has not begun another look.
    fn still(dialog: &Weak<Self>, look: u32) -> Option<Rc<Self>> {
        dialog.upgrade().filter(|dialog| dialog.look.get() == look)
    }

    /// Find out whether the link was added before.
    fn look_in_list(self: &Rc<Self>, link: String, look: u32) {
        let dialog = Rc::downgrade(self);
        spawn(async move {
            let earlier = blocking(move || Ok::<_, Infallible>(app().manager.find_duplicates(&link))).await;
            if let (Some(dialog), Ok(earlier)) = (Self::still(&dialog, look), earlier) {
                dialog.already_there.replace(words::already_there(&earlier));
                dialog.show_note();
            }
        });
    }

    /// What to ask the server for.
    fn question(&self, link: &str) -> Result<NewDownload, String> {
        let request = form::request_for(link, &self.source)?;
        let options = Options { user: self.window.get_user().into(), password: self.window.get_password().into(), ..Options::default() };
        // Whether it is a stream is best found out, unless the browser has seen one.
        options.add_to(NewDownload { kind: request.kind.filter(|kind| *kind == DownloadKind::Hls), ..request })
    }

    /// Show what the link leads to, and do what the user has chosen meanwhile. If nothing was found,
    /// the user has to choose again.
    fn show_answer(self: &Rc<Self>, answer: Result<Found, Failure>) {
        let waiting = self.stop_waiting();
        match answer {
            Ok(found) => {
                self.show_found(found);
                if let Some(finish) = waiting {
                    self.add(finish);
                }
            }
            Err(failure) => self.show_failure(failure),
        }
    }

    fn show_failure(&self, failure: Failure) {
        self.window.set_lookup(Lookup::Nothing);
        match failure {
            Failure::NeedsTools(note) => {
                self.window.set_offers_setup(true);
                self.say(Tone::Caution, note);
            }
            Failure::Other(note) => self.say(Tone::Bad, note),
        }
    }

    /// Let the user choose again. Returns what was chosen while nobody knew what the link leads to.
    fn stop_waiting(&self) -> Option<Finish> {
        let waiting = self.waiting.take()?;
        self.window.set_can_add(true);
        Some(waiting)
    }

    /// The name to suggest for what was found. The browser names a stream after the title of its
    /// page, which says more than the name of the playlist.
    fn name_for(&self, found: &Found, name: String) -> String {
        let is_untouched = self.link() == self.source.link;
        let title = self.source.suggested_name.as_deref().filter(|title| is_untouched && !title.trim().is_empty());
        match title {
            Some(title) if found.is_stream() => lookup::name_of_stream(title, &name),
            _ => name,
        }
    }

    fn show_found(&self, found: Found) {
        let Summary { name, size, resume, note, qualities } = found.summary();
        let name = self.name_for(&found, name);
        let is_video = matches!(found, Found::Video(_));
        self.window.set_lookup(Lookup::Found);
        self.window.set_size(size.into());
        self.window.set_resume(resume);
        self.window.set_can_sign_in(!is_video);
        self.window.set_can_check(found.is_plain_file());
        self.window.set_quality(0);
        self.window.set_qualities(texts(qualities.iter().map(|quality| quality.label.as_str())));
        self.qualities.replace(qualities);
        self.found.replace(Some(found));
        self.say(Tone::Plain, note);
        // What a video becomes in the end is only known when it is there.
        self.suggest(|known| if is_video { known.guess(name) } else { known.learn(name) });
    }

    fn quality(&self) -> Option<Source> {
        let index = usize::try_from(self.window.get_quality()).ok()?;
        self.qualities.borrow().get(index).map(|quality| quality.source.clone())
    }

    /// A video as MP3 has another name.
    fn follow_quality(&self) {
        let name = match (&*self.found.borrow(), self.quality()) {
            (Some(Found::Video(video)), Some(Source::Site(format))) => lookup::name_of_video(video, format),
            _ => return,
        };
        self.suggest(|known| known.guess(name));
    }

    fn say(&self, tone: Tone, note: impl Into<String>) {
        self.note.replace((tone, note.into()));
        self.show_note();
    }

    /// Say why the download was not added. An answer about the link does not wipe that away.
    fn complain(&self, problem: impl Into<String>) {
        self.problem.replace(problem.into());
        self.show_note();
    }

    /// The user has changed something, or tries again.
    fn stop_complaining(&self) {
        if !self.problem.take().is_empty() {
            self.show_note();
        }
    }

    /// There is room for one note. Why the download was not added goes first, then a problem with the
    /// link, then that it was added before.
    fn show_note(&self) {
        let (problem, already_there, note) = (self.problem.borrow(), self.already_there.borrow(), self.note.borrow());
        let (tone, note) = match (&*already_there, &*note) {
            _ if !problem.is_empty() => (Tone::Bad, &*problem),
            (Some(warning), (Tone::Plain, _)) => (Tone::Caution, warning),
            (_, (tone, note)) => (*tone, note),
        };
        self.window.set_note(note.into());
        self.window.set_note_tone(tone);
    }

    /// Fetch the programs that can read video pages, and look at the link again.
    fn set_up(self: &Rc<Self>) {
        let look = self.forget();
        self.window.set_lookup(Lookup::Running);
        self.say(Tone::Plain, "Setting up video downloads…");
        let dialog = Rc::downgrade(self);
        spawn(async move {
            let (report, mut reports) = mpsc::unbounded_channel();
            let installing = background(async move {
                let progress = move |program: &str, received, size| {
                    // Nobody listens any more once the window is gone.
                    let _ = report.send(words::fetching(program, received, size));
                };
                app().manager.install_media_tools(&progress).await
            });
            let reporting = async {
                while let Some(note) = reports.recv().await {
                    if let Some(dialog) = Self::still(&dialog, look) {
                        dialog.say(Tone::Plain, note);
                    }
                }
            };
            let (installed, ()) = tokio::join!(installing, reporting);
            let Some(dialog) = Self::still(&dialog, look) else { return };
            match installed {
                Ok(_) => dialog.look(),
                Err(e) => {
                    dialog.stop_waiting();
                    dialog.window.set_lookup(Lookup::Nothing);
                    dialog.window.set_offers_setup(true);
                    dialog.say(Tone::Bad, format!("Could not set up video downloads: {e}"));
                }
            }
        });
    }

    // ------------------------------------------------------------ adding

    /// The download as the window describes it.
    fn request(&self) -> Result<NewDownload, String> {
        let window = &self.window;
        let mut request = form::request_for(&self.link(), &self.source)?;
        request.folder = self.folder.borrow().requested()?;
        request.name = self.name.borrow().requested()?;
        let offered = |text: SharedString, is_offered: bool| if is_offered { text.into() } else { String::new() };
        let options = Options {
            connections: window.get_connections().into(),
            limit: window.get_limited().then(|| window.get_limit().into()),
            user: offered(window.get_user(), window.get_can_sign_in()),
            password: offered(window.get_password(), window.get_can_sign_in()),
            checksum: offered(window.get_checksum(), window.get_can_check()),
            extract: window.get_can_extract().then(|| window.get_extract()),
        };
        let request = options.add_to(request)?;
        Ok(match &*self.found.borrow() {
            Some(found) => form::with_findings(request, found, self.quality().as_ref()),
            None => request,
        })
    }

    /// Put the download on the list. `finish` says what becomes of it there.
    fn add(self: &Rc<Self>, finish: impl FnOnce(NewDownload) -> NewDownload + 'static) {
        self.stop_complaining();
        if *self.looked_at.borrow() != self.link() {
            // It has just been changed. What is known is about another link.
            self.look();
        }
        let request = match self.request() {
            Ok(request) => request,
            Err(problem) => return self.complain(problem),
        };
        if self.may_be_a_page() {
            self.window.set_can_add(false);
            self.say(Tone::Plain, "Checking the link first…");
            self.waiting.replace(Some(Box::new(finish)));
            return;
        }
        if self.is_adding.replace(true) {
            return;
        }
        let request = finish(request);
        self.window.set_can_add(false);
        let remembered = self.window.get_remember_folder().then(|| self.remembered()).flatten();
        let starts = request.start;
        // The request does not name an automatic folder, but it has to be usable as well.
        let folder = PathBuf::from(self.window.get_folder().trim());
        let dialog = Rc::downgrade(self);
        spawn(async move {
            let added = blocking(move || add_to_list(request, &folder, remembered)).await;
            if let Some(dialog) = dialog.upgrade() {
                match &added {
                    Ok(_) => dialog.close(),
                    Err(problem) => dialog.try_again(problem),
                }
            }
            if let Ok(id) = added
                && starts
                && app().manager.settings().app.progress_window
            {
                progress::open(id);
            }
        });
    }

    /// Whether nobody knows yet if the link leads to a file or to the page of a video. Added now, the
    /// web page would be saved instead of the video.
    fn may_be_a_page(&self) -> bool {
        self.window.get_lookup() == Lookup::Running && !lookup::is_file(&self.link())
    }

    fn remembered(&self) -> Option<(String, PathBuf)> {
        self.folder.borrow().to_remember().map(|(category, folder)| (category.to_owned(), folder.to_owned()))
    }

    fn try_again(&self, problem: &str) {
        self.is_adding.set(false);
        self.window.set_can_add(true);
        self.complain(problem);
    }
}

/// Add a download, if its folder can be used, and let the files of a category go to a folder from
/// now on.
fn add_to_list(request: NewDownload, folder: &Path, remembered: Option<(String, PathBuf)>) -> Result<DownloadId, String> {
    target::make_ready(folder)?;
    let manager = &app().manager;
    let id = manager.add(request).map_err(|e| e.to_string())?;
    if let Some((category, folder)) = remembered
        && let Err(e) = manager.set_category_folder(&category, &folder)
    {
        tracing::warn!("the folder for {category} was not remembered: {e}");
    }
    Ok(id)
}

/// The name at the end of a link.
fn name_in(link: &str) -> String {
    filename::from_url(link).map_or_default(|name| filename::sanitize_file_name(&name))
}

fn shown(folder: &Path) -> SharedString {
    folder.to_string_lossy().as_ref().into()
}

/// Whether a window came up by itself so short a time ago that a key may be meant for another
/// program. `None` = the user has opened it.
fn is_too_early(age: Option<Duration>) -> bool {
    age.is_some_and(|age| age < GRACE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_comes_up_by_itself_waits_a_moment() {
        let after = |milliseconds| is_too_early(Some(Duration::from_millis(milliseconds)));
        assert!(after(40) && !after(600));
        assert!(!is_too_early(None));
    }
}
