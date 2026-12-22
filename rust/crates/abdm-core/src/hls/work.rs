//! The work folder of a stream: one file for each of its pieces, until they are joined.
//!
//! The names of the files and of the note about the plan must not change: a stream that an
//! older version of the app has begun goes on with the pieces that are there.

use super::Track;
use super::playlist::{MediaPlaylist, Source};
use crate::model::StreamProgress;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

/// Says which stream the pieces belong to.
const PLAN_FILE: &str = "plan.txt";

/// Something to download into a file of its own: a segment, or what goes before segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Piece {
    /// One of [`MediaPlaylist::maps`].
    Map {
        /// The track it belongs to.
        track: usize,
        /// Its place in the playlist.
        index: usize,
    },
    /// One of [`MediaPlaylist::segments`].
    Segment {
        /// The track it belongs to.
        track: usize,
        /// Its place in the playlist.
        index: usize,
    },
}

impl Piece {
    /// Its file, which exists only when the piece is complete.
    pub(super) fn file(self, folder: &Path) -> PathBuf {
        folder.join(match self {
            Self::Map { track, index } => format!("t{track}-map{index}.seg"),
            Self::Segment { track, index } => format!("t{track}-{index:07}.seg"),
        })
    }

    /// Where it comes from. `tracks` are the ones it was made for.
    #[expect(clippy::indexing_slicing, reason = "pieces are made from the playlists of these tracks")]
    pub(super) fn source(self, tracks: &[Track]) -> &Source {
        match self {
            Self::Map { track, index } => &tracks[track].playlist.maps[index],
            Self::Segment { track, index } => &tracks[track].playlist.segments[index].source,
        }
    }
}

/// What is in a work folder.
#[derive(Debug, Default)]
pub(super) struct Inventory {
    /// The pieces that are not there yet.
    pub(super) missing: Vec<Piece>,
    /// How far the stream is.
    pub(super) progress: StreamProgress,
}

/// Get the work folder ready for these tracks, and look what is there already.
pub(super) fn open(folder: &Path, tracks: &[Track]) -> io::Result<Inventory> {
    std::fs::create_dir_all(folder)?;
    let (plan_file, plan) = (folder.join(PLAN_FILE), describe_plan(tracks));
    if std::fs::read(&plan_file).ok().as_deref() != Some(plan.as_bytes()) {
        // Another stream, or its playlist has changed: start over. A piece that stays would
        // end up in the middle of the wrong video.
        for entry in std::fs::read_dir(folder)? {
            std::fs::remove_file(entry?.path())?;
        }
        std::fs::write(&plan_file, &plan)?;
    }
    let mut inventory = Inventory::default();
    for piece in pieces(tracks) {
        inventory.progress.segments += 1;
        match std::fs::metadata(piece.file(folder)) {
            Ok(file) => {
                inventory.progress.segments_done += 1;
                inventory.progress.bytes += file.len();
            }
            Err(_) => inventory.missing.push(piece),
        }
    }
    Ok(inventory)
}

/// Every piece of the stream.
fn pieces(tracks: &[Track]) -> impl Iterator<Item = Piece> {
    tracks.iter().enumerate().flat_map(|(track, Track { playlist, .. })| {
        let maps = (0..playlist.maps.len()).map(move |index| Piece::Map { track, index });
        maps.chain((0..playlist.segments.len()).map(move |index| Piece::Segment { track, index }))
    })
}

/// The pieces of one track in the order they are joined in: a map goes before the first of the
/// segments that need it.
pub(super) fn in_order(track: usize, playlist: &MediaPlaylist) -> Vec<Piece> {
    let mut pieces = Vec::with_capacity(playlist.segments.len() + playlist.maps.len());
    let mut current = None;
    for (index, segment) in playlist.segments.iter().enumerate() {
        if let Some(map) = segment.map.filter(|map| current != Some(*map)) {
            pieces.push(Piece::Map { track, index: map });
            current = Some(map);
        }
        pieces.push(Piece::Segment { track, index });
    }
    pieces
}

/// The address (without its query, which often is a token that changes) and the number of
/// pieces of every track.
fn describe_plan(tracks: &[Track]) -> String {
    let mut plan = String::new();
    for Track { url, playlist, .. } in tracks {
        let mut url = url.clone();
        url.set_query(None);
        // Writing to a string cannot fail.
        let _ = writeln!(plan, "{url} {} {}", playlist.segments.len(), playlist.maps.len());
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::super::playlist::{Playlist, parse};
    use super::*;
    use url::Url;

    fn track(link: &str, playlist: &str) -> Track {
        let url = Url::parse(link).unwrap();
        let Playlist::Media(playlist) = parse(playlist, &url).unwrap() else { panic!("a master playlist") };
        Track { suffix: "", url, playlist }
    }

    /// Two segments, a new map, and two more.
    fn video(link: &str) -> Track {
        track(link, "#EXTM3U\n#EXT-X-MAP:URI=\"i0\"\ns0\ns1\n#EXT-X-MAP:URI=\"i1\"\ns2\ns3\n#EXT-X-ENDLIST\n")
    }

    #[test]
    fn the_names_are_those_of_older_versions() {
        let folder = Path::new("work");
        assert_eq!(Piece::Map { track: 0, index: 3 }.file(folder), folder.join("t0-map3.seg"));
        assert_eq!(Piece::Segment { track: 1, index: 12 }.file(folder), folder.join("t1-0000012.seg"));
        let tracks = [video("https://x.com/v.m3u8?token=1#a"), track("https://x.com/a.m3u8", "#EXTM3U\ns0\n")];
        assert_eq!(describe_plan(&tracks), "https://x.com/v.m3u8#a 4 2\nhttps://x.com/a.m3u8 1 0\n");
    }

    #[test]
    fn a_stream_goes_on_with_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(".abdm-hls-1");
        let first = open(&folder, &[video("https://x.com/v.m3u8?token=1")]).unwrap();
        assert_eq!(first.missing.len(), 6);
        assert_eq!(first.progress, StreamProgress { segments_done: 0, segments: 6, bytes: 0 });
        std::fs::write(folder.join("t0-map0.seg"), b"init").unwrap();
        std::fs::write(folder.join("t0-0000002.seg"), b"segment").unwrap();
        std::fs::write(folder.join("t0-0000003.part"), b"half").unwrap();

        let same = open(&folder, &[video("https://x.com/v.m3u8?token=2")]).unwrap();
        assert_eq!(same.progress, StreamProgress { segments_done: 2, segments: 6, bytes: 11 });
        let segment = |index| Piece::Segment { track: 0, index };
        assert_eq!(same.missing, [Piece::Map { track: 0, index: 1 }, segment(0), segment(1), segment(3)]);

        let other = open(&folder, &[video("https://x.com/other.m3u8")]).unwrap();
        assert_eq!(other.progress.segments_done, 0, "the pieces of another stream are not used");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "only the plan is left");
    }

    #[cfg(windows)]
    #[test]
    fn a_piece_of_another_stream_never_stays() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        open(dir.path(), &[video("https://x.com/v.m3u8")]).unwrap();
        let piece = dir.path().join("t0-map0.seg");
        std::fs::write(&piece, b"init").unwrap();
        let in_use = std::fs::OpenOptions::new().read(true).share_mode(0).open(&piece).unwrap();
        let other = [video("https://x.com/other.m3u8")];
        assert!(open(dir.path(), &other).is_err(), "another program keeps it");
        drop(in_use);
        assert_eq!(open(dir.path(), &other).unwrap().progress.segments_done, 0);
    }

    #[test]
    fn pieces_are_joined_in_order() {
        let track = video("https://x.com/v.m3u8");
        let sources: Vec<String> = in_order(0, &track.playlist)
            .into_iter()
            .map(|piece| piece.source(std::slice::from_ref(&track)).url.path().to_owned())
            .collect();
        assert_eq!(sources, ["/i0", "/s0", "/s1", "/i1", "/s2", "/s3"]);
    }
}
