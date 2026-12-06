// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Which NER model file belongs on this PC (`model.int8.onnx` on the CPU, `model.onnx` on an
//! iGPU/GPU). Pure rules shared by Setup, the agent and the worker.

/// Full NER graph (used on iGPU/GPU, or on the CPU when the INT8 mix is not on disk).
pub const FULL_FILE: &str = "model.onnx";
/// CPU INT8 mix of the NER graph.
pub const CPU_FILE: &str = "model.int8.onnx";

/// `inference.nerPrecision` values (0.4.5-beta.part3 hotfix1): `auto` keeps the device rule
/// (INT8 on the CPU, Full on an iGPU/GPU), `full` uses `model.onnx` everywhere, `int8` uses
/// `model.int8.onnx` and runs NER on the CPU (the INT8 mix is an ONNX Runtime CPU graph).
pub const NER_PRECISIONS: [&str; 3] = ["auto", "full", "int8"];

/// [`device_setting`] with `inference.nerPrecision` applied: `int8` always runs on the CPU.
pub fn device_setting_for(ocr_device: &str, inference_device: &str, precision: &str) -> &'static str {
    if precision.trim() == "int8" {
        return "cpu";
    }
    device_setting(ocr_device, inference_device)
}

/// True when this PC uses the CPU INT8 file (`model.int8.onnx`) for these settings.
pub fn uses_cpu_file(ocr_device: &str, inference_device: &str, precision: &str) -> bool {
    match precision.trim() {
        "full" => false,
        "int8" => true,
        _ => runs_on_cpu(ocr_device, inference_device),
    }
}

/// Every NER model file that settings choose between in the `ner` component.
pub fn choice_files() -> [&'static str; 2] {
    [FULL_FILE, CPU_FILE]
}

/// Device setting for `PiiNer`: CPU by default (runs on every OCR frame when any redaction
/// category is on, and must stay off the Intel iGPU during GPU yield), or an explicit
/// `igpu`/`gpu` choice on `ocr.device` when `inference.device` is not pinning models off GPU.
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

/// True when NER runs on the CPU for these settings (`ocr.device` and `inference.device`).
pub fn runs_on_cpu(ocr_device: &str, inference_device: &str) -> bool {
    device_setting(ocr_device, inference_device) == "cpu"
}

/// Which of [`choice_files`] a PC keeps (and downloads): the file for the device NER runs on
/// (`model.int8.onnx` on the CPU, `model.onnx` on an iGPU/GPU), plus the other one while the
/// wanted file is not on disk yet and the other is already on disk (so NER keeps working until
/// the wanted file downloads, without ever downloading both on a fresh install).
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
    fn precision_rules() {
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
        // Fresh install on CPU: only model.int8.onnx.
        assert_eq!(vec![CPU_FILE], keep_files(true, |_| false));
        // Fresh install on iGPU/GPU: only model.onnx.
        assert_eq!(vec![FULL_FILE], keep_files(false, |_| false));
        // CPU with model.int8.onnx already on disk (and model.onnx too): only model.int8.onnx.
        assert_eq!(vec![CPU_FILE], keep_files(true, |_| true));
        // iGPU with model.onnx already on disk (and model.int8.onnx too): only model.onnx.
        assert_eq!(vec![FULL_FILE], keep_files(false, |_| true));
        // CPU, wanted model.int8.onnx missing but model.onnx on disk: keep both until download.
        assert_eq!(
            vec![CPU_FILE, FULL_FILE],
            keep_files(true, |f| f == FULL_FILE)
        );
        // iGPU, wanted model.onnx missing but model.int8.onnx on disk: keep both until download.
        assert_eq!(
            vec![FULL_FILE, CPU_FILE],
            keep_files(false, |f| f == CPU_FILE)
        );
        assert_eq!([FULL_FILE, CPU_FILE], choice_files());
    }
}
