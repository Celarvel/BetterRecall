// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5-beta.part2: which OCR recogniser reads, and in which precision (`ocr.model`,
//! `ocr.precision`). The choices trade accuracy for speed: BetterRecall OCR (Medium) reads best
//! and costs 2-3x the time per line, BetterRecall OCR Lite reads at the original model's speed,
//! fp16 halves the file and is faster on a graphics card, int8 is the fastest on the CPU and
//! reads a little worse. The original PP-OCRv6 small recogniser stays available (better on photos
//! of Chinese and Japanese text). Only the recogniser changes; the detector and the script
//! recognisers are shared. Pure rules: Setup and the agent use them to decide which file to
//! download, the worker to decide which file to load on the device it runs on.

/// 0.4.6 S2: engine name the fake worker reports for OCR.
pub const FAKE_OCR_ENGINE: &str = "fake";
/// 0.4.6 S2: `ocr_rev` stored for text read by the fake engine; never a real model's
/// revision, so every re-OCR with a real model picks these rows up.
pub const FAKE_OCR_REV: &str = "fake";

/// `ocr.model` values, in Settings order.
pub const OCR_MODELS: [&str; 4] = ["auto", "medium", "lite", "original"];
/// `ocr.precision` values, in Settings order.
pub const OCR_PRECISIONS: [&str; 4] = ["auto", "fp32", "fp16", "int8"];

/// Dictionary of the BetterRecall recognisers (the original's characters plus Vietnamese).
pub const DICT_VI: &str = "dict-vi.txt";

/// A recogniser the user can pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrModel {
    /// BetterRecall OCR (PP-OCRv6 medium, fine-tuned).
    Medium,
    /// BetterRecall OCR Lite (PP-OCRv6 small, fine-tuned).
    Lite,
    /// PP-OCRv6 small as published (`rec-main.onnx`).
    Original,
}

/// File precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OcrPrecision {
    Fp32,
    Fp16,
    Int8,
}

/// Where the recogniser runs, as far as the precision is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrDeviceClass {
    Cpu,
    /// OpenVINO NPU or integrated GPU: computes in fp32 whatever the file.
    OpenVino,
    /// A graphics card through DirectML: fp16 runs faster there.
    DirectMl,
}

impl OcrModel {
    /// `ocr.model` with `auto` resolved: Medium on the full edition, Lite on BetterRecall Lite.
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

    /// The model of a manifest `model` field (`None` for the original and script recognisers).
    pub fn from_manifest(field: &str) -> Option<Self> {
        match field {
            "medium" => Some(Self::Medium),
            "lite" => Some(Self::Lite),
            _ => None,
        }
    }

    /// The manifest's `model` field of this recogniser (empty for the original `main`).
    pub const fn manifest_model(self) -> &'static str {
        match self {
            Self::Original => "",
            m => m.as_str(),
        }
    }

    /// The recogniser file of `p`; the original exists in fp32 only.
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

    /// The other BetterRecall recogniser to read with while this one is not on disk yet (an
    /// edition switch keeps the old one until the new one lands).
    pub const fn fallback_order(self) -> &'static [Self] {
        match self {
            Self::Medium => &[Self::Lite],
            Self::Lite => &[Self::Medium],
            Self::Original => &[],
        }
    }

    /// Precisions this model ships in.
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

    /// `ocr.precision` for a device: `auto` is int8 on the CPU, fp32 on OpenVINO (which computes
    /// in fp32 anyway) and fp16 on a graphics card; on BetterRecall Lite it is int8. fp16 on the
    /// CPU reads the fp32 file (ONNX Runtime's CPU kernels are fp32). int8 on an accelerator is
    /// [`Self::cpu_only`]: the caller keeps it to the CPU.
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

    /// int8 graphs run on the CPU only (QDQ graphs are not compiled for the NPU or GPUs).
    pub const fn cpu_only(self) -> bool {
        matches!(self, Self::Int8)
    }

    /// Files to fall back to, in order, when this precision's file is not on disk.
    pub const fn fallbacks(self) -> [Self; 2] {
        match self {
            Self::Fp32 => [Self::Fp16, Self::Int8],
            Self::Fp16 => [Self::Fp32, Self::Int8],
            Self::Int8 => [Self::Fp32, Self::Fp16],
        }
    }
}

/// Every BetterRecall recogniser file (all models and precisions).
pub fn variant_files() -> Vec<&'static str> {
    let mut v = Vec::new();
    for m in [OcrModel::Medium, OcrModel::Lite] {
        for &p in m.precisions() {
            v.push(m.file(p));
        }
    }
    v
}

/// The device `ocr.device` most likely gives the recogniser on a PC with this hardware (the
/// worker prefers an Intel NPU, then an Intel GPU, then the CPU; a graphics card only when
/// `ocr.device` is `gpu`).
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

/// The recogniser and dictionary files the choice needs on a PC with this hardware: what Setup
/// downloads and what the agent keeps. The worker asks for another precision through
/// `models-needed.json` when it lands on another device.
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

/// Every file `ocr.model` and `ocr.precision` choose between in the `ocr` component: the
/// BetterRecall variants, their dictionary and the original recogniser with its dictionary.
pub fn choice_files() -> Vec<&'static str> {
    let mut v = variant_files();
    v.push(DICT_VI);
    v.push(OcrModel::Original.file(OcrPrecision::Fp32));
    v.push(OcrModel::Original.dict());
    v
}

/// Which of [`choice_files`] a PC keeps (and downloads): `wanted` ([`wanted_files`]), the
/// chosen model's other precisions already on disk (the worker may have asked for one), and the
/// original while the wanted recogniser is not on disk yet (it reads meanwhile).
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
            // The previous BetterRecall recogniser (an edition switch) reads until the new one
            // is on disk: never delete it first.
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
        // Nothing of Medium yet: the original stays to read meanwhile.
        let keep = keep_files("auto", false, &wanted, |f| f.starts_with("rec-main") || f == "dict-main.txt");
        assert!(keep.contains(&"rec-br.int8.onnx"));
        assert!(keep.contains(&"rec-main.onnx") && keep.contains(&"dict-main.txt"));
        // Medium int8 and the dictionary on disk, plus fp32 the worker fetched: the original goes.
        let keep = keep_files("auto", false, &wanted, |f| {
            ["rec-br.int8.onnx", "rec-br.onnx", DICT_VI].contains(&f)
        });
        assert_eq!(vec!["rec-br.int8.onnx", DICT_VI, "rec-br.onnx"], keep);
        // Fresh install (nothing on disk): do not add the original recogniser to the download set.
        let keep = keep_files("auto", false, &wanted, |_| false);
        assert_eq!(vec!["rec-br.int8.onnx", DICT_VI], keep);
        // The original by choice keeps only its own files.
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
        // Back to Full: the Lite recogniser stays until Medium lands.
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
        // fp16 on the CPU reads the fp32 file; explicit choices stand otherwise.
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
        // Full edition, Intel NPU: Medium fp32.
        assert_eq!(
            vec!["rec-br.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, true, false)
        );
        // Full edition, no Intel GPU or NPU: Medium int8 on the CPU.
        assert_eq!(
            vec!["rec-br.int8.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", false, false, false)
        );
        // BetterRecall Lite: Lite int8.
        assert_eq!(
            vec!["rec-br-lite.int8.onnx", DICT_VI],
            wanted_files("auto", "auto", "auto", true, true, true)
        );
        // A graphics card by choice: fp16.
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
