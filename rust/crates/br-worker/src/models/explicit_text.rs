// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Small text model that says how explicit a window title or the text of a window is. It runs on the processor and
//! gives one score for the title and one for the text; the limits are in `br_contracts::explicit_text`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use br_contracts::explicit_text::{ExplicitItem, MODEL_DIR, MODEL_FILE, MODEL_SHA256, MODEL_SIZE};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::inference::{DeviceInfo, HostTensor, IInferenceBackend, IInferenceSession};
use crate::protocol::errors::WorkerError;

const ROWS: usize = 7;
const WINDOW: usize = 384;
const STEP: usize = 256;
const TITLE_MAX: usize = 160;
const TEXT_MIN: usize = 20;
const PAD: usize = 64;
const MAX_WINDOWS: usize = 64;
const MASK: u32 = (1 << 17) - 1;
const PRIME: u32 = 0x9E37_79B1;
const ENDINGS: [&str; 20] = [
    "google chrome", "chrome", "brave", "mozilla firefox", "firefox", "microsoft\u{200b} edge", "microsoft edge", "edge", "opera", "vivaldi",
    "safari", "chromium", "arc", "zen browser", "tor browser", "private browsing", "incognito", "inprivate", "personal", "profile 0",
];
const BRACKETED: [&str; 7] = ["brave", "chrome", "firefox", "edge", "private browsing", "incognito", "inprivate"];

pub fn prep(s: &str, title: bool) -> String {
    let n: String = s.nfkc().collect::<String>().to_lowercase();
    let n: String = n.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    let mut t = n.split_whitespace().collect::<Vec<_>>().join(" ");
    if !title {
        return t;
    }
    for b in BRACKETED {
        if let Some(x) = t.strip_suffix(&format!("({b})")) {
            t.truncate(x.trim_end().len());
            return t;
        }
    }
    while let Some(k) = ENDINGS.iter().find_map(|e| {
        let x = t.strip_suffix(e)?.trim_end();
        Some(x.strip_suffix(['-', '\u{2013}', '\u{2014}', '|'])?.trim_end().len())
    }) {
        t.truncate(k);
    }
    t
}

pub fn windows(chars: usize) -> Vec<usize> {
    (0..chars.saturating_sub(WINDOW / 3).max(1)).step_by(STEP).collect()
}

fn base(c: char) -> u32 {
    match c {
        'đ' => 100,
        c if c.is_ascii() || ('\u{AC00}'..='\u{D7A3}').contains(&c) => c as u32,
        c => std::iter::once(c).nfd().next().unwrap_or(c) as u32,
    }
}

fn word(a: u32) -> bool {
    matches!(a, 97..=122 | 48 | 0xAC00..=0xD7A3) || ((0xC0..0x2000).contains(&a) && a != 0xD7 && a != 0xF7)
}

fn mix(h: u32) -> u32 {
    let h = (h ^ (h >> 15)).wrapping_mul(0x85EB_CA6B);
    h ^ (h >> 13)
}

fn row(h: u32) -> i64 {
    i64::from((h & MASK).max(1))
}

fn gram(a: &[u32], i: usize, n: usize, seed: u32) -> i64 {
    let mut h = seed;
    for k in (0..n).rev() {
        let c = if i >= k { a[i - k] } else { 0 };
        h = (h ^ c).wrapping_mul(PRIME);
        h ^= h >> 15;
    }
    row(mix(h))
}

fn words(a: &[u32], seed: u32) -> Vec<i64> {
    let mut p = seed;
    a.iter()
        .map(|&c| {
            if !word(c) {
                p = seed;
                return 0;
            }
            p = (p ^ c).wrapping_mul(PRIME);
            p ^= p >> 15;
            row(mix(p))
        })
        .collect()
}

pub fn ids(text: &[char], len: usize) -> Vec<i64> {
    let t = &text[..text.len().min(len)];
    let a: Vec<u32> = t.iter().map(|&c| c as u32).collect();
    let b: Vec<u32> = t.iter().map(|&c| base(c)).collect();
    let (wa, wb) = (words(&a, 6), words(&b, 7));
    let mut o = vec![0; len * ROWS];
    for i in 0..a.len() {
        let r = [gram(&a, i, 1, 1), gram(&a, i, 2, 2), gram(&a, i, 3, 3), gram(&b, i, 4, 4), gram(&b, i, 6, 5), wa[i], wb[i]];
        o[i * ROWS..(i + 1) * ROWS].copy_from_slice(&r);
    }
    o
}

pub struct ExplicitText {
    session: Box<dyn IInferenceSession>,
}

impl ExplicitText {
    pub fn file(model_dir: &Path) -> PathBuf {
        model_dir.join(MODEL_DIR).join(MODEL_FILE)
    }

    // PRIVACY: this model decides what is covered, so only the exact file this version was tested with is loaded.
    pub fn is_ours(path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.len() == MODEL_SIZE)
            && std::fs::read(path).is_ok_and(|b| Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect::<String>() == MODEL_SHA256)
    }

    pub fn new(backend: &dyn IInferenceBackend, device: &DeviceInfo, path: &Path, cache: Option<&Path>) -> Result<Self, WorkerError> {
        Ok(Self { session: backend.load(path, device, cache, None::<&HashMap<String, Vec<i64>>>)? })
    }

    fn run(&self, parts: &[&[char]], len: usize) -> Result<Vec<[f32; 2]>, WorkerError> {
        let data: Vec<i64> = parts.iter().flat_map(|p| ids(p, len)).collect();
        let feed = HostTensor::l("ids", data, &[parts.len() as i64, len as i64, ROWS as i64]);
        let out = self.session.run(&[feed])?;
        let logits = out
            .into_values()
            .find_map(|mut t| t.floats.take())
            .filter(|f| f.len() == parts.len() * 2)
            .ok_or_else(|| WorkerError::Internal("explicit text: unexpected output".into()))?;
        Ok(logits.as_chunks::<2>().0.to_vec())
    }

    pub fn title(&self, title: &str) -> Result<Option<f32>, WorkerError> {
        let t: Vec<char> = prep(title, true).chars().take(TITLE_MAX).collect();
        if t.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.run(&[&t], t.len().next_multiple_of(PAD))?[0][0]))
    }

    pub fn text(&self, text: &str) -> Result<Option<[f32; 3]>, WorkerError> {
        let t: Vec<char> = prep(text, false).chars().collect();
        if t.len() < TEXT_MIN {
            return Ok(None);
        }
        let parts: Vec<&[char]> = windows(t.len()).into_iter().take(MAX_WINDOWS).map(|a| &t[a..t.len().min(a + WINDOW)]).collect();
        let len = parts.iter().map(|p| p.len()).max().unwrap_or(PAD).next_multiple_of(PAD);
        let mut s: Vec<f32> = self.run(&parts, len)?.into_iter().map(|r| r[1]).collect();
        s.sort_by(|a, b| b.total_cmp(a));
        let all = s[0] + (s.iter().map(|x| (x - s[0]).exp()).sum::<f32>() / s.len() as f32).ln();
        let two = &s[..s.len().min(2)];
        Ok(Some([two.iter().sum::<f32>() / two.len() as f32, s[0], all]))
    }

    pub fn judge(&self, items: &[ExplicitItem]) -> Result<Vec<f32>, WorkerError> {
        let mut out = Vec::with_capacity(items.len() * 4);
        for i in items {
            out.push(self.title(&i.title)?.unwrap_or(f32::NAN));
            let mut best = [f32::NAN; 3];
            for b in &i.blocks {
                if let Some(s) = self.text(b)? {
                    best = std::array::from_fn(|k| best[k].max(s[k]));
                }
            }
            out.extend(best);
        }
        Ok(out)
    }
}
