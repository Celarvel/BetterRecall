// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Constants and helpers for the 0.4.6 explicit-content filter (CNN + Embedding 1.1 head).

use crate::embedding_models::precision_file;

pub const NSFW_LEVELS: [&str; 3] = ["fast", "balanced", "strongest"];

pub const NSFW_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

pub const FILTER_COMPONENT: &str = "nsfw-filter";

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

pub fn filter_file(precision: &str) -> String {
    precision_file("model.onnx", precision)
}

pub fn filter_choice_files() -> [&'static str; 3] {
    ["model.fp32.onnx", "model.fp16.onnx", "model.int8.onnx"]
}
