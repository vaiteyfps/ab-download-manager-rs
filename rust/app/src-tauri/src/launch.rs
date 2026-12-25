//! What a start of the app is for: the first one, and every later one while it runs.

use crate::app::App;
use crate::{browser, deeplink, ui};
use std::io;
use std::process::Command;
use tauri::async_runtime::spawn;

/// Starts the app without a window.
const BACKGROUND: &str = "--background";

/// What the user, Windows or a browser wants from the app.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    /// Show the main window.
    Show,
    /// Only run. Windows starts the app like this when the user signs in, and the browser host
    /// when the extension needs its API.
    InBackground,
    /// Open an `abdm://` link.
    Link(String),
}

impl Launch {
    /// Read the command line, which begins with the program itself.
    ///
    /// A link only counts as the first argument, where Windows puts it (`abdm-app.exe "<link>"`).
    /// So a crafted link cannot smuggle in further options.
    pub(crate) fn from_arguments(arguments: &[String]) -> Self {
        match arguments.get(1) {
            Some(link) if deeplink::is_deep_link(link) => Self::Link(link.clone()),
            _ if arguments.iter().any(|argument| argument == BACKGROUND) => Self::InBackground,
            _ => Self::Show,
        }
    }

    /// What [`Self::from_arguments`] reads this from, without the program.
    fn arguments(&self) -> Option<&str> {
        match self {
            Self::Show => None,
            Self::InBackground => Some(BACKGROUND),
            Self::Link(link) => Some(link),
        }
    }

    /// Start another copy of the app for this.
    pub(crate) fn start_app(&self) -> io::Result<()> {
        Command::new(std::env::current_exe()?).args(self.arguments()).spawn().map(drop)
    }

    pub(crate) fn carry_out(self) {
        match self {
            Self::Show => ui::show_main(),
            Self::InBackground => {}
            Self::Link(link) => browser::open_deep_link(&link),
        }
    }
}

/// The app was started again while it runs.
pub(crate) fn again(arguments: &[String]) {
    if let Some(app) = App::running() {
        // Perhaps the browser did it, because the extension cannot reach the app.
        spawn(app.browser.retry());
        Launch::from_arguments(arguments).carry_out();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(arguments: &[&str]) -> Launch {
        Launch::from_arguments(&arguments.iter().map(ToString::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn links_only_count_as_the_first_argument() {
        assert_eq!(launch(&["app.exe", "abdm://add?data=x", "--background"]), Launch::Link("abdm://add?data=x".into()));
        assert_eq!(launch(&["app.exe", "--background", "abdm://add?data=x"]), Launch::InBackground);
    }

    #[test]
    fn a_copy_is_started_for_the_same() {
        for launch in [Launch::Show, Launch::InBackground, Launch::Link("abdm://add?data=x".into())] {
            let arguments: Vec<String> = ["app.exe"].into_iter().chain(launch.arguments()).map(str::to_owned).collect();
            assert_eq!(Launch::from_arguments(&arguments), launch);
        }
    }

    #[test]
    fn everything_else_shows_the_window() {
        for arguments in
            [&["app.exe"][..], &["app.exe", "magnet:?xt=urn:btih:0123456789abcdef"], &["app.exe", r"C:\Windows\notepad.exe"], &[]]
        {
            assert_eq!(launch(arguments), Launch::Show, "{arguments:?}");
        }
    }
}
