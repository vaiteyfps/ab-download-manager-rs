//! The details of one download, in the panel at the right. They follow the selection.

use super::super::failures::explain;
use super::super::generated::{Details, Fact, PartRow};
use super::super::{renew, status, text, texts};
use super::list::row;
use super::models::update;
use super::{Command, DownloadId, DownloadSnapshot, Glyph, Main, to_i32};
use crate::app::app;
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{Activity, DownloadKind, DownloadStatus};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// The lists in the details.
#[derive(Default)]
pub(super) struct Models {
    facts: Rc<VecModel<Fact>>,
    parts: Rc<VecModel<PartRow>>,
}

impl Main {
    pub(super) fn connect_details(self: &Rc<Self>) {
        let details = self.window.global::<Details>();
        details.set_facts(ModelRc::from(Rc::clone(&self.details.facts) as Rc<dyn Model<Data = Fact>>));
        details.set_parts(ModelRc::from(Rc::clone(&self.details.parts) as Rc<dyn Model<Data = PartRow>>));
        details.on_run(self.handler_with(|main, command| {
            if let Some(id) = main.detailed.get() {
                main.run_for(vec![id], command, 0);
            }
        }));
        details.on_close(self.handler(|main| main.open_details(None)));
        details.on_set_connections(self.handler_with(|main, count: i32| {
            main.change_download(|id| app().manager.set_connections(id, u32::try_from(count).unwrap_or(1)));
        }));
        details.on_set_limit(self.handler_with(|main, limit: SharedString| {
            let limit = text::parse_number(&limit);
            let problem = if limit.is_none() { "A number, or nothing for no limit." } else { "" };
            main.window.global::<Details>().set_limit_problem(problem.into());
            if let Some(limit) = limit {
                main.change_download(|id| app().manager.set_speed_limit(id, limit.saturating_mul(1024)));
            }
        }));
        details.on_set_queue(self.handler_with(|main, index: i32| {
            if let Some((queue, _)) = main.queue_at(index) {
                main.change_download(|id| app().manager.move_to_queue(id, queue));
            }
        }));
    }

    /// Change the download that is shown, and show that at once. The news of it take a moment, and a quick
    /// second click would still start from the old value.
    fn change_download(&self, change: impl FnOnce(DownloadId) -> abdm_core::Result<()>) {
        let Some(id) = self.detailed.get() else { return };
        if let Err(e) = change(id) {
            self.complain(&e.to_string());
        }
        self.list.borrow_mut().downloads_changed(app().manager.get(id).into_iter().collect(), &[]);
        self.show_list();
        self.show_details();
    }

    /// Open the details of a download, or close them.
    pub(super) fn open_details(&self, id: Option<DownloadId>) {
        self.detailed.set(id);
        self.show_details();
    }

    pub(super) fn show_details(&self) {
        let details = self.window.global::<Details>();
        let list = self.list.borrow();
        let selected = list.selected();
        // They follow the selection, as long as they are open.
        let id = self.detailed.get().map(|id| if let [one] = *selected { one } else { id });
        let Some(download) = id.and_then(|id| list.get(id)) else {
            self.detailed.set(None);
            details.set_open(false);
            return;
        };
        if self.detailed.replace(id) != id {
            details.set_limit_problem(SharedString::default());
        }

        details.set_row(row(download, false));
        details.set_left(download.eta_seconds.map_or_default(text::left).into());
        details.set_connections_text(connections(download).into());
        update(&self.details.facts, facts(download));
        let parts = download.parts.iter().map(|part| PartRow { from: part.from, to: part.to, current: part.current, busy: part.busy });
        update(&self.details.parts, parts.collect());

        let failure = (download.status == DownloadStatus::Error).then(|| explain(download));
        let (problem, advice) = failure.map_or_default(|failure| (failure.what_happened, failure.what_to_do));
        details.set_problem(problem.into());
        details.set_advice(advice.into());

        details.set_can_open(download.status == DownloadStatus::Completed && !status::is_threat(download));
        details.set_can_start(status::can_start(download));
        details.set_can_pause(status::can_pause(download));
        details.set_can_restart(status::can_restart(download));
        details.set_can_renew(renew::is_possible(download));
        details.set_editable(download.status != DownloadStatus::Completed);
        details.set_connections(i32::try_from(download.connections).unwrap_or(1));
        let limit = download.speed_limit / 1024;
        details.set_limit(if limit > 0 { limit.to_string() } else { String::new() }.into());
        let queues = list.queues();
        details.set_queue(to_i32(queues.iter().position(|queue| queue.id == download.queue_id).unwrap_or(0)));
        let names: Vec<SharedString> = queues.iter().map(|queue| queue.name.as_str().into()).collect();
        // A new list would take the open menu away from under the mouse, and with it a click.
        if !details.get_queues().iter().eq(names.iter().cloned()) {
            details.set_queues(texts(names));
        }
        details.set_open(true);
    }
}

/// How the download is being fetched right now.
fn connections(download: &DownloadSnapshot) -> String {
    match (download.status, download.kind, download.segments) {
        (_, _, Some(segments)) => format!("{} of {} pieces of the video", segments.done, segments.total),
        (DownloadStatus::Downloading, DownloadKind::Http, None) if download.activity == Activity::Receiving => {
            format!("{} of {} connections are receiving", download.active_connections, download.connections)
        }
        _ => String::new(),
    }
}

fn facts(download: &DownloadSnapshot) -> Vec<Fact> {
    let fact = |title: &str, text: String| Fact { title: title.into(), text: text.into(), ..Fact::default() };
    let button = |fact, glyph, hint: &str, command| Fact { glyph, hint: hint.into(), command, ..fact };
    let mut facts = vec![
        button(fact("Address", text::middle(&download.link, 300)), Glyph::Copy, "Copy address", Command::CopyLink),
        button(fact("Saved in", download.folder.display().to_string()), Glyph::Folder, "Show in folder", Command::ShowInFolder),
    ];
    let amount = status::amount(download);
    if !amount.is_empty() {
        facts.push(fact("Size", amount));
    }
    if let Some(format) = download.media_format {
        facts.push(fact("Quality", text::quality(format).into()));
    }
    facts.push(fact("Added", text::date(download.date_added)));
    if let Some(finished) = download.complete_time {
        facts.push(fact("Finished", text::date(finished)));
    } else if let Some(can_resume) = download.resume_support {
        let text = if can_resume { "Yes" } else { "No, a pause means to begin again" };
        facts.push(Fact { good: can_resume, bad: !can_resume, ..fact("Can go on after a pause", text.into()) });
    }
    facts.extend(match &download.scan {
        Some(ScanResult::Clean) => Some(Fact { good: true, ..fact("Virus scan", "Nothing found by Microsoft Defender".into()) }),
        Some(ScanResult::Threat(threat)) => Some(Fact { bad: true, ..fact("Virus scan", format!("Threat found: {threat}")) }),
        Some(ScanResult::NotScanned(why)) => Some(fact("Virus scan", format!("Not scanned: {why}"))),
        None => None,
    });
    facts.extend(match &download.extracted {
        Some(ExtractResult::Extracted(folder)) => {
            let extracted = fact("Extracted to", folder.display().to_string());
            Some(button(extracted, Glyph::BoxOpen, "Show extracted files", Command::ShowExtracted))
        }
        Some(ExtractResult::Failed(why)) => Some(Fact { bad: true, ..fact("Archive", format!("Not extracted: {why}")) }),
        None if download.extract => Some(fact("Archive", "Will be extracted when it is finished".into())),
        None => None,
    });
    facts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample::download;
    use abdm_core::SegmentProgress;

    fn titles(download: &DownloadSnapshot) -> Vec<String> {
        facts(download).into_iter().map(|fact| fact.title.into()).collect()
    }

    #[test]
    fn facts_are_only_those_that_are_known() {
        assert_eq!(titles(&download()), ["Address", "Saved in", "Added"]);
        let finished = DownloadSnapshot {
            status: DownloadStatus::Completed,
            content_length: Some(5),
            complete_time: Some(9),
            resume_support: Some(true),
            scan: Some(ScanResult::Clean),
            extracted: Some(ExtractResult::Extracted(r"C:\x".into())),
            ..download()
        };
        assert_eq!(titles(&finished), ["Address", "Saved in", "Size", "Added", "Finished", "Virus scan", "Extracted to"]);
    }

    #[test]
    fn connections_are_told_while_they_receive() {
        let running = DownloadSnapshot { status: DownloadStatus::Downloading, active_connections: 7, ..download() };
        assert_eq!(connections(&running), "7 of 8 connections are receiving");
        assert_eq!(connections(&DownloadSnapshot { activity: Activity::Scanning, ..running.clone() }), "");
        let stream = DownloadSnapshot { segments: Some(SegmentProgress { done: 2, total: 9 }), ..running };
        assert_eq!(connections(&stream), "2 of 9 pieces of the video");
    }
}
