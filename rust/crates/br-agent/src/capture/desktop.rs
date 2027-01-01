// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The part of a screen where only the desktop shows, in cells of 8 pixels. A cell that no window covers completely
//! belongs to the desktop, so movement behind a window edge does not count as a change of the window.

use crate::native::Rect;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopCells {
    width: i32,
    height: i32,
    cols: usize,
    rows: usize,
    desktop: Vec<bool>,
    count: usize,
}

impl DesktopCells {
    pub const CELL: i32 = 8;

    pub fn new(width: i32, height: i32, bounds: Rect, windows: &[Rect]) -> Option<Self> {
        if width <= 0 || height <= 0 || bounds.width() <= 0 || bounds.height() <= 0 {
            return None;
        }
        let cell = i64::from(Self::CELL);
        let cols = (width as usize).div_ceil(Self::CELL as usize);
        let rows = (height as usize).div_ceil(Self::CELL as usize);
        let mut desktop = vec![true; cols * rows];
        let span = |lo: i32, hi: i32, from: i32, len: i32, size: i32, cells: usize| {
            let (len, size) = (i64::from(len), i64::from(size));
            let first = (i64::from(lo) - i64::from(from)).clamp(0, len) * size;
            let last = (i64::from(hi) - i64::from(from)).clamp(0, len) * size;
            let start = ((first + len * cell - 1) / (len * cell)) as usize;
            let end = if last == len * size { cells } else { (last / (len * cell)) as usize };
            (start, end.max(start))
        };
        for w in windows {
            let (x0, x1) = span(w.left, w.right, bounds.left, bounds.width(), width, cols);
            let (y0, y1) = span(w.top, w.bottom, bounds.top, bounds.height(), height, rows);
            if x1 <= x0 {
                continue;
            }
            for y in y0..y1 {
                let edge_row = (y == y0 && w.top > bounds.top) || (y + 1 == y1 && w.bottom < bounds.bottom);
                let skip_left = usize::from(edge_row && w.left > bounds.left);
                let skip_right = usize::from(edge_row && w.right < bounds.right);
                let (from, to) = (x0 + skip_left, x1.saturating_sub(skip_right));
                if from < to {
                    desktop[y * cols + from..y * cols + to].fill(false);
                }
            }
        }
        let count = desktop.iter().filter(|d| **d).count();
        Some(Self { width, height, cols, rows, desktop, count })
    }

    pub fn any(&self) -> bool {
        self.count > 0
    }

    pub fn same_size(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height
    }

    pub fn at_cell(&self, col: usize, row: usize) -> bool {
        col < self.cols && row < self.rows && self.desktop[row * self.cols + col]
    }

    pub fn at_pixel(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && self.at_cell((x / Self::CELL) as usize, (y / Self::CELL) as usize)
    }

    pub fn covers_what_was_desktop(&self, before: &Self) -> bool {
        !self.same_size(before) || before.desktop.iter().zip(&self.desktop).any(|(was, is)| *was && !*is)
    }

    pub fn percent_outside(&self, rects: &[Rect]) -> f64 {
        let cell = Self::CELL;
        let mut area = 0.0;
        for r in rects {
            let (left, top) = (r.left.clamp(0, self.width), r.top.clamp(0, self.height));
            let (right, bottom) = (r.right.clamp(left, self.width), r.bottom.clamp(top, self.height));
            if right <= left || bottom <= top {
                continue;
            }
            let (c0, c1) = ((left / cell) as usize, ((right - 1) / cell) as usize);
            let mut outside = 0usize;
            let mut all = 0usize;
            for y in (top / cell) as usize..=((bottom - 1) / cell) as usize {
                let row = &self.desktop[y * self.cols + c0..=y * self.cols + c1];
                all += row.len();
                outside += row.iter().filter(|d| !**d).count();
            }
            area += f64::from(right - left) * f64::from(bottom - top) * outside as f64 / all as f64;
        }
        (100.0 * area / (f64::from(self.width) * f64::from(self.height))).min(100.0)
    }
}
