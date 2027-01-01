// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pre-grab change gate of one output.

use crate::capture::desktop::DesktopCells;
use crate::native::Rect;

#[derive(Debug, Clone)]
pub struct ChangeGate {
    frames: bool,
    dirty_pct: f64,
    desktop: Option<DesktopCells>,
}

impl Default for ChangeGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ChangeGate {
    pub fn new() -> Self {
        Self {
            frames: true,
            dirty_pct: 100.0,
            desktop: None,
        }
    }

    pub fn frame(&mut self, dirty_pct: f64) {
        self.frames = true;
        self.dirty_pct = (self.dirty_pct + dirty_pct).min(100.0);
    }

    pub fn frame_rects(&mut self, rects: Option<&[Rect]>, dirty_pct: f64) {
        let pct = match (&self.desktop, rects) {
            (Some(d), Some(r)) if !r.is_empty() => d.percent_outside(r).min(dirty_pct),
            _ => dirty_pct,
        };
        self.frame(pct);
    }

    pub fn set_desktop(&mut self, desktop: Option<DesktopCells>) {
        let desktop = desktop.filter(DesktopCells::any);
        let uncovered = match (&self.desktop, &desktop) {
            (Some(before), Some(now)) => now.covers_what_was_desktop(before),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if uncovered {
            self.invalidate();
        }
        self.desktop = desktop;
    }

    pub fn invalidate(&mut self) {
        self.frames = true;
        self.dirty_pct = 100.0;
    }

    pub fn changed(&self, min_percent: f64) -> bool {
        self.frames && self.dirty_pct >= min_percent
    }

    pub fn reset(&mut self) {
        self.frames = false;
        self.dirty_pct = 0.0;
    }
}
