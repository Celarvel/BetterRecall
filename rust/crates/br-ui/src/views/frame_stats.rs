// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `--stats` UI frame timing: one log line per 10 s of continuous drawing.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::Window;

use crate::args::Page;

const FLUSH_EVERY: Duration = Duration::from_secs(10);
const TICK_TO_RENDER_MAX: Duration = Duration::from_millis(8);
const OVER_60HZ_MS: f32 = 16.7;
const OVER_30HZ_MS: f32 = 33.0;

#[derive(Default)]
struct Tracker {
    last_render: Option<Instant>,
    tick_at: Option<Instant>,
    started: Option<Instant>,
    samples: Vec<f32>,
}

thread_local! {
    static TRACKER: RefCell<Tracker> = RefCell::new(Tracker::default());
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSummary {
    pub frames: usize,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub max_ms: f32,
    pub over_16ms: usize,
    pub over_33ms: usize,
}

pub fn summarize(samples: &mut [f32]) -> Option<FrameSummary> {
    let n = samples.len();
    if n == 0 {
        return None;
    }
    samples.sort_by(f32::total_cmp);
    let rank = |q: f32| samples[((q * n as f32).ceil() as usize).clamp(1, n) - 1];
    Some(FrameSummary {
        frames: n,
        p50_ms: rank(0.50),
        p95_ms: rank(0.95),
        max_ms: samples[n - 1],
        over_16ms: samples.iter().filter(|&&ms| ms > OVER_60HZ_MS).count(),
        over_33ms: samples.iter().filter(|&&ms| ms > OVER_30HZ_MS).count(),
    })
}

fn format_line(page: Page, s: &FrameSummary) -> String {
    format!(
        "ui frames: page={page:?} frames={} p50_ms={:.1} p95_ms={:.1} max_ms={:.1} over_16ms={} over_33ms={}",
        s.frames, s.p50_ms, s.p95_ms, s.max_ms, s.over_16ms, s.over_33ms
    )
}

pub fn tick(page: Page, window: &Window) {
    if !crate::args::stats_enabled() {
        return;
    }
    let now = Instant::now();
    let line = TRACKER.with_borrow_mut(|t| {
        let continuous = t
            .tick_at
            .is_some_and(|at| now.saturating_duration_since(at) <= TICK_TO_RENDER_MAX);
        if continuous && let Some(last) = t.last_render {
            t.samples.push(now.saturating_duration_since(last).as_secs_f32() * 1000.0);
            t.started.get_or_insert(now);
        }
        t.last_render = Some(now);
        t.tick_at = None;
        if !t.started.is_some_and(|s| now.saturating_duration_since(s) >= FLUSH_EVERY) {
            return None;
        }
        t.started = None;
        let mut samples = std::mem::take(&mut t.samples);
        summarize(&mut samples).map(|s| format_line(page, &s))
    });
    window.on_next_frame(|_, _| {
        TRACKER.with_borrow_mut(|t| t.tick_at = Some(Instant::now()));
    });
    if let Some(line) = line {
        br_core::Log::info(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_summary_percentiles_and_slow_counts() {
        let _why = br_testwhy::why!("S19 Optiplex batch 1: --stats only timed the replay player, UI jank was measured with burst screenshots; summarize gives nearest-rank p50/p95/max and >16.7/>33 ms counts for the log line");
        assert_eq!(summarize(&mut []), None);
        let mut samples: Vec<f32> = (1..=100).map(|i| i as f32).collect();
        samples.reverse();
        let s = summarize(&mut samples).unwrap();
        assert_eq!(s.frames, 100);
        assert_eq!(s.p50_ms, 50.0);
        assert_eq!(s.p95_ms, 95.0);
        assert_eq!(s.max_ms, 100.0);
        assert_eq!(s.over_16ms, 84);
        assert_eq!(s.over_33ms, 67);
        let one = summarize(&mut [20.0]).unwrap();
        assert_eq!((one.p50_ms, one.p95_ms, one.max_ms, one.over_16ms, one.over_33ms), (20.0, 20.0, 20.0, 1, 0));
        let line = format_line(Page::Settings, &one);
        assert!(line.starts_with("ui frames: page=Settings frames=1 "), "{line}");
    }
}
