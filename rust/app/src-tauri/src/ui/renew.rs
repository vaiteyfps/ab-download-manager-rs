//! A new address for a download whose old one does not work any more.
//!
//! Many websites make links that expire. The user clicks the download on the website again, and the
//! link that comes from the browser then goes to the unfinished download instead of a new one.

use super::add;
use super::generated::Glyph;
use super::message::{self, Question};
use super::{background, progress, spawn, text};
use crate::app::app;
use crate::files;
use crate::incoming::{Incoming, is_web_link};
use abdm_core::{DownloadId, DownloadItem, DownloadKind, DownloadSnapshot, DownloadStatus, NewAddress, filename};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// So long the next link from the browser may be meant for the download.
const PATIENCE: Duration = Duration::from_mins(10);

/// Somebody is waiting for the window that opens after that.
const TIME_TO_LOOK: Duration = Duration::from_secs(8);

/// The download that waits for a link from the browser, and since when.
static WAITING: Mutex<Option<(DownloadId, Instant)>> = Mutex::new(None);

/// Whether a download can get a new address.
pub(super) fn is_possible(download: &DownloadSnapshot) -> bool {
    download.kind == DownloadKind::Http && !matches!(download.status, DownloadStatus::Completed | DownloadStatus::Downloading)
}

/// The download that waits for a new address.
pub(crate) fn waiting() -> Option<DownloadId> {
    let waiting = *WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    waiting.filter(|(_, since)| since.elapsed() < PATIENCE).map(|(id, _)| id)
}

fn wait_for(id: Option<DownloadId>) {
    *WAITING.lock().unwrap_or_else(PoisonError::into_inner) = id.map(|id| (id, Instant::now()));
}

/// Help the user to find the new address.
pub(super) fn ask(id: DownloadId) {
    spawn(async move {
        let Some(item) = app().manager.item(id) else { return };
        let copied = add::copied_link().filter(|link| *link != item.link).map(Incoming::link);
        // Most of what people copy has nothing to do with this download, and nobody is asked about it.
        if let Some(copied) = copied.filter(|copied| could_be(&item, &copied.link)) {
            let link = copied.link.clone();
            let question = Question {
                glyph: Glyph::Link,
                title: "Use the address you have copied?".into(),
                text: format!("{}\n\nThe download goes on there where it stopped, if it is the same file.", text::middle(&link, 120)),
                yes: "Use it".into(),
                no: "No, find another".into(),
                ..Question::default()
            };
            if message::ask(question).await.is_some() {
                go_on(id, copied).await;
                return;
            }
        }
        let page = item.download_page.filter(|page| is_web_link(page));
        let (text, yes) = match &page {
            Some(page) => {
                let site = text::host(page);
                (format!("Click the download again on the website ({site}). It then goes on here where it stopped."), "Open the website")
            }
            None => (
                "Go to the website in your browser, and click the download there again. It then goes on here where it stopped.".into(),
                "OK",
            ),
        };
        let question = Question {
            glyph: Glyph::Globe,
            title: "Get a new address".into(),
            text,
            yes: yes.into(),
            no: "Cancel".into(),
            ..Question::default()
        };
        if message::ask(question).await.is_none() {
            return;
        }
        wait_for(Some(id));
        if let Some(Err(e)) = page.map(|page| files::open_website(&page)) {
            message::show("The website could not be opened", e.to_string());
        }
    });
}

/// A link came from the browser while a download waits for one. If it leads to a file of the same size, it
/// is its new address. If not, `otherwise` decides what becomes of it.
pub(super) fn receive(id: DownloadId, link: Incoming, otherwise: impl FnOnce(Incoming) + 'static) {
    spawn(async move {
        if leads_there(id, &link).await {
            wait_for(None);
            go_on(id, link).await;
        } else {
            otherwise(link);
        }
    });
}

/// Whether a copied link may lead to the file: it is on the same website, or has the same name. The link is
/// only looked at here. It could be a private one that works once.
fn could_be(item: &DownloadItem, link: &str) -> bool {
    let host = text::host(link);
    let is_same_site = host == text::host(&item.link) || item.download_page.as_deref().is_some_and(|page| host == text::host(page));
    is_same_site || filename::from_url(link).is_some_and(|name| name.eq_ignore_ascii_case(&item.name))
}

/// Whether a file of the right size is at `link`.
async fn leads_there(id: DownloadId, link: &Incoming) -> bool {
    let request = link.clone().into_download();
    let look = async move {
        tokio::time::timeout(TIME_TO_LOOK, app().manager.probe(&request)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    };
    let found = background(look).await;
    app().manager.item(id).is_some_and(|item| found.is_ok_and(|found| fits(&item, found.content_length)))
}

fn fits(item: &DownloadItem, size: Option<u64>) -> bool {
    item.status != DownloadStatus::Completed && size.is_some() && item.content_length == size
}

async fn go_on(id: DownloadId, link: Incoming) {
    let address = NewAddress { link: link.link, headers: link.headers, download_page: link.download_page, user_agent: None };
    match background(async move { app().manager.renew(id, address).await }).await {
        Ok(()) if app().manager.settings().app.progress_window => progress::open(id),
        Ok(()) => {}
        Err(e) => message::show("The download did not go on", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;

    #[test]
    fn only_unfinished_files_can_get_a_new_address() {
        let with = |status, kind| is_possible(&DownloadSnapshot { status, kind, ..download() });
        assert!(with(DownloadStatus::Error, DownloadKind::Http) && with(DownloadStatus::Paused, DownloadKind::Http));
        assert!(!with(DownloadStatus::Completed, DownloadKind::Http) && !with(DownloadStatus::Downloading, DownloadKind::Http));
        assert!(!with(DownloadStatus::Error, DownloadKind::Media) && !with(DownloadStatus::Error, DownloadKind::Hls));
    }

    #[test]
    fn a_new_address_has_a_file_of_the_same_size() {
        let mut item = DownloadItem::new(1, DownloadKind::Http, "https://example.com/a".into(), "C:\\".into(), "a".into());
        assert!(!fits(&item, None), "nobody knows");
        item.content_length = Some(5);
        assert!(fits(&item, Some(5)) && !fits(&item, Some(6)) && !fits(&item, None));
        item.status = DownloadStatus::Completed;
        assert!(!fits(&item, Some(5)));
    }

    #[test]
    fn only_a_copied_link_that_fits_is_offered() {
        let mut item = DownloadItem::new(1, DownloadKind::Http, "https://cdn.example.com/x?key=1".into(), "C:\\".into(), "film.mkv".into());
        item.download_page = Some("https://www.films.example.org/film".into());
        for link in ["https://cdn.example.com/y?key=2", "https://films.example.org/get/7", "https://mirror.example.net/a/Film.mkv?key=3"] {
            assert!(could_be(&item, link), "{link}");
        }
        assert!(!could_be(&item, "https://bank.example/reset?token=1"));
    }

    #[test]
    fn a_download_waits_for_one_link() {
        wait_for(Some(7));
        assert_eq!(waiting(), Some(7));
        wait_for(None);
        assert_eq!(waiting(), None);
    }
}
