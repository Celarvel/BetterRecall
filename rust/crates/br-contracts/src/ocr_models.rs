// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5-beta.part2: which OCR recogniser reads, and in which precision (`ocr.model`,
//! `ocr.precision`).

pub const FAKE_OCR_ENGINE: &str = "fake";
pub const FAKE_OCR_REV: &str = "fake";

pub const UNREAD_OCR_REV: &str = "unread";

// PRIVACY: a picture that came back from a file set aside before it was ever read; it is not shown until it is read and redacted.
pub const HELD_OCR_REV: &str = "unread/held";

pub fn unread_failed_rev(cur: &str) -> String {
    format!("{UNREAD_OCR_REV}/{cur}")
}

// PRIVACY: a screen without mark and text was saved with text recognition off, or by 0.4.5 and older without its model; its picture was never redacted either.
pub fn never_read(ocr_rev: Option<&str>, screen_without_text: bool) -> bool {
    match ocr_rev.filter(|r| !r.is_empty()) {
        None => screen_without_text,
        Some(r) => r.strip_prefix(UNREAD_OCR_REV).is_some_and(|r| r.is_empty() || r.starts_with('/')),
    }
}

pub const WINDOWS_OCR_ENGINE: &str = "windows";
pub const WINDOWS_OCR_REV: &str = "windows";

pub const OCR_MODELS: [&str; 3] = ["auto", "medium", "lite"];
pub const OCR_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

pub const DICT_VI: &str = "dict-vi.txt";
pub const DICT_2: &str = "dict-2.txt";
pub const DICTS: [&str; 2] = [DICT_2, DICT_VI];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrModel {
    Medium,
    Lite,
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
            _ if lite_edition => Self::Lite,
            _ => Self::Medium,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Medium => "medium",
            Self::Lite => "lite",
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
        self.as_str()
    }

    pub const fn file(self, p: OcrPrecision) -> &'static str {
        match (self, p) {
            (Self::Medium, OcrPrecision::Fp32) => "rec-br.onnx",
            (Self::Medium, OcrPrecision::Fp16) => "rec-br.fp16.onnx",
            (Self::Medium, OcrPrecision::Int8) => "rec-br.int8.onnx",
            (Self::Lite, OcrPrecision::Fp32) => "rec-br-lite.onnx",
            (Self::Lite, OcrPrecision::Fp16) => "rec-br-lite.fp16.onnx",
            (Self::Lite, OcrPrecision::Int8) => "rec-br-lite.int8.onnx",
        }
    }

    pub const fn dict(self) -> &'static str {
        match self {
            Self::Medium => DICT_2,
            Self::Lite => DICT_VI,
        }
    }

    pub const fn fallback_order(self) -> &'static [Self] {
        match self {
            Self::Medium => &[Self::Lite],
            Self::Lite => &[Self::Medium],
        }
    }

    pub fn precisions(self) -> &'static [OcrPrecision] {
        &[OcrPrecision::Fp32, OcrPrecision::Fp16, OcrPrecision::Int8]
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
        v.extend(DICTS);
        return v;
    }
    let model = OcrModel::resolve(model_setting, lite_edition);
    let device = predicted_device(ocr_device, intel_npu, intel_gpu);
    let p = OcrPrecision::resolve(precision_setting, device, lite_edition);
    vec![model.file(p), model.dict()]
}

pub fn better_ocr_revs(cur: &str) -> Option<&'static str> {
    cur.starts_with("rec-br-lite.").then_some("rec-br.")
}

pub fn class_rank(model: &str) -> i32 {
    match model.trim() {
        "medium" => 2,
        "lite" => 1,
        _ => 0,
    }
}

pub fn choice_files() -> Vec<&'static str> {
    let mut v = variant_files();
    v.extend(DICTS);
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
    for &p in model.precisions() {
        let f = model.file(p);
        if on_disk(f) && !keep.contains(&f) {
            keep.push(f);
        }
    }
    let rec_wanted = wanted.iter().any(|f| !DICTS.contains(f));
    let ready = wanted.iter().all(|f| on_disk(f));
    if rec_wanted && !ready {
        for m in [OcrModel::Medium, OcrModel::Lite] {
            let files = m.precisions().iter().map(|&p| m.file(p)).chain([m.dict()]);
            for f in files {
                if on_disk(f) && !keep.contains(&f) {
                    keep.push(f);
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
    fn kept_files_hold_the_other_family_until_the_choice_is_on_disk() {
        let _why = br_testwhy::why!("S7 (2eb825b): OCR model pruning dropped the previous recogniser before the new one was on disk; keep fallback until wanted exists");
        let wanted = wanted_files("auto", "auto", "auto", false, false, false);
        let keep = keep_files("auto", false, &wanted, |_| true);
        assert!(keep.iter().all(|f| choice_files().contains(f)));
        let keep = keep_files("auto", false, &wanted, |f| {
            ["rec-br.int8.onnx", "rec-br.onnx", DICT_2, DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_2, DICT_VI, "rec-br.onnx"], keep);
        let keep = keep_files("auto", false, &wanted, |_| false);
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_2, DICT_VI], keep);
        assert_eq!(wanted_files("medium", "auto", "auto", false, false, false), wanted_files("original", "auto", "auto", false, false, false));
        assert_eq!(8, choice_files().len());
    }

    #[test]
    fn lite_switch_keeps_medium_until_lite_is_on_disk() {
        let _why = br_testwhy::why!("S7 (2eb825b): switching to Lite pruned Medium OCR before Lite recogniser was downloaded; keep Medium until Lite is on disk");
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_2, DICT_VI], wanted);
        let keep = keep_files("auto", true, &wanted, |f| f == "rec-br.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br.onnx"));
        assert!(keep.contains(&"rec-br-lite.int8.onnx") && keep.contains(&DICT_VI));
        let wanted = wanted_files("auto", "auto", "auto", false, false, false);
        let keep = keep_files("auto", false, &wanted, |f| f == "rec-br-lite.int8.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br-lite.int8.onnx"));
    }

    #[test]
    fn auto_keeps_both_families_in_lite_and_explicit_lite_drops_medium() {
        let _why = br_testwhy::why!("documented: ocr.model=auto keeps both families for fallback/benchmark while explicit lite prunes medium once lite is present (agents.md 3.10)");
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        let keep = keep_files("auto", true, &wanted, |f| {
            ["rec-br.int8.onnx", "rec-br.onnx", "rec-br-lite.int8.onnx", DICT_2, DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", DICT_2, DICT_VI], keep);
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
        let _why = br_testwhy::why!("documented: ocr.model=auto resolves to Medium in Full edition and Lite in Lite edition (agents.md 3.10)");
        assert_eq!(OcrModel::Medium, OcrModel::resolve("auto", false));
        assert_eq!(OcrModel::Lite, OcrModel::resolve("auto", true));
        assert_eq!(OcrModel::Medium, OcrModel::resolve("medium", true));
        assert_eq!(OcrModel::Medium, OcrModel::resolve("original", false));
        assert_eq!(OcrModel::Lite, OcrModel::resolve("original", true));
        assert_eq!(OcrModel::Medium, OcrModel::resolve("nonsense", false));
    }

    #[test]
    fn auto_precision_per_device_and_edition() {
        let _why = br_testwhy::why!("documented: ocr.precision int8 is CPU-only and auto chooses precision per device class and edition (agents.md 3.10)");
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
}
