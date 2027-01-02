//! The speed of the last minute, and its curve.

use std::collections::VecDeque;
use std::fmt::Write;

/// The graph of the main window shows this many seconds.
const SECONDS: usize = 60;
/// Slower downloads do not fill the graph (in KB/s).
const LOWEST_TOP: f32 = 64.0;

/// The speed of each of the last seconds.
#[derive(Debug)]
pub(super) struct Speeds {
    /// In KB/s, the newest last.
    samples: VecDeque<f32>,
    /// Which second the newest sample is.
    now: u32,
    /// So many seconds are shown.
    seconds: usize,
}

impl Default for Speeds {
    fn default() -> Self {
        Self { samples: VecDeque::new(), now: 0, seconds: SECONDS }
    }
}

/// The curve of the last minute. One step to the right is a second, one step up 1 KB/s.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Graph {
    pub(super) line: String,
    /// The same, down to the bottom and closed.
    pub(super) area: String,
    pub(super) newest: f32,
    pub(super) top: f32,
}

impl Speeds {
    /// The last `seconds` of something that stood still until now: the curve begins at the left.
    pub(super) fn from_rest(seconds: u32) -> Self {
        let samples: VecDeque<f32> = (0..=seconds).map(|_| 0.0).collect();
        Self { samples, now: seconds, seconds: seconds as usize }
    }

    /// Add the speed of this second (in bytes).
    pub(super) fn add(&mut self, speed: u64) {
        self.now += 1;
        self.samples.push_back(speed as f32 / 1024.0);
        // The curve glides out at the left, so there is a little more than is shown.
        while self.samples.len() > self.seconds + 3 {
            self.samples.pop_front();
        }
    }

    pub(super) fn now(&self) -> u32 {
        self.now
    }

    /// The highest speed of the last minute, in bytes.
    pub(super) fn peak(&self) -> u64 {
        (self.samples.iter().copied().fold(0.0, f32::max) * 1024.0) as u64
    }

    pub(super) fn graph(&self) -> Graph {
        let first = self.now + 1 - u32::try_from(self.samples.len()).unwrap_or(0);
        let points: Vec<(f32, f32)> = (first..).map(|second| second as f32).zip(self.samples.iter().copied()).collect();
        let (Some(&(left, _)), Some(&(right, newest))) = (points.first(), points.last()) else { return Graph::default() };
        let line = curve(&points);
        let area = format!("{line} L {right} 0 L {left} 0 Z");
        let top = self.samples.iter().copied().fold(0.0, f32::max).max(LOWEST_TOP) * 1.12;
        Graph { line, area, newest, top }
    }
}

/// A smooth curve through all points, as the commands of an SVG path. Up is negative there.
fn curve(points: &[(f32, f32)]) -> String {
    let mut path = String::new();
    let Some(&(x, y)) = points.first() else { return path };
    // Writing to a string cannot fail.
    let _ = write!(path, "M {x} {:.1}", -y);
    for (index, pair) in points.windows(2).enumerate() {
        let &[(from_x, from_y), (to_x, to_y)] = pair else { continue };
        let before = index.checked_sub(1).and_then(|index| points.get(index)).map_or(from_y, |point| point.1);
        let after = points.get(index + 2).map_or(to_y, |point| point.1);
        // It leaves and reaches each point in the direction of its neighbours, but never goes
        // higher or lower than the two points it connects.
        let (low, high) = (from_y.min(to_y), from_y.max(to_y));
        let leave = (from_y + (to_y - before) / 6.0).clamp(low, high);
        let reach = (to_y - (after - from_y) / 6.0).clamp(low, high);
        let third = (to_x - from_x) / 3.0;
        let _ = write!(path, " C {} {:.1} {} {:.1} {to_x} {:.1}", from_x + third, -leave, to_x - third, -reach, -to_y);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_graph_shows_the_last_minute() {
        let mut speeds = Speeds::default();
        assert_eq!(speeds.graph(), Graph::default());
        speeds.add(0);
        speeds.add(1024 * 100);
        let graph = speeds.graph();
        assert_eq!(graph.line, "M 1 -0.0 C 1.3333334 -16.7 1.6666666 -83.3 2 -100.0");
        assert!(graph.area.ends_with(" L 2 0 L 1 0 Z"));
        assert_eq!((graph.newest, speeds.peak(), speeds.now()), (100.0, 102_400, 2));
        for _ in 0..200 {
            speeds.add(10);
        }
        assert_eq!((speeds.samples.len(), speeds.peak(), speeds.now()), (SECONDS + 3, 10, 202));
        assert!(speeds.graph().top > LOWEST_TOP, "a slow download stays at the bottom");
    }

    #[test]
    fn a_graph_from_rest_begins_at_the_left() {
        let mut speeds = Speeds::from_rest(30);
        assert_eq!((speeds.now(), speeds.peak(), speeds.samples.len()), (30, 0, 31));
        let graph = speeds.graph();
        assert!(graph.line.starts_with("M 0 -0.0 C "), "{}", graph.line);
        assert!(graph.area.ends_with(" L 30 0 L 0 0 Z"), "{}", graph.area);
        assert_eq!((graph.newest, graph.top), (0.0, LOWEST_TOP * 1.12));
        // It keeps what is shown, and a little more for gliding out.
        for _ in 0..100 {
            speeds.add(2048);
        }
        assert_eq!((speeds.now(), speeds.peak(), speeds.samples.len()), (130, 2048, 33));
    }

    #[test]
    fn the_curve_stays_between_its_points() {
        let points: Vec<(f32, f32)> = [0.0, 0.0, 100.0, 100.0, 0.0, 50.0].into_iter().enumerate().map(|(x, y)| (x as f32, y)).collect();
        let numbers = curve(&points);
        let heights = numbers.split(['M', 'C', ' ']).filter_map(|number| number.parse::<f32>().ok());
        assert!(heights.skip(1).step_by(2).all(|y| (-100.0..=0.0).contains(&y)), "{numbers}");
    }
}
