//! Adding downloads: one link in a window of its own, or many to choose from.

mod batch;
mod form;
mod lookup;
mod quality;
mod single;
mod target;
mod words;

use super::message;
use crate::clipboard::Clipboard;
use crate::incoming::{Incoming, is_web_link};
use std::collections::HashSet;
use std::rc::Rc;

/// Most links taken from the clipboard, or from the browser at once.
const MAX_LINKS: usize = 500;

/// Where a window is among those of other programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Normal,
    /// Above them all. The browser the user has just clicked in would cover the window else.
    OnTop,
}

/// Who has opened a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opener {
    /// The user, in the app.
    User,
    /// The browser, an `abdm://` link, or a link that was copied in another program. The user may be
    /// typing there.
    Others,
}

/// Ask what should become of a link. Without one, ask for it: a copied link is filled in.
pub(super) fn open(link: Option<Incoming>) {
    let link = link.or_else(|| copied_link().map(Incoming::link)).unwrap_or_default();
    single::open(link, Layer::Normal, Opener::User);
}

/// Ask what should become of a copied link that was offered.
pub(super) fn offered(link: String) {
    single::open(Incoming::link(link), Layer::Normal, Opener::Others);
}

/// Ask what should become of links from the browser or from an `abdm://` link.
pub(super) fn incoming(links: Vec<Incoming>) {
    ask(links, Layer::OnTop, Opener::Others);
}

/// Ask which of the links in the copied text to download.
pub(super) fn from_clipboard() {
    let links = links_in(&Clipboard::text().unwrap_or_default());
    if links.is_empty() {
        message::show("Add links from the clipboard", "The clipboard has no http:// or https:// links.");
    } else {
        ask(links.into_iter().map(Incoming::link).collect(), Layer::Normal, Opener::User);
    }
}

fn ask(links: Vec<Incoming>, layer: Layer, opener: Opener) {
    match <[Incoming; 1]>::try_from(links) {
        Ok([link]) => single::open(link, layer, opener),
        Err(links) if links.is_empty() => {}
        Err(links) => batch::open(links, layer),
    }
}

/// The copied link, if there is nothing else on the clipboard.
fn copied_link() -> Option<String> {
    let text = Clipboard::text()?;
    let link = text.trim();
    (is_web_link(link) && !link.contains(char::is_whitespace)).then(|| link.to_owned())
}

/// Every web link in a text, each of them once.
fn links_in(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
        .map(|word| word.trim_matches([',', ';', '(', ')', '\'']))
        .filter(|word| is_web_link(word) && seen.insert(*word))
        .take(MAX_LINKS)
        .map(ToOwned::to_owned)
        .collect()
}

/// A callback for a window: it calls `action` as long as the state of the window exists.
fn calling<T: 'static>(state: &Rc<T>, action: impl Fn(&Rc<T>) + 'static) -> impl Fn() + 'static {
    let state = Rc::downgrade(state);
    move || {
        if let Some(state) = state.upgrade() {
            action(&state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_found_in_any_text() {
        let text = "See https://example.com/a.zip, (http://example.com/b.zip) and\n<a href=\"https://example.com/c.zip\">\
            https://example.com/a.zip;\tftp://example.com/d.zip example.com/e.zip magnet:?xt=urn:btih:0 'https://example.com/f?x=1'";
        assert_eq!(
            links_in(text),
            ["https://example.com/a.zip", "http://example.com/b.zip", "https://example.com/c.zip", "https://example.com/f?x=1"]
        );
        assert!(links_in("no links").is_empty());
    }

    #[test]
    fn a_long_list_is_cut_off() {
        let many: Vec<String> = (0..MAX_LINKS + 5).map(|number| format!("https://example.com/{number}")).collect();
        let links = links_in(&many.join("\n"));
        assert_eq!(links.len(), MAX_LINKS);
        assert_eq!(links[0], "https://example.com/0");
    }
}
