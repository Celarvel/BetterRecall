// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall Embedding 1.0 precision choice (`inference.embeddingPrecision`), file naming,
//! display names, and selection rules shared by Setup, the agent, the UI, and the worker.

/// `inference.embeddingPrecision` values, in Settings order.
pub const EMBEDDING_PRECISIONS: [&str; 3] = ["auto", "fp16", "int8"];

/// `inference.embeddingModel` values, in Settings order (0.4.6 X3a).
pub const EMBEDDING_MODELS: [&str; 4] = ["auto", "betterrecall", "siglip2", "text"];

/// Maps a worker model folder name to its user-facing embedding family (`X3a`).
pub fn family_of_component(component: &str) -> Option<&'static str> {
    match component.trim() {
        COMPONENT_FULL => Some("betterrecall"),
        COMPONENT_LITE => Some("text"),
        "siglip2-base" => Some("siglip2"),
        _ => None,
    }
}

/// Model id of BetterRecall Embedding 1.0 (fine-tuned EmbeddingGemma 2).
pub const MODEL_ID_BETTERRECALL_1_0: &str = "Celarvel/BetterRecall-Embedding-1.0";
/// Model id of stock EmbeddingGemma 2 (kept for older installs).
pub const MODEL_ID_STOCK_GEMMA2: &str = "google/embeddinggemma-2";

/// Folder/component id of the full embedder.
pub const COMPONENT_FULL: &str = "embeddinggemma-2";
/// Folder/component id of the Lite (text-only) embedder.
pub const COMPONENT_LITE: &str = "embeddinggemma-2-lite";

/// Concrete precision build shipped for each ONNX graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmbeddingPrecision {
    Fp16,
    Int8,
}

impl EmbeddingPrecision {
    pub const ALL: [Self; 2] = [Self::Fp16, Self::Int8];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fp16 => "fp16",
            Self::Int8 => "int8",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "fp16" => Some(Self::Fp16),
            "int8" => Some(Self::Int8),
            _ => None,
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::Fp16 => Self::Int8,
            Self::Int8 => Self::Fp16,
        }
    }
}

/// Real file name of a logical graph `file` (e.g. `"text.onnx"`) at `precision` (e.g. `"fp16"` ->
/// `"text.fp16.onnx"`). Pure.
pub fn precision_file(logical: &str, precision: &str) -> String {
    if let Some(stem) = crate::strip_suffix_ci(logical, ".onnx") {
        format!("{stem}.{precision}.onnx")
    } else if let Some((stem, ext)) = logical.rsplit_once('.') {
        format!("{stem}.{precision}.{ext}")
    } else {
        format!("{logical}.{precision}")
    }
}

/// Every precision graph file `inference.embeddingPrecision` chooses between for the full or Lite
/// embedder component.
pub fn choice_files(lite: bool) -> Vec<&'static str> {
    if lite {
        vec!["text.fp16.onnx", "text.int8.onnx"]
    } else {
        vec![
            "text.fp16.onnx",
            "text.int8.onnx",
            "vision.fp16.onnx",
            "vision.int8.onnx",
            "nsfw_head.fp32.onnx",
            "nsfw_head.int8.onnx",
        ]
    }
}

/// Graph files needed for a concrete `precision`.
pub fn files_for_precision(precision: EmbeddingPrecision, lite: bool) -> Vec<&'static str> {
    match (precision, lite) {
        (EmbeddingPrecision::Fp16, true) => vec!["text.fp16.onnx"],
        (EmbeddingPrecision::Int8, true) => vec!["text.int8.onnx"],
        (EmbeddingPrecision::Fp16, false) => {
            vec!["text.fp16.onnx", "vision.fp16.onnx", "nsfw_head.fp32.onnx"]
        }
        (EmbeddingPrecision::Int8, false) => {
            vec!["text.int8.onnx", "vision.int8.onnx", "nsfw_head.int8.onnx"]
        }
    }
}

/// Graph files wanted for `precision_setting` (`"auto"` wants both so the benchmark can pick the
/// fastest passing precision; `"fp16"` or `"int8"` wants that precision).
pub fn wanted_files(precision_setting: &str, lite: bool) -> Vec<&'static str> {
    match EmbeddingPrecision::parse(precision_setting) {
        Some(p) => files_for_precision(p, lite),
        None => choice_files(lite),
    }
}

/// Which of [`choice_files`] a PC keeps: `wanted`, plus the other precision if already on disk and
/// `wanted` is not yet complete on disk (so embedding keeps working while the new precision
/// downloads). When `chosen_after_bench` is `Some(p)` under `auto`, only `p`'s files are kept so
/// the unused precision can be pruned.
pub fn keep_files(
    precision_setting: &str,
    lite: bool,
    chosen_after_bench: Option<EmbeddingPrecision>,
    on_disk: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    let wanted = match (EmbeddingPrecision::parse(precision_setting), chosen_after_bench) {
        (Some(p), _) => files_for_precision(p, lite),
        (None, Some(p)) => files_for_precision(p, lite),
        (None, None) => choice_files(lite),
    };
    let mut keep = wanted.clone();
    let ready = wanted.iter().all(|f| on_disk(f));
    if !ready {
        for f in choice_files(lite) {
            if on_disk(f) && !keep.contains(&f) {
                keep.push(f);
            }
        }
    }
    keep
}

/// User-facing display name for an embedding model id (`google/embeddinggemma-2` keeps
/// "EmbeddingGemma 2" for older installs; everything else shows "BetterRecall Embedding 1.0").
pub fn display_name(model_id: &str, lite: bool) -> &'static str {
    display_name_for_release(model_id, None, lite)
}

/// User-facing display name accounting for an optional manifest `release` (e.g. `"1.1"`).
pub fn display_name_for_release(
    model_id: &str,
    release: Option<&str>,
    lite: bool,
) -> &'static str {
    if model_id.trim() == MODEL_ID_STOCK_GEMMA2 {
        if lite {
            "EmbeddingGemma 2 Lite"
        } else {
            "EmbeddingGemma 2"
        }
    } else if release.map(str::trim) == Some("1.1") {
        if lite {
            "BetterRecall Embedding 1.1 Lite"
        } else {
            "BetterRecall Embedding 1.1"
        }
    } else if lite {
        "BetterRecall Embedding 1.0 Lite"
    } else {
        "BetterRecall Embedding 1.0"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_file_inserts_precision_before_extension() {
        assert_eq!("text.fp16.onnx", precision_file("text.onnx", "fp16"));
        assert_eq!("vision.int8.onnx", precision_file("vision.onnx", "int8"));
        assert_eq!("text.fp16.onnx", precision_file("text.ONNX", "fp16"));
    }

    #[test]
    fn keep_files_prunes_unused_precision_when_wanted_is_ready() {
        let keep = keep_files("int8", false, None, |f| {
            matches!(
                f,
                "text.int8.onnx" | "vision.int8.onnx" | "nsfw_head.int8.onnx" | "text.fp16.onnx"
            )
        });
        assert_eq!(
            vec!["text.int8.onnx", "vision.int8.onnx", "nsfw_head.int8.onnx"],
            keep
        );

        // While int8 is not yet on disk, keep fp16 so search/indexing keeps working.
        let keep = keep_files("int8", false, None, |f| {
            matches!(f, "text.fp16.onnx" | "vision.fp16.onnx" | "nsfw_head.fp32.onnx")
        });
        assert!(keep.contains(&"text.int8.onnx"));
        assert!(keep.contains(&"vision.int8.onnx"));
        assert!(keep.contains(&"nsfw_head.int8.onnx"));
        assert!(keep.contains(&"text.fp16.onnx"));
        assert!(keep.contains(&"vision.fp16.onnx"));
        assert!(keep.contains(&"nsfw_head.fp32.onnx"));

        // Under auto after bench picked fp16, only fp16 stays.
        let keep = keep_files("auto", true, Some(EmbeddingPrecision::Fp16), |_| true);
        assert_eq!(vec!["text.fp16.onnx"], keep);
    }

    #[test]
    fn files_for_precision_includes_nsfw_head_for_full_only() {
        assert!(files_for_precision(EmbeddingPrecision::Int8, false).contains(&"nsfw_head.int8.onnx"));
        assert!(files_for_precision(EmbeddingPrecision::Fp16, false).contains(&"nsfw_head.fp32.onnx"));
        assert_eq!(vec!["text.int8.onnx"], files_for_precision(EmbeddingPrecision::Int8, true));
        assert!(choice_files(false).contains(&"nsfw_head.fp32.onnx"));
        assert!(choice_files(false).contains(&"nsfw_head.int8.onnx"));
        assert!(!choice_files(true).contains(&"nsfw_head.int8.onnx"));
    }

    #[test]
    fn display_name_keeps_gemma_only_for_old_model_id() {
        assert_eq!(
            "BetterRecall Embedding 1.0",
            display_name(MODEL_ID_BETTERRECALL_1_0, false)
        );
        assert_eq!(
            "BetterRecall Embedding 1.0 Lite",
            display_name(MODEL_ID_BETTERRECALL_1_0, true)
        );
        assert_eq!(
            "BetterRecall Embedding 1.1",
            display_name_for_release(MODEL_ID_BETTERRECALL_1_0, Some("1.1"), false)
        );
        assert_eq!(
            "BetterRecall Embedding 1.1 Lite",
            display_name_for_release(MODEL_ID_BETTERRECALL_1_0, Some("1.1"), true)
        );
        assert_eq!(
            "EmbeddingGemma 2",
            display_name(MODEL_ID_STOCK_GEMMA2, false)
        );
        assert_eq!(
            "EmbeddingGemma 2 Lite",
            display_name(MODEL_ID_STOCK_GEMMA2, true)
        );
    }
}
