//! The icons. Each one is drawn once for each size it is shown in, and the picture is kept.

use super::generated::Glyph;
use slint::Image;
use std::cell::RefCell;
use std::collections::HashMap;

macro_rules! sources {
    ($($glyph:ident: $file:literal),* $(,)?) => {
        /// The drawing of an icon.
        fn source(glyph: Glyph) -> Option<&'static str> {
            match glyph {
                Glyph::None => None,
                $(Glyph::$glyph => Some(include_str!(concat!("../../ui/icons/", $file, ".svg"))),)*
            }
        }

        #[cfg(test)]
        const ALL: &[Glyph] = &[$(Glyph::$glyph),*];
    };
}

sources! {
    Alert: "alert",
    Archive: "archive",
    BoxOpen: "box-open",
    Calendar: "calendar",
    Check: "check",
    CheckCircle: "check-circle",
    ChevronDown: "chevron-down",
    ChevronLeft: "chevron-left",
    ChevronRight: "chevron-right",
    ChevronUp: "chevron-up",
    Clipboard: "clipboard",
    Clock: "clock",
    Close: "close",
    Copy: "copy",
    Document: "document",
    Download: "download",
    File: "file",
    Film: "film",
    Folder: "folder",
    Gauge: "gauge",
    Globe: "globe",
    Inbox: "inbox",
    Info: "info",
    Key: "key",
    Layers: "layers",
    Link: "link",
    List: "list",
    ListPlay: "list-play",
    ListStop: "list-stop",
    Logo: "logo",
    Monitor: "monitor",
    Moon: "moon",
    More: "more",
    Music: "music",
    Open: "open",
    Pause: "pause",
    Picture: "picture",
    Play: "play",
    Plus: "plus",
    Power: "power",
    Program: "program",
    Refresh: "refresh",
    Search: "search",
    Settings: "settings",
    Sliders: "sliders",
    Sparkle: "sparkle",
    Sun: "sun",
    Tag: "tag",
    Trash: "trash",
    TrashDone: "trash-done",
    Video: "video",
    CompactArchive: "abdm/archive",
    CompactCheck: "abdm/check",
    CompactChevronDown: "abdm/chevron-down",
    CompactChevronUp: "abdm/chevron-up",
    CompactClipboard: "abdm/clipboard",
    CompactCross: "abdm/cross",
    CompactDocument: "abdm/document",
    CompactDrag: "abdm/drag",
    CompactFile: "abdm/file",
    CompactFolder: "abdm/folder",
    CompactInfo: "abdm/info",
    CompactMusic: "abdm/music",
    CompactPause: "abdm/pause",
    CompactPicture: "abdm/picture",
    CompactProgram: "abdm/program",
    CompactQuestion: "abdm/question",
    CompactQueue: "abdm/queue",
    CompactRefresh: "abdm/refresh",
    CompactResume: "abdm/resume",
    CompactSettings: "abdm/settings",
    CompactVideo: "abdm/video",
}

thread_local! {
    static DRAWN: RefCell<HashMap<(Glyph, i32), Image>> = RefCell::default();
}

/// The picture of an icon, `size` physical pixels wide and high.
pub(super) fn image(glyph: Glyph, size: i32) -> Image {
    let Some(source) = source(glyph).filter(|_| size > 0) else { return Image::default() };
    DRAWN.with_borrow_mut(|drawn| drawn.entry((glyph, size)).or_insert_with(|| draw(source, size)).clone())
}

/// Draw an SVG picture. Slint would do that again each time the picture is shown, so it gets the
/// finished pixels.
fn draw(svg: &str, size: i32) -> Image {
    let sized = svg.replacen("<svg ", &format!("<svg width=\"{size}\" height=\"{size}\" "), 1);
    let picture =
        Image::load_from_svg_data(sized.as_bytes()).inspect_err(|e| tracing::error!("an icon is broken: {e}")).unwrap_or_default();
    picture.to_rgba8_premultiplied().map_or(picture, Image::from_rgba8_premultiplied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_can_be_drawn() {
        for &glyph in ALL {
            let picture = image(glyph, 24).to_rgba8_premultiplied().unwrap();
            assert_eq!((picture.width(), picture.height()), (24, 24), "{glyph:?}");
            assert!(picture.as_slice().iter().any(|pixel| pixel.a > 0), "{glyph:?} is empty");
        }
        assert_eq!(image(Glyph::None, 24).size().width, 0);
    }
}
