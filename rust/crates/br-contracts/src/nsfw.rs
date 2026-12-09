// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Constants and helpers for the 0.4.6 explicit-content filter (CNN + Embedding 1.1 head).

use crate::embedding_models::precision_file;

/// Valid values of `privacy.nsfwLevel`.
pub const NSFW_LEVELS: [&str; 3] = ["fast", "balanced", "strongest"];

/// Valid values of `privacy.nsfwPrecision`.
pub const NSFW_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

/// Model catalog component id for Celarvel NSFW Filter 1.0.
pub const FILTER_COMPONENT: &str = "nsfw-filter";

/// Privacy strength rank for `privacy.nsfwLevel`.
/// `strongest` (2) > `fast` / `balanced` (1). Switching between `fast` and `balanced` is not
/// a weakening (different models, neither is a subset of the other).
pub fn level_rank(level: &str) -> u8 {
    match level {
        "strongest" => 2,
        "fast" | "balanced" => 1,
        _ => 0,
    }
}

/// Effective gate level given the user setting and whether an embedding head is available.
/// When no head is available (Lite, SigLIP 2, text-only, or 1.0 manifest without a head),
/// the gate runs `"balanced"` (CNN only).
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

/// Precision-suffixed model file name inside `models/nsfw-filter/` (`model.<p>.onnx`).
pub fn filter_file(precision: &str) -> String {
    precision_file("model.onnx", precision)
}

/// All selectable CNN precision files inside `models/nsfw-filter/`.
pub fn filter_choice_files() -> [&'static str; 3] {
    ["model.fp32.onnx", "model.fp16.onnx", "model.int8.onnx"]
}
