// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! NSFW filter level and precision, embedding family and runtime choices (0.4.6 X1h, X3c).

use crate::i18n::{tr, trf};
use crate::views::settings_schema::SettingChoice;

pub const CHOICES_NSFW_LEVEL: &[SettingChoice] = &[
    SettingChoice { value: "off", label: "Off" },
    SettingChoice { value: "fast", label: "Normal: checked by the search model" },
    SettingChoice { value: "balanced", label: "High: checked by the image filter model" },
    SettingChoice { value: "strongest", label: "Strictest: both; blocks if either finds explicit content" },
];

pub const NSFW_FILTER_LABEL: &str = "Filter explicit images";
pub const NSFW_LEVEL_DESC: &str = "Explicit frames are deleted and never indexed. High and Strictest need the image filter model.";
pub const NSFW_LEVEL_NO_HEAD: &str = "The search model cannot check images on this PC right now, so the image filter model checks them at every level.";
pub const NSFW_DOWNLOAD_TITLE: &str = "Download the image filter model?";
pub const NSFW_DOWNLOAD_TEXT: &str = "This setting needs the image filter model ({0}). The setting changes when the model is downloaded and checked. Until then, the current setting stays.";
pub const NSFW_DOWNLOAD_FAILED: &str = "The filter setting stays as it was.";
pub const NSFW_DOWNLOAD_SAVED: &str = "The image filter model is downloading. The filter setting changes when it is ready.";

pub const CHOICES_NSFW_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic (benchmark picks)" },
    SettingChoice { value: "fp32", label: "FP32" },
    SettingChoice { value: "fp16", label: "FP16" },
    SettingChoice { value: "int8", label: "INT8 (smallest, catches a little less)" },
];

pub const NSFW_PRECISION_LABEL: &str = "Image filter precision";
pub const NSFW_THRESHOLD_LABEL: &str = "Sensitivity of the search-vector check";
pub const NSFW_THRESHOLD_DESC: &str = "0.8 is the tested setting. Lower blocks more.";

pub fn filter_model_asked(old: &br_contracts::Settings, new: &br_contracts::Settings) -> bool {
    use br_contracts::nsfw::{filter_model_wanted, filter_state, level_rank};
    let rank = |s: &br_contracts::Settings| level_rank(filter_state(&s.privacy));
    rank(new) > rank(old) && filter_model_wanted(new)
}

pub fn filter_model_to_fetch(list: &crate::mock::ModelsList) -> Option<i64> {
    list.components
        .iter()
        .find(|c| c.id == br_contracts::nsfw::FILTER_COMPONENT)
        .filter(|c| c.state != "complete")
        .map(|c| c.bytes)
}

pub fn nsfw_loaded_line(precision: Option<&str>) -> Option<String> {
    let p = precision?.trim();
    (!p.is_empty()).then(|| trf("Loaded: {0}", &[&p.to_ascii_uppercase()]))
}

pub fn nsfw_marked_row(rows: &[br_contracts::NsfwBenchRow]) -> Option<(usize, bool)> {
    match rows.iter().position(|r| r.chosen) {
        Some(i) => Some((i, true)),
        None => fastest_nsfw_row(rows).map(|i| (i, false)),
    }
}

pub const EXPERIMENTAL: &str = "(Experimental)";
pub const PLUGIN_EP_PREFIX: &str = "Plugin:";

pub fn is_experimental_ep(ep: &str) -> bool {
    ep.starts_with(PLUGIN_EP_PREFIX)
}

pub fn ep_label(ep: &str) -> &str {
    ep.strip_prefix(PLUGIN_EP_PREFIX).unwrap_or(ep)
}

pub fn device_name(name: &str, ep: &str) -> String {
    let t = name.trim_end();
    if !is_experimental_ep(ep) {
        return t.to_string();
    }
    let suffix = tr(EXPERIMENTAL);
    if t.ends_with(EXPERIMENTAL) || t.ends_with(suffix) {
        t.to_string()
    } else {
        format!("{t} {suffix}")
    }
}

pub fn chosen_device_name(chosen: &str, devices: &[crate::mock::BenchDevice]) -> String {
    match devices
        .iter()
        .find(|d| d.ok && d.device.eq_ignore_ascii_case(chosen) && is_experimental_ep(&d.ep))
    {
        Some(d) => device_name(chosen, &d.ep),
        None => chosen.to_string(),
    }
}

pub fn nsfw_bench_line(row: &br_contracts::NsfwBenchRow, mark: Option<bool>) -> String {
    let device = if is_experimental_ep(&row.ep) {
        device_name(&row.device, &row.ep)
    } else {
        row.device.to_ascii_uppercase()
    };
    let precision = row.precision.to_ascii_uppercase();
    let base = if row.ok {
        trf("{0} {1}: {2} ms", &[&device, &precision, &crate::i18n::decimal(row.ms, 1)])
    } else {
        trf("{0} {1}: failed", &[&device, &precision])
    };
    match mark {
        Some(true) => trf("{0} (benchmark pick)", &[&base]),
        Some(false) => trf("{0} (fastest)", &[&base]),
        None => base,
    }
}

pub fn fastest_nsfw_row(rows: &[br_contracts::NsfwBenchRow]) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.ok && r.ms > 0.0)
        .min_by(|a, b| a.1.ms.total_cmp(&b.1.ms))
        .map(|(i, _)| i)
}

pub const CHOICES_EMBEDDING_MODEL: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "betterrecall", label: "BetterRecall Embedding 1.2" },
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

pub fn reembed_confirm_text(family: &str, captures: Option<i64>, eta_secs: Option<i64>) -> String {
    let Some(captures) = captures else {
        return trf(
            "Switching to {0} indexes your whole history again. Search finds only re-indexed captures until it finishes.",
            &[&family_label(family)],
        );
    };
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

pub const CHOICES_RUNTIME: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic (benchmark)" },
    SettingChoice { value: "openvino:npu", label: "OpenVINO NPU" },
    SettingChoice { value: "openvino:gpu", label: "OpenVINO GPU" },
    SettingChoice { value: "openvino:cpu", label: "OpenVINO CPU" },
    SettingChoice { value: "ort:cpu", label: "ONNX Runtime CPU" },
    SettingChoice { value: "directml:gpu", label: "DirectML GPU" },
];

pub fn runtime_pair_value(runtime: &str, device: &str) -> String {
    if runtime == "auto" {
        "auto".to_string()
    } else {
        format!("{runtime}:{}", device.to_ascii_lowercase())
    }
}

pub fn split_runtime_pair(value: &str) -> (String, Option<String>) {
    match value.split_once(':') {
        Some((rt, dev)) => (rt.to_string(), Some(dev.to_string())),
        None => (value.to_string(), None),
    }
}

fn runtime_of_ep(ep: &str) -> Option<&'static str> {
    match ep.to_ascii_lowercase().as_str() {
        "openvino" => Some("openvino"),
        "cpu" => Some("ort"),
        "directml" | "dml" => Some("directml"),
        _ => None,
    }
}

pub fn runtime_pairs(devices: &[crate::mock::BenchDevice]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in devices {
        let Some(runtime) = runtime_of_ep(&d.ep) else { continue };
        let device = d.device.to_ascii_lowercase();
        let valid = match runtime {
            "openvino" => matches!(device.as_str(), "npu" | "gpu" | "cpu"),
            "ort" => device == "cpu",
            _ => device == "gpu",
        };
        let v = runtime_pair_value(runtime, &device);
        if valid && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

pub fn runtime_offered(value: &str, current: &str, pairs: Option<&[String]>) -> bool {
    value == "auto" || value == current || pairs.is_none_or(|p| p.iter().any(|x| x == value))
}

pub fn runtime_label(runtime: &str) -> &'static str {
    match runtime {
        "openvino" => "OpenVINO",
        "ort" => "ONNX Runtime",
        "directml" => "DirectML",
        _ => tr("Automatic (benchmark)"),
    }
}

pub fn recs_need_confirm<'a>(mut selected: impl Iterator<Item = (&'a str, &'a str, bool)>, current_family: &str) -> Option<String> {
    selected.find_map(|(key, value, needs_confirm)| {
        let family = recommended_value(value);
        (key == "inference.embeddingModel"
            && (needs_confirm || switch_needs_reembed(current_family, &family)))
        .then_some(family)
    })
}

pub fn recommended_suffix(label: &str, recommended: bool) -> String {
    if recommended {
        trf("{0} (Recommended)", &[&label])
    } else {
        label.to_string()
    }
}

pub fn recommended_value(raw: &str) -> String {
    let t = raw.trim();
    serde_json::from_str::<String>(t).unwrap_or_else(|_| t.to_string())
}

pub fn ocr_device_label(device: &str) -> &'static str {
    crate::views::settings_schema::find_descriptor("ocr.device")
        .and_then(|d| d.choices.iter().find(|c| c.value.eq_ignore_ascii_case(device)))
        .map_or("CPU", |c| tr(c.label))
}

pub fn ocr_screens_per_min(ms: f64, keyframes_per_min: f64) -> Option<i64> {
    (ms > 0.0).then(|| (60_000.0 / ms).min(keyframes_per_min.max(0.0)).round() as i64)
}

pub fn ocr_marked_rows(
    rows: &[br_contracts::OcrBenchRow],
    engine: &str,
    device: &str,
    recs: &[(String, String)],
) -> Vec<(bool, bool)> {
    let rec = |key: &str| {
        recs.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| recommended_value(v))
    };
    let rec_engine = rec("ocr.engine");
    let rec_device = rec("ocr.device");
    let fastest_br = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.ok && r.engine == br_contracts::OCR_BENCH_BR)
        .min_by(|a, b| a.1.ms.total_cmp(&b.1.ms))
        .map(|(i, _)| i);
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let windows = r.engine == br_contracts::OCR_BENCH_WINDOWS;
            let in_use = if windows {
                engine == "windows"
            } else {
                engine == "onnx" && r.device.eq_ignore_ascii_case(device)
            };
            let recommended = r.ok
                && if windows {
                    rec_engine.as_deref() == Some("windows")
                } else if let Some(d) = rec_device.as_deref() {
                    r.device.eq_ignore_ascii_case(d)
                } else {
                    rec_engine.as_deref() == Some("onnx") && fastest_br == Some(i)
                };
            (in_use, recommended)
        })
        .collect()
}

pub fn bench_picks(r: &crate::mock::BenchReport) -> Vec<(&'static str, String)> {
    let Some(inf) = r.inference.as_ref() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(o) = inf
        .ocr
        .iter()
        .find(|o| o.picked && o.engine == br_contracts::OCR_BENCH_BR)
    {
        if let Some(m) = &o.model {
            out.push(("ocr.model", m.clone()));
        }
        if let Some(p) = &o.precision {
            out.push(("ocr.precision", p.clone()));
        }
        out.push(("ocr.device", o.device.clone()));
    }
    if let Some(w) = inf.whisper.iter().find(|w| w.picked) {
        out.push(("audio.whisperModel", w.model.clone()));
    }
    if let Some(n) = inf.ner.iter().find(|n| n.picked) {
        out.push(("inference.nerPrecision", n.precision.clone()));
    }
    if let Some(n) = inf.nsfw.iter().find(|n| n.chosen) {
        out.push(("privacy.nsfwPrecision", n.precision.clone()));
    }
    out
}

pub fn pick_caption(key: &str, current: &str, picks: &[(&'static str, String)]) -> Option<String> {
    if current != "auto" {
        return None;
    }
    let (_, value) = picks.iter().find(|(k, _)| *k == key)?;
    let label = crate::views::settings_schema::find_descriptor(key)
        .and_then(|d| d.choices.iter().find(|c| c.value == value.as_str()))
        .map_or_else(|| value.clone(), |c| tr(c.label).to_string());
    Some(trf("Chosen by the benchmark: {0}", &[&label]))
}

pub fn over_budget_note(picked: bool, mem_mb: Option<f64>, lite_edition: bool) -> Option<&'static str> {
    let share = br_contracts::model_pick::worker_share_mb(lite_edition);
    (picked && br_contracts::model_pick::over_budget(mem_mb, share)).then(|| tr("Over the memory budget"))
}

pub fn ner_bench_line(row: &br_contracts::NerBenchRow) -> String {
    let name = trf("Name detector {0}", &[&row.precision.to_ascii_uppercase()]);
    let device = ocr_device_label(&row.device);
    let line = if row.ok {
        trf("{0} on {1}: {2} ms", &[&name, &device, &format!("{:.0}", row.ms)])
    } else {
        trf("{0} on {1}: failed", &[&name, &device])
    };
    if row.picked {
        trf("{0} (benchmark pick)", &[&line])
    } else {
        line
    }
}

pub fn whisper_bench_line(row: &br_contracts::WhisperBenchRow) -> String {
    let name = trf("Whisper {0}", &[&row.model]);
    let line = if row.ok {
        trf(
            "{0} on {1}: {2} s for 10 s of audio",
            &[&name, &row.device, &crate::i18n::decimal(row.rtf * br_contracts::whisper_models::BENCH_CLIP_S, 1)],
        )
    } else {
        trf("{0} on {1}: failed", &[&name, &row.device])
    };
    if row.picked {
        trf("{0} (benchmark pick)", &[&line])
    } else {
        line
    }
}

pub fn ocr_bench_line(
    row: &br_contracts::OcrBenchRow,
    per_min: Option<i64>,
    in_use: bool,
    recommended: bool,
) -> String {
    let engine = if row.engine == br_contracts::OCR_BENCH_WINDOWS {
        tr("Windows OCR").to_string()
    } else {
        let name = match row.model.as_deref() {
            Some("lite") => tr("BetterRecall OCR 2.0 Lite"),
            _ => tr("BetterRecall OCR 2.0"),
        };
        match row.precision.as_deref() {
            Some(p) => format!("{name} {}", p.to_ascii_uppercase()),
            None => name.to_string(),
        }
    };
    let device = ocr_device_label(&row.device);
    let mut line = if !row.ok {
        trf("{0} on {1}: failed", &[&engine, &device])
    } else {
        let base = trf("{0} on {1}: {2} ms", &[&engine, &device, &format!("{:.0}", row.ms)]);
        let base = match per_min {
            Some(n) => trf("{0}, about {1} screens a minute", &[&base, &n.to_string()]),
            None => base,
        };
        if row.error.is_some() {
            trf("{0}, too slow, runs skipped", &[&base])
        } else {
            base
        }
    };
    if row.picked {
        line = trf("{0} (benchmark pick)", &[&line]);
    }
    if in_use {
        line = trf("{0} (in use)", &[&line]);
    }
    if recommended {
        line = recommended_suffix(&line, true);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_devices_keep_the_experimental_suffix() {
        let _why = br_testwhy::why!("documented: AMD WinML plugin EP labels strip Plugin: and keep the (Experimental) suffix on Bench, Settings, and Home (81acbd5, agents.md 3.12)");
        let ep = "Plugin:VitisAIExecutionProvider";
        assert_eq!("AMD NPU (Experimental)", device_name("AMD NPU (Experimental)", ep));
        assert_eq!("NPU (Experimental)", device_name("NPU", ep));
        assert_eq!("NPU", device_name("NPU", "OpenVINO"));
        assert_eq!("VitisAIExecutionProvider", ep_label(ep));
        assert_eq!("DirectML", ep_label("DirectML"));
        let row = br_contracts::NsfwBenchRow {
            device: "AMD NPU (Experimental)".to_string(),
            ep: ep.to_string(),
            precision: "int8".to_string(),
            ok: true,
            ms: 4.0,
            diff: None,
            error: None,
            chosen: false,
            mem_mb: None,
        };
        assert!(nsfw_bench_line(&row, None).starts_with("AMD NPU (Experimental) INT8"));
        let dev = |device: &str, ep: &str| crate::mock::BenchDevice {
            device: device.to_string(),
            ep: ep.to_string(),
            ok: true,
            image_ms: 1.0,
            text_ms: 1.0,
            cosine: 1.0,
            error: None,
            model: None,
            compile_ms: None,
            adapter: None,
            mem_mb: None,
        };
        assert_eq!("NPU (Experimental)", chosen_device_name("NPU", &[dev("CPU", "CPU"), dev("NPU", ep)]));
        assert_eq!("GPU", chosen_device_name("GPU", &[dev("GPU", "DirectML")]));
    }

    #[test]
    fn capped_ocr_row_says_its_runs_were_skipped() {
        let _why = br_testwhy::why!("01faf27: OCR bench rows stopped early for slow devices must display too slow, runs skipped (agents.md 3.6, 5)");
        let row = br_contracts::OcrBenchRow {
            engine: "betterrecall".into(),
            device: "cpu".into(),
            ok: true,
            ms: 25_000.0,
            error: Some("too slow, runs skipped".into()),
            ..Default::default()
        };
        assert!(ocr_bench_line(&row, None, false, false).ends_with(": 25000 ms, too slow, runs skipped"));
        let fine = br_contracts::OcrBenchRow { error: None, ..row };
        assert!(!ocr_bench_line(&fine, None, false, false).contains("skipped"));
    }

    #[test]
    fn over_budget_note_only_on_a_picked_row_above_the_share() {
        let _why = br_testwhy::why!("O8 (01faf27): Over the memory budget note must appear only on picked bench rows exceeding the edition memory share (agents.md 3.6, 5)");
        assert_eq!(Some("Over the memory budget"), over_budget_note(true, Some(20_000.0), false));
        assert_eq!(None, over_budget_note(false, Some(20_000.0), false));
        assert_eq!(None, over_budget_note(true, Some(500.0), false));
        assert_eq!(Some("Over the memory budget"), over_budget_note(true, Some(20_000.0), true));
        assert_eq!(None, over_budget_note(true, None, true));
    }

    fn dev(device: &str, ep: &str) -> crate::mock::BenchDevice {
        crate::mock::BenchDevice {
            device: device.to_string(),
            ep: ep.to_string(),
            ok: true,
            image_ms: 10.0,
            text_ms: 2.0,
            cosine: 1.0,
            error: None,
            model: None,
            compile_ms: None,
            adapter: None,
            mem_mb: None,
        }
    }

    #[test]
    fn only_a_higher_level_waits_for_the_filter_model() {
        let _why = br_testwhy::why!("U6 review 4: Strictest to High with the model missing asked for a download and never changed the level");
        let at = |on: bool, level: &str| {
            let mut s = br_contracts::Settings::default();
            s.privacy.nsfw_filter = on;
            s.privacy.nsfw_level = level.to_string();
            s
        };
        assert!(filter_model_asked(&at(true, "fast"), &at(true, "balanced")));
        assert!(filter_model_asked(&at(false, "strongest"), &at(true, "balanced")));
        assert!(!filter_model_asked(&at(true, "strongest"), &at(true, "balanced")));
        assert!(!filter_model_asked(&at(true, "strongest"), &at(true, "fast")));
        assert!(!filter_model_asked(&at(false, "fast"), &at(true, "fast")));
    }

    #[test]
    fn nsfw_choices_match_the_contract() {
        let _why = br_testwhy::why!("documented: UI NSFW level/precision and embedding family choices must match br_contracts enums with Off as an extra first entry (D-59)");
        assert_eq!("off", CHOICES_NSFW_LEVEL[0].value);
        let levels: Vec<_> = CHOICES_NSFW_LEVEL[1..].iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::nsfw::NSFW_LEVELS.to_vec(), levels);
        let precisions: Vec<_> = CHOICES_NSFW_PRECISION.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::nsfw::NSFW_PRECISIONS.to_vec(), precisions);
        let families: Vec<_> = CHOICES_EMBEDDING_MODEL.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::embedding_models::EMBEDDING_MODELS.to_vec(), families);
    }

    #[test]
    fn family_recommendations_ask_before_applying() {
        let _why = br_testwhy::why!("documented: applying a benchmark recommendation that switches embedding family must request re-index confirmation first (fe95e06, agents.md 3.6)");
        let sel = [("inference.device", "\"gpu\"", false), ("inference.embeddingModel", "\"siglip2\"", true)];
        assert_eq!(
            Some("siglip2".to_string()),
            recs_need_confirm(sel.iter().map(|(k, v, c)| (*k, *v, *c)), "auto")
        );
        let plain = [("inference.embeddingModel", "\"auto\"", false)];
        assert_eq!(None, recs_need_confirm(plain.iter().map(|(k, v, c)| (*k, *v, *c)), "text"));
        assert_eq!(
            Some("auto".to_string()),
            recs_need_confirm(plain.iter().map(|(k, v, c)| (*k, *v, *c)), "siglip2")
        );
        assert_eq!("ONNX Runtime", runtime_label("ort"));
    }

    #[test]
    fn reembed_only_when_the_space_changes() {
        let _why = br_testwhy::why!("documented: switching between BetterRecall and text keeps the vector space, while switching to or from SigLIP 2 requires re-embedding (agents.md 3.10, 3.12)");
        assert!(switch_needs_reembed("betterrecall", "siglip2"));
        assert!(switch_needs_reembed("text", "siglip2"));
        assert!(switch_needs_reembed("siglip2", "auto"));
        assert!(!switch_needs_reembed("betterrecall", "text"));
        assert!(!switch_needs_reembed("auto", "betterrecall"));
        assert_eq!(
            "Switching to SigLIP 2 indexes 12,345 captures again (about 1 h 30 min). Until that is finished, search finds only the captures that are done.",
            reembed_confirm_text("siglip2", Some(12_345), Some(5_400))
        );
        assert!(!reembed_confirm_text("siglip2", Some(3), None).contains("about"));
        assert!(reembed_confirm_text("siglip2", None, None).contains("whole history"));
    }

    #[test]
    fn runtime_pairs_list_valid_pairs_once() {
        let _why = br_testwhy::why!("documented: inference.runtime and inference.device allow only valid pairs (openvino:npu/gpu/cpu, ort:cpu, directml:gpu) listed once (agents.md 3.10)");
        let devices = vec![
            dev("NPU", "OpenVINO"),
            dev("GPU", "OpenVINO"),
            dev("cpu", "CPU"),
            dev("gpu", "DirectML"),
            dev("gpu", "DirectML"),
            dev("npu", "DirectML"),
        ];
        let pairs = runtime_pairs(&devices);
        assert_eq!(vec!["openvino:npu", "openvino:gpu", "ort:cpu", "directml:gpu"], pairs);
        for p in &pairs {
            assert!(CHOICES_RUNTIME.iter().any(|c| c.value == p), "{p}");
        }
        assert!(runtime_offered("auto", "auto", Some(&pairs)));
        assert!(!runtime_offered("openvino:cpu", "auto", Some(&pairs)));
        assert!(runtime_offered("openvino:cpu", "openvino:cpu", Some(&pairs)));
        assert!(runtime_offered("openvino:cpu", "auto", None));
        assert_eq!("auto", runtime_pair_value("auto", "gpu"));
        assert_eq!(("ort".to_string(), Some("cpu".to_string())), split_runtime_pair("ort:cpu"));
        assert_eq!("SigLIP 2 (Recommended)", recommended_suffix("SigLIP 2", true));
        assert_eq!("siglip2", recommended_value("\"siglip2\""));
        assert_eq!("auto", recommended_value("auto"));
    }
}
