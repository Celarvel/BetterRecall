// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which NER model file belongs on this PC (`model.int8.onnx` on the CPU, `model.onnx` on an
//! iGPU/GPU).

pub const FULL_FILE: &str = "model.onnx";
pub const CPU_FILE: &str = "model.int8.onnx";

pub const NER_PRECISIONS: [&str; 3] = ["auto", "full", "int8"];

pub const BENCH_TEXT: &str =
    "Please call Maria Gonzalez at maria.gonzalez@example.com about the March invoice.";
pub const BENCH_SPANS: [&str; 2] = ["Maria Gonzalez", "maria.gonzalez@example.com"];
pub const NER_BENCH_DEVICES: [&str; 3] = ["cpu", "igpu", "gpu"];
pub const NER_PICK_DEVICES: [&str; 4] = ["cpu", "igpu", "gpu", "npu"];

pub fn bench_precision(file_is_cpu: bool) -> &'static str {
    if file_is_cpu { "int8" } else { "full" }
}

pub fn spans_found(text: &str, wanted: &[&str], found: &[(i32, i32)]) -> bool {
    let u16_index = |byte: usize| text[..byte].encode_utf16().count() as i32;
    wanted.iter().all(|w| {
        text.find(w).is_some_and(|b| {
            let start = u16_index(b);
            let end = start + w.encode_utf16().count() as i32;
            found.iter().any(|&(s, len)| s < end && s + len > start)
        })
    })
}

pub fn pick_candidate(r: &crate::NerBenchRow) -> crate::model_pick::PickCandidate {
    crate::model_pick::PickCandidate {
        class: "ner".to_string(),
        precision: Some(if r.precision == "int8" { "int8" } else { "fp32" }.to_string()),
        device: r.device.clone(),
        class_rank: 1,
        cost: r.ms,
        mem_mb: r.mem_mb,
        ok: r.ok,
        headroom_ok: true,
        capped: false,
    }
}

pub fn mark_pick(rows: &mut [crate::NerBenchRow]) -> Option<usize> {
    mark_pick_in(rows, f64::INFINITY)
}

pub fn mark_pick_in(rows: &mut [crate::NerBenchRow], budget_mb: f64) -> Option<usize> {
    let cands: Vec<_> = rows.iter().map(pick_candidate).collect();
    let picked = crate::model_pick::pick_in_budget(&cands, crate::model_pick::NER_MS, budget_mb);
    for (i, r) in rows.iter_mut().enumerate() {
        r.picked = Some(i) == picked;
        r.meets_target = r.ok && crate::model_pick::meets_target(r.ms, crate::model_pick::NER_MS);
    }
    picked
}

pub fn apply_pick(
    precision: &str,
    ocr_device: &str,
    inference_device: &str,
    pick: Option<&crate::model_pick::ModelPick>,
) -> (String, bool, crate::model_pick::PickSource) {
    use crate::model_pick::PickSource;
    let p = precision.trim();
    if p != "auto" {
        return (
            device_setting_for(ocr_device, inference_device, p).to_string(),
            p != "full",
            PickSource::User,
        );
    }
    let cpu_only = matches!(inference_device.trim(), "cpu" | "npu") || ocr_device.trim() == "cpu";
    match pick {
        Some(k) if NER_PICK_DEVICES.contains(&k.device.as_str()) && !(cpu_only && k.device != "cpu") => (
            k.device.clone(),
            k.precision.as_deref() == Some("int8"),
            PickSource::Auto,
        ),
        _ => (device_setting_for(ocr_device, inference_device, p).to_string(), true, PickSource::Auto),
    }
}

pub fn pick_file(precision: &str, pick: &crate::model_pick::ModelPick) -> Option<&'static str> {
    if precision.trim() != "auto" || !NER_PICK_DEVICES.contains(&pick.device.as_str()) {
        return None;
    }
    Some(if pick.precision.as_deref() == Some("int8") {
        CPU_FILE
    } else {
        FULL_FILE
    })
}

pub fn device_setting_for(ocr_device: &str, inference_device: &str, precision: &str) -> &'static str {
    if precision.trim() == "int8" {
        return "cpu";
    }
    device_setting(ocr_device, inference_device)
}

pub fn uses_cpu_file(ocr_device: &str, inference_device: &str, precision: &str) -> bool {
    match precision.trim() {
        "full" => false,
        "int8" => true,
        _ => runs_on_cpu(ocr_device, inference_device),
    }
}

pub fn choice_files() -> [&'static str; 2] {
    [FULL_FILE, CPU_FILE]
}

pub fn device_setting(ocr_device: &str, inference_device: &str) -> &'static str {
    if matches!(inference_device.trim(), "cpu" | "npu") {
        return "cpu";
    }
    match ocr_device.trim() {
        "igpu" => "igpu",
        "gpu" => "gpu",
        _ => "cpu",
    }
}

pub fn runs_on_cpu(ocr_device: &str, inference_device: &str) -> bool {
    device_setting(ocr_device, inference_device) == "cpu"
}

pub fn keep_files(ner_on_cpu: bool, on_disk: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let (wanted, other) = if ner_on_cpu {
        (CPU_FILE, FULL_FILE)
    } else {
        (FULL_FILE, CPU_FILE)
    };
    let mut keep = vec![wanted];
    if !on_disk(wanted) && on_disk(other) {
        keep.push(other);
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_pick_prefers_full_within_150_ms_and_spans_match_by_overlap() {
        let _why = br_testwhy::why!("documented: NER model pick prefers full precision within the 150 ms target and falls back to fastest runnable (agents.md 3.5)");
        let row = |p: &str, d: &str, ms: f64| crate::NerBenchRow {
            precision: p.to_string(),
            device: d.to_string(),
            ms,
            ok: true,
            ..Default::default()
        };
        let mut rows = vec![row("int8", "cpu", 40.0), row("full", "cpu", 120.0), row("full", "igpu", 30.0)];
        assert_eq!(Some(2), mark_pick(&mut rows));
        rows[2].ok = false;
        assert_eq!(Some(1), mark_pick(&mut rows));
        rows[1].ms = 400.0;
        assert_eq!(Some(0), mark_pick(&mut rows));
        let name = BENCH_TEXT.find("Maria").unwrap() as i32;
        let mail = BENCH_TEXT.find("maria.").unwrap() as i32;
        assert!(spans_found(BENCH_TEXT, &BENCH_SPANS, &[(name, 5), (mail + 3, 4)]));
        assert!(!spans_found(BENCH_TEXT, &BENCH_SPANS, &[(name, 5)]));
    }

    #[test]
    fn gpu_pick_gives_way_to_cpu_device_settings() {
        let _why = br_testwhy::why!("ac6e8f6: NER GPU bench pick ignored explicit CPU or GPU-yield device settings; apply_pick must honour CPU and NPU settings");
        let gpu = crate::model_pick::ModelPick::of(
            crate::model_pick::KIND_NER,
            &pick_candidate(&crate::NerBenchRow {
                precision: "full".to_string(),
                device: "gpu".to_string(),
                ms: 30.0,
                ok: true,
                ..Default::default()
            }),
            crate::model_pick::NER_MS,
            crate::model_pick::PickKey::default(),
            String::new(),
        );
        assert_eq!("gpu", apply_pick("auto", "auto", "auto", Some(&gpu)).0);
        assert_eq!("cpu", apply_pick("auto", "npu", "npu", Some(&gpu)).0, "GPU yield");
        assert_eq!("cpu", apply_pick("auto", "cpu", "cpu", Some(&gpu)).0);
        assert_eq!("cpu", apply_pick("auto", "cpu", "auto", Some(&gpu)).0);
    }

    #[test]
    fn apply_pick_follows_the_pick_for_auto_only() {
        let _why = br_testwhy::why!("documented: NER bench pick applies only when settings are auto; explicit user precision overrides it (agents.md 3.10)");
        let pick = crate::model_pick::ModelPick::of(
            crate::model_pick::KIND_NER,
            &pick_candidate(&crate::NerBenchRow {
                precision: "full".to_string(),
                device: "igpu".to_string(),
                ms: 30.0,
                ok: true,
                ..Default::default()
            }),
            crate::model_pick::NER_MS,
            Default::default(),
            String::new(),
        );
        use crate::model_pick::PickSource;
        assert_eq!(("igpu".to_string(), false, PickSource::Auto), apply_pick("auto", "auto", "auto", Some(&pick)));
        assert_eq!(("cpu".to_string(), true, PickSource::Auto), apply_pick("auto", "auto", "auto", None));
        assert_eq!(("cpu".to_string(), true, PickSource::User), apply_pick("int8", "igpu", "auto", Some(&pick)));
    }

    #[test]
    fn amd_npu_pick_is_applied_and_selects_the_full_file() {
        let _why = br_testwhy::why!("D-2 (2c6aea8): AMD NPU NER picks were dropped because npu was missing from NER_PICK_DEVICES; npu pick must apply and select full model");
        let npu = crate::model_pick::ModelPick::of(
            crate::model_pick::KIND_NER,
            &pick_candidate(&crate::NerBenchRow {
                precision: "full".to_string(),
                device: "npu".to_string(),
                ms: 20.0,
                ok: true,
                ..Default::default()
            }),
            crate::model_pick::NER_MS,
            Default::default(),
            String::new(),
        );
        assert_eq!("npu", apply_pick("auto", "auto", "auto", Some(&npu)).0);
        assert_eq!("cpu", apply_pick("auto", "cpu", "auto", Some(&npu)).0);
        assert_eq!("cpu", apply_pick("auto", "auto", "npu", Some(&npu)).0);
        assert_eq!(Some(FULL_FILE), pick_file("auto", &npu));
        assert!(!NER_BENCH_DEVICES.contains(&"npu"));
    }

    #[test]
    fn precision_rules() {
        let _why = br_testwhy::why!("documented: inference.nerPrecision int8 runs on CPU model.int8.onnx while full selects model.onnx (agents.md 3.10)");
        assert!(uses_cpu_file("auto", "auto", "auto"));
        assert!(!uses_cpu_file("igpu", "auto", "auto"));
        assert!(!uses_cpu_file("auto", "auto", "full"));
        assert!(uses_cpu_file("igpu", "auto", "int8"));
        assert_eq!("cpu", device_setting_for("igpu", "auto", "int8"));
        assert_eq!("igpu", device_setting_for("igpu", "auto", "full"));
        assert_eq!("cpu", device_setting_for("auto", "auto", "full"));
    }

    #[test]
    fn device_setting_rules() {
        let _why = br_testwhy::why!("documented: NER device routing follows OCR/inference device settings and falls back to CPU on auto/npu or yield (agents.md 3.5, 3.10)");
        assert_eq!("cpu", device_setting("auto", "auto"));
        assert_eq!("cpu", device_setting("npu", "auto"));
        assert_eq!("cpu", device_setting("cpu", "auto"));
        assert_eq!("igpu", device_setting("igpu", "auto"));
        assert_eq!("gpu", device_setting("gpu", "auto"));
        assert_eq!("cpu", device_setting("igpu", "cpu"));
        assert_eq!("cpu", device_setting("gpu", "npu"));
        assert!(runs_on_cpu("auto", "auto"));
        assert!(!runs_on_cpu("igpu", "auto"));
        assert!(!runs_on_cpu("gpu", "auto"));
        assert!(runs_on_cpu("igpu", "cpu"));
    }

    #[test]
    fn keep_files_cpu_and_gpu_and_transition() {
        let _why = br_testwhy::why!("documented: NER variant pruning keeps the active file until the newly chosen variant is on disk (agents.md 3.2)");
        assert_eq!(vec![CPU_FILE], keep_files(true, |_| false));
        assert_eq!(vec![FULL_FILE], keep_files(false, |_| false));
        assert_eq!(vec![CPU_FILE], keep_files(true, |_| true));
        assert_eq!(vec![FULL_FILE], keep_files(false, |_| true));
        assert_eq!(
            vec![CPU_FILE, FULL_FILE],
            keep_files(true, |f| f == FULL_FILE)
        );
        assert_eq!(
            vec![FULL_FILE, CPU_FILE],
            keep_files(false, |f| f == CPU_FILE)
        );
        assert_eq!([FULL_FILE, CPU_FILE], choice_files());
    }
}
