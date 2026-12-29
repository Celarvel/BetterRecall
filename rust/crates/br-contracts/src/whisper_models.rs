// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Whisper model classes and the mode caps.

use crate::model_pick::{self, PickSource};
use crate::performance::WhisperRule;
use crate::WhisperBenchRow;

pub const LARGE: &str = "large-v3-turbo";
pub const SMALL: &str = "small";
pub const BASE: &str = "base";
pub const MODELS: [&str; 3] = [LARGE, SMALL, BASE];
pub const BENCH_CLIP_S: f64 = 10.0;
pub const SHIPPED_PRECISION: &str = "ov";
pub const VAD_COMPONENT: &str = "silero-vad";

pub fn component_id(model: &str) -> &'static str {
    match model.trim() {
        SMALL => "whisper-small",
        BASE => "whisper-base",
        _ => "whisper-large-v3-turbo",
    }
}

pub fn is_speech_component(id: &str) -> bool {
    id == VAD_COMPONENT || MODELS.iter().any(|m| component_id(m) == id)
}

pub fn audio_model(setting: &str, cap: WhisperRule, installed: &dyn Fn(&str) -> bool) -> &'static str {
    let s = setting.trim().to_ascii_lowercase();
    if let Some(m) = MODELS.iter().copied().find(|m| *m == s) {
        return m;
    }
    MODELS
        .iter()
        .copied()
        .find(|m| cap_allows(cap, m) && installed(component_id(m)))
        .unwrap_or_else(|| largest_allowed(cap))
}

pub fn class_rank(model: &str) -> i32 {
    match model {
        LARGE => 3,
        SMALL => 2,
        BASE => 1,
        _ => 0,
    }
}

pub fn cap_rank(cap: WhisperRule) -> i32 {
    match cap {
        WhisperRule::Base => class_rank(BASE),
        WhisperRule::Small => class_rank(SMALL),
        WhisperRule::Uncapped => class_rank(LARGE),
    }
}

pub fn cap_allows(cap: WhisperRule, model: &str) -> bool {
    class_rank(model) <= cap_rank(cap)
}

pub fn cannot_keep_up(rows: &[WhisperBenchRow]) -> bool {
    let mut ok = rows.iter().filter(|r| r.ok).peekable();
    ok.peek().is_some() && ok.all(|r| r.rtf > 1.0)
}

pub fn largest_allowed(cap: WhisperRule) -> &'static str {
    match cap {
        WhisperRule::Base => BASE,
        WhisperRule::Small => SMALL,
        WhisperRule::Uncapped => LARGE,
    }
}

pub fn wanted_size(setting: &str, cap: WhisperRule) -> (Option<&'static str>, PickSource) {
    let s = setting.trim().to_ascii_lowercase();
    if let Some(m) = MODELS.into_iter().find(|m| *m == s) {
        return (Some(m), PickSource::User);
    }
    if cap == WhisperRule::Uncapped {
        (None, PickSource::Auto)
    } else {
        (Some(largest_allowed(cap)), PickSource::Cap)
    }
}

pub fn normalized_words(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn transcript_error(expected: &str, got: &str) -> f64 {
    model_pick::char_error_rate(&normalized_words(expected), &normalized_words(got))
}
