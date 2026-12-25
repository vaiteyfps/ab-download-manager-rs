//! Reading playlists (RFC 8216).

use super::crypt::Block;
use super::{error, extension};
use crate::Result;
use crate::http::validate_link;
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

const MAX_VARIANTS: usize = 500;
const MAX_SEGMENTS: usize = 200_000;
/// How the names of codecs for sound begin.
const SOUND_CODECS: [&str; 8] = ["mp4a", "ac-3", "ec-3", "ac-4", "opus", "flac", "alac", "mp3"];
/// All addresses together. Each line can be a short one relative to that of the playlist, so a small
/// playlist can become a lot of memory.
const MAX_ADDRESS_BYTES: usize = 32 * 1024 * 1024;

/// A playlist is one of two kinds.
#[derive(Debug, PartialEq)]
pub(super) enum Playlist {
    /// The qualities on offer (at least one), and sound that comes separately from them.
    Master {
        /// The qualities.
        variants: Vec<Variant>,
        /// The sound.
        audio: Vec<Rendition>,
    },
    /// The segments of one quality.
    Media(MediaPlaylist),
}

/// One quality of a stream.
#[derive(Debug, PartialEq)]
pub(super) struct Variant {
    /// Its media playlist.
    pub(super) url: Url,
    /// Bits per second.
    pub(super) bandwidth: u64,
    /// Like `1920x1080`.
    pub(super) resolution: Option<String>,
    /// The group its sound is in; `None` = in the video itself.
    pub(super) audio_group: Option<String>,
    /// Some streams also offer their sound alone.
    pub(super) has_picture: bool,
}

/// The sound for some of the qualities, for example in one language.
#[derive(Debug, PartialEq)]
pub(super) struct Rendition {
    /// The group it belongs to, which variants name.
    pub(super) group: String,
    /// Its media playlist; `None` = it is in the video itself.
    pub(super) url: Option<Url>,
    /// To be taken unless the user prefers another one, like another language.
    pub(super) default: bool,
}

/// The segments of one quality, in order (at least one).
#[derive(Debug, Default, PartialEq)]
pub(super) struct MediaPlaylist {
    /// The segments.
    pub(super) segments: Vec<Segment>,
    /// What players must read before they understand the segments (`EXT-X-MAP`).
    pub(super) maps: Vec<Source>,
    /// No segments will be added any more: this is not a live stream.
    pub(super) ended: bool,
}

impl MediaPlaylist {
    /// Its length in seconds.
    pub(super) fn duration(&self) -> f64 {
        self.segments.iter().map(|segment| segment.duration).sum()
    }

    /// Whether any segment is encrypted.
    pub(super) fn is_encrypted(&self) -> bool {
        self.segments.iter().any(|segment| segment.source.encryption.is_some())
    }

    /// The extension of the joined file: `mp4` for fragmented MP4, `aac` or `mp3` for sound
    /// without a container, else `ts` (MPEG-TS).
    pub(super) fn container(&self) -> &'static str {
        if !self.maps.is_empty() {
            return "mp4";
        }
        let first = self.segments.first().and_then(|segment| extension(&segment.source.url));
        match first.as_deref() {
            Some("m4s" | "mp4" | "cmfv") => "mp4",
            Some("aac") => "aac",
            Some("mp3") => "mp3",
            _ => "ts",
        }
    }
}

/// A few seconds of video.
#[derive(Debug, PartialEq)]
pub(super) struct Segment {
    /// Where it is.
    pub(super) source: Source,
    /// Its length in seconds.
    pub(super) duration: f64,
    /// Which of [`MediaPlaylist::maps`] goes before it.
    pub(super) map: Option<usize>,
}

/// Bytes on a server.
#[derive(Debug, PartialEq)]
pub(super) struct Source {
    /// The address of the file they are in.
    pub(super) url: Url,
    /// Where in the file they are; `None` = all of it.
    pub(super) range: Option<ByteRange>,
    /// How to decrypt them, if they are encrypted.
    pub(super) encryption: Option<Encryption>,
}

/// How a segment is encrypted (with AES-128; anything else is refused).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Encryption {
    /// Where the key is.
    pub(super) key_url: Arc<Url>,
    /// The value that encryption starts with.
    pub(super) iv: Block,
}

/// Some of the bytes of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ByteRange {
    start: u64,
    length: u64,
}

impl ByteRange {
    /// Its end has to be a position that a file can have, too.
    fn new(start: u64, length: u64) -> Result<Self> {
        match start.checked_add(length) {
            Some(end) if i64::try_from(end).is_ok() => Ok(Self { start, length }),
            _ => Err(error("invalid byte range")),
        }
    }

    /// The first byte.
    pub(super) fn start(self) -> u64 {
        self.start
    }

    /// The position after the last byte.
    pub(super) fn end(self) -> u64 {
        self.start + self.length
    }

    /// The last byte, to ask a server for (it cannot be asked for nothing).
    pub(super) fn last(self) -> u64 {
        self.start + self.length.max(1) - 1
    }

    /// What of `chunk`, which begins at `position` of the file, is in this range.
    pub(super) fn cut(self, chunk: &[u8], position: u64) -> &[u8] {
        let index = |at: u64| at.saturating_sub(position).min(chunk.len() as u64) as usize;
        chunk.get(index(self.start)..index(self.end())).unwrap_or_default()
    }
}

/// Read a playlist that came from `base`; the addresses in it are relative to that.
pub(super) fn parse(text: &str, base: &Url) -> Result<Playlist> {
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|line| !line.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(error("not an HLS playlist"));
    }
    let mut parser = Parser::new(base);
    for line in lines {
        match line.strip_prefix('#') {
            Some(tag) => {
                let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
                parser.tag(name, value)?;
            }
            None => parser.address(line)?,
        }
        if parser.address_bytes > MAX_ADDRESS_BYTES {
            return Err(error("the addresses in the playlist are too long"));
        }
    }
    parser.finish()
}

/// What has been read of a playlist so far.
struct Parser<'a> {
    base: &'a Url,
    variants: Vec<Variant>,
    audio: Vec<Rendition>,
    media: MediaPlaylist,

    // Tags for the next address.
    variant: Option<Attributes<'a>>,
    duration: f64,
    range: Option<RangeTag>,
    /// The server does not have the segment.
    gap: bool,

    // Tags for every address after them.
    /// The number of the first segment.
    sequence: u64,
    key: Option<Key>,
    map: Option<usize>,

    /// Where the last range in each file ended: one without a start goes on from there.
    range_ends: HashMap<Url, u64>,
    /// The length of all addresses so far.
    address_bytes: usize,
}

impl<'a> Parser<'a> {
    fn new(base: &'a Url) -> Self {
        Self {
            base,
            variants: Vec::new(),
            audio: Vec::new(),
            media: MediaPlaylist::default(),
            variant: None,
            duration: 0.0,
            range: None,
            gap: false,
            sequence: 0,
            key: None,
            map: None,
            range_ends: HashMap::new(),
            address_bytes: 0,
        }
    }

    fn resolve(&mut self, link: &str) -> Result<Url> {
        let url = resolve(self.base, link)?;
        self.address_bytes += url.as_str().len();
        Ok(url)
    }

    fn tag(&mut self, name: &str, value: &'a str) -> Result<()> {
        match name {
            "EXT-X-STREAM-INF" => self.variant = Some(Attributes::parse(value)),
            "EXT-X-MEDIA" => self.add_rendition(&Attributes::parse(value))?,
            "EXT-X-MEDIA-SEQUENCE" => self.sequence = value.trim().parse().unwrap_or(0),
            "EXT-X-KEY" => self.key = Key::parse(&Attributes::parse(value), |link| self.resolve(link))?,
            "EXT-X-MAP" => self.add_map(&Attributes::parse(value))?,
            "EXTINF" => self.duration = parse_duration(value),
            "EXT-X-BYTERANGE" => self.range = RangeTag::parse(value),
            "EXT-X-GAP" => self.gap = true,
            "EXT-X-ENDLIST" => self.media.ended = true,
            // Such a list never changes, even if it does not say that it has ended.
            "EXT-X-PLAYLIST-TYPE" => self.media.ended |= value.trim() == "VOD",
            // Tags that do not matter here, and comments.
            _ => {}
        }
        Ok(())
    }

    /// A line that is not a tag is the address of a variant or a segment.
    fn address(&mut self, link: &str) -> Result<()> {
        match self.variant.take() {
            Some(attributes) => self.add_variant(link, &attributes),
            None => self.add_segment(link),
        }
    }

    fn add_variant(&mut self, link: &str, attributes: &Attributes<'_>) -> Result<()> {
        if self.variants.len() >= MAX_VARIANTS {
            return Err(error("too many variants"));
        }
        let url = self.resolve(link)?;
        self.variants.push(Variant {
            url,
            bandwidth: attributes.get("BANDWIDTH").and_then(|value| value.parse().ok()).unwrap_or(0),
            resolution: attributes.get("RESOLUTION").map(str::to_owned),
            audio_group: attributes.get("AUDIO").map(str::to_owned),
            has_picture: attributes.get("RESOLUTION").is_some() || !attributes.get("CODECS").is_some_and(is_sound),
        });
        Ok(())
    }

    fn add_rendition(&mut self, attributes: &Attributes<'_>) -> Result<()> {
        if attributes.get("TYPE") != Some("AUDIO") {
            return Ok(());
        }
        if self.audio.len() >= MAX_VARIANTS {
            return Err(error("too many variants"));
        }
        let url = attributes.get("URI").map(|link| self.resolve(link)).transpose()?;
        self.audio.push(Rendition {
            group: attributes.get("GROUP-ID").unwrap_or_default().to_owned(),
            url,
            default: attributes.get("DEFAULT") == Some("YES"),
        });
        Ok(())
    }

    fn add_map(&mut self, attributes: &Attributes<'_>) -> Result<()> {
        if self.media.maps.len() >= MAX_SEGMENTS {
            return Err(error("too many segments"));
        }
        let link = attributes.get("URI").ok_or_else(|| error("EXT-X-MAP without URI"))?;
        let range = attributes.get("BYTERANGE").and_then(RangeTag::parse);
        let url = self.resolve(link)?;
        self.map = Some(self.media.maps.len());
        self.media.maps.push(Source {
            url,
            range: range.map(|range| ByteRange::new(range.start.unwrap_or(0), range.length)).transpose()?,
            encryption: self.key.as_ref().map(|key| key.encryption(0)),
        });
        Ok(())
    }

    fn add_segment(&mut self, link: &str) -> Result<()> {
        if self.media.segments.len() >= MAX_SEGMENTS {
            return Err(error("too many segments"));
        }
        if std::mem::take(&mut self.gap) {
            // There is nothing to fetch, but it has a number like the others.
            self.sequence = self.sequence.wrapping_add(1);
            (self.duration, self.range) = (0.0, None);
            return Ok(());
        }
        let url = self.resolve(link)?;
        let range = match self.range.take() {
            Some(range) => {
                let start = range.start.or_else(|| self.range_ends.get(&url).copied()).unwrap_or(0);
                let range = ByteRange::new(start, range.length)?;
                self.range_ends.insert(url.clone(), range.end());
                Some(range)
            }
            None => None,
        };
        let sequence = self.sequence.wrapping_add(self.media.segments.len() as u64);
        let encryption = self.key.as_ref().map(|key| key.encryption(sequence));
        self.media.segments.push(Segment {
            source: Source { url, range, encryption },
            duration: std::mem::take(&mut self.duration),
            map: self.map,
        });
        Ok(())
    }

    fn finish(self) -> Result<Playlist> {
        if !self.variants.is_empty() {
            Ok(Playlist::Master { variants: self.variants, audio: self.audio })
        } else if !self.media.segments.is_empty() {
            Ok(Playlist::Media(self.media))
        } else {
            Err(error("the playlist has no segments"))
        }
    }
}

/// Whether codecs, like `avc1.4d401e,mp4a.40.2`, are only for sound.
fn is_sound(codecs: &str) -> bool {
    let codecs = codecs.to_ascii_lowercase();
    codecs.split(',').all(|codec| SOUND_CODECS.iter().any(|sound| codec.trim().starts_with(sound)))
}

/// The values of a tag: `KEY=VALUE,KEY="quoted, value"`.
struct Attributes<'a>(HashMap<String, &'a str>);

impl<'a> Attributes<'a> {
    fn parse(list: &'a str) -> Self {
        let mut attributes = HashMap::new();
        let mut rest = list.trim();
        while let Some((name, after)) = rest.split_once('=') {
            let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
                let (value, next) = quoted.split_once('"').unwrap_or((quoted, ""));
                (value, next.trim_start_matches(','))
            } else {
                let (value, next) = after.split_once(',').unwrap_or((after, ""));
                (value.trim(), next)
            };
            attributes.insert(name.trim().to_ascii_uppercase(), value);
            rest = next.trim_start();
        }
        Self(attributes)
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.0.get(name).copied()
    }
}

/// `<length>` or `<length>@<start>`.
#[derive(Clone, Copy)]
struct RangeTag {
    length: u64,
    start: Option<u64>,
}

impl RangeTag {
    fn parse(text: &str) -> Option<Self> {
        let number = |text: &str| text.trim().parse().ok();
        match text.split_once('@') {
            Some((length, start)) => Some(Self { length: number(length)?, start: Some(number(start)?) }),
            None => Some(Self { length: number(text)?, start: None }),
        }
    }
}

/// The key for the segments that follow.
struct Key {
    url: Arc<Url>,
    iv: Option<Block>,
}

impl Key {
    /// `None` = the segments that follow are not encrypted. `resolve` finds the full address of the
    /// key.
    fn parse(attributes: &Attributes<'_>, resolve: impl FnOnce(&str) -> Result<Url>) -> Result<Option<Self>> {
        let drm = || error("this stream is DRM-protected and cannot be downloaded");
        match attributes.get("METHOD").unwrap_or("NONE") {
            "NONE" => Ok(None),
            "AES-128" if attributes.get("KEYFORMAT").is_some_and(|format| format != "identity") => Err(drm()),
            "AES-128" => {
                let link = attributes.get("URI").ok_or_else(|| error("encryption key has no URI"))?;
                let url = Arc::new(resolve(link).map_err(|_| drm())?);
                let iv = attributes.get("IV").map(parse_iv).transpose()?;
                Ok(Some(Self { url, iv }))
            }
            _ => Err(error("this stream is DRM-protected (SAMPLE-AES) and cannot be downloaded")),
        }
    }

    /// For the segment with this number, which is what encryption starts with unless the
    /// playlist says otherwise.
    fn encryption(&self, sequence: u64) -> Encryption {
        Encryption { key_url: Arc::clone(&self.url), iv: self.iv.unwrap_or_else(|| u128::from(sequence).to_be_bytes()) }
    }
}

/// `0x` and up to 32 hexadecimal digits.
fn parse_iv(text: &str) -> Result<Block> {
    let digits = text.trim().trim_start_matches("0x").trim_start_matches("0X");
    let bytes = hex::decode(format!("{digits:0>32}")).map_err(|_| error("invalid key IV"))?;
    bytes.try_into().map_err(|_| error("invalid key IV length"))
}

/// `<seconds>` or `<seconds>,<title>`.
fn parse_duration(text: &str) -> f64 {
    let seconds = text.split(',').next().unwrap_or_default().trim().parse::<f64>().ok();
    seconds.filter(|seconds| seconds.is_finite() && *seconds >= 0.0).unwrap_or(0.0)
}

/// The full address of `link`, which has to lead to a web server (never to a file on this PC).
fn resolve(base: &Url, link: &str) -> Result<Url> {
    let url = base.join(link.trim()).map_err(|e| error(format!("bad URL {link:?}: {e}")))?;
    validate_link(url.as_str()).map_err(|_| error(format!("unsupported URL in playlist: {}", url.scheme())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/video/master.m3u8?token=1").unwrap()
    }

    fn media(text: &str) -> MediaPlaylist {
        match parse(text, &base()).unwrap() {
            Playlist::Media(playlist) => playlist,
            Playlist::Master { .. } => panic!("a master playlist"),
        }
    }

    fn refusal(text: &str) -> String {
        parse(text, &base()).unwrap_err().to_string()
    }

    #[test]
    fn master_playlists() {
        let text = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English, US\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"in video\",NAME=\"English\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"sub\",URI=\"en.vtt\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\"\nlow/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\nhttps://other.example.net/hi.m3u8\n";
        let Playlist::Master { variants, audio } = parse(text, &base()).unwrap() else { panic!("a media playlist") };
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].url.as_str(), "https://cdn.example.com/video/low/index.m3u8");
        assert_eq!((variants[0].bandwidth, variants[0].resolution.as_deref()), (800_000, Some("640x360")));
        assert_eq!((variants[0].audio_group.as_deref(), variants[1].audio_group.as_deref()), (None, Some("aud")));
        assert_eq!(audio.len(), 2, "only sound");
        assert_eq!((audio[0].group.as_str(), audio[0].default), ("aud", true));
        assert_eq!(audio[0].url.as_ref().unwrap().as_str(), "https://cdn.example.com/video/audio/en.m3u8");
        assert_eq!((audio[1].group.as_str(), audio[1].url.as_ref()), ("in video", None));
    }

    #[test]
    fn some_variants_have_no_picture() {
        let has_picture = |attributes: &str| {
            let text = format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1{attributes}\na.m3u8\n");
            let Playlist::Master { variants, .. } = parse(&text, &base()).unwrap() else { panic!("a media playlist") };
            variants[0].has_picture
        };
        assert!(!has_picture(",CODECS=\"mp4a.40.2\"") && !has_picture(",CODECS=\"mp4a.40.2, Opus\""));
        assert!(has_picture("") && has_picture(",CODECS=\"\"") && has_picture(",CODECS=\"avc1.4d401e,mp4a.40.2\""));
        assert!(has_picture(",CODECS=\"mp4a.40.2\",RESOLUTION=640x360"), "the list of codecs is not complete");
    }

    #[test]
    fn segments_that_the_server_does_not_have() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n\
            #EXTINF:4,\na.ts\n#EXTINF:4,\n#EXT-X-GAP\nb.ts\n#EXTINF:4,\nc.ts\n",
        );
        let numbers: Vec<u128> =
            playlist.segments.iter().map(|segment| u128::from_be_bytes(segment.source.encryption.as_ref().unwrap().iv)).collect();
        assert_eq!(numbers, [5, 7], "the others keep their numbers, which the encryption needs");
        assert!((playlist.duration() - 8.0).abs() < 1e-9);
        assert!(playlist.ended, "it says that it is complete, although it has no end");
    }

    #[test]
    fn media_playlists_with_keys_ranges_and_maps() {
        let playlist = media(
            "\u{feff}#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n\
            #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x000102030405060708090a0b0c0d0e0f\n\
            #EXTINF:6.0,\n#EXT-X-BYTERANGE:1000@720\nmain.mp4\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
            #EXTINF:4.5,title\n#EXT-X-BYTERANGE:500\nmain.mp4\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nseg3.m4s\n#EXT-X-ENDLIST\n",
        );
        let [first, second, third] = playlist.segments.as_slice() else { panic!("not three segments") };
        assert_eq!(playlist.maps, [Source { url: base().join("init.mp4").unwrap(), range: ByteRange::new(0, 720).ok(), encryption: None }]);
        assert_eq!((first.map, third.map), (Some(0), Some(0)));
        assert_eq!(first.source.range, ByteRange::new(720, 1000).ok());
        assert_eq!(second.source.range, ByteRange::new(1720, 500).ok(), "goes on after the range before it");
        assert_eq!(third.source.range, None);
        let iv = |segment: &Segment| segment.source.encryption.as_ref().map(|encryption| encryption.iv);
        assert_eq!(iv(first), Some(std::array::from_fn(|i| i as u8)));
        assert_eq!(iv(second), Some(8u128.to_be_bytes()), "the number of the segment");
        assert_eq!(iv(third), None);
        assert!(playlist.ended && playlist.is_encrypted());
        assert_eq!(playlist.container(), "mp4");
        assert!((playlist.duration() - 12.5).abs() < 1e-9);
    }

    #[test]
    fn containers() {
        let container = |segment: &str| media(&format!("#EXTM3U\n#EXTINF:1,\n{segment}\n")).container();
        assert_eq!(container("a.ts"), "ts");
        assert_eq!(container("a.aac?x=.mp4"), "aac");
        assert_eq!(container("a.mp3"), "mp3");
        assert_eq!(container("a.M4S?token=1"), "mp4");
        assert_eq!(container("a.cmfv"), "mp4");
    }

    #[test]
    fn impossible_ranges_are_refused() {
        let max = u64::MAX;
        for bad in [
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:2@{max}\na.ts\n"),
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:{max}@{max}\na.ts\n"),
            format!("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:9@0\na.ts\n#EXTINF:1,\n#EXT-X-BYTERANGE:{max}\na.ts\n"),
            format!("#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"5@{max}\"\n#EXTINF:1,\na.ts\n"),
        ] {
            assert_eq!(refusal(&bad), "invalid byte range", "{bad}");
        }
        // A huge number for a segment is fine: it only starts over.
        assert!(parse(&format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{max}\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n"), &base()).is_ok());
    }

    #[test]
    fn ranges_are_cut_out_of_a_whole_file() {
        let range = ByteRange::new(5, 4).unwrap();
        assert_eq!((range.start(), range.last(), range.end()), (5, 8, 9));
        assert_eq!(ByteRange::new(5, 0).unwrap().last(), 5);
        // The file "0123456789abcdef", in pieces of 3 bytes.
        let cut: Vec<u8> =
            b"0123456789abcdef".chunks(3).enumerate().flat_map(|(i, chunk)| range.cut(chunk, i as u64 * 3).to_vec()).collect();
        assert_eq!(cut, b"5678");
        assert_eq!(range.cut(b"0123456789", 0), b"5678");
        assert!(range.cut(b"0123", 0).is_empty() && range.cut(b"9ab", 9).is_empty());
    }

    #[test]
    fn drm_is_refused() {
        for key in [
            "METHOD=SAMPLE-AES,URI=\"skd://x\"",
            "METHOD=AES-128,URI=\"https://k/\",KEYFORMAT=\"com.widevine\"",
            "METHOD=AES-128,URI=\"skd://x\"",
        ] {
            let text = refusal(&format!("#EXTM3U\n#EXT-X-KEY:{key}\n#EXTINF:1,\na.ts\n"));
            assert!(text.contains("DRM"), "{key}: {text}");
        }
        let bad_iv = |iv: &str| refusal(&format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV={iv}\n#EXTINF:1,\na.ts\n"));
        assert_eq!(bad_iv("0xzz"), "invalid key IV");
        assert_eq!(bad_iv(&format!("0x{}", "0".repeat(34))), "invalid key IV length");
    }

    #[test]
    fn what_is_no_playlist_is_refused() {
        assert_eq!(refusal("<html>"), "not an HLS playlist");
        assert_eq!(refusal(""), "not an HLS playlist");
        assert_eq!(refusal("#EXTM3U\n"), "the playlist has no segments");
        for link in ["file:///C:/Windows/win.ini", "ftp://x.com/a.ts"] {
            assert!(refusal(&format!("#EXTM3U\n#EXTINF:1,\n{link}\n")).contains("unsupported URL"), "{link}");
        }
    }

    #[test]
    fn counts_are_limited() {
        let list = |line: &str, count: usize| format!("#EXTM3U\n{}", line.repeat(count));
        let variant = "#EXT-X-STREAM-INF:BANDWIDTH=1\na.m3u8\n";
        assert!(parse(&list(variant, MAX_VARIANTS), &base()).is_ok());
        assert_eq!(refusal(&list(variant, MAX_VARIANTS + 1)), "too many variants");
        assert_eq!(refusal(&list("#EXT-X-MEDIA:TYPE=AUDIO,URI=a\n", MAX_VARIANTS + 1)), "too many variants");
        assert_eq!(refusal(&list("a\n", MAX_SEGMENTS + 1)), "too many segments");
        assert_eq!(refusal(&list("#EXT-X-MAP:URI=a\n", MAX_SEGMENTS + 1)), "too many segments");
    }

    #[test]
    fn a_small_playlist_does_not_need_much_memory() {
        let base = Url::parse(&format!("https://x.com/{}/v.m3u8", "a".repeat(60_000))).unwrap();
        let list = |line: &str, count: usize| parse(&format!("#EXTM3U\n{}", line.repeat(count)), &base);
        assert!(list("b\n", 100).is_ok());
        for line in ["b\n", "#EXT-X-KEY:METHOD=AES-128,URI=k\nb\n"] {
            assert_eq!(list(line, 600).unwrap_err().to_string(), "the addresses in the playlist are too long");
        }
    }

    #[test]
    fn live_streams_have_no_end() {
        assert!(!media("#EXTM3U\n#EXTINF:1,\na.ts\n").ended);
    }

    #[test]
    fn attributes() {
        let attributes = Attributes::parse("BANDWIDTH=1 ,name=\"a, b\",URI=\"x.m3u8\", DEFAULT=YES");
        assert_eq!(attributes.get("BANDWIDTH"), Some("1"));
        assert_eq!(attributes.get("NAME"), Some("a, b"));
        assert_eq!(attributes.get("URI"), Some("x.m3u8"));
        assert_eq!(attributes.get("DEFAULT"), Some("YES"));
        assert_eq!(attributes.get("AUDIO"), None);
        assert_eq!(Attributes::parse("URI=\"never closed").get("URI"), Some("never closed"));
        assert!(Attributes::parse("no value").0.is_empty());
    }
}
