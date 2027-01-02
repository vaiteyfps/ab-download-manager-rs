//! What all windows have in common: how they look, where they appear and how they come up.

use super::backdrop::Lights;
use super::generated::{
    AddWindow, BatchWindow, ClipWindow, Compact, CompletedWindow, FailedWindow, Frame, Glyphs, MainWindow, MessageWindow, Motion, Palette,
    PowerWindow, ProgressWindow,
};
use super::pace::Pace;
use super::{glyphs, later, platform, rest};
use crate::app::app;
use abdm_core::{Animations, Theme};
use i_slint_core::MotionPreference;
use slint::language::ColorScheme;
use slint::platform::WindowEvent as SlintEvent;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::platform::windows::{Color, CornerPreference, WindowAttributesExtWindows, WindowExtWindows};
use slint::winit_030::winit::window::{Theme as NativeTheme, Window as NativeWindow, WindowAttributes};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Image, PhysicalPosition, PlatformError, Window};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

/// How far a window is moved away from another one, in physical pixels.
const STEP: i32 = 32;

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
    /// That of the original AB Download Manager, for the small windows.
    Compact,
}

/// Where a new window goes, on the screen the mouse is on.
#[derive(Debug, Clone, Copy)]
pub(super) enum Place {
    /// The middle, a little above the centre. With `after` other windows like it there, it is the
    /// first free one of so many more places down and to the right.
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

    fn look(&self) -> Look;

    /// Where it is on the screen, if it can be seen.
    fn place(&self) -> Option<(i32, i32)>;

    /// Give it the look of the moment, if it is still open.
    fn dress(&self);
}

impl<W: AppWindow> Open for slint::Weak<W> {
    fn is_open(&self) -> bool {
        self.upgrade().is_some()
    }

    fn look(&self) -> Look {
        W::LOOK
    }

    fn place(&self) -> Option<(i32, i32)> {
        let window = self.upgrade()?;
        let position = window.window().position();
        window.window().is_visible().then_some((position.x, position.y))
    }

    fn dress(&self) {
        if let Some(window) = self.upgrade() {
            AppWindow::dress(&window);
            window.window().with_winit_window(|native| {
                native.set_theme(Some(native_theme()));
                native.set_border_color(Some(border_colour(W::LOOK)));
            });
        }
    }
}

/// A window of the app.
pub(super) trait AppWindow: ComponentHandle + Sized + 'static {
    const LOOK: Look;

    fn new_window() -> Result<Self, PlatformError>;

    /// Give it the colours, icons and motion of the moment.
    fn dress(&self);

    /// Let the buttons in its title bar do something.
    fn connect_title_bar(&self);

    /// Tell it whether it has the keyboard.
    fn set_active(&self, is_active: bool);

    fn set_maximized(&self, is_maximized: bool);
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
                let style = self.global::<super::generated::Theme>();
                let behavior = app().manager.settings().app;
                let choice = behavior.theme;
                style.set_oled(choice == Theme::Oled);
                let custom = super::main::settings::accent(&behavior.accent);
                style.set_custom(custom.is_some());
                style.set_tint(slint::Color::from_argb_encoded(0xff00_0000 | custom.unwrap_or_default()));
                style.set_blood(choice == Theme::Blood);
                style.set_classic(choice == Theme::Classic);
                self.global::<Motion>().set_calm(Movement::now() != Movement::Everything);
                if Self::LOOK == Look::Compact {
                    let compact = self.global::<Compact>();
                    // Oled stays black.
                    compact.set_light(if choice == Theme::Oled {
                        Image::default()
                    } else {
                        let colours = (compact.get_background(), compact.get_blue(), compact.get_violet());
                        Lights::small(colours.0, colours.1, colours.2, is_dark(), self.window().scale_factor())
                    });
                }
                self.global::<Glyphs>().on_image(glyphs::image);
            }

            fn connect_title_bar(&self) {
                let frame = self.global::<Frame>();
                frame.on_minimize(acting_on(self, |window| window.set_minimized(true)));
                frame.on_toggle_maximized(acting_on(self, |window| window.set_maximized(!window.is_maximized())));
                // The same as if Windows had asked for it. Every window hears of that.
                frame.on_close(acting_on(self, |window| window.dispatch_event(SlintEvent::CloseRequested)));
            }

            fn set_active(&self, is_active: bool) {
                self.global::<Frame>().set_active(is_active);
            }

            fn set_maximized(&self, is_maximized: bool) {
                self.global::<Frame>().set_maximized(is_maximized);
            }
        }
    )*};
}

/// A callback that does something with the window it belongs to.
fn acting_on(window: &(impl ComponentHandle + 'static), action: fn(&Window)) -> impl Fn() + 'static {
    let window = window.as_weak();
    move || {
        if let Some(window) = window.upgrade() {
            action(window.window());
        }
    }
}

app_windows! {
    MainWindow: Pulse,
    MessageWindow: Compact,
    ClipWindow: Compact,
    PowerWindow: Compact,
    AddWindow: Compact,
    BatchWindow: Compact,
    ProgressWindow: Compact,
    CompletedWindow: Compact,
    FailedWindow: Compact,
}

/// Create a window. It is still hidden. `None` if Windows cannot make one.
pub(super) fn create<W: AppWindow>(entrance: Entrance) -> Option<W> {
    NEW.set((W::LOOK, entrance));
    // What comes in with a movement starts it as soon as it exists.
    Movement::now().tell_slint();
    let window = W::new_window().inspect_err(|e| tracing::error!("a window could not be created: {e}")).ok()?;
    // This makes the native window, or at least decides what it will be like.
    window.window();
    window.dress();
    window.connect_title_bar();
    window.set_active(entrance == Entrance::InFront);
    listen(&window, |_| {});
    OPEN.with_borrow_mut(|all| {
        // Even a reference to a window that is gone keeps some of its memory.
        all.retain(|window| window.is_open());
        all.push(Box::new(window.as_weak()));
    });
    Some(window)
}

/// Hear about everything that happens to a native window. This takes the place of an earlier
/// `heard` of the same window.
pub(super) fn listen<W: AppWindow>(window: &W, heard: impl Fn(&WindowEvent) + 'static) {
    let component = window.as_weak();
    let pace = Pace::new(acting_on(window, |window| {
        window.with_winit_window(NativeWindow::request_redraw);
    }));
    window.window().on_winit_window_event(move |_, event| {
        if let Some(window) = component.upgrade() {
            match event {
                WindowEvent::Focused(is_active) => {
                    window.set_active(*is_active);
                    if *is_active {
                        // Slint does what Windows says as soon as it has seen this.
                        later(|| Movement::now().tell_slint());
                    }
                }
                // The user has switched Windows between light and dark.
                WindowEvent::ThemeChanged(_) => later(dress_all),
                WindowEvent::Resized(_) => {
                    let is_maximized = window.window().with_winit_window(NativeWindow::is_maximized);
                    AppWindow::set_maximized(&window, is_maximized.unwrap_or(false));
                }
                _ => {}
            }
        }
        heard(event);
        if pace.lets(event) { EventResult::Propagate } else { EventResult::PreventDefault }
    });
}

pub(super) fn is_any_open() -> bool {
    OPEN.with_borrow(|all| all.iter().any(|window| window.is_open()))
}

fn is_any_small_open() -> bool {
    OPEN.with_borrow(|all| all.iter().any(|window| window.look() == Look::Compact && window.is_open()))
}

/// Give every open window the look of the moment.
pub(super) fn dress_all() {
    Movement::now().tell_slint();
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
    later(move || {
        drop(window);
        if !is_any_small_open() {
            Lights::forget_small();
        }
        rest::soon();
    });
}

/// The first of these places where no window of the app is, so that none hides another one.
fn first_free(mut places: impl Iterator<Item = (i32, i32)>, taken: &[(i32, i32)]) -> Option<(i32, i32)> {
    places.find(|place| !taken.contains(place))
}

pub(super) fn position(place: Place, width: f32, height: f32) -> Option<(i32, i32)> {
    let screen = platform::screen_with_mouse()?;
    let pixels = |length: f32| (length * screen.scale) as i32;
    let (width, height) = (pixels(width), pixels(height));
    Some(match place {
        Place::Centre { after } => {
            let (x, y) = (screen.left + (screen.width - width).max(0) / 2, screen.top + (screen.height - height).max(0) * 2 / 5);
            let taken: Vec<(i32, i32)> = OPEN.with_borrow(|all| all.iter().filter_map(|window| window.place()).collect());
            let steps = 0..=i32::try_from(after).unwrap_or(0);
            first_free(steps.map(|step| (x + step * STEP, y + step * STEP)), &taken).unwrap_or((x, y))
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
        Theme::Dark | Theme::Blood | Theme::Oled => true,
        Theme::Light | Theme::Classic => false,
        Theme::System => platform::prefers_dark(),
    }
}

// ---------------------------------------------------------------- movement

/// How much moves in the windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Movement {
    /// Nothing: whatever changes is there at once.
    Nothing,
    /// Only what the user touches, and only for a moment.
    Short,
    Everything,
}

impl Movement {
    /// As the user wants it at the moment.
    pub(super) fn now() -> Self {
        Self::of(app().manager.settings().app.animations, platform::animations_are_on())
    }

    /// Animations are switched off in Windows, maybe only for the sake of games, and the user has
    /// not said whether that is meant for this app as well.
    pub(super) fn is_undecided() -> bool {
        app().manager.settings().app.animations == Animations::Undecided && !platform::animations_are_on()
    }

    fn of(choice: Animations, are_on_in_windows: bool) -> Self {
        match choice {
            Animations::Full => Self::Everything,
            Animations::Reduced => Self::Short,
            Animations::Undecided | Animations::Windows if are_on_in_windows => Self::Everything,
            Animations::Undecided | Animations::Windows => Self::Nothing,
        }
    }

    /// Slint asks Windows itself, when it starts and whenever a window gets the keyboard, and runs no
    /// animation at all if they are off there.
    fn tell_slint(self) {
        let preference = if self == Self::Nothing { MotionPreference::Reduced } else { MotionPreference::NoPreference };
        if let Err(e) = i_slint_core::with_existing_context(|slint| slint.set_motion_preference(preference)) {
            tracing::debug!("nobody can be told how much moves: {e}");
        }
    }
}

/// The options of the native window that is being created. No window has a title bar from Windows,
/// but all of them have its shadow and its round corners. None gets a theme here: winit would no
/// longer tell when the user switches Windows between light and dark.
pub(super) fn native_options(options: WindowAttributes) -> WindowAttributes {
    let (look, entrance) = NEW.take();
    options
        .with_active(entrance == Entrance::InFront)
        .with_skip_taskbar(entrance == Entrance::Offer)
        .with_undecorated_shadow(true)
        .with_corner_preference(CornerPreference::Round)
        .with_border_color(Some(border_colour(look)))
}

fn native_theme() -> NativeTheme {
    if is_dark() { NativeTheme::Dark } else { NativeTheme::Light }
}

/// The thin line around a window. (Windows 10 keeps its own.)
fn border_colour(look: Look) -> Color {
    match (look, is_dark()) {
        (Look::Pulse, true) => Color::from_rgb(0x2a, 0x2e, 0x3d),
        (Look::Pulse, false) => Color::from_rgb(0xc9, 0xcd, 0xdd),
        (Look::Compact, true) => Color::from_rgb(0x34, 0x34, 0x3e),
        (Look::Compact, false) => Color::from_rgb(0xc4, 0xc4, 0xc4),
    }
}

// ---------------------------------------------------------------- choosing a folder

/// Let the user choose a folder. `start` is where the dialog begins.
pub(super) async fn choose_folder(parent: &Window, start: &Path) -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Choose a folder").set_parent(&parent.window_handle());
    // The folder may not exist yet, but often the one above it does.
    if let Some(folder) = start.ancestors().find(|folder| folder.is_dir()) {
        dialog = dialog.set_directory(folder);
    }
    dialog.pick_folder().await.map(|folder| folder.path().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_window_never_hides_another_one() {
        let steps = || (0..=2).map(|step| (step * STEP, step * STEP));
        assert_eq!(first_free(steps(), &[]), Some((0, 0)));
        // The first of three was closed. Its place is free, not the one after the last.
        assert_eq!(first_free(steps(), &[(32, 32), (64, 64)]), Some((0, 0)));
        assert_eq!(first_free(steps(), &[(0, 0), (64, 64)]), Some((32, 32)));
    }

    #[test]
    fn the_user_decides_how_much_moves_and_otherwise_windows_does() {
        for choice in [Animations::Undecided, Animations::Windows] {
            assert_eq!(Movement::of(choice, true), Movement::Everything);
            assert_eq!(Movement::of(choice, false), Movement::Nothing);
        }
        for in_windows in [true, false] {
            assert_eq!(Movement::of(Animations::Full, in_windows), Movement::Everything);
            assert_eq!(Movement::of(Animations::Reduced, in_windows), Movement::Short);
        }
    }
}
