// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Which NER model file belongs on this PC (`model.int8.onnx` on the CPU, `model.onnx` on an
//! iGPU/GPU).

pub const FULL_FILE: &str = "model.onnx";
pub const CPU_FILE: &str = "model.int8.onnx";

pub const NER_PRECISIONS: [&str; 3] = ["auto", "full", "int8"];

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
