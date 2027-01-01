// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which NER model file belongs on this PC (`model-int8-mixed.onnx` on the CPU, `model.onnx` on an
//! iGPU/GPU).

pub const FULL_FILE: &str = "model.onnx";
pub const CPU_FILE: &str = "model-int8-mixed.onnx";
pub const OLD_CPU_FILE: &str = "model.int8.onnx";

pub const NER_PRECISIONS: [&str; 3] = ["auto", "full", "int8"];

pub fn file_precision(file_is_cpu: bool) -> &'static str {
    if file_is_cpu { "int8" } else { "full" }
}

pub fn device_setting_for(ocr_device: &str, inference_device: &str, precision: &str) -> &'static str {
    if precision.trim() == "int8" {
        return "cpu";
    }
    device_setting(ocr_device, inference_device)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_rules() {
        let _why = br_testwhy::why!("documented: inference.nerPrecision int8 runs on the int8 file on the CPU while full selects model.onnx (agents.md 3.10)");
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
    }
}
