// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The names of the model kinds, the memory share of the worker and what a choice came from.

pub const KIND_EMBEDDER: &str = "embedder";
pub const KIND_NSFW: &str = "nsfw";
pub const KIND_OCR: &str = "ocr";
pub const KIND_WHISPER: &str = "whisper";
pub const KIND_NER: &str = "ner";

pub const WORKER_SHARE_LITE_MB: f64 = 3072.0;

pub const HEADROOM_MIN_MB: f64 = 1536.0;
pub const HEADROOM_SHARE: f64 = 0.15;

pub fn worker_share_for(lite_edition: bool, total_ram_mb: f64) -> f64 {
    let machine = crate::hw_balance::ram_budget_mb(total_ram_mb);
    if lite_edition {
        machine.min(WORKER_SHARE_LITE_MB)
    } else {
        machine
    }
}

pub fn worker_share_mb(lite_edition: bool) -> f64 {
    worker_share_for(lite_edition, crate::hw_balance::total_ram_mb())
}

pub fn over_budget(mem_mb: Option<f64>, budget_mb: f64) -> bool {
    mem_mb.is_some_and(|m| m > budget_mb)
}

pub fn headroom_ok(available_mb: f64, total_mb: f64) -> bool {
    if available_mb <= 0.0 || total_mb <= 0.0 {
        return true;
    }
    available_mb >= HEADROOM_MIN_MB.max(total_mb * HEADROOM_SHARE)
}

pub fn captured_monitors(attached: &[i32], chosen: &[i32]) -> i32 {
    let all = (attached.len() as i32).max(1);
    if chosen.is_empty() {
        return all;
    }
    let mut distinct: Vec<i32> = chosen.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    let n = if attached.is_empty() {
        distinct.len()
    } else {
        distinct.iter().filter(|i| attached.contains(i)).count()
    };
    (n as i32).max(1)
}

pub fn char_error_rate(expected: &str, got: &str) -> f64 {
    let norm = |s: &str| -> Vec<char> {
        s.split_whitespace()
            .flat_map(|w| w.chars())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let a = norm(expected);
    let b = norm(got);
    if a.is_empty() {
        return if b.is_empty() { 0.0 } else { 1.0 };
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    (prev[b.len()] as f64 / a.len() as f64).min(1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickSource {
    Auto,
    User,
    Cap,
}

impl PickSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::User => "user",
            Self::Cap => "cap",
        }
    }
}

