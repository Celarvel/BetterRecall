// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Splits the text of a screen by window and asks the worker how explicit each window is. An explicit window is covered
//! in the picture, and its text and title are left out. Runs only when the text model is installed.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use br_contracts::{OcrLine, PrivacySettings};
use br_contracts::explicit_text::{ExplicitItem, ExplicitScore, MODEL_DIR, MODEL_FILE};

use crate::host::fallbacks;
use crate::native::Rect;
use crate::privacy::text_blocks::TextBlocks;

const SUMMARY_EVERY: u64 = 200;
const FAILURES_TO_TELL: u32 = 3;
pub const NOT_CHECKED: &str = "explicit-text-off";

static INSTALLED: AtomicBool = AtomicBool::new(false);
static SCREENS: AtomicU64 = AtomicU64::new(0);
static WINDOWS: AtomicU64 = AtomicU64::new(0);
static FOUND: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);
static FAILURES: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitledWindow {
    pub hwnd: isize,
    pub area: Rect,
    pub title: String,
    pub app: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowText {
    pub window: Option<usize>,
    pub blocks: Vec<String>,
}

pub fn look_for_model(model_dir: &Path) {
    INSTALLED.store(model_dir.join(MODEL_DIR).join(MODEL_FILE).is_file(), Ordering::Release);
    FAILURES.store(0, Ordering::Release);
    fallbacks::clear(NOT_CHECKED);
}

pub fn installed() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

pub fn wanted(p: &PrivacySettings) -> bool {
    p.nsfw_filter && p.nsfw_text && installed()
}

pub fn stop() {
    INSTALLED.store(false, Ordering::Release);
    fallbacks::set(NOT_CHECKED, "off", None, 1);
}

pub fn checked(ok: bool) {
    if ok {
        if FAILURES.swap(0, Ordering::AcqRel) >= FAILURES_TO_TELL {
            fallbacks::clear(NOT_CHECKED);
        }
    } else if FAILURES.fetch_add(1, Ordering::AcqRel) + 1 == FAILURES_TO_TELL {
        fallbacks::set(NOT_CHECKED, "failing", None, FAILURES_TO_TELL);
    }
}

fn owner_at(l: &OcrLine, (w, h): (i32, i32), bounds: Rect, windows: &[TitledWindow]) -> Option<usize> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let sx = f64::from(bounds.width()) / f64::from(w);
    let sy = f64::from(bounds.height()) / f64::from(h);
    let x = bounds.left + ((f64::from(l.x) + f64::from(l.w) / 2.0) * sx) as i32;
    let y = bounds.top + ((f64::from(l.y) + f64::from(l.h) / 2.0) * sy) as i32;
    windows.iter().position(|t| x >= t.area.left && x < t.area.right && y >= t.area.top && y < t.area.bottom)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cover {
    pub areas: Vec<Rect>,
    windows: Vec<usize>,
}

impl Cover {
    pub const NOTHING_LEFT: f64 = 0.9;

    pub fn of(explicit: Vec<usize>, windows: &[TitledWindow], bounds: Rect) -> Self {
        let mut areas: Vec<Rect> = Vec::new();
        for &i in &explicit {
            let mut left: Vec<Rect> = common(windows[i].area, bounds).into_iter().collect();
            for front in windows[..i].iter().enumerate().filter(|(j, _)| !explicit.contains(j)).map(|(_, w)| w.area) {
                left = left.into_iter().flat_map(|r| without(r, front)).collect();
            }
            for &seen in &areas {
                left = left.into_iter().flat_map(|r| without(r, seen)).collect();
            }
            areas.extend(left);
        }
        Self { areas, windows: explicit }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    // PRIVACY: a line that no window owns stays; every line of a covered window goes, also where the recognised place is a little off.
    pub fn without_its_lines(&self, lines: &[OcrLine], size: (i32, i32), bounds: Rect, windows: &[TitledWindow]) -> Vec<OcrLine> {
        lines.iter().filter(|l| owner_at(l, size, bounds, windows).is_none_or(|i| !self.windows.contains(&i))).cloned().collect()
    }

    // PRIVACY: the title of the screen and the titles of the windows are read at different times, so the window itself decides, not only its title.
    pub fn has_window(&self, hwnd: isize, title: &str, windows: &[TitledWindow]) -> bool {
        self.windows.iter().any(|&i| i == 0 || (hwnd != 0 && windows[i].hwnd == hwnd) || windows[i].title == title)
    }

    pub fn handles(&self, windows: &[TitledWindow]) -> Vec<isize> {
        self.windows.iter().map(|&i| windows[i].hwnd).collect()
    }

    pub fn apps<'a>(&self, windows: &'a [TitledWindow]) -> std::collections::BTreeSet<&'a str> {
        self.windows.iter().map(|&i| windows[i].app.as_str()).collect()
    }

    pub fn leaves_nothing(&self, bounds: Rect) -> bool {
        let size = |r: &Rect| f64::from(r.width().max(0)) * f64::from(r.height().max(0));
        size(&bounds) > 0.0 && self.areas.iter().map(size).sum::<f64>() >= size(&bounds) * Self::NOTHING_LEFT
    }
}

fn common(a: Rect, b: Rect) -> Option<Rect> {
    let r = Rect::new(a.left.max(b.left), a.top.max(b.top), a.right.min(b.right), a.bottom.min(b.bottom));
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

fn without(r: Rect, cut: Rect) -> Vec<Rect> {
    let Some(c) = common(r, cut) else {
        return vec![r];
    };
    [
        Rect::new(r.left, r.top, r.right, c.top),
        Rect::new(r.left, c.bottom, r.right, r.bottom),
        Rect::new(r.left, c.top, c.left, c.bottom),
        Rect::new(c.right, c.top, r.right, c.bottom),
    ]
    .into_iter()
    .filter(|p| p.left < p.right && p.top < p.bottom)
    .collect()
}

pub fn split(lines: &[OcrLine], (w, h): (i32, i32), bounds: Rect, windows: &[TitledWindow]) -> Vec<WindowText> {
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let mut parts: Vec<(Option<usize>, Vec<OcrLine>)> = Vec::new();
    for l in lines {
        let o = owner_at(l, (w, h), bounds, windows);
        match parts.iter_mut().find(|p| p.0 == o) {
            Some(p) => p.1.push(l.clone()),
            None => parts.push((o, vec![l.clone()])),
        }
    }
    parts.sort_by_key(|p| p.0.unwrap_or(usize::MAX));
    parts
        .into_iter()
        .map(|(window, lines)| {
            let blocks = TextBlocks::order(&lines)
                .iter()
                .map(|b| b.iter().map(|&i| lines[i].text.as_str()).collect::<Vec<_>>().join("\n"))
                .collect();
            WindowText { window, blocks }
        })
        .collect()
}

pub fn items(parts: &[WindowText], windows: &[TitledWindow]) -> Vec<ExplicitItem> {
    parts
        .iter()
        .map(|p| ExplicitItem { title: p.window.map(|i| windows[i].title.clone()).unwrap_or_default(), blocks: p.blocks.clone() })
        .collect()
}

// PRIVACY: the log gets scores, sizes and counts, never a title or text.
pub fn note(monitor: i32, parts: &[WindowText], scores: &[ExplicitScore], micros: u64) -> Vec<String> {
    let screens = SCREENS.fetch_add(1, Ordering::AcqRel) + 1;
    let windows = WINDOWS.fetch_add(parts.len() as u64, Ordering::AcqRel) + parts.len() as u64;
    let took = MICROS.fetch_add(micros, Ordering::AcqRel) + micros;
    let show = |v: Option<f32>| v.map_or_else(|| "-".to_string(), |v| format!("{v:.2}"));
    let mut out = Vec::new();
    for (p, s) in parts.iter().zip(scores) {
        if s.is_explicit() {
            FOUND.fetch_add(1, Ordering::AcqRel);
        }
        if s.worth_a_look() {
            out.push(format!(
                "explicit text: monitor {monitor}, {} of {}: title {}, text {}, {} characters in {} blocks, {}",
                p.window.map_or_else(|| "no window".to_string(), |i| format!("window {}", i + 1)),
                parts.len(),
                show(s.title),
                show(s.text),
                p.blocks.iter().map(|b| b.chars().count()).sum::<usize>(),
                p.blocks.len(),
                if s.is_explicit() { "covered" } else { "stays" },
            ));
        }
    }
    if screens.is_multiple_of(SUMMARY_EVERY) {
        out.push(format!(
            "explicit text: {screens} screens, {windows} windows, {} covered, {:.1} ms per screen",
            FOUND.load(Ordering::Acquire),
            took as f64 / screens as f64 / 1000.0,
        ));
    }
    out
}
