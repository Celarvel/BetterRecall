// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! NSFW filter level and precision, embedding family and runtime choices (0.4.6 X1h, X3c).

#![allow(dead_code)]

use crate::i18n::{tr, trf};
use crate::views::settings_schema::SettingChoice;

pub const NSFW_LEVEL_KEY: &str = "privacy.nsfwLevel";
pub const NSFW_PRECISION_KEY: &str = "privacy.nsfwPrecision";
pub const EMBEDDING_MODEL_KEY: &str = "inference.embeddingModel";
pub const RUNTIME_KEY: &str = "inference.runtime";
pub const NSFW_COMPONENT: &str = "nsfw-filter";

pub const CHOICES_NSFW_LEVEL: &[SettingChoice] = &[
    SettingChoice { value: "fast", label: "Fast: checks the search vector only" },
    SettingChoice { value: "balanced", label: "Balanced: the image filter only" },
    SettingChoice { value: "strongest", label: "Strongest: both; blocks if either finds explicit content" },
];

pub const NSFW_LEVEL_LABEL: &str = "Filter strength";
pub const NSFW_LEVEL_DESC: &str = "Lite and PCs that index screens by text use Balanced.";
pub const NSFW_LEVEL_NO_HEAD: &str = "Fast and Strongest need BetterRecall Embedding.";

pub const CHOICES_NSFW_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic (benchmark picks)" },
    SettingChoice { value: "fp32", label: "FP32" },
    SettingChoice { value: "fp16", label: "FP16" },
    SettingChoice { value: "int8", label: "INT8 (smallest, catches a little less)" },
];

pub const NSFW_PRECISION_LABEL: &str = "Image filter precision";
pub const NSFW_THRESHOLD_LABEL: &str = "Sensitivity of the search-vector check";
pub const NSFW_THRESHOLD_DESC: &str = "0.8 is the tested setting. Lower blocks more.";
pub const NSFW_THRESHOLD_MIN: f64 = 0.5;
pub const NSFW_THRESHOLD_MAX: f64 = 0.95;

pub fn nsfw_level_disabled_reason(head_available: bool) -> Option<&'static str> {
    (!head_available).then(|| tr(NSFW_LEVEL_NO_HEAD))
}

pub fn nsfw_threshold_enabled(level: &str) -> bool {
    level != "balanced"
}

pub fn nsfw_precision_label(value: &str) -> &'static str {
    CHOICES_NSFW_PRECISION
        .iter()
        .find(|c| c.value == value)
        .map_or(tr("Automatic"), |c| tr(c.label))
}

pub fn nsfw_loaded_line(loaded: Option<&str>) -> Option<String> {
    let p = loaded?.trim();
    (!p.is_empty()).then(|| trf("Loaded: {0}", &[&p.to_ascii_uppercase()]))
}

#[derive(Debug, Clone, PartialEq)]
pub struct NsfwBenchRow {
    pub device: String,
    pub precision: String,
    pub ms: f64,
    pub ok: bool,
}

pub fn nsfw_bench_line(row: &NsfwBenchRow, chosen: bool) -> String {
    let device = row.device.to_ascii_uppercase();
    let precision = row.precision.to_ascii_uppercase();
    let base = if row.ok {
        trf("{0} {1}: {2} ms", &[&device, &precision, &format!("{:.1}", row.ms)])
    } else {
        trf("{0} {1}: failed", &[&device, &precision])
    };
    if chosen {
        trf("{0} (in use)", &[&base])
    } else {
        base
    }
}

pub const CHOICES_EMBEDDING_MODEL: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "betterrecall", label: "BetterRecall Embedding 1.1" },
    SettingChoice { value: "siglip2", label: "SigLIP 2" },
    SettingChoice { value: "text", label: "Text only" },
];

pub fn embedding_space(family: &str) -> &'static str {
    if family == "siglip2" { "siglip2" } else { "betterrecall" }
}

pub fn switch_needs_reembed(from: &str, to: &str) -> bool {
    embedding_space(from) != embedding_space(to)
}

pub fn family_label(family: &str) -> &'static str {
    CHOICES_EMBEDDING_MODEL
        .iter()
        .find(|c| c.value == family)
        .map_or(tr("Automatic"), |c| tr(c.label))
}

pub fn reembed_confirm_text(family: &str, captures: i64, eta_secs: Option<i64>) -> String {
    let n = crate::mock::types::format_int_commas(captures);
    match eta_secs {
        Some(s) => trf(
            "Switching to {0} re-indexes {1} captures (about {2}). Search finds only re-indexed captures until it finishes.",
            &[&family_label(family), &n, &crate::views::reindex::format_eta(s)],
        ),
        None => trf(
            "Switching to {0} re-indexes {1} captures. Search finds only re-indexed captures until it finishes.",
            &[&family_label(family), &n],
        ),
    }
}

pub const REEMBED_CONFIRM_TITLE: &str = "Re-index your captures?";
pub const REEMBED_CONFIRM_OK: &str = "Switch and re-index";

pub fn download_prompt_title(name: &str, bytes: i64) -> String {
    trf("Download {0} ({1})?", &[&name, &crate::mock::types::format_bytes(bytes)])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeOption {
    pub runtime: &'static str,
    pub device: String,
    pub adapter: Option<String>,
    pub label: String,
}

fn runtime_of_ep(ep: &str) -> Option<&'static str> {
    match ep.to_ascii_lowercase().as_str() {
        "openvino" => Some("openvino"),
        "cpu" => Some("ort"),
        "directml" | "dml" => Some("directml"),
        _ => None,
    }
}

fn runtime_device_label(runtime: &str, device: &str, adapter: Option<&str>) -> String {
    let dev = device.to_ascii_uppercase();
    match runtime {
        "openvino" => format!("OpenVINO {dev}"),
        "ort" => format!("ONNX Runtime {dev}"),
        _ => match adapter.filter(|a| !a.trim().is_empty()) {
            Some(a) => format!("DirectML {dev} ({})", a.trim()),
            None => format!("DirectML {dev}"),
        },
    }
}

pub fn runtime_options(devices: &[br_contracts::BenchDevice]) -> Vec<RuntimeOption> {
    let mut out = vec![RuntimeOption {
        runtime: "auto",
        device: "auto".to_string(),
        adapter: None,
        label: tr("Automatic").to_string(),
    }];
    for d in devices {
        let Some(runtime) = runtime_of_ep(&d.ep) else { continue };
        let device = d.device.to_ascii_lowercase();
        let valid = match runtime {
            "openvino" => matches!(device.as_str(), "npu" | "gpu" | "cpu"),
            "ort" => device == "cpu",
            _ => device == "gpu",
        };
        if !valid {
            continue;
        }
        let adapter = (runtime == "directml").then(|| d.adapter.clone()).flatten();
        if out
            .iter()
            .any(|o| o.runtime == runtime && o.device == device && o.adapter == adapter)
        {
            continue;
        }
        let label = runtime_device_label(runtime, &device, adapter.as_deref());
        out.push(RuntimeOption { runtime, device, adapter, label });
    }
    out
}

pub fn selected_runtime_index(options: &[RuntimeOption], runtime: &str, device: &str, adapter: &str) -> usize {
    options
        .iter()
        .position(|o| {
            o.runtime == runtime
                && o.device.eq_ignore_ascii_case(device)
                && (o.runtime != "directml"
                    || o.adapter.as_deref().is_none_or(|a| a.eq_ignore_ascii_case(adapter)))
        })
        .unwrap_or(0)
}

pub fn recommended_suffix(label: &str, recommended: bool) -> String {
    if recommended {
        trf("{0} (Recommended)", &[&label])
    } else {
        label.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(device: &str, ep: &str, adapter: Option<&str>) -> br_contracts::BenchDevice {
        br_contracts::BenchDevice {
            device: device.to_string(),
            ep: ep.to_string(),
            ok: true,
            image_ms: 10.0,
            text_ms: 2.0,
            cosine: 1.0,
            error: None,
            model: None,
            text_device: None,
            compile_ms: None,
            adapter: adapter.map(str::to_string),
            adapter_auto: false,
        }
    }

    #[test]
    fn nsfw_choices_match_the_spec_values() {
        let levels: Vec<_> = CHOICES_NSFW_LEVEL.iter().map(|c| c.value).collect();
        assert_eq!(vec!["fast", "balanced", "strongest"], levels);
        let precisions: Vec<_> = CHOICES_NSFW_PRECISION.iter().map(|c| c.value).collect();
        assert_eq!(vec!["auto", "fp32", "fp16", "int8"], precisions);
        assert_eq!("INT8 (smallest, catches a little less)", nsfw_precision_label("int8"));
        assert_eq!("Automatic", nsfw_precision_label("weird"));
        assert!(nsfw_threshold_enabled("fast") && nsfw_threshold_enabled("strongest"));
        assert!(!nsfw_threshold_enabled("balanced"));
        assert_eq!(None, nsfw_level_disabled_reason(true));
        assert_eq!(Some(NSFW_LEVEL_NO_HEAD), nsfw_level_disabled_reason(false));
        assert_eq!(Some("Loaded: INT8".to_string()), nsfw_loaded_line(Some("int8")));
        assert_eq!(None, nsfw_loaded_line(Some(" ")));
    }

    #[test]
    fn nsfw_bench_line_marks_the_build_in_use() {
        let row = NsfwBenchRow { device: "cpu".into(), precision: "fp16".into(), ms: 12.34, ok: true };
        let line = nsfw_bench_line(&row, true);
        assert!(line.contains("FP16") && line.contains("12.3 ms") && line.ends_with("(in use)"), "{line}");
        let bad = NsfwBenchRow { ok: false, ..row };
        assert!(nsfw_bench_line(&bad, false).ends_with("FP16: failed"));
    }

    #[test]
    fn reembed_only_when_the_space_changes() {
        assert!(switch_needs_reembed("betterrecall", "siglip2"));
        assert!(switch_needs_reembed("text", "siglip2"));
        assert!(switch_needs_reembed("siglip2", "auto"));
        assert!(!switch_needs_reembed("betterrecall", "text"));
        assert!(!switch_needs_reembed("auto", "betterrecall"));
        let t = reembed_confirm_text("siglip2", 12_345, Some(5_400));
        assert_eq!(
            "Switching to SigLIP 2 re-indexes 12,345 captures (about 1 h 30 min). Search finds only re-indexed captures until it finishes.",
            t
        );
        assert!(!reembed_confirm_text("siglip2", 3, None).contains("about"));
    }

    #[test]
    fn runtime_options_list_valid_pairs_once() {
        let devices = vec![
            dev("npu", "OpenVINO", None),
            dev("gpu", "OpenVINO", None),
            dev("cpu", "OpenVINO", None),
            dev("cpu", "CPU", None),
            dev("gpu", "DirectML", Some("NVIDIA GeForce RTX 3050")),
            dev("gpu", "DirectML", Some("NVIDIA GeForce RTX 3050")),
            dev("npu", "DirectML", None),
        ];
        let opts = runtime_options(&devices);
        let labels: Vec<_> = opts.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            vec![
                "Automatic",
                "OpenVINO NPU",
                "OpenVINO GPU",
                "OpenVINO CPU",
                "ONNX Runtime CPU",
                "DirectML GPU (NVIDIA GeForce RTX 3050)",
            ],
            labels
        );
        assert_eq!(4, selected_runtime_index(&opts, "ort", "cpu", ""));
        assert_eq!(5, selected_runtime_index(&opts, "directml", "gpu", "nvidia geforce rtx 3050"));
        assert_eq!(0, selected_runtime_index(&opts, "directml", "npu", ""));
        assert_eq!("SigLIP 2 (Recommended)", recommended_suffix("SigLIP 2", true));
        assert_eq!("Download SigLIP 2 (1.2 GB)?", download_prompt_title("SigLIP 2", 1_288_490_189));
    }
}
