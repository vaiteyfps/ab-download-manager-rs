//! Downloads as the windows show them.

use super::state::State;
use crate::error::FailureKind;
use crate::model::{
    Activity, DownloadId, DownloadItem, DownloadKind, DownloadSnapshot, DownloadStatus, Failure, Part, PartProgress, SegmentProgress,
};

/// How far a download is.
#[derive(Default)]
struct Position {
    downloaded: u64,
    /// The size, if it is known.
    size: Option<u64>,
    parts: Vec<(Part, bool, u64)>,
    segments: Option<SegmentProgress>,
    speed: u64,
    connections: u32,
    activity: Activity,
}

impl State {
    pub(super) fn snapshots(&self) -> Vec<DownloadSnapshot> {
        self.items.values().map(|item| self.snapshot_of(item)).collect()
    }

    pub(super) fn snapshot(&self, id: DownloadId) -> Option<DownloadSnapshot> {
        self.items.get(&id).map(|item| self.snapshot_of(item))
    }

    fn snapshot_of(&self, item: &DownloadItem) -> DownloadSnapshot {
        let position = self.position(item);
        DownloadSnapshot {
            id: item.id,
            name: item.name.clone(),
            folder: item.folder.clone(),
            link: item.link.clone(),
            kind: item.kind,
            status: item.status,
            activity: position.activity,
            failure: failure(item),
            queued: self.can_wait(item.id) && self.is_active(item.queue_id),
            by_queue: self.by_queue.contains(&item.id),
            queue_id: item.queue_id,
            content_length: position.size,
            downloaded: position.downloaded,
            speed: position.speed,
            eta_seconds: position.seconds_left(),
            parts: position.fractions(),
            segments: position.segments,
            resume_support: item.resume_support,
            connections: item.connections.unwrap_or(self.settings.default_connections),
            active_connections: position.connections,
            speed_limit: item.speed_limit,
            date_added: item.date_added,
            last_try: item.last_try.or(item.start_time).unwrap_or(item.date_added),
            complete_time: item.complete_time,
            scan: item.scan.clone(),
            extract: item.kind == DownloadKind::Http && self.settings.extracts(item.extract, &item.name),
            extracted: item.extracted.clone(),
            media_format: item.media.as_ref().map(|media| media.format),
        }
    }

    fn position(&self, item: &DownloadItem) -> Position {
        let running = self.running.get(&item.id);
        // What was there before is shown until a run knows its own progress.
        let current = running.filter(|running| running.progress.downloaded() > 0);
        let activity = running.map_or_default(|running| running.progress.live().activity);
        if item.status == DownloadStatus::Completed || (item.received && current.is_none()) {
            return Position { downloaded: item.content_length.unwrap_or(0), size: item.content_length, activity, ..Position::default() };
        }
        let saved_segments = item.hls_progress.map(|p| SegmentProgress { done: p.segments_done, total: p.segments });
        let has_saved = self.saved_parts.contains_key(&item.id) || saved_segments.is_some();
        if let Some(running) = current.or(running.filter(|_| !has_saved)) {
            let live = running.progress.live();
            let segments = SegmentProgress { done: live.stream.segments_done, total: live.stream.segments };
            return Position {
                downloaded: running.progress.downloaded(),
                size: live.site_total.or(item.content_length),
                parts: running.progress.parts.list_busy(),
                segments: Some(segments).filter(|segments| segments.total > 0).or(saved_segments),
                speed: running.meter.speed(),
                connections: running.progress.connections(),
                activity: live.activity,
            };
        }
        let parts: Vec<_> = self.saved_parts.get(&item.id).into_iter().flatten().map(|part| (*part, false, 0)).collect();
        let media = item.media.as_ref();
        Position {
            downloaded: parts.iter().map(|(part, ..)| part.downloaded()).sum::<u64>()
                + item.hls_progress.map_or(0, |progress| progress.bytes)
                + media.map_or(0, |media| media.downloaded),
            size: media.map_or(item.content_length, |media| media.total),
            parts,
            segments: saved_segments,
            activity,
            ..Position::default()
        }
    }
}

fn failure(item: &DownloadItem) -> Option<Failure> {
    let message = item.error.clone()?;
    Some(Failure { kind: item.error_code.unwrap_or(FailureKind::Other), message })
}

impl Position {
    fn seconds_left(&self) -> Option<u64> {
        // The size of a stream is estimated from the segments that are there.
        let estimate = || {
            let segments = self.segments.filter(|s| s.done > 0 && s.done < s.total)?;
            Some(self.downloaded / u64::from(segments.done) * u64::from(segments.total))
        };
        self.size.or_else(estimate)?.saturating_sub(self.downloaded).checked_div(self.speed)
    }

    fn fractions(&self) -> Vec<PartProgress> {
        let Some(size) = self.size.filter(|size| *size > 0) else {
            return Vec::new();
        };
        // Without ranges the size is only what the server said before, and the end is not known.
        let fraction = |position: u64| position.min(size) as f32 / size as f32;
        let progress = |&(part, busy, rate): &(Part, bool, u64)| {
            let to = part.to.map_or(size, |to| to + 1);
            PartProgress { from: fraction(part.from), to: fraction(to), current: fraction(part.current), busy, rate }
        };
        self.parts.iter().map(progress).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left() {
        let position = |downloaded, size, speed| Position { downloaded, size, speed, ..Position::default() };
        assert_eq!(position(400, Some(1000), 100).seconds_left(), Some(6));
        assert_eq!(position(400, Some(1000), 0).seconds_left(), None);
        assert_eq!(position(400, None, 100).seconds_left(), None);
        assert_eq!(position(1200, Some(1000), 100).seconds_left(), Some(0), "larger than announced");
        let stream = Position { segments: Some(SegmentProgress { done: 4, total: 10 }), ..position(400, None, 100) };
        assert_eq!(stream.seconds_left(), Some(6));
        let last = Position { segments: Some(SegmentProgress { done: 10, total: 10 }), ..position(1000, None, 100) };
        assert_eq!(last.seconds_left(), None);
    }

    #[test]
    fn parts_as_fractions() {
        let parts = vec![(Part { from: 0, to: Some(49), current: 25 }, true, 80), (Part::new(50, Some(99)), false, 0)];
        let position = Position { size: Some(100), parts, ..Position::default() };
        let expected = [
            PartProgress { from: 0.0, to: 0.5, current: 0.25, busy: true, rate: 80 },
            PartProgress { from: 0.5, to: 1.0, current: 0.5, busy: false, rate: 0 },
        ];
        assert_eq!(position.fractions(), expected);
        assert!(Position::default().fractions().is_empty(), "the size is not known");
        let longer = vec![(Part { from: 0, to: None, current: 110 }, true, 0)];
        let whole = PartProgress { from: 0.0, to: 1.0, current: 1.0, busy: true, rate: 0 };
        assert_eq!(Position { size: Some(100), parts: longer, ..Position::default() }.fractions(), [whole]);
    }
}
