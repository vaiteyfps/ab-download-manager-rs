//! Where a new download goes: the name and the folder of its file. Both are filled in for the
//! user, until they choose themselves.

use abdm_core::{DownloadSnapshot, Settings, filename};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Most folders offered to choose from.
const MAX_SUGGESTIONS: usize = 20;

/// The name of the file: the best one that is known, or what the user has typed.
#[derive(Debug, Default)]
pub(super) struct Name {
    suggested: String,
    /// The suggestion comes from the server or the browser. Else it is a guess.
    is_certain: bool,
    typed: Option<String>,
}

impl Name {
    /// Suggest a name that the server may still replace.
    pub(super) fn guess(&mut self, name: String) {
        (self.suggested, self.is_certain) = (name, false);
    }

    /// Suggest the name that the file really has.
    pub(super) fn learn(&mut self, name: String) {
        (self.suggested, self.is_certain) = (name, true);
    }

    /// The user has typed this. What was suggested is nobody's choice.
    pub(super) fn edit(&mut self, text: &str) {
        self.typed = (text != self.suggested).then(|| text.to_owned());
    }

    /// The name to show, unless the user has typed one.
    pub(super) fn suggestion(&self) -> Option<&str> {
        self.typed.is_none().then_some(&self.suggested)
    }

    pub(super) fn current(&self) -> &str {
        self.typed.as_deref().unwrap_or(&self.suggested).trim()
    }

    /// The name to ask the engine for. `None` leaves it to the server.
    pub(super) fn requested(&self) -> Result<Option<String>, String> {
        match &self.typed {
            None => Ok(self.is_certain.then(|| self.suggested.clone())),
            Some(name) if name.trim().is_empty() => Err("Enter a name for the file.".into()),
            Some(name) => Ok(Some(name.trim().to_owned())),
        }
    }
}

/// The folder of the file: the automatic one for its name, or the one the user has chosen.
#[derive(Debug, Default)]
pub(super) struct Folder {
    automatic: PathBuf,
    chosen: Option<PathBuf>,
    /// The category of the file, while each category has its own folder.
    category: Option<String>,
}

impl Folder {
    /// The file has another name now.
    pub(super) fn follow(&mut self, name: &str, settings: &Settings) {
        self.automatic = settings.auto_folder_for(name);
        self.category = settings.category_of(name).filter(|_| settings.category_subfolders).map(|category| category.name.clone());
    }

    /// The user has typed or picked a folder. The automatic one is nobody's choice.
    pub(super) fn choose(&mut self, folder: &str) {
        let folder = Path::new(folder.trim());
        self.chosen = (!is_same(folder, &self.automatic)).then(|| folder.to_owned());
    }

    /// The folder to show, unless the user has chosen one.
    pub(super) fn suggestion(&self) -> Option<&Path> {
        self.chosen.is_none().then_some(&self.automatic)
    }

    /// The category whose files can go to the chosen folder from now on, and that folder.
    pub(super) fn to_remember(&self) -> Option<(&str, &Path)> {
        let folder = self.chosen.as_deref().filter(|folder| folder.is_absolute() && !is_same(folder, &self.automatic))?;
        Some((self.category.as_deref()?, folder))
    }

    /// The folder to ask the engine for. `None` leaves it to the engine, which can then follow the
    /// name the server gives.
    pub(super) fn requested(&self) -> Result<Option<PathBuf>, String> {
        self.chosen.as_deref().map(checked).transpose()
    }
}

/// A folder the user has typed must have a full path.
pub(super) fn checked(folder: &Path) -> Result<PathBuf, String> {
    if folder.is_absolute() { Ok(folder.to_owned()) } else { Err("The location needs a full path, like C:\\Downloads.".into()) }
}

/// Create a folder if it is not there yet, and try to write into it. If that does not work, the user
/// hears of it while the window with the choice is still open. This waits for the disk.
pub(super) fn make_ready(folder: &Path) -> Result<(), String> {
    let folder = &filename::validate_folder(folder).map_err(|e| e.to_string())?;
    let attempt = folder.join(format!(".abdm-{}", std::process::id()));
    let result = fs::create_dir_all(folder).and_then(|()| fs::write(&attempt, [])).and_then(|()| fs::remove_file(&attempt));
    result.map_err(|e| format!("This folder cannot be used: {e}"))
}

/// Folders to choose from: where the last downloads went, the download folder, and the folders of
/// the categories.
pub(super) fn suggestions(mut downloads: Vec<DownloadSnapshot>, settings: &Settings) -> Vec<String> {
    downloads.sort_unstable_by_key(|download| Reverse(download.date_added));
    let mut seen = HashSet::new();
    let recent = downloads.into_iter().map(|download| download.folder);
    recent
        .chain(settings.download_folders())
        .filter(|folder| !folder.as_os_str().is_empty() && seen.insert(comparable(folder)))
        .take(MAX_SUGGESTIONS)
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect()
}

fn is_same(one: &Path, other: &Path) -> bool {
    comparable(one) == comparable(other)
}

/// A path without the differences that do not matter to Windows.
fn comparable(path: &Path) -> PathBuf {
    path.components().map(|part| part.as_os_str().to_string_lossy().to_lowercase()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    fn settings() -> Settings {
        Settings { default_folder: r"C:\Downloads".into(), ..Settings::default() }
    }

    #[test]
    fn a_name_is_replaced_until_the_user_types_one() {
        let mut name = Name::default();
        name.guess("42".into());
        assert_eq!((name.current(), name.requested()), ("42", Ok(None)), "the server may know better");
        name.learn("report.pdf".into());
        assert_eq!((name.suggestion(), name.requested()), (Some("report.pdf"), Ok(Some("report.pdf".into()))));
        name.edit(" mine.pdf ");
        name.learn("other.pdf".into());
        assert_eq!((name.suggestion(), name.current(), name.requested()), (None, "mine.pdf", Ok(Some("mine.pdf".into()))));
        name.edit(" ");
        assert!(name.requested().is_err());
        // Typing what is suggested anyway gives it back.
        name.edit("other.pdf");
        name.learn("third.pdf".into());
        assert_eq!(name.suggestion(), Some("third.pdf"));
    }

    #[test]
    fn the_folder_follows_the_name() {
        let mut folder = Folder::default();
        for (name, expected) in
            [("a.mkv", r"C:\Downloads\Video"), ("a.zip", r"C:\Downloads\Compressed"), ("a.unknown", r"C:\Downloads"), ("", r"C:\Downloads")]
        {
            folder.follow(name, &settings());
            assert_eq!(folder.suggestion(), Some(Path::new(expected)), "{name}");
            assert_eq!(folder.requested(), Ok(None), "the engine finds it again");
            assert_eq!(folder.to_remember(), None);
        }
    }

    #[test]
    fn a_chosen_folder_stays_and_can_be_remembered() {
        let mut folder = Folder::default();
        folder.follow("a.mkv", &settings());
        folder.choose(r" D:\Films ");
        assert_eq!(folder.suggestion(), None);
        assert_eq!(folder.requested(), Ok(Some(r"D:\Films".into())));
        assert_eq!(folder.to_remember(), Some(("Video", Path::new(r"D:\Films"))));
        // It stays when the name changes. Then it would be remembered for the new category.
        folder.follow("a.zip", &settings());
        assert_eq!(folder.requested(), Ok(Some(r"D:\Films".into())));
        assert_eq!(folder.to_remember(), Some(("Compressed", Path::new(r"D:\Films"))));
        folder.follow("a.unknown", &settings());
        assert_eq!(folder.to_remember(), None, "there is no category");
    }

    #[test]
    fn choosing_the_automatic_folder_is_no_choice() {
        let mut folder = Folder::default();
        folder.follow("a.mkv", &settings());
        folder.choose(r"D:\Films");
        folder.choose("c:/downloads/VIDEO/");
        assert_eq!(folder.suggestion(), Some(Path::new(r"C:\Downloads\Video")));
        assert_eq!(folder.to_remember(), None);
    }

    #[test]
    fn half_a_path_is_not_accepted() {
        let mut folder = Folder::default();
        folder.follow("a.mkv", &settings());
        for text in ["", "Films", r"\Films", "C:Films"] {
            folder.choose(text);
            assert!(folder.requested().is_err() && folder.to_remember().is_none(), "{text}");
        }
    }

    #[test]
    fn a_folder_is_tried_out() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("new").join("Films");
        make_ready(&folder).unwrap();
        assert_eq!(folder.read_dir().unwrap().count(), 0, "nothing is left in it");
        let file = folder.join("file");
        fs::write(&file, b"x").unwrap();
        for wrong in [file.clone(), file.join("Films"), dir.path().join("a<b")] {
            assert!(make_ready(&wrong).unwrap_err().starts_with("This folder cannot be used: "), "{}", wrong.display());
        }
    }

    #[test]
    fn nothing_is_remembered_while_downloads_are_not_sorted() {
        let unsorted = Settings { category_subfolders: false, ..settings() };
        let mut folder = Folder::default();
        folder.follow("a.mkv", &unsorted);
        assert_eq!(folder.suggestion(), Some(Path::new(r"C:\Downloads")));
        folder.choose(r"D:\Films");
        assert_eq!(folder.to_remember(), None);
    }

    #[test]
    fn folders_are_offered_once_with_the_last_one_first() {
        let to = |folder: &str, date_added| DownloadSnapshot { folder: folder.into(), date_added, ..download() };
        let folders = suggestions(vec![to(r"D:\Old", 1), to(r"D:\New", 3), to(r"d:\old\", 2), to("", 4)], &settings());
        assert_eq!(folders[..3], [r"D:\New", r"d:\old\", r"C:\Downloads"]);
        assert_eq!(folders.len(), 3 + settings().categories.len());

        let many = (0..100).map(|number| to(&format!(r"D:\{number}"), number)).collect();
        assert_eq!(suggestions(many, &settings()).len(), MAX_SUGGESTIONS);
    }
}
