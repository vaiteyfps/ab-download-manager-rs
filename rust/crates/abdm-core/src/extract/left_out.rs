//! What is missing after an archive was extracted that is fine otherwise: links, and names that
//! cannot be created here.

/// So many letters of a name are shown.
const MAX_NAME: usize = 120;

/// Entries of an archive that were not extracted.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LeftOut {
    /// Links, and files with names that Windows does not allow.
    names: Vec<String>,
    /// How many files have names that `tar.exe` cannot read. It only knows the letters in the
    /// code page of this PC: on an English one no Persian or Japanese letters, for example.
    unreadable: usize,
}

impl LeftOut {
    /// Read what `tar.exe` wrote before it ended with an error. `None` if anything else was
    /// wrong than that it had to leave something out.
    pub(super) fn read(errors: &str) -> Option<Self> {
        let lines = errors.lines().map(str::trim).filter(|line| !line.is_empty());
        let complaints = lines.map(Complaint::read).collect::<Option<Vec<_>>>()?;
        if complaints.iter().all(|complaint| *complaint == Complaint::Summary) {
            return None;
        }
        let name = |complaint: &Complaint<'_>| if let Complaint::NotCreated(name) = complaint { Some((*name).to_owned()) } else { None };
        Some(Self {
            names: complaints.iter().filter_map(name).collect(),
            unreadable: complaints.iter().filter(|complaint| **complaint == Complaint::Unreadable).count(),
        })
    }

    /// Add things that were deleted after extracting.
    pub(super) fn add(&mut self, names: Vec<String>) {
        self.names.extend(names);
    }

    /// What is missing, for the user; `None` if nothing is.
    pub(super) fn describe(&self) -> Option<String> {
        let short = |name: &str| name.chars().take(MAX_NAME).collect::<String>();
        let names = match self.names.as_slice() {
            [] => None,
            [name] => Some(format!("{} (a link, or a name that Windows does not allow)", short(name))),
            [name, others @ ..] => Some(format!("{} and {} more (links, or names that Windows does not allow)", short(name), others.len())),
        };
        let unreadable = match self.unreadable {
            0 => None,
            1 => Some("1 file with letters in its name that Windows' tar.exe cannot read (File Explorer can)".to_owned()),
            count => Some(format!("{count} files with letters in their names that Windows' tar.exe cannot read (File Explorer can)")),
        };
        let missing: Vec<String> = [names, unreadable].into_iter().flatten().collect();
        (!missing.is_empty()).then(|| missing.join(", and "))
    }
}

/// One line of what `tar.exe` has to complain about.
#[derive(Debug, PartialEq, Eq)]
enum Complaint<'a> {
    /// There were errors. The lines before it say which.
    Summary,
    /// Something that does not keep a file from being extracted.
    Note,
    /// The name of an entry cannot be read, so it was left out.
    Unreadable,
    /// The entry with this name could not be created.
    NotCreated(&'a str),
}

impl<'a> Complaint<'a> {
    /// `None` if the archive or the disk is the problem.
    fn read(line: &'a str) -> Option<Self> {
        if let Some(text) = line.strip_prefix("tar.exe: ") {
            return match text {
                _ if text.starts_with("Error exit delayed") => Some(Self::Summary),
                _ if text.starts_with("Archive entry has empty or unreadable filename") => Some(Self::Unreadable),
                _ if text.starts_with("Removing leading") || text.ends_with("to current locale.") => Some(Self::Note),
                _ => None,
            };
        }
        // `<name>: Can't create '<path>': <reason>`
        let (name, reason) = [": Can't create '", ": Hard-link target '"].iter().find_map(|text| line.split_once(text))?;
        (!reason.ends_with("No space left on device")).then_some(Self::NotCreated(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "a/lib.so: Can't create '\\\\\\\\?\\\\C:\\\\out\\\\a\\\\lib.so': Invalid argument\r\n";
    const UNREADABLE: &str = "tar.exe: Archive entry has empty or unreadable filename ... skipping\r\n";
    const SUMMARY: &str = "tar.exe: Error exit delayed from previous errors\r\n";

    fn missing(errors: &[&str]) -> Option<String> {
        LeftOut::read(&errors.concat())?.describe()
    }

    #[test]
    fn what_is_missing_is_told() {
        assert_eq!(missing(&[LINK, SUMMARY]).unwrap(), "a/lib.so (a link, or a name that Windows does not allow)");
        assert_eq!(missing(&[LINK, LINK, LINK, SUMMARY]).unwrap(), "a/lib.so and 2 more (links, or names that Windows does not allow)");
        let both = missing(&[UNREADABLE, LINK, UNREADABLE, SUMMARY]).unwrap();
        assert!(both.starts_with("a/lib.so (") && both.contains("), and 2 files with letters in their names"), "{both}");
        assert!(missing(&[UNREADABLE, SUMMARY]).unwrap().starts_with("1 file with letters"));
        let harmless = "tar.exe: Pathname cannot be converted from UTF-8 to current locale.\r\n";
        assert_eq!(LeftOut::read(&[harmless, SUMMARY].concat()), Some(LeftOut::default()));
        assert_eq!(LeftOut::default().describe(), None);
    }

    #[test]
    fn other_failures_are_none_of_its_business() {
        for error in [
            "tar.exe: Truncated input file (needed 5 bytes, only 0 available)\r\n",
            "a.txt: ZIP bad CRC: 0x1 should be 0x2\r\n",
            "a.txt: Can't create '\\\\\\\\?\\\\C:\\\\a.txt': No space left on device\r\n",
        ] {
            assert_eq!(LeftOut::read(&[LINK, error, SUMMARY].concat()), None, "{error}");
        }
        assert_eq!((LeftOut::read(SUMMARY), LeftOut::read("")), (None, None), "nothing says why");
    }
}
