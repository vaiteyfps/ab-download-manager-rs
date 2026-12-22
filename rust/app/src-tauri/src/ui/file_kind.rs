//! Which kind of file something is, by its name.

use super::generated::FileKind;
use abdm_core::{Category, DownloadKind, DownloadSnapshot};

const KINDS: [(FileKind, &[&str]); 6] = [
    (FileKind::Archive, &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab", "img"]),
    (FileKind::Program, &["exe", "msi", "msix", "appx", "apk", "jar", "dmg", "pkg", "deb", "rpm", "appimage"]),
    (FileKind::Video, &["mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "mpg", "mpeg", "ts", "3gp", "m3u8"]),
    (FileKind::Music, &["mp3", "flac", "wav", "aac", "ogg", "opus", "m4a", "wma", "aiff"]),
    (FileKind::Picture, &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "tif", "tiff", "heic", "avif", "ico", "psd"]),
    (FileKind::Document, &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "txt", "rtf", "csv", "epub", "md"]),
];

pub(super) fn of_name(name: &str) -> FileKind {
    name.rsplit_once('.').map_or(FileKind::Other, |(_, extension)| of_extension(extension))
}

fn of_extension(extension: &str) -> FileKind {
    let is_known = |known: &&str| known.eq_ignore_ascii_case(extension);
    KINDS.iter().find(|(_, extensions)| extensions.iter().any(is_known)).map_or(FileKind::Other, |(kind, _)| *kind)
}

pub(super) fn of_download(download: &DownloadSnapshot) -> FileKind {
    match (download.media_format, download.kind) {
        (Some(format), _) if format.is_audio() => FileKind::Music,
        (Some(_), _) | (None, DownloadKind::Hls | DownloadKind::Media) => FileKind::Video,
        (None, DownloadKind::Http) => of_name(&download.name),
    }
}

/// The kind that most files of a category are.
pub(super) fn of_category(category: &Category) -> FileKind {
    let count = |kind: FileKind| category.extensions.iter().filter(|extension| of_extension(extension) == kind).count();
    let best = KINDS.iter().map(|(kind, _)| (count(*kind), *kind)).max_by_key(|(count, _)| *count);
    best.filter(|(count, _)| *count > 0).map_or(FileKind::Other, |(_, kind)| kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;
    use abdm_core::Settings;
    use abdm_core::media::MediaFormat;

    #[test]
    fn names_have_a_kind() {
        for (name, kind) in [
            ("Firefox Installer.exe", FileKind::Program),
            ("a.MP4", FileKind::Video),
            ("song.tar.gz", FileKind::Archive),
            ("no extension", FileKind::Other),
            ("notes.xyz", FileKind::Other),
        ] {
            assert_eq!(of_name(name), kind, "{name}");
        }
    }

    #[test]
    fn videos_are_known_before_they_have_a_name() {
        let video = |format| DownloadSnapshot {
            name: "A talk. Part 1".into(),
            kind: DownloadKind::Media,
            media_format: Some(format),
            ..download()
        };
        assert_eq!(of_download(&video(MediaFormat::Best)), FileKind::Video);
        assert_eq!(of_download(&video(MediaFormat::Mp3)), FileKind::Music);
    }

    #[test]
    fn every_standard_category_has_a_kind() {
        let kinds: Vec<FileKind> = Settings::default().categories.iter().map(of_category).collect();
        assert!(!kinds.contains(&FileKind::Other), "{kinds:?}");
        assert_eq!(of_category(&Category::new("Mine", &["xyz"])), FileKind::Other);
    }
}
