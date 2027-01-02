// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Splits the text of a screen by window and asks the worker how explicit each window is. For now the answer only goes
//! into the log: nothing is covered or left out. Runs only when the text model is installed.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use br_contracts::OcrLine;
use br_contracts::explicit_text::{ExplicitItem, ExplicitScore, MODEL_DIR, MODEL_FILE};

use crate::native::Rect;
use crate::privacy::text_blocks::TextBlocks;

const SUMMARY_EVERY: u64 = 200;

static INSTALLED: AtomicBool = AtomicBool::new(false);
static SCREENS: AtomicU64 = AtomicU64::new(0);
static WINDOWS: AtomicU64 = AtomicU64::new(0);
static FOUND: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitledWindow {
    pub area: Rect,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowText {
    pub window: Option<usize>,
    pub blocks: Vec<String>,
}

pub fn look_for_model(model_dir: &Path) {
    INSTALLED.store(model_dir.join(MODEL_DIR).join(MODEL_FILE).is_file(), Ordering::Release);
}

pub fn wanted() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

pub fn stop() {
    INSTALLED.store(false, Ordering::Release);
}

pub fn split(lines: &[OcrLine], (w, h): (i32, i32), bounds: Rect, windows: &[TitledWindow]) -> Vec<WindowText> {
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let sx = f64::from(bounds.width()) / f64::from(w);
    let sy = f64::from(bounds.height()) / f64::from(h);
    let owner = |l: &OcrLine| {
        let x = bounds.left + ((f64::from(l.x) + f64::from(l.w) / 2.0) * sx) as i32;
        let y = bounds.top + ((f64::from(l.y) + f64::from(l.h) / 2.0) * sy) as i32;
        windows.iter().position(|t| x >= t.area.left && x < t.area.right && y >= t.area.top && y < t.area.bottom)
    };
    let mut parts: Vec<(Option<usize>, Vec<OcrLine>)> = Vec::new();
    for l in lines {
        let o = owner(l);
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
                "explicit text (log only): monitor {monitor}, {} of {}: title {}, text {} (highest part {}, all parts {}), {} characters in {} blocks, {}",
                p.window.map_or_else(|| "no window".to_string(), |i| format!("window {}", i + 1)),
                parts.len(),
                show(s.title),
                show(s.text),
                show(s.highest),
                show(s.all),
                p.blocks.iter().map(|b| b.chars().count()).sum::<usize>(),
                p.blocks.len(),
                if s.is_explicit() { "would be covered" } else { "stays" },
            ));
        }
    }
    if screens.is_multiple_of(SUMMARY_EVERY) {
        out.push(format!(
            "explicit text (log only): {screens} screens, {windows} windows, {} would be covered, {:.1} ms per screen",
            FOUND.load(Ordering::Acquire),
            took as f64 / screens as f64 / 1000.0,
        ));
    }
    out
}
