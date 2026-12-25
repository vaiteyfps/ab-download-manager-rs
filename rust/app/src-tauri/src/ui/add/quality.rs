//! The qualities a video can be downloaded in.

use abdm_core::hls::HlsInfo;
use abdm_core::media::{MediaFormat, MediaInfo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Quality {
    /// How it is called in the list.
    pub(super) label: String,
    pub(super) source: Source,
}

/// What a quality means for the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Source {
    /// The best stream of a playlist, or the one with this address.
    Stream(Option<String>),
    /// A format of a video site.
    Site(MediaFormat),
}

impl Quality {
    fn new(label: impl Into<String>, source: Source) -> Self {
        Self { label: label.into(), source }
    }
}

/// The formats with a height, and their names.
const HEIGHTS: [(MediaFormat, &str); 6] = [
    (MediaFormat::P2160, "2160p (4K)"),
    (MediaFormat::P1440, "1440p (2K)"),
    (MediaFormat::P1080, "1080p (Full HD)"),
    (MediaFormat::P720, "720p (HD)"),
    (MediaFormat::P480, "480p"),
    (MediaFormat::P360, "360p"),
];

/// The qualities of a stream, if there is more than one.
pub(super) fn of_stream(stream: &HlsInfo) -> Vec<Quality> {
    if stream.variants.len() < 2 {
        return Vec::new();
    }
    let best = Quality::new("Best available", Source::Stream(None));
    let variants = stream.variants.iter().map(|variant| Quality::new(variant.label.as_str(), Source::Stream(Some(variant.uri.clone()))));
    std::iter::once(best).chain(variants).collect()
}

/// The qualities of a video on a page. The first one is the best.
pub(super) fn of_video(video: &MediaInfo) -> Vec<Quality> {
    let highest = highest(video);
    let best = highest.map_or_else(|| "Best quality".into(), |height| format!("Best quality ({height}p)"));
    let mut qualities = vec![Quality::new(best, Source::Site(MediaFormat::Best))];
    let is_there = |format: MediaFormat| format.height() <= highest;
    qualities
        .extend(HEIGHTS.iter().filter(|(format, _)| is_there(*format)).map(|(format, label)| Quality::new(*label, Source::Site(*format))));
    if video.has_audio || highest.is_some() {
        qualities.push(Quality::new("Audio only (M4A)", Source::Site(MediaFormat::Audio)));
        qualities.push(Quality::new("Audio only (MP3)", Source::Site(MediaFormat::Mp3)));
    }
    qualities
}

/// The lines of the best video there is.
pub(super) fn highest(video: &MediaInfo) -> Option<u32> {
    video.heights.iter().copied().max().filter(|height| *height > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use abdm_core::hls::VariantInfo;

    fn labels(qualities: &[Quality]) -> Vec<&str> {
        qualities.iter().map(|quality| quality.label.as_str()).collect()
    }

    #[test]
    fn streams_offer_their_variants() {
        let variant = |label: &str| VariantInfo { uri: format!("https://example.com/{label}"), label: label.into() };
        let variants = vec![variant("1080p")];
        let mut stream = HlsInfo { variants, duration_secs: None, container: "ts", encrypted: false, separate_sound: false };
        assert!(of_stream(&stream).is_empty(), "there is nothing to choose");
        stream.variants.push(variant("720p"));
        let qualities = of_stream(&stream);
        assert_eq!(labels(&qualities), ["Best available", "1080p", "720p"]);
        assert_eq!(qualities[0].source, Source::Stream(None));
        assert_eq!(qualities[2].source, Source::Stream(Some("https://example.com/720p".into())));
    }

    #[test]
    fn videos_offer_what_they_have() {
        let video = MediaInfo { heights: vec![720, 480, 144], ..MediaInfo::default() };
        let qualities = of_video(&video);
        assert_eq!(labels(&qualities), ["Best quality (720p)", "720p (HD)", "480p", "360p", "Audio only (M4A)", "Audio only (MP3)"]);
        assert_eq!(qualities[0].source, Source::Site(MediaFormat::Best));
        assert_eq!(qualities[1].source, Source::Site(MediaFormat::P720));
        // The size is not always known.
        assert_eq!(labels(&of_video(&MediaInfo::default())), ["Best quality"]);
        let sound = MediaInfo { has_audio: true, ..MediaInfo::default() };
        assert_eq!(labels(&of_video(&sound)), ["Best quality", "Audio only (M4A)", "Audio only (MP3)"]);
    }
}
