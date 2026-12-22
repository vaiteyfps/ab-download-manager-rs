//! Finding a name that is not taken.

use super::numbered;
use crate::sys;
use std::path::Path;

/// `name`, or else `name (1).ext`, `name (2).ext` and so on. A name is free when `folder` has
/// neither that file nor an unfinished download of it, and `taken` does not know it either.
pub fn unique_name(folder: &Path, name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let is_free = |name: &str| !taken(name) && !folder.join(name).exists() && !folder.join(format!("{name}.abdm-part")).exists();
    if is_free(name) {
        return name.to_owned();
    }
    (1..10_000).map(|number| numbered(name, number)).find(|name| is_free(name)).unwrap_or_else(|| numbered(name, sys::now_millis()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taken_names_get_a_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::write(dir.path().join("a (1).txt.abdm-part"), b"x").unwrap();
        assert_eq!(unique_name(dir.path(), "a.txt", &|_| false), "a (2).txt");
        assert_eq!(unique_name(dir.path(), "b.txt", &|name| name == "b.txt"), "b (1).txt");
        assert_eq!(unique_name(dir.path(), "c.txt", &|_| false), "c.txt");
        // Even when everything seems to be taken, there is an answer.
        assert!(unique_name(dir.path(), "d.txt", &|_| true).starts_with("d ("));
    }
}
