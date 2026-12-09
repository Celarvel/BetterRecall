// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5-beta.part2: which OCR recogniser reads, and in which precision (`ocr.model`,
//! `ocr.precision`).

pub const FAKE_OCR_ENGINE: &str = "fake";
pub const FAKE_OCR_REV: &str = "fake";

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
    let model = OcrModel::resolve(model_setting, lite_edition);
    if model == OcrModel::Original {
        return vec![model.file(OcrPrecision::Fp32), model.dict()];
    }
    let device = predicted_device(ocr_device, intel_npu, intel_gpu);
    let p = OcrPrecision::resolve(precision_setting, device, lite_edition);
    vec![model.file(p), model.dict()]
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
        assert_eq!(vec!["rec-br.int8.onnx", DICT_VI, "rec-br.onnx"], keep);
        let keep = keep_files("auto", false, &wanted, |_| false);
        assert_eq!(vec!["rec-br.int8.onnx", DICT_VI], keep);
        let w = wanted_files("original", "auto", "auto", false, false, false);
        assert_eq!(w, keep_files("original", false, &w, |_| true));
        assert_eq!(9, choice_files().len());
    }

    #[test]
    fn lite_switch_keeps_medium_until_lite_is_on_disk() {
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        assert_eq!(vec!["rec-br-lite.int8.onnx", DICT_VI], wanted);
        let keep = keep_files("auto", true, &wanted, |f| f == "rec-br.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br.onnx"));
        assert!(keep.contains(&"rec-br-lite.int8.onnx") && keep.contains(&DICT_VI));
        let wanted = wanted_files("auto", "auto", "auto", false, false, false);
        let keep = keep_files("auto", false, &wanted, |f| f == "rec-br-lite.int8.onnx" || f == DICT_VI);
        assert!(keep.contains(&"rec-br-lite.int8.onnx"));
    }

    #[test]
    fn medium_goes_once_lite_is_on_disk() {
        let wanted = wanted_files("auto", "auto", "auto", true, false, false);
        let keep = keep_files("auto", true, &wanted, |f| {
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
            vec!["rec-br.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, true, false)
        );
        assert_eq!(
            vec!["rec-br.int8.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, false, false)
        );
        assert_eq!(
            vec!["rec-br-lite.int8.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", true, true, true)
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
