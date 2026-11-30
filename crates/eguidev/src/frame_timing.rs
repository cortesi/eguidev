//! Timing of captured automation frames, for scripts that measure UI cost.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::Duration,
};

use serde::Serialize;
use web_time::Instant;

use crate::{registry::lock, viewports};

/// The largest count of frames that one request can wait for.
pub const MAX_FRAME_TIMING_COUNT: usize = 240;

/// Frames kept for each viewport. A waiter collects frames between polls, and
/// twice the largest request keeps a waiter that falls behind from losing any.
const FRAME_TIMING_CAPACITY: usize = 2 * MAX_FRAME_TIMING_COUNT;

/// The time of one captured frame of a viewport.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FrameTiming {
    /// The automation frame count that the frame captured.
    pub frame: u64,
    /// The egui passes of the frame. A pass that requests a discard adds one.
    pub passes: usize,
    /// Milliseconds from the start of the first pass to the end of the last
    /// pass: the UI code of the app and the pass work of egui, without
    /// tessellation, GPU work, or presentation.
    pub pass_ms: f64,
    /// Milliseconds from the start of the previous frame of the viewport.
    pub interval_ms: Option<f64>,
}

/// The recent frames of one viewport.
#[derive(Default)]
struct ViewportFrames {
    /// The start of the previous frame, captured or not, which begins the
    /// interval of the next frame.
    last_start: Option<Instant>,
    /// The frame count of the newest sample. A frame that captured no newer
    /// frame count adds no sample.
    last_frame: u64,
    samples: VecDeque<FrameTiming>,
}

/// The frame times of each viewport, newest last.
#[derive(Default)]
pub struct FrameTimings {
    viewports: Mutex<HashMap<egui::ViewportId, ViewportFrames>>,
}

impl FrameTimings {
    /// Record one frame of `viewport_id` that ran `passes` passes from `start`
    /// to `end`. `frame` is the latest frame count that the viewport captured,
    /// so a frame that captured nothing adds no sample.
    pub fn record(
        &self,
        viewport_id: egui::ViewportId,
        frame: u64,
        start: Instant,
        end: Instant,
        passes: usize,
    ) {
        let mut viewports = lock(&self.viewports, "frame timings lock");
        let frames = viewports.entry(viewport_id).or_default();
        let interval_ms = frames
            .last_start
            .map(|last| millis(start.saturating_duration_since(last)));
        frames.last_start = Some(start);
        if frame <= frames.last_frame {
            return;
        }
        frames.last_frame = frame;
        if frames.samples.len() == FRAME_TIMING_CAPACITY {
            frames.samples.pop_front();
        }
        frames.samples.push_back(FrameTiming {
            frame,
            passes,
            pass_ms: millis(end.saturating_duration_since(start)),
            interval_ms,
        });
    }

    /// The frames of `viewport_id` that captured a frame count above `after`,
    /// oldest first.
    pub fn since(&self, viewport_id: egui::ViewportId, after: u64) -> Vec<FrameTiming> {
        lock(&self.viewports, "frame timings lock")
            .get(&viewport_id)
            .map(|frames| {
                frames
                    .samples
                    .iter()
                    .filter(|sample| sample.frame > after)
                    .copied()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drop the frames of each viewport that left the live set.
    pub fn retain_live(&self, live: &HashSet<egui::ViewportId>) {
        lock(&self.viewports, "frame timings lock")
            .retain(|viewport_id, _| viewports::is_live(live, *viewport_id));
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(timings: &FrameTimings, frame: u64, start: Instant, pass_ms: u64) {
        timings.record(
            egui::ViewportId::ROOT,
            frame,
            start,
            start + Duration::from_millis(pass_ms),
            1,
        );
    }

    #[test]
    fn a_frame_records_its_pass_time_and_its_interval() {
        let timings = FrameTimings::default();
        let start = Instant::now();
        record(&timings, 1, start, 4);
        record(&timings, 2, start + Duration::from_millis(16), 6);

        let frames = timings.since(egui::ViewportId::ROOT, 0);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].interval_ms, None);
        assert!((frames[0].pass_ms - 4.0).abs() < 1e-6);
        assert_eq!(frames[1].frame, 2);
        assert!((frames[1].pass_ms - 6.0).abs() < 1e-6);
        assert!((frames[1].interval_ms.expect("interval") - 16.0).abs() < 1e-6);
    }

    #[test]
    fn a_frame_that_captured_nothing_adds_no_sample_but_starts_the_interval() {
        let timings = FrameTimings::default();
        let start = Instant::now();
        record(&timings, 1, start, 1);
        record(&timings, 1, start + Duration::from_millis(10), 1);
        record(&timings, 2, start + Duration::from_millis(30), 1);

        let frames = timings.since(egui::ViewportId::ROOT, 0);
        assert_eq!(frames.len(), 2);
        assert!((frames[1].interval_ms.expect("interval") - 20.0).abs() < 1e-6);
    }

    #[test]
    fn since_returns_only_newer_frames() {
        let timings = FrameTimings::default();
        let start = Instant::now();
        for frame in 1..=3 {
            record(&timings, frame, start, 1);
        }
        let frames = timings.since(egui::ViewportId::ROOT, 1);
        assert_eq!(
            frames.iter().map(|frame| frame.frame).collect::<Vec<_>>(),
            [2, 3]
        );
    }

    #[test]
    fn the_ring_keeps_the_newest_frames() {
        let timings = FrameTimings::default();
        let start = Instant::now();
        let total = FRAME_TIMING_CAPACITY as u64 + 5;
        for frame in 1..=total {
            record(&timings, frame, start, 1);
        }
        let frames = timings.since(egui::ViewportId::ROOT, 0);
        assert_eq!(frames.len(), FRAME_TIMING_CAPACITY);
        assert_eq!(frames.first().map(|frame| frame.frame), Some(6));
        assert_eq!(frames.last().map(|frame| frame.frame), Some(total));
    }

    #[test]
    fn retain_live_drops_closed_viewports() {
        let timings = FrameTimings::default();
        let child = egui::ViewportId::from_hash_of("child");
        let start = Instant::now();
        timings.record(child, 1, start, start, 1);
        timings.retain_live(&HashSet::new());
        assert!(timings.since(child, 0).is_empty());
    }
}
