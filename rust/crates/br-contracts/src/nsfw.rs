// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Constants and helpers for the 0.4.6 explicit-content filter (CNN + Embedding 1.1 head).

use crate::embedding_models::precision_file;

pub const NSFW_LEVELS: [&str; 3] = ["fast", "balanced", "strongest"];

pub const NSFW_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

pub const FILTER_COMPONENT: &str = "nsfw-filter";

pub const NPU_PRECISION: &str = "fp16";

pub fn level_rank(level: &str) -> u8 {
    match level {
        "strongest" => 2,
        "fast" | "balanced" => 1,
        _ => 0,
    }
}

pub fn effective_level(level: &str, head_available: bool) -> &'static str {
    if !head_available {
        return "balanced";
    }
    match level {
        "fast" => "fast",
        "balanced" => "balanced",
        _ => "strongest",
    }
}

pub fn runs_filter(effective: &str) -> bool {
    matches!(effective, "balanced" | "strongest")
}

pub fn filter_needed_after_load(pre_level: &str, level: &str) -> bool {
    !runs_filter(pre_level) && runs_filter(level)
}

pub fn filter_file(precision: &str) -> String {
    precision_file("model.onnx", precision)
}

pub fn filter_choice_files() -> [&'static str; 3] {
    ["model.fp32.onnx", "model.fp16.onnx", "model.int8.onnx"]
}

pub fn head_possible(s: &crate::Settings) -> bool {
    crate::Edition::parse(&s.inference.edition) != crate::Edition::Lite
        && matches!(s.inference.embedding_model.trim(), "" | "auto" | "betterrecall")
}

pub fn filter_model_wanted(s: &crate::Settings) -> bool {
    s.privacy.nsfw_filter && runs_filter(effective_level(&s.privacy.nsfw_level, head_possible(s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_runs_when_the_loaded_embedder_has_no_head() {
        let _why = br_testwhy::why!("ac6e8f6: NSFW gate was skipped after embedder fallback to a model without an NSFW head; fast must fall back to balanced CNN filter");
        let pre = effective_level("fast", true);
        let now = effective_level("fast", false);
        assert!(!runs_filter(pre));
        assert!(filter_needed_after_load(pre, now));
        assert!(!filter_needed_after_load(now, now));
        assert!(!filter_needed_after_load(pre, pre));
        assert!(!filter_needed_after_load("strongest", "balanced"));
    }
}
