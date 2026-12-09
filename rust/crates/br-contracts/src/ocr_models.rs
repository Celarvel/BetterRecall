// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5-beta.part2: which OCR recogniser reads, and in which precision (`ocr.model`,
//! `ocr.precision`).

pub const FAKE_OCR_ENGINE: &str = "fake";
pub const FAKE_OCR_REV: &str = "fake";

pub const UNREAD_OCR_REV: &str = "unread";

pub const OCR_MODELS: [&str; 4] = ["auto", "medium", "lite", "original"];
pub const OCR_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

pub const DICT_VI: &str = "dict-vi.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrModel {
    Medium,
    Lite,
    Original,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrPrecision {
    Fp32,
    Fp16,
    Int8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrDeviceClass {
    Cpu,
    OpenVino,
    DirectMl,
}

impl OcrModel {
    pub fn resolve(setting: &str, lite_edition: bool) -> Self {
        match setting.trim() {
            "medium" => Self::Medium,
            "lite" => Self::Lite,
            "original" => Self::Original,
            _ if lite_edition => Self::Lite,
            _ => Self::Medium,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Medium => "medium",
            Self::Lite => "lite",
            Self::Original => "original",
        }
    }

    pub fn from_manifest(field: &str) -> Option<Self> {
        match field {
            "medium" => Some(Self::Medium),
            "lite" => Some(Self::Lite),
            _ => None,
        }
    }

    pub const fn manifest_model(self) -> &'static str {
        match self {
            Self::Original => "",
            m => m.as_str(),
        }
    }

    pub const fn file(self, p: OcrPrecision) -> &'static str {
        match (self, p) {
            (Self::Medium, OcrPrecision::Fp32) => "rec-br.onnx",
            (Self::Medium, OcrPrecision::Fp16) => "rec-br.fp16.onnx",
            (Self::Medium, OcrPrecision::Int8) => "rec-br.int8.onnx",
            (Self::Lite, OcrPrecision::Fp32) => "rec-br-lite.onnx",
            (Self::Lite, OcrPrecision::Fp16) => "rec-br-lite.fp16.onnx",
            (Self::Lite, OcrPrecision::Int8) => "rec-br-lite.int8.onnx",
            (Self::Original, _) => "rec-main.onnx",
        }
    }

    pub const fn dict(self) -> &'static str {
        match self {
            Self::Original => "dict-main.txt",
            _ => DICT_VI,
        }
    }

    pub const fn fallback_order(self) -> &'static [Self] {
        match self {
            Self::Medium => &[Self::Lite],
            Self::Lite => &[Self::Medium],
            Self::Original => &[],
        }
    }

    pub fn precisions(self) -> &'static [OcrPrecision] {
        match self {
            Self::Original => &[OcrPrecision::Fp32],
            _ => &[OcrPrecision::Fp32, OcrPrecision::Fp16, OcrPrecision::Int8],
        }
    }
}

impl OcrPrecision {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "fp32" => Some(Self::Fp32),
            "fp16" => Some(Self::Fp16),
            "int8" => Some(Self::Int8),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fp32 => "fp32",
            Self::Fp16 => "fp16",
            Self::Int8 => "int8",
        }
    }

    pub fn resolve(setting: &str, device: OcrDeviceClass, lite_edition: bool) -> Self {
        let p = match setting.trim() {
            "fp32" => Self::Fp32,
            "fp16" => Self::Fp16,
            "int8" => Self::Int8,
            _ if lite_edition => Self::Int8,
            _ => match device {
                OcrDeviceClass::Cpu => Self::Int8,
                OcrDeviceClass::OpenVino => Self::Fp32,
                OcrDeviceClass::DirectMl => Self::Fp16,
            },
        };
        if p == Self::Fp16 && device == OcrDeviceClass::Cpu {
            Self::Fp32
        } else {
            p
        }
    }

    pub const fn cpu_only(self) -> bool {
        matches!(self, Self::Int8)
    }

    pub const fn fallbacks(self) -> [Self; 2] {
        match self {
            Self::Fp32 => [Self::Fp16, Self::Int8],
            Self::Fp16 => [Self::Fp32, Self::Int8],
            Self::Int8 => [Self::Fp32, Self::Fp16],
        }
    }
}

pub fn variant_files() -> Vec<&'static str> {
    let mut v = Vec::new();
    for m in [OcrModel::Medium, OcrModel::Lite] {
        for &p in m.precisions() {
            v.push(m.file(p));
        }
    }
    v
}

pub fn predicted_device(ocr_device: &str, intel_npu: bool, intel_gpu: bool) -> OcrDeviceClass {
    match ocr_device.trim() {
        "cpu" => OcrDeviceClass::Cpu,
        "gpu" => OcrDeviceClass::DirectMl,
        "npu" if intel_npu => OcrDeviceClass::OpenVino,
        "igpu" if intel_gpu => OcrDeviceClass::OpenVino,
        "npu" | "igpu" => OcrDeviceClass::Cpu,
        _ if intel_npu || intel_gpu => OcrDeviceClass::OpenVino,
        _ => OcrDeviceClass::Cpu,
    }
}

pub fn wanted_files(
    model_setting: &str,
    precision_setting: &str,
    ocr_device: &str,
    lite_edition: bool,
    intel_npu: bool,
    intel_gpu: bool,
) -> Vec<&'static str> {
    if model_setting.trim() == "auto" {
        let classes = if ocr_device.trim() == "auto" {
            let mut c = vec![OcrDeviceClass::Cpu];
            if intel_npu || intel_gpu {
                c.push(OcrDeviceClass::OpenVino);
            }
            c
        } else {
            vec![predicted_device(ocr_device, intel_npu, intel_gpu)]
        };
        let mut v: Vec<&'static str> = Vec::new();
        for m in [OcrModel::Medium, OcrModel::Lite] {
            for &c in &classes {
                let p = OcrPrecision::resolve(precision_setting, c, false);
                let p = if c != OcrDeviceClass::Cpu && p.cpu_only() { OcrPrecision::Fp32 } else { p };
                let f = m.file(p);
                if !v.contains(&f) {
                    v.push(f);
                }
            }
        }
        v.push(DICT_VI);
        return v;
    }
    let model = OcrModel::resolve(model_setting, lite_edition);
    if model == OcrModel::Original {
        return vec![model.file(OcrPrecision::Fp32), model.dict()];
    }
    let device = predicted_device(ocr_device, intel_npu, intel_gpu);
    let p = OcrPrecision::resolve(precision_setting, device, lite_edition);
    vec![model.file(p), model.dict()]
}

pub const BR_SLOW_MS: f64 = 2_000.0;
pub const BR_FAST_DUTY: f64 = 0.10;
pub const WINDOWS_FACTOR: f64 = 5.0;
pub const DEVICE_FACTOR: f64 = 1.5;

pub fn class_rank(model: &str) -> i32 {
    match model.trim() {
        "medium" => 2,
        "lite" => 1,
        _ => 0,
    }
}

pub fn pick_candidate(r: &crate::OcrBenchRow) -> crate::model_pick::PickCandidate {
    crate::model_pick::PickCandidate {
        class: r.model.clone().unwrap_or_default(),
        precision: r.precision.clone(),
        device: r.device.clone(),
        class_rank: class_rank(r.model.as_deref().unwrap_or_default()),
        cost: r.ms,
        mem_mb: r.mem_mb,
        ok: r.ok,
        headroom_ok: true,
        capped: false,
    }
}

pub fn bench_pick(rows: &[crate::OcrBenchRow], target_ms: f64) -> Option<usize> {
    bench_pick_in(rows, target_ms, f64::INFINITY)
}

pub fn bench_pick_in(rows: &[crate::OcrBenchRow], target_ms: f64, budget_mb: f64) -> Option<usize> {
    let br: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].engine == crate::OCR_BENCH_BR)
        .collect();
    let cands: Vec<_> = br.iter().map(|&i| pick_candidate(&rows[i])).collect();
    crate::model_pick::pick_in_budget(&cands, target_ms, budget_mb).map(|k| br[k])
}

pub fn mark_pick(rows: &mut [crate::OcrBenchRow], target_ms: f64) -> Option<usize> {
    mark_pick_in(rows, target_ms, f64::INFINITY)
}

pub fn mark_pick_in(rows: &mut [crate::OcrBenchRow], target_ms: f64, budget_mb: f64) -> Option<usize> {
    let picked = bench_pick_in(rows, target_ms, budget_mb);
    for (i, r) in rows.iter_mut().enumerate() {
        r.picked = Some(i) == picked;
        r.meets_target = r.ok
            && r.engine == crate::OCR_BENCH_BR
            && crate::model_pick::meets_target(r.ms, target_ms);
    }
    picked
}

fn picked_row(rows: &[crate::OcrBenchRow], target_ms: f64) -> Option<&crate::OcrBenchRow> {
    rows.iter()
        .find(|r| r.picked && r.ok && r.engine == crate::OCR_BENCH_BR)
        .or_else(|| bench_pick(rows, target_ms).map(|i| &rows[i]))
}

pub fn engine_choice(
    rows: &[crate::OcrBenchRow],
    keyframes_per_second: f64,
    current_engine: &str,
) -> Option<(&'static str, f64, Option<f64>)> {
    let target = crate::model_pick::duty_target_ms(crate::model_pick::OCR_DUTY, keyframes_per_second);
    let br = picked_row(rows, target)?;
    let win = rows
        .iter()
        .find(|r| r.engine == crate::OCR_BENCH_WINDOWS)
        .filter(|w| w.ok)?;
    let duty = br.ms / 1000.0 * keyframes_per_second;
    let slow = duty > crate::model_pick::OCR_DUTY || br.ms > BR_SLOW_MS || br.ms > WINDOWS_FACTOR * win.ms;
    if win.languages_covered && slow {
        return (current_engine != "windows").then_some(("windows", br.ms, Some(win.ms)));
    }
    let fast = duty <= BR_FAST_DUTY;
    if current_engine == "windows" && (fast || !win.languages_covered) {
        return Some(("onnx", br.ms, Some(win.ms)));
    }
    None
}

pub fn device_choice<'a>(
    rows: &'a [crate::OcrBenchRow],
    current_device: &str,
) -> Option<&'a crate::OcrBenchRow> {
    let br = || {
        rows.iter()
            .filter(|r| r.ok && r.engine == crate::OCR_BENCH_BR && r.ms > 0.0)
    };
    let fastest = br().min_by(|a, b| a.ms.total_cmp(&b.ms))?;
    let current = br()
        .filter(|r| r.device.eq_ignore_ascii_case(current_device.trim()))
        .min_by(|a, b| a.ms.total_cmp(&b.ms))?;
    (!fastest.device.eq_ignore_ascii_case(&current.device) && fastest.ms * DEVICE_FACTOR < current.ms)
        .then_some(fastest)
}

pub fn apply_pick(
    model: &str,
    precision: &str,
    device: &str,
    pick: Option<&crate::model_pick::ModelPick>,
) -> (String, String, String, crate::model_pick::PickSource) {
    let mut used = false;
    let mut take = |setting: &str, picked: Option<String>| match picked {
        Some(v) if setting.trim() == "auto" => {
            used = true;
            v
        }
        _ => setting.to_string(),
    };
    let m = take(model, pick.map(|p| p.class.clone()));
    let p = take(precision, pick.and_then(|p| p.precision.clone()));
    let d = take(device, pick.map(|p| p.device.clone()));
    let any_auto = [model, precision, device].iter().any(|s| s.trim() == "auto");
    let source = if used || any_auto {
        crate::model_pick::PickSource::Auto
    } else {
        crate::model_pick::PickSource::User
    };
    (m, p, d, source)
}

pub fn pick_files(
    model: &str,
    precision: &str,
    device: &str,
    lite_edition: bool,
    pick: &crate::model_pick::ModelPick,
) -> Option<[&'static str; 2]> {
    let (m, p, _, _) = apply_pick(model, precision, device, Some(pick));
    let model = OcrModel::resolve(&m, lite_edition);
    let prec = if model == OcrModel::Original {
        OcrPrecision::Fp32
    } else {
        OcrPrecision::parse(&p)?
    };
    Some([model.file(prec), model.dict()])
}

pub fn choice_files() -> Vec<&'static str> {
    let mut v = variant_files();
    v.push(DICT_VI);
    v.push(OcrModel::Original.file(OcrPrecision::Fp32));
    v.push(OcrModel::Original.dict());
    v
}

pub fn keep_files(
    model_setting: &str,
    lite_edition: bool,
    wanted: &[&'static str],
    on_disk: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    let model = OcrModel::resolve(model_setting, lite_edition);
    let mut keep: Vec<&'static str> = wanted.to_vec();
    if model != OcrModel::Original {
        for &p in model.precisions() {
            let f = model.file(p);
            if on_disk(f) && !keep.contains(&f) {
                keep.push(f);
            }
        }
        let rec_wanted = wanted.iter().any(|f| *f != model.dict());
        let ready = wanted.iter().all(|f| on_disk(f));
        if rec_wanted && !ready {
            for f in [OcrModel::Original.file(OcrPrecision::Fp32), OcrModel::Original.dict()] {
                if on_disk(f) && !keep.contains(&f) {
                    keep.push(f);
                }
            }
            for m in [OcrModel::Medium, OcrModel::Lite] {
                let files = m.precisions().iter().map(|&p| m.file(p)).chain([m.dict()]);
                for f in files {
                    if on_disk(f) && !keep.contains(&f) {
                        keep.push(f);
                    }
                }
            }
        }
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_files_hold_the_original_until_the_choice_is_on_disk() {
        let wanted = wanted_files("auto", "auto", "auto", false, false, false);
        let keep = keep_files("auto", false, &wanted, |f| f.starts_with("rec-main") || f == "dict-main.txt");
        assert!(keep.contains(&"rec-br.int8.onnx"));
        assert!(keep.contains(&"rec-main.onnx") && keep.contains(&"dict-main.txt"));
        let keep = keep_files("auto", false, &wanted, |f| {
            ["rec-br.int8.onnx", "rec-br.onnx", DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_VI, "rec-br.onnx"], keep);
        let keep = keep_files("auto", false, &wanted, |_| false);
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_VI], keep);
        let w = wanted_files("original", "auto", "auto", false, false, false);
        assert_eq!(w, keep_files("original", false, &w, |_| true));
        assert_eq!(9, choice_files().len());
    }

    #[test]
    fn lite_switch_keeps_medium_until_lite_is_on_disk() {
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_VI], wanted);
        let keep = keep_files("auto", true, &wanted, |f| f == "rec-br.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br.onnx"));
        assert!(keep.contains(&"rec-br-lite.int8.onnx") && keep.contains(&DICT_VI));
        let wanted = wanted_files("auto", "auto", "auto", false, false, false);
        let keep = keep_files("auto", false, &wanted, |f| f == "rec-br-lite.int8.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br-lite.int8.onnx"));
    }

    #[test]
    fn auto_keeps_both_families_in_lite_and_explicit_lite_drops_medium() {
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        let keep = keep_files("auto", true, &wanted, |f| {
            ["rec-br.int8.onnx", "rec-br.onnx", "rec-br-lite.int8.onnx", DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_VI], keep);
        let wanted = wanted_files("lite", "auto", "auto", true, false, false);
        let keep = keep_files("lite", true, &wanted, |f| {
            ["rec-br.onnx", "rec-br-lite.int8.onnx", DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br-lite.int8.onnx", DICT_VI], keep);
        assert_eq!(&[OcrModel::Medium], OcrModel::Lite.fallback_order());
        assert_eq!(&[OcrModel::Lite], OcrModel::Medium.fallback_order());
    }

    #[test]
    fn auto_model_follows_the_edition() {
        assert_eq!(OcrModel::Medium, OcrModel::resolve("auto", false));
        assert_eq!(OcrModel::Lite, OcrModel::resolve("auto", true));
        assert_eq!(OcrModel::Medium, OcrModel::resolve("medium", true));
        assert_eq!(OcrModel::Original, OcrModel::resolve("original", false));
        assert_eq!(OcrModel::Medium, OcrModel::resolve("nonsense", false));
    }

    #[test]
    fn auto_precision_per_device_and_edition() {
        use OcrDeviceClass::*;
        assert_eq!(OcrPrecision::Int8, OcrPrecision::resolve("auto", Cpu, false));
        assert_eq!(OcrPrecision::Fp32, OcrPrecision::resolve("auto", OpenVino, false));
        assert_eq!(OcrPrecision::Fp16, OcrPrecision::resolve("auto", DirectMl, false));
        assert_eq!(OcrPrecision::Int8, OcrPrecision::resolve("auto", OpenVino, true));
        assert_eq!(OcrPrecision::Fp32, OcrPrecision::resolve("fp16", Cpu, false));
        assert_eq!(OcrPrecision::Fp16, OcrPrecision::resolve("fp16", OpenVino, false));
        assert_eq!(OcrPrecision::Int8, OcrPrecision::resolve("int8", DirectMl, false));
        assert!(OcrPrecision::Int8.cpu_only());
        assert!(!OcrPrecision::Fp16.cpu_only());
    }

    #[test]
    fn files_and_wanted_sets() {
        assert_eq!(6, variant_files().len());
        assert_eq!("rec-main.onnx", OcrModel::Original.file(OcrPrecision::Int8));
        assert_eq!(
            vec!["rec-br.int8.onnx", "rec-br.onnx", "rec-br-lite.int8.onnx", "rec-br-lite.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, true, false)
        );
        assert_eq!(
            vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, false, false)
        );
        assert_eq!(
            vec!["rec-br.int8.onnx", "rec-br.onnx", "rec-br-lite.int8.onnx", "rec-br-lite.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", true, true, true)
        );
        assert_eq!(
            vec!["rec-br.onnx", "rec-br-lite.onnx", DICT_VI],
            wanted_files("auto", "auto", "igpu", true, false, true)
        );
        assert_eq!(
            vec!["rec-br-lite.fp16.onnx", DICT_VI],
            wanted_files("lite", "auto", "gpu", false, false, false)
        );
        assert_eq!(
            vec!["rec-main.onnx", "dict-main.txt"],
            wanted_files("original", "int8", "auto", false, false, false)
        );
        assert_eq!(OcrDeviceClass::Cpu, predicted_device("npu", false, true));
    }
}
