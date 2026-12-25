//! Finding the web links in a text: in a list, in a sentence, or in what was copied from a page.

use crate::incoming::is_web_link;

/// What can stand between two links instead of a space.
const BETWEEN: [char; 9] = [',', ';', '|', '(', ')', '[', ']', '{', '}'];

/// Every web link in a text, in their order.
pub(super) fn in_text(text: &str) -> impl Iterator<Item = &str> {
    text.lines().flat_map(|line| with_spaces(line).map_or_else(|| in_line(line), |link| vec![link])).filter(|link| is_web_link(link))
}

/// A line that is nothing but the link to a file with spaces in its name. They do not belong into
/// a link, but some lists have them.
fn with_spaces(line: &str) -> Option<&str> {
    let line = line.trim();
    let (first_word, _) = line.split_once(char::is_whitespace)?;
    let is_one_link = is_web_link(first_word) && line.matches("://").count() == 1;
    (is_one_link && !ends_like_a_file(first_word) && ends_like_a_file(line)).then_some(line)
}

fn ends_like_a_file(text: &str) -> bool {
    let name = text.rsplit('/').next().unwrap_or_default();
    let is_extension = |end: &str| (1..=5).contains(&end.len()) && end.bytes().all(|byte| byte.is_ascii_alphanumeric());
    name.rsplit_once('.').is_some_and(|(_, end)| is_extension(end))
}

fn in_line(line: &str) -> Vec<&str> {
    line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>')).flat_map(in_word).collect()
}

/// The links in a text without spaces. One inside of another
/// (`https://a.example/?to=https://b.example`) belongs to it.
fn in_word(word: &str) -> Vec<&str> {
    let lower = word.to_ascii_lowercase();
    let mut starts: Vec<usize> = Vec::new();
    for (start, _) in lower.match_indices("http") {
        let is_link = lower.get(start..).is_some_and(|rest| rest.starts_with("http://") || rest.starts_with("https://"));
        let is_apart = word.get(..start).is_some_and(|before| before.ends_with(BETWEEN));
        if is_link && (starts.is_empty() || is_apart) {
            starts.push(start);
        }
    }
    let ends = starts.iter().skip(1).copied().chain([word.len()]);
    starts.iter().zip(ends).filter_map(|(start, end)| word.get(*start..end)).map(without_loose_end).collect()
}

/// A link without what follows it in a sentence.
fn without_loose_end(mut link: &str) -> &str {
    while let Some(shorter) = link.strip_suffix(move |last: char| is_loose(link, last)) {
        link = shorter;
    }
    link
}

/// Whether the last character does not belong to the link. A closing bracket does if the opening
/// one is there, too.
fn is_loose(link: &str, last: char) -> bool {
    let is_alone = |opening: char| link.matches(last).count() > link.matches(opening).count();
    match last {
        ')' => is_alone('('),
        ']' => is_alone('['),
        '}' => is_alone('{'),
        _ => matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '|' | '(' | '[' | '{'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str, links: &[&str]) {
        assert_eq!(in_text(text).collect::<Vec<_>>(), links, "{text}");
    }

    #[test]
    fn what_is_around_a_link_does_not_belong_to_it() {
        check("Get https://a.example/a.zip. Or (http://a.example/b.zip)!", &["https://a.example/a.zip", "http://a.example/b.zip"]);
        check("[here](https://a.example/a.zip), *HTTPS://a.example/b.zip*", &["https://a.example/a.zip", "HTTPS://a.example/b.zip"]);
        check("https://a.example/a.zip,https://b.example/b.zip;", &["https://a.example/a.zip", "https://b.example/b.zip"]);
    }

    #[test]
    fn what_belongs_to_a_link_stays() {
        for link in ["https://a.example/wiki/Rust_(film)", "https://a.example/?to=https://b.example/b.zip", "https://a.example/a,b.zip"] {
            check(link, &[link]);
        }
    }

    #[test]
    fn a_line_can_be_a_link_with_spaces() {
        check("https://a.example/My file.zip\nhttps://a.example/b.zip", &["https://a.example/My file.zip", "https://a.example/b.zip"]);
        // Words behind a link are not part of it.
        check("https://a.example/a.zip is the new version", &["https://a.example/a.zip"]);
        check("https://a.example/page has more", &["https://a.example/page"]);
    }
}
