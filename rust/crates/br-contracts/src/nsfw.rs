// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Constants and helpers for the 0.4.6 explicit-content filter (CNN + search-model head).

use crate::embedding_models::precision_file;

pub const NSFW_LEVELS: [&str; 3] = ["fast", "balanced", "strongest"];

pub const LEVEL_NEW_INSTALL: &str = "balanced";

pub const FILTER_ALONE: &str = "filter";

pub const SECOND_LOOK_HINT: f64 = 0.02;
pub const LEVEL_BEFORE_080: &str = "strongest";

pub const NSFW_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

pub const THRESHOLD_MIN: f64 = 0.3;
pub const THRESHOLD_MAX: f64 = 0.95;

pub const FILTER_COMPONENT: &str = "nsfw-filter";

pub const NPU_PRECISION: &str = "fp16";

pub fn level_rank(level: &str) -> u8 {
    match level {
        "strongest" => 3,
        "balanced" => 2,
        "fast" => 1,
        _ => 0,
    }
}

pub fn effective_level(level: &str, head_available: bool) -> &'static str {
    if !head_available {
        return FILTER_ALONE;
    }
    match level {
        "fast" => "fast",
        "balanced" => "balanced",
        _ => "strongest",
    }
}

pub fn runs_filter(effective: &str) -> bool {
    matches!(effective, FILTER_ALONE | "balanced" | "strongest")
}

pub fn filter_runs_first(effective: &str) -> bool {
    matches!(effective, FILTER_ALONE | "strongest")
}

pub fn head_decides(effective: &str) -> bool {
    effective != FILTER_ALONE
}

pub fn second_look(effective: &str) -> bool {
    matches!(effective, "balanced" | "strongest")
}

pub fn head_possible(s: &crate::Settings) -> bool {
    crate::Edition::parse(&s.inference.edition) != crate::Edition::Lite
        && matches!(s.inference.embedding_model.trim(), "" | "auto" | "betterrecall")
}

pub fn filter_model_wanted(s: &crate::Settings) -> bool {
    s.privacy.nsfw_filter && runs_filter(effective_level(&s.privacy.nsfw_level, head_possible(s)))
}

pub fn filter_state(p: &crate::settings::PrivacySettings) -> &str {
    if p.nsfw_filter { &p.nsfw_level } else { "off" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelAfter<'a> {
    pub level: &'a str,
    pub chosen_at: &'a str,
}

pub fn download_then_level(level: &str, chosen_at: &str) -> String {
    format!("{FILTER_COMPONENT}@{level}@{chosen_at}")
}

pub fn level_after_download(target: &str) -> (&str, Option<LevelAfter<'_>>) {
    let known = |level: &str| NSFW_LEVELS.contains(&level);
    let parts: Vec<&str> = target.split('@').collect();
    match parts[..] {
        [FILTER_COMPONENT, level, chosen_at] if known(level) && (chosen_at == "off" || known(chosen_at)) => {
            (FILTER_COMPONENT, Some(LevelAfter { level, chosen_at }))
        }
        _ => (target, None),
    }
}

pub fn filter_needed_after_load(pre_level: &str, level: &str) -> bool {
    !filter_runs_first(pre_level) && filter_runs_first(level)
}

pub fn filter_file(precision: &str) -> String {
    precision_file("model.onnx", precision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_runs_when_the_loaded_embedder_has_no_head() {
        let _why = br_testwhy::why!("ac6e8f6: NSFW gate was skipped after embedder fallback to a model without an NSFW head; every level must fall back to the filter alone");
        let pre = effective_level("fast", true);
        let now = effective_level("fast", false);
        assert!(!runs_filter(pre));
        assert!(filter_needed_after_load(pre, now));
        assert!(!filter_needed_after_load(now, now));
        assert!(!filter_needed_after_load(pre, pre));
        assert!(!filter_needed_after_load("strongest", FILTER_ALONE));
        assert!(filter_needed_after_load("balanced", FILTER_ALONE));
    }
}
