//! What all windows have in common: how they look, where they appear and how they come up.

use super::generated::{
    AddWindow, BatchWindow, ClipWindow, CompletedWindow, FailedWindow, Glyphs, MainWindow, MessageWindow, Motion, Palette, PowerWindow,
    ProgressWindow,
};
use super::{glyphs, later, pace, platform};
use crate::app::app;
use abdm_core::Theme;
use slint::language::ColorScheme;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::platform::windows::{Color, WindowAttributesExtWindows, WindowExtWindows};
use slint::winit_030::winit::window::{Theme as NativeTheme, Window as NativeWindow, WindowAttributes};
use slint::{ComponentHandle, PhysicalPosition, PlatformError};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

/// How a window comes up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Entrance {
    /// In front, ready to type into.
    #[default]
    InFront,
    /// In front, but the keyboard stays with the program the user is in. A key pressed there at
    /// that moment must not press a button here.
    Quiet,
    /// Quiet, and not on the taskbar.
    Offer,
}

/// The two looks a window can have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Look {
    /// The app's own.
    #[default]
    Pulse,
    /// That of the original AB Download Manager, for the small windows around a download.
    Compact,
}

/// Where a new window goes, on the screen the mouse is on.
#[derive(Debug, Clone, Copy)]
pub(super) enum Place {
    /// The middle, a little above the centre. Each of the windows that are there already moves
    /// it down and to the right.
    Centre { after: usize },
    /// The bottom right corner, above the taskbar.
    Corner,
}

thread_local! {
    /// The window that is being created, for [`native_options`].
    static NEW: Cell<(Look, Entrance)> = const { Cell::new((Look::Pulse, Entrance::InFront)) };
    /// The windows that are open, and maybe some that no longer are.
    static OPEN: RefCell<Vec<Box<dyn Open>>> = const { RefCell::new(Vec::new()) };
}

/// A window that was open once, whichever it is.
trait Open {
    fn is_open(&self) -> bool;

    /// Give it the look of the moment, if it is still open.
    fn dress(&self);
}

impl<W: AppWindow> Open for slint::Weak<W> {
    fn is_open(&self) -> bool {
        self.upgrade().is_some()
    }

    fn dress(&self) {
        if let Some(window) = self.upgrade() {
            AppWindow::dress(&window);
            window.window().with_winit_window(|native| colour_title_bar(native, W::LOOK));
        }
    }
}

/// A window of the app.
pub(super) trait AppWindow: ComponentHandle + Sized + 'static {
    const LOOK: Look;

    fn new_window() -> Result<Self, PlatformError>;

    /// Give it the colours, icons and motion of the moment.
    fn dress(&self);
}

macro_rules! app_windows {
    ($($window:ident: $look:ident),* $(,)?) => {$(
        impl AppWindow for $window {
            const LOOK: Look = Look::$look;

            fn new_window() -> Result<Self, PlatformError> {
                Self::new()
            }

            fn dress(&self) {
                self.global::<Palette>().set_color_scheme(if is_dark() { ColorScheme::Dark } else { ColorScheme::Light });
                self.global::<Motion>().set_calm(!platform::animations_are_on());
                self.global::<Glyphs>().on_image(glyphs::image);
            }
        }
    )*};
}

app_windows! {
    MainWindow: Pulse,
    MessageWindow: Pulse,
    ClipWindow: Pulse,
    PowerWindow: Pulse,
    AddWindow: Compact,
    BatchWindow: Compact,
    ProgressWindow: Compact,
    CompletedWindow: Compact,
    FailedWindow: Compact,
}

/// Create a window. It is still hidden. `None` if Windows cannot make one.
pub(super) fn create<W: AppWindow>(entrance: Entrance) -> Option<W> {
    NEW.set((W::LOOK, entrance));
    let window = W::new_window().inspect_err(|e| tracing::error!("a window could not be created: {e}")).ok()?;
    // This makes the native window, or at least decides what it will be like.
    window.window();
    window.dress();
    pace::listen(&window, |_| {});
    OPEN.with_borrow_mut(|all| {
        // Even a reference to a window that is gone keeps some of its memory.
        all.retain(|window| window.is_open());
        all.push(Box::new(window.as_weak()));
    });
    Some(window)
}

/// Give every open window the look of the moment.
pub(super) fn dress_all() {
    OPEN.with_borrow(|all| all.iter().for_each(|window| window.dress()));
}

/// Show a window that was just created. `width` and `height` are its size, in logical pixels.
pub(super) fn show(window: &impl AppWindow, place: Place, width: f32, height: f32) {
    if let Some((x, y)) = position(place, width, height) {
        window.window().set_position(PhysicalPosition::new(x, y));
    }
    if let Err(e) = window.show() {
        tracing::error!("a window could not be shown: {e}");
    }
}

/// Bring a window that is open to the front.
pub(super) fn bring_to_front(window: &impl ComponentHandle) {
    if let Err(e) = window.show() {
        tracing::error!("a window could not be shown: {e}");
        return;
    }
    window.window().with_winit_window(|native| {
        native.set_minimized(false);
        native.focus_window();
    });
}

/// Hide a window, and drop it as soon as that is safe.
pub(super) fn close(window: impl ComponentHandle + 'static) {
    if let Err(e) = window.hide() {
        tracing::warn!("a window could not be hidden: {e}");
    }
    later(move || drop(window));
}

pub(super) fn position(place: Place, width: f32, height: f32) -> Option<(i32, i32)> {
    let screen = platform::screen_with_mouse()?;
    let pixels = |length: f32| (length * screen.scale) as i32;
    let (width, height) = (pixels(width), pixels(height));
    Some(match place {
        Place::Centre { after } => {
            let shift = i32::try_from(after).unwrap_or(0) * 32;
            (screen.left + (screen.width - width).max(0) / 2 + shift, screen.top + (screen.height - height).max(0) * 2 / 5 + shift)
        }
        Place::Corner => {
            let gap = pixels(12.0);
            (screen.left + screen.width - width - gap, screen.top + screen.height - height - gap)
        }
    })
}

// ---------------------------------------------------------------- colours

/// Whether the windows are dark now.
pub(super) fn is_dark() -> bool {
    match app().manager.settings().app.theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => platform::prefers_dark(),
    }
}

/// The options of the native window that is being created.
pub(super) fn native_options(options: WindowAttributes) -> WindowAttributes {
    let (look, entrance) = NEW.take();
    let (background, text) = title_bar_colours(look);
    options
        .with_theme(Some(native_theme()))
        .with_active(entrance == Entrance::InFront)
        .with_skip_taskbar(entrance == Entrance::Offer)
        .with_title_background_color(Some(background))
        .with_title_text_color(text)
        .with_border_color(Some(border_colour(look)))
}

fn native_theme() -> NativeTheme {
    if is_dark() { NativeTheme::Dark } else { NativeTheme::Light }
}

fn colour_title_bar(native: &NativeWindow, look: Look) {
    let (background, text) = title_bar_colours(look);
    native.set_theme(Some(native_theme()));
    native.set_title_background_color(Some(background));
    native.set_title_text_color(text);
    native.set_border_color(Some(border_colour(look)));
}

/// The background and the text of a title bar: like the window under it. (Windows 10 keeps its
/// own colours.)
fn title_bar_colours(look: Look) -> (Color, Color) {
    match (look, is_dark()) {
        (Look::Pulse, true) => (Color::from_rgb(0x0b, 0x0c, 0x12), Color::from_rgb(0xa5, 0xab, 0xbe)),
        (Look::Pulse, false) => (Color::from_rgb(0xf4, 0xf5, 0xfb), Color::from_rgb(0x53, 0x5a, 0x70)),
        (Look::Compact, true) => (Color::from_rgb(0x16, 0x16, 0x1e), Color::from_rgb(0xaa, 0xaa, 0xaa)),
        (Look::Compact, false) => (Color::from_rgb(0xe5, 0xe5, 0xe5), Color::from_rgb(0x35, 0x35, 0x35)),
    }
}

fn border_colour(look: Look) -> Color {
    match (look, is_dark()) {
        (Look::Pulse, true) => Color::from_rgb(0x2a, 0x2e, 0x3d),
        (Look::Pulse, false) => Color::from_rgb(0xc9, 0xcd, 0xdd),
        (Look::Compact, true) => Color::from_rgb(0x16, 0x16, 0x1e),
        (Look::Compact, false) => Color::from_rgb(0xe5, 0xe5, 0xe5),
    }
}

// ---------------------------------------------------------------- choosing a folder

/// Let the user choose a folder. `start` is where the dialog begins.
pub(super) async fn choose_folder(parent: &slint::Window, start: &Path) -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Choose a folder").set_parent(&parent.window_handle());
    // The folder may not exist yet, but often the one above it does.
    if let Some(folder) = start.ancestors().find(|folder| folder.is_dir()) {
        dialog = dialog.set_directory(folder);
    }
    dialog.pick_folder().await.map(|folder| folder.path().to_owned())
}
