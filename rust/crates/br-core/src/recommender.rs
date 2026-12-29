// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the benchmark page of the app still calls; goes away with that page.

pub struct Recommender;

impl Recommender {
    pub const R_DEVICE: &'static str = "R_device_fastest";
    pub const R_GPU_ADAPTER: &'static str = "R_gpu_fastest";
    pub const R_TOKENS: &'static str = "R_tokens_budget";
    pub const R_INTERVAL: &'static str = "R_interval_slow_inference";
    pub const R_ENCODER: &'static str = "R_encoder_realtime";
    pub const R_LAYOUT: &'static str = "R_layout";
    pub const R_FPS: &'static str = "R_fps_headroom";
    pub const R_RESOLUTION: &'static str = "R_resolution_realtime";
    pub const R_BITRATE: &'static str = "R_bitrate_quality";
    pub const R_SECONDS: &'static str = "R_seconds_ram";
    pub const R_UNSUPPORTED: &'static str = "R_replay_unsupported";
    pub const R_DIM: &'static str = "R_dim_ram";
    pub const R_BATTERY: &'static str = "R_battery";
    pub const R_RUNTIME: &'static str = "R_runtime_fastest";
    pub const R_FAMILY_SIGLIP: &'static str = "R_family_siglip";
    pub const R_FAMILY_AUTO: &'static str = "R_family_auto";
    pub const R_OCR_WINDOWS: &'static str = "R_ocr_windows";
    pub const R_OCR_ONNX: &'static str = "R_ocr_onnx";
    pub const R_OCR_ONNX_LANG: &'static str = "R_ocr_onnx_languages";
    pub const R_OCR_DEVICE: &'static str = "R_ocr_device";
    pub const R_OCR_LITE: &'static str = "R_ocr_lite";
    pub const R_WHISPER_DOWNLOAD: &'static str = "R_whisper_download";
    pub const R_WHISPER_FASTER: &'static str = "R_whisper_faster";

    pub fn recommend(_report: &br_contracts::BenchReport, _settings: &br_contracts::Settings) -> Vec<br_contracts::Recommendation> {
        Vec::new()
    }

    pub fn pick_image_tokens(_rows: &[br_contracts::TokenBench], _device: &str, _kps: f64) -> i32 {
        br_contracts::IMAGE_TOKEN_FALLBACK
    }

    pub fn expected_keyframes_per_second(monitors: i32, interval_ms: i32) -> f64 {
        f64::from(monitors.max(1)) * 0.3 / (f64::from(interval_ms.max(1)) / 1000.0)
    }
}

pub fn merge_undo(earlier: serde_json::Value, later: serde_json::Value) -> serde_json::Value {
    match (earlier, later) {
        (serde_json::Value::Object(mut a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                let merged = match a.remove(&k) {
                    Some(old) => merge_undo(old, v),
                    None => v,
                };
                a.insert(k, merged);
            }
            serde_json::Value::Object(a)
        }
        (earlier, _) => earlier,
    }
}

pub fn runtime_of_ep(ep: &str) -> Option<&'static str> {
    if ep.eq_ignore_ascii_case("OpenVINO") {
        Some("openvino")
    } else if ep.eq_ignore_ascii_case("DirectML") || ep.eq_ignore_ascii_case("dml") {
        Some("directml")
    } else if ep.eq_ignore_ascii_case("CPU") {
        Some("ort")
    } else {
        None
    }
}
