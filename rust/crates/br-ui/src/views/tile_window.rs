// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 part 2: windowed tile grid for the Timeline.

use std::ops::Range;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileWindows {
    pub render: Range<usize>,
    pub fetch: Range<usize>,
    pub keep: Range<usize>,
}

const LEAD_S: f32 = 0.6;
const MAX_EXTRA_ROWS: usize = 30;
const FAST_ROWS_PER_S: f32 = 8.0;
const STILL_ROWS_PER_S: f32 = 0.5;

pub fn tile_windows(
    scroll_y: f32,
    viewport_h: f32,
    row_h: f32,
    total_rows: usize,
    rows_per_s: f32,
) -> TileWindows {
    let row_h = row_h.max(1.0);
    let viewport_h = if viewport_h > 0.0 { viewport_h } else { 1200.0 };
    let y = scroll_y.max(0.0);
    let first = ((y / row_h).floor() as usize).min(total_rows);
    let last = (((y + viewport_h) / row_h).ceil() as usize).clamp(first, total_rows);

    let speed = rows_per_s.abs();
    let extra = ((speed * LEAD_S).ceil() as usize).min(MAX_EXTRA_ROWS);
    let down = rows_per_s > STILL_ROWS_PER_S;
    let up = rows_per_s < -STILL_ROWS_PER_S;
    let moving = down || up;

    let fetch_ahead = 2 + extra;
    let fetch_behind = if moving { 1 } else { 2 };
    let keep_ahead = fetch_ahead + 2;
    let keep_behind = if speed > FAST_ROWS_PER_S { 2 } else { 6 };
    let render_ahead = 1 + extra.min(4);
    let render_behind = 1;

    let span = |above: usize, below: usize| {
        first.saturating_sub(above)..last.saturating_add(below).min(total_rows)
    };
    let pick = |ahead: usize, behind: usize, still: usize| {
        if down {
            span(behind, ahead)
        } else if up {
            span(ahead, behind)
        } else {
            span(still, still)
        }
    };
    TileWindows {
        render: pick(render_ahead, render_behind, render_behind.max(1)),
        fetch: pick(fetch_ahead, fetch_behind, 2),
        keep: pick(keep_ahead, keep_behind, 6),
    }
}

pub fn row_items(rows: &Range<usize>, cols: usize, len: usize) -> Range<usize> {
    let cols = cols.max(1);
    let start = rows.start.saturating_mul(cols).min(len);
    let end = rows.end.saturating_mul(cols).min(len);
    start..end.max(start)
}

#[derive(Debug, Clone)]
pub struct ScrollVelocity {
    last_y: f32,
    last_at: Option<Instant>,
    rows_per_s: f32,
}

impl Default for ScrollVelocity {
    fn default() -> Self {
        Self { last_y: 0.0, last_at: None, rows_per_s: 0.0 }
    }
}

impl ScrollVelocity {
    const RESET_AFTER: Duration = Duration::from_millis(400);

    pub fn update(&mut self, y: f32, row_h: f32, now: Instant) -> f32 {
        let row_h = row_h.max(1.0);
        match self.last_at {
            Some(at) if now.duration_since(at) < Self::RESET_AFTER => {
                let dt = now.duration_since(at).as_secs_f32();
                if dt > 0.001 {
                    let inst = (y - self.last_y) / row_h / dt;
                    self.rows_per_s = 0.6 * self.rows_per_s + 0.4 * inst;
                }
            }
            _ => self.rows_per_s = 0.0,
        }
        if self.rows_per_s.abs() < 0.05 {
            self.rows_per_s = 0.0;
        }
        self.last_y = y;
        self.last_at = Some(now);
        self.rows_per_s
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

pub fn scroll_to_row(row: usize, scroll_y: f32, viewport_h: f32, row_h: f32, tile_h: f32) -> Option<f32> {
    let top = row as f32 * row_h;
    let bottom = top + tile_h;
    if top < scroll_y {
        Some(top)
    } else if viewport_h > 0.0 && bottom > scroll_y + viewport_h {
        Some((bottom - viewport_h).max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 184.0;

    #[test]
    fn still_grid_is_symmetric_around_the_viewport() {
        let _why = br_testwhy::why!("89b7b9c: unwindowed Timeline rebuilt every row on busy days; TileWindows must compute bounded symmetric render/fetch/keep ranges when idle");
        let w = tile_windows(10.0 * ROW, 5.0 * ROW, ROW, 1000, 0.0);
        assert_eq!(w.render, 9..16);
        assert_eq!(w.fetch, 8..17);
        assert_eq!(w.keep, 4..21);
    }

    #[test]
    fn fast_scroll_down_fetches_further_below_and_releases_above_early() {
        let _why = br_testwhy::why!("89b7b9c: fast downward scrolling starved thumbnails and held stale tiles above; TileWindows must bias fetch ahead and release behind");
        let w = tile_windows(10.0 * ROW, 5.0 * ROW, ROW, 1000, 20.0);
        assert_eq!(w.fetch, 9..(15 + 2 + 12));
        assert_eq!(w.keep, 8..(15 + 2 + 12 + 2));
        assert_eq!(w.render, 9..(15 + 1 + 4));
    }

    #[test]
    fn fast_scroll_up_leans_upward() {
        let _why = br_testwhy::why!("89b7b9c: fast upward scrolling starved thumbnails above viewport; TileWindows must bias fetch and keep windows upward");
        let w = tile_windows(40.0 * ROW, 5.0 * ROW, ROW, 1000, -20.0);
        assert_eq!(w.fetch, (40 - 2 - 12)..46);
        assert_eq!(w.keep, (40 - 2 - 12 - 2)..47);
    }

    #[test]
    fn slow_scroll_keeps_more_behind() {
        let _why = br_testwhy::why!("89b7b9c: slow scrolling evicted just-passed tiles too aggressively; TileWindows must retain trailing keep rows at low velocity");
        let w = tile_windows(10.0 * ROW, 5.0 * ROW, ROW, 1000, 3.0);
        assert_eq!(w.keep.start, 4);
    }

    #[test]
    fn lead_is_capped_and_windows_clamp_to_the_grid() {
        let _why = br_testwhy::why!("89b7b9c: extreme scroll velocity or empty grids must not overshoot bounds; TileWindows must cap lead at MAX_EXTRA_ROWS and clamp to grid");
        let w = tile_windows(0.0, 5.0 * ROW, ROW, 1000, 500.0);
        assert_eq!(w.fetch, 0..(5 + 2 + MAX_EXTRA_ROWS));
        let end = tile_windows(98.0 * ROW, 5.0 * ROW, ROW, 100, 50.0);
        assert_eq!(end.fetch.end, 100);
        assert_eq!(end.render.end, 100);
        let empty = tile_windows(0.0, 600.0, ROW, 0, 0.0);
        assert_eq!(empty.render, 0..0);
    }

    #[test]
    fn velocity_smooths_and_resets_after_a_pause() {
        let _why = br_testwhy::why!("89b7b9c: raw frame-to-frame scroll deltas jittered preload windows; ScrollVelocity must smooth velocity and reset after a pause");
        let t0 = Instant::now();
        let mut v = ScrollVelocity::default();
        assert_eq!(v.update(0.0, ROW, t0), 0.0);
        let s = v.update(ROW, ROW, t0 + Duration::from_millis(100));
        assert!((s - 4.0).abs() < 0.01, "{s}");
        let s = v.update(2.0 * ROW, ROW, t0 + Duration::from_millis(200));
        assert!((s - 6.4).abs() < 0.01, "{s}");
        let s = v.update(0.0, ROW, t0 + Duration::from_millis(300));
        assert!(s < 0.0);
        assert_eq!(v.update(0.0, ROW, t0 + Duration::from_millis(900)), 0.0);
    }
}
