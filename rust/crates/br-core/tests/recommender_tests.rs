// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::collections::HashMap;

use br_contracts::{
    BenchDevice, BenchReport, BenchResult, CaptureBench, EncoderBench, GpuInfo, HardwareInfo,
    MonitorInfo, NpuInfo, Recommendation, Settings, TokenBench,
};
use br_core::{RecLimits, Recommender, SettingsStore};
use chrono::{DateTime, Utc};

use common::TempHome;

const INTEL_IGPU: &str = "Intel(R) Graphics";
const RTX: &str = "NVIDIA GeForce RTX 3050";
const ARC_OV: &str = "Intel(R) Arc(TM) Graphics (iGPU)";

#[allow(clippy::too_many_arguments)]
fn enc(
    adapter: &str,
    codec: &str,
    layout: &str,
    w: i32,
    h: i32,
    fps: i32,
    p95: f64,
    cpu: f64,
    ok: bool,
) -> EncoderBench {
    EncoderBench {
        adapter: adapter.to_string(),
        codec: codec.to_string(),
        api: if codec == "av1" && adapter.starts_with("Intel") {
            "vpl"
        } else {
            "mf"
        }
        .to_string(),
        layout: layout.to_string(),
        width: w,
        height: h,
        fps,
        ok,
        encode_ms_p95: p95,
        cpu_percent: cpu,
        working_set_mb: 90,
        error: if ok { None } else { Some("failed".to_string()) },
        resolution: None,
    }
}

fn dev(
    device: &str,
    ep: &str,
    ok: bool,
    image_ms: f64,
    text_ms: f64,
    cosine: f64,
    error: Option<&str>,
) -> BenchDevice {
    BenchDevice {
        device: device.to_string(),
        ep: ep.to_string(),
        ok,
        image_ms,
        text_ms,
        cosine,
        error: error.map(ToOwned::to_owned),
        model: None,
        text_device: None,
        compile_ms: None,
        adapter: None,
        adapter_auto: false,
        mem_mb: None,
    }
}

fn tok(device: &str, image_tokens: i32, image_ms: f64) -> TokenBench {
    TokenBench {
        device: device.to_string(),
        image_tokens,
        image_ms,
    }
}

fn report(hw: HardwareInfo, inf: Option<BenchResult>, encoders: Vec<EncoderBench>) -> BenchReport {
    BenchReport {
        ts: "2026-11-10T08:00:00Z".parse::<DateTime<Utc>>().unwrap(),
        took_ms: 240_000,
        hardware: hw,
        inference: inf,
        encoders,
        capture: Some(CaptureBench {
            tick_ms: 1.2,
            keyframe_encode_ms: 6.5,
            cross_adapter_ms: 2.1,
            keyframe_encoder: None,
        }),
        search: None,
        recommendations: Vec::new(),
        cpu_threads: None,
        replay_skipped: false,
        undo: None,
    }
}

fn this_pc() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "Intel(R) Core(TM) Ultra 7 265K".to_string(),
            cores: 20,
            threads: 20,
            ram_mb: 32768,
            has_battery: false,
            gpus: vec![
                GpuInfo {
                    name: INTEL_IGPU.to_string(),
                    vendor: "Intel".to_string(),
                    integrated: true,
                    vram_mb: 0,
                    luid: "0x1".to_string(),
                    driver: "32.0.101.6".to_string(),
                    codecs: vec!["av1".into(), "hevc".into(), "h264".into()],
                },
                GpuInfo {
                    name: "AMD Radeon RX 6600".to_string(),
                    vendor: "AMD".to_string(),
                    integrated: false,
                    vram_mb: 8192,
                    luid: "0x2".to_string(),
                    driver: "32.0.21".to_string(),
                    codecs: vec!["hevc".into(), "h264".into()],
                },
                GpuInfo {
                    name: RTX.to_string(),
                    vendor: "NVIDIA".to_string(),
                    integrated: false,
                    vram_mb: 8192,
                    luid: "0x3".to_string(),
                    driver: "581.42".to_string(),
                    codecs: vec!["hevc".into(), "h264".into()],
                },
            ],
            npu: Some(NpuInfo {
                name: "Intel(R) AI Boost".to_string(),
                driver: "32.0.100.4".to_string(),
            }),
            monitors: vec![
                MonitorInfo {
                    index: 0,
                    width: 2560,
                    height: 1440,
                    refresh_hz: 165,
                    adapter: "AMD Radeon RX 6600".to_string(),
                },
                MonitorInfo {
                    index: 1,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    adapter: "AMD Radeon RX 6600".to_string(),
                },
                MonitorInfo {
                    index: 2,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    adapter: RTX.to_string(),
                },
            ],
            os: "Windows 11 29704".to_string(),
        },
        Some(BenchResult {
            chosen: "NPU".to_string(),
            devices: vec![
                dev("NPU", "OpenVINO", true, 90.0, 12.0, 0.9995, None),
                dev("GPU", "OpenVINO", true, 110.0, 8.0, 0.9996, None),
                dev("CPU", "OpenVINO", true, 400.0, 30.0, 1.0, None),
            ],
            tokens: Some(vec![
                tok("NPU", 280, 650.0),
                tok("NPU", 140, 330.0),
                tok("NPU", 70, 170.0),
                tok("CPU", 140, 900.0),
            ]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        vec![
            enc(INTEL_IGPU, "av1", "composited", 6400, 1440, 30, 9.0, 0.6, true),
            enc(INTEL_IGPU, "av1", "composited", 6400, 1440, 60, 9.5, 0.9, true),
            enc(INTEL_IGPU, "av1", "composited", 4800, 1080, 30, 5.0, 0.4, true),
            enc(INTEL_IGPU, "av1", "composited", 4800, 1080, 60, 5.5, 0.7, true),
            enc(INTEL_IGPU, "av1", "perMonitor", 2560, 1440, 30, 7.0, 0.9, true),
            enc(INTEL_IGPU, "hevc", "composited", 6400, 1440, 30, 8.0, 0.6, true),
            enc("AMD Radeon RX 6600", "hevc", "composited", 6400, 1440, 30, 4.0, 0.5, true),
            enc(RTX, "h264", "composited", 6400, 1440, 30, 3.0, 0.5, true),
        ],
    )
}

fn multi_gpu() -> BenchReport {
    let mut r = this_pc();
    let mut arc = dev("GPU", "OpenVINO", true, 500.0, 8.0, 0.9996, None);
    arc.adapter = Some(ARC_OV.to_string());
    arc.adapter_auto = true;
    let mut rtx = dev("GPU", "DirectML", true, 80.0, 6.0, 0.9997, None);
    rtx.adapter = Some(RTX.to_string());
    let mut amd = dev("GPU", "DirectML", false, 0.0, 0.0, 0.0, Some("cosine"));
    amd.adapter = Some("AMD Radeon RX 6600".to_string());
    r.inference = Some(BenchResult {
        chosen: "NPU".to_string(),
        devices: vec![
            dev("NPU", "OpenVINO", true, 330.0, 12.0, 0.9995, None),
            dev("CPU", "OpenVINO", true, 900.0, 30.0, 1.0, None),
            arc,
            rtx,
            amd,
        ],
        tokens: Some(vec![
            tok("NPU", 280, 650.0),
            tok("NPU", 140, 330.0),
            tok("NPU", 70, 170.0),
        ]),
        chosen_adapter: None,
        nsfw: None,
        ocr: None,
        whisper: None,
        ner: None,
    });
    r
}

fn slow_npu(mut rep: BenchReport) -> BenchReport {
    if let Some(ref mut inf) = rep.inference {
        for d in &mut inf.devices {
            if d.device == "NPU" {
                d.image_ms = 2500.0;
            }
        }
    }
    rep
}

fn nvidia_desktop() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "AMD Ryzen 7 7800X3D".to_string(),
            cores: 8,
            threads: 16,
            ram_mb: 65536,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "NVIDIA GeForce RTX 4070".to_string(),
                vendor: "NVIDIA".to_string(),
                integrated: false,
                vram_mb: 12288,
                luid: "0x1".to_string(),
                driver: "581.42".to_string(),
                codecs: vec!["av1".into(), "hevc".into(), "h264".into()],
            }],
            npu: None,
            monitors: vec![MonitorInfo {
                index: 0,
                width: 3840,
                height: 2160,
                refresh_hz: 144,
                adapter: "NVIDIA GeForce RTX 4070".to_string(),
            }],
            os: "Windows 11".to_string(),
        },
        Some(BenchResult {
            chosen: "GPU".to_string(),
            devices: vec![
                dev("GPU", "DirectML", true, 40.0, 5.0, 0.9998, None),
                dev("CPU", "CPU", true, 300.0, 25.0, 1.0, None),
            ],
            tokens: Some(vec![
                tok("GPU", 280, 80.0),
                tok("GPU", 140, 45.0),
                tok("GPU", 70, 30.0),
            ]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        vec![
            enc("NVIDIA GeForce RTX 4070", "av1", "composited", 3840, 2160, 30, 3.0, 0.4, true),
            enc("NVIDIA GeForce RTX 4070", "av1", "composited", 3840, 2160, 60, 3.2, 0.6, true),
            enc("NVIDIA GeForce RTX 4070", "av1", "composited", 3840, 2160, 144, 3.3, 0.9, true),
        ],
    )
}

fn amd_laptop() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "AMD Ryzen 7 7840U".to_string(),
            cores: 8,
            threads: 16,
            ram_mb: 7680,
            has_battery: true,
            gpus: vec![GpuInfo {
                name: "AMD Radeon 780M Graphics".to_string(),
                vendor: "AMD".to_string(),
                integrated: true,
                vram_mb: 2048,
                luid: "0x1".to_string(),
                driver: "32.0.12".to_string(),
                codecs: vec!["av1".into(), "hevc".into(), "h264".into()],
            }],
            npu: Some(NpuInfo {
                name: "AMD Ryzen AI".to_string(),
                driver: "1.2".to_string(),
            }),
            monitors: vec![MonitorInfo {
                index: 0,
                width: 2880,
                height: 1800,
                refresh_hz: 120,
                adapter: "AMD Radeon 780M Graphics".to_string(),
            }],
            os: "Windows 11".to_string(),
        },
        Some(BenchResult {
            chosen: "GPU".to_string(),
            devices: vec![
                dev("NPU", "VitisAI", false, 0.0, 0.0, 0.91, Some("cosine")),
                dev("GPU", "DirectML", true, 150.0, 20.0, 0.9997, None),
                dev("CPU", "CPU", true, 600.0, 40.0, 1.0, None),
            ],
            tokens: Some(vec![
                tok("GPU", 280, 420.0),
                tok("GPU", 140, 230.0),
                tok("GPU", 70, 140.0),
            ]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        vec![
            enc("AMD Radeon 780M Graphics", "av1", "composited", 2880, 1800, 30, 12.0, 0.8, true),
            enc("AMD Radeon 780M Graphics", "av1", "composited", 2880, 1800, 60, 13.0, 1.2, true),
            enc("AMD Radeon 780M Graphics", "av1", "composited", 1728, 1080, 30, 6.0, 0.5, true),
            enc("AMD Radeon 780M Graphics", "av1", "composited", 1728, 1080, 60, 7.0, 0.8, true),
        ],
    )
}

fn old_intel() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "Intel(R) Core(TM) i7-8700".to_string(),
            cores: 6,
            threads: 12,
            ram_mb: 16384,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "Intel(R) UHD Graphics 630".to_string(),
                vendor: "Intel".to_string(),
                integrated: true,
                vram_mb: 0,
                luid: "0x1".to_string(),
                driver: "31.0.101".to_string(),
                codecs: vec!["hevc".into(), "h264".into()],
            }],
            npu: None,
            monitors: vec![
                MonitorInfo {
                    index: 0,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    adapter: "Intel(R) UHD Graphics 630".to_string(),
                },
                MonitorInfo {
                    index: 1,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    adapter: "Intel(R) UHD Graphics 630".to_string(),
                },
            ],
            os: "Windows 11".to_string(),
        },
        Some(BenchResult {
            chosen: "GPU".to_string(),
            devices: vec![
                dev("GPU", "OpenVINO", true, 2600.0, 90.0, 0.9993, None),
                dev("CPU", "OpenVINO", true, 3100.0, 120.0, 1.0, None),
            ],
            tokens: Some(vec![
                tok("GPU", 280, 5000.0),
                tok("GPU", 140, 2600.0),
                tok("GPU", 70, 2000.0),
            ]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        vec![
            enc("Intel(R) UHD Graphics 630", "hevc", "composited", 3840, 1080, 30, 18.0, 1.5, true),
            enc("Intel(R) UHD Graphics 630", "hevc", "perMonitor", 1920, 1080, 30, 7.0, 0.7, true),
            enc("Intel(R) UHD Graphics 630", "hevc", "perMonitor", 1920, 1080, 60, 7.5, 1.4, true),
            enc("Intel(R) UHD Graphics 630", "h264", "perMonitor", 1920, 1080, 30, 5.0, 0.6, true),
        ],
    )
}

fn no_encoder() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "Intel(R) Xeon(R)".to_string(),
            cores: 4,
            threads: 4,
            ram_mb: 16384,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "Microsoft Basic Display Adapter".to_string(),
                vendor: "Microsoft".to_string(),
                integrated: false,
                vram_mb: 0,
                luid: "0x1".to_string(),
                driver: "10.0".to_string(),
                codecs: Vec::new(),
            }],
            npu: None,
            monitors: vec![MonitorInfo {
                index: 0,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                adapter: "Microsoft Basic Display Adapter".to_string(),
            }],
            os: "Windows 11".to_string(),
        },
        Some(BenchResult {
            chosen: "CPU".to_string(),
            devices: vec![dev("CPU", "CPU", true, 700.0, 50.0, 1.0, None)],
            tokens: Some(vec![tok("CPU", 140, 700.0)]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        Vec::new(),
    )
}

fn ultrawide() -> BenchReport {
    report(
        HardwareInfo {
            cpu: "cpu".to_string(),
            cores: 8,
            threads: 8,
            ram_mb: 16384,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "iGPU".to_string(),
                vendor: "Intel".to_string(),
                integrated: true,
                vram_mb: 0,
                luid: "0x1".to_string(),
                driver: "1".to_string(),
                codecs: vec!["hevc".into()],
            }],
            npu: None,
            monitors: vec![MonitorInfo {
                index: 0,
                width: 5120,
                height: 1440,
                refresh_hz: 60,
                adapter: "iGPU".to_string(),
            }],
            os: "Windows 11".to_string(),
        },
        None,
        vec![
            enc("iGPU", "hevc", "composited", 5120, 1440, 30, 20.0, 0.9, true),
            enc("iGPU", "hevc", "composited", 3840, 1080, 30, 8.0, 0.6, true),
        ],
    )
}

fn run(r: &BenchReport, s: Option<&Settings>) -> HashMap<String, Recommendation> {
    let default = Settings::default();
    Recommender::recommend(r, s.unwrap_or(&default))
        .into_iter()
        .map(|rec| (rec.key.clone(), rec))
        .collect()
}

fn apply(s: &mut Settings, r: &Recommendation) {
    let mut parts = r.key.split('.');
    let sec = parts.next().unwrap();
    let key = parts.next().unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&format!("{{\"{sec}\":{{\"{key}\":{}}}}}", r.value)).expect("json");
    let home = TempHome::new(None);
    let store = SettingsStore::load(home.path());
    assert!(store.replace(s.clone()).expect("replace").is_none());
    assert!(store.try_update(&json).is_none());
    let cur = store.current();
    s.inference = cur.inference;
    s.capture = cur.capture;
    s.replay = cur.replay;
    s.index = cur.index;
    s.governance = cur.governance;
}

#[test]
fn duty_cycle_maths() {
    let _why = br_testwhy::why!("documented: Recommender duty cycle uses kps = monitors * 0.3 / interval_s and 50% duty limit (agents.md 3.4)");
    assert!((Recommender::expected_keyframes_per_second(3, 2000) - 0.45).abs() < 1e-6);
    assert!((Recommender::expected_keyframes_per_second(1, 2000) - 0.15).abs() < 1e-6);
    assert!((Recommender::expected_keyframes_per_second(2, 10000) - 0.06).abs() < 1e-6);
    assert!((Recommender::duty(650.0, 0.45) - 0.2925).abs() < 1e-6);
    assert!(Recommender::duty(1111.0, 0.45) <= 0.5);
    assert!(Recommender::duty(1112.0, 0.45) > 0.5);
}

#[test]
fn realtime_and_bitrate_maths() {
    let _why = br_testwhy::why!("documented: Recommender realtime P95 budget and bitrate formula px*fps*bpp/1000 clamped 500..50000 step 500 (agents.md 3.4)");
    assert!((Recommender::period_ms(60) - 1000.0 / 60.0).abs() < 1e-9);
    assert!(Recommender::realtime(8.33, 60, Recommender::REALTIME_SHARE));
    assert!(!Recommender::realtime(8.34, 60, Recommender::REALTIME_SHARE));
    assert!(Recommender::realtime(16.6, 30, Recommender::REALTIME_SHARE));
    assert!(!Recommender::realtime(1.75, 144, 0.25));
    assert!(Recommender::realtime(1.73, 144, 0.25));
    assert!(!Recommender::realtime(0.0, 30, Recommender::REALTIME_SHARE));
    assert_eq!(Recommender::bitrate_kbps(1920, 1080, 30, "h264"), 5000);
    assert_eq!(Recommender::bitrate_kbps(1920, 1080, 30, "hevc"), 3000);
    assert_eq!(Recommender::bitrate_kbps(3840, 2160, 60, "av1"), 17500);
    assert_eq!(Recommender::bitrate_kbps(640, 360, 10, "av1"), 500);
    assert_eq!(Recommender::bitrate_kbps(7680, 4320, 240, "h264"), 50000);
}

#[test]
fn cost_estimate_scales_by_pixels_and_failed_rows_fail() {
    let _why = br_testwhy::why!("documented: Recommender::cost uses exact bench row or pixel-scales nearest matching row; failed rows never pass (agents.md 3.4)");
    let rows = vec![
        enc("A", "hevc", "composited", 3840, 2160, 30, 8.0, 1.0, true),
        enc("A", "hevc", "composited", 1920, 1080, 60, 0.0, 0.0, false),
    ];
    let est = Recommender::cost(&rows, "A", "hevc", "composited", 2560, 1440, 30).expect("est");
    assert!(!est.measured);
    assert!((est.p95 - 8.0 * (2560.0 * 1440.0) / (3840.0 * 2160.0)).abs() < 1e-6);
    assert!(Recommender::cost(&rows, "A", "hevc", "composited", 1920, 1080, 60).is_none());
    assert!(Recommender::cost(&rows, "A", "av1", "composited", 3840, 2160, 30).is_none());
    assert!(Recommender::cost(&rows, "A", "hevc", "composited", 3840, 2160, 30).expect("ex").measured);
}

#[test]
fn failed_max_hz_row_blocks_only_its_fps_and_above_s4_11() {
    let _why = br_testwhy::why!("S4-11 (4774298): a failed max-Hz encoder bench row blocked lower fps at that height; only its fps and above may be blocked");
    let rows = vec![
        enc("A", "hevc", "composited", 2560, 1440, 60, 6.0, 1.3, true),
        enc("A", "hevc", "composited", 2560, 1440, 144, 0.0, 0.0, false),
    ];
    let at30 = Recommender::cost(&rows, "A", "hevc", "composited", 2560, 1440, 30).expect("30 fps");
    assert!((at30.cpu - 0.65).abs() < 1e-6, "cpu={}", at30.cpu);
    assert!(Recommender::cost(&rows, "A", "hevc", "composited", 2560, 1440, 15).is_some());
    assert!(Recommender::cost(&rows, "A", "hevc", "composited", 2560, 1440, 165).is_none());
}

#[test]
fn this_pc_profile() {
    let _why = br_testwhy::why!("documented: Recommender rules for tokens, HEVC encoder, adapter, fps, and bitrate on a multi-monitor desktop with NPU (agents.md 3.4)");
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    let r = run(&this_pc(), Some(&s));
    assert!(!r.contains_key("inference.device"));
    assert_eq!(r["inference.imageTokens"].value, "280");
    assert_eq!(r["inference.imageTokens"].current, "140");
    assert_eq!(r["inference.imageTokens"].reason, Recommender::R_TOKENS);
    assert_eq!(r["inference.imageTokens"].args, vec!["280", "650", "0.45", "29.3"]);
    assert!(!r.contains_key("capture.intervalMs"));
    assert_eq!(r["replay.encoder"].value, "\"hevc\"");
    assert_eq!(r["replay.encoder"].current, "\"auto\"");
    assert_eq!(r["replay.encoder"].reason, Recommender::R_ENCODER);
    assert_eq!(r["replay.encoderAdapter"].value, "\"AMD Radeon RX 6600\"");
    assert!(!r.contains_key("replay.layout"));
    assert!(!r.contains_key("replay.resolution"));
    assert_eq!(r["replay.fps"].value, "60");
    assert_eq!(r["replay.fps"].current, "30");
    assert_eq!(r["replay.bitrateKbps"].value, "27500");
    assert_eq!(r["replay.bitrateKbps"].reason, Recommender::R_BITRATE);
    assert!(!r.contains_key("replay.seconds"));
    assert!(!r.contains_key("index.dim"));
    assert!(!r.contains_key("governance.pauseOnBattery"));
    assert!(!r.contains_key("replay.enabled"));
}

#[test]
fn multi_gpu_keeps_auto_when_the_npu_keeps_up() {
    let _why = br_testwhy::why!("documented: Recommender keeps inference.device auto when NPU keeps up and advises returning from GPU to auto (agents.md 3.4)");
    let r = run(&multi_gpu(), None);
    assert!(!r.contains_key("inference.device"));
    assert!(!r.contains_key("inference.gpuAdapter"));
    let mut s = Settings::default();
    s.inference.device = "gpu".to_string();
    let r = run(&multi_gpu(), Some(&s));
    assert_eq!(r["inference.device"].value, "\"auto\"");
    assert_eq!(r["inference.device"].args, vec!["NPU", "330"]);
}

#[test]
fn auto_stays_on_an_npu_that_is_busy_but_keeps_up() {
    let _why = br_testwhy::why!("336eac0: Recommender switched off auto NPU when busy over 50% duty even while keeping up; auto must stay on keeping-up NPU");
    let mut rep = multi_gpu();
    if let Some(ref mut inf) = rep.inference {
        for d in &mut inf.devices {
            if d.device == "NPU" {
                d.image_ms = 1491.0;
            }
        }
    }
    let r = run(&rep, None);
    assert!(!r.contains_key("inference.device"));
    assert!(Recommender::duty(1491.0, 0.45) > Recommender::DUTY_LIMIT);
    assert!(Recommender::keeps_up("NPU", 1491.0, 0.45));
    assert!(!Recommender::keeps_up("GPU", 1491.0, 0.45));
}

#[test]
fn multi_gpu_recommends_the_fastest_graphics_card_by_name() {
    let _why = br_testwhy::why!("documented: multi-GPU system with slow NPU recommends fastest GPU by name and skips adapter change if current matches substring (agents.md 3.4)");
    let rep = slow_npu(multi_gpu());
    let r = run(&rep, None);
    assert_eq!(r["inference.device"].value, "\"gpu\"");
    assert_eq!(r["inference.device"].args, vec!["GPU (NVIDIA GeForce RTX 3050)", "80"]);
    assert_eq!(r["inference.gpuAdapter"].value, "\"NVIDIA GeForce RTX 3050\"");
    assert_eq!(r["inference.gpuAdapter"].current, "\"auto\"");
    assert_eq!(r["inference.gpuAdapter"].reason, Recommender::R_GPU_ADAPTER);
    assert_eq!(r["inference.gpuAdapter"].args, vec![RTX, "80"]);
    assert!(!r.contains_key("inference.imageTokens"));

    let mut s = Settings::default();
    apply(&mut s, &r["inference.device"]);
    apply(&mut s, &r["inference.gpuAdapter"]);
    apply(&mut s, &r["inference.runtime"]);
    assert_eq!((s.inference.device.as_str(), s.inference.gpu_adapter.as_str()), ("gpu", RTX));
    assert!(!Recommender::recommend(&rep, &s).iter().any(|x| x.key.starts_with("inference.")));

    s.inference.gpu_adapter = "rtx 3050".to_string();
    assert!(!Recommender::recommend(&rep, &s).iter().any(|x| x.key == "inference.gpuAdapter"));
}

#[test]
fn multi_gpu_auto_pick_sets_adapter_auto_and_tokens_follow_the_chosen_adapter() {
    let _why = br_testwhy::why!("documented: when auto GPU adapter is fastest, recommends gpuAdapter auto and scopes token rows to the chosen card (agents.md 3.4)");
    let mut rep = slow_npu(multi_gpu());
    if let Some(ref mut inf) = rep.inference {
        for d in &mut inf.devices {
            if d.adapter.as_deref() == Some(ARC_OV) {
                d.image_ms = 60.0;
            }
        }
        inf.chosen = "GPU".to_string();
        inf.chosen_adapter = Some(ARC_OV.to_string());
        inf.tokens = Some(vec![
            tok("GPU", 280, 120.0),
            tok("GPU", 140, 60.0),
            tok("GPU", 70, 40.0),
        ]);
    }
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    s.inference.gpu_adapter = "RTX 3050".to_string();
    let r = run(&rep, Some(&s));
    assert_eq!(r["inference.device"].value, "\"gpu\"");
    assert_eq!(r["inference.gpuAdapter"].value, "\"auto\"");
    assert_eq!(r["inference.imageTokens"].value, "280");

    let mut no_npu = rep.clone();
    no_npu.hardware.npu = None;
    if let Some(ref mut inf) = no_npu.inference {
        inf.devices.retain(|d| d.device != "NPU");
    }
    let r = run(&no_npu, Some(&s));
    assert!(!r.contains_key("inference.device"));
    assert_eq!(r["inference.gpuAdapter"].value, "\"auto\"");

    let mut rtx_fastest = rep.clone();
    if let Some(ref mut inf) = rtx_fastest.inference {
        for d in &mut inf.devices {
            if d.adapter.as_deref() == Some(ARC_OV) {
                d.image_ms = 500.0;
            }
        }
    }
    assert!(!run(&rtx_fastest, None).contains_key("inference.imageTokens"));
}

#[test]
fn nvidia_desktop_without_npu() {
    let _why = br_testwhy::why!("documented: desktop without NPU keeps auto device and selects AV1 encoder, adapter, 60 fps, and bitrate (agents.md 3.4)");
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    let r = run(&nvidia_desktop(), Some(&s));
    assert!(!r.contains_key("inference.device"));
    assert_eq!(r["inference.imageTokens"].value, "280");
    assert_eq!(r["replay.encoderAdapter"].value, "\"NVIDIA GeForce RTX 4070\"");
    assert_eq!(r["replay.encoder"].value, "\"av1\"");
    assert_eq!(r["replay.fps"].value, "60");
    assert_eq!(r["replay.fps"].reason, Recommender::R_FPS);
    assert_eq!(r["replay.bitrateKbps"].value, "17500");
}

#[test]
fn nvidia_desktop_high_refresh_with_headroom() {
    let _why = br_testwhy::why!("documented: Recommender unlocks monitor refresh >=120 Hz fps when encoder P95 is under 1/4 frame period (agents.md 3.4)");
    let mut rep = nvidia_desktop();
    for e in &mut rep.encoders {
        if e.fps == 144 {
            e.encode_ms_p95 = 1.5;
        }
    }
    let r = run(&rep, None);
    assert_eq!(r["replay.fps"].value, "144");
}

#[test]
fn amd_laptop_battery_low_ram() {
    let _why = br_testwhy::why!("documented: low-RAM battery laptop recommends replay.seconds 60, index.dim 512 when retention >30, and pauseOnBattery true (agents.md 3.4)");
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    s.retention.days = 90;
    s.governance.pause_on_battery = false;
    let r = run(&amd_laptop(), Some(&s));
    assert_eq!(r["inference.device"].value, "\"gpu\"");
    assert_eq!(r["inference.device"].reason, Recommender::R_DEVICE);
    assert_eq!(r["inference.device"].args, vec!["GPU", "150"]);
    assert_eq!(r["inference.imageTokens"].value, "280");
    assert_eq!(r["replay.seconds"].value, "60");
    assert_eq!(r["replay.seconds"].reason, Recommender::R_SECONDS);
    assert_eq!(r["index.dim"].value, "512");
    assert_eq!(r["index.dim"].reason, Recommender::R_DIM);
    assert_eq!(r["governance.pauseOnBattery"].value, "true");
    assert_eq!(r["governance.pauseOnBattery"].current, "false");
    assert_eq!(r["governance.pauseOnBattery"].reason, Recommender::R_BATTERY);
    assert!(!r.contains_key("replay.fps"));
    assert_eq!(r["replay.bitrateKbps"].value, "5500");

    let r2 = run(&amd_laptop(), None);
    assert!(!r2.contains_key("index.dim"));
    assert!(!r2.contains_key("governance.pauseOnBattery"));
}

#[test]
fn old_intel_without_av1() {
    let _why = br_testwhy::why!("documented: slow GPU without AV1 lowers imageTokens to 70, raises capture.intervalMs, selects HEVC, and switches to perMonitor (agents.md 3.4)");
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    let r = run(&old_intel(), Some(&s));
    assert!(!r.contains_key("inference.device"));
    assert_eq!(r["inference.imageTokens"].value, "70");
    assert_eq!(r["capture.intervalMs"].value, "3000");
    assert_eq!(r["capture.intervalMs"].reason, Recommender::R_INTERVAL);
    assert_eq!(r["capture.intervalMs"].args, vec!["3000", "2000", "0.2", "40"]);
    assert_eq!(r["replay.encoder"].value, "\"hevc\"");
    assert_eq!(r["replay.layout"].value, "\"perMonitor\"");
    assert_eq!(r["replay.layout"].reason, Recommender::R_LAYOUT);
    assert_eq!(r["replay.fps"].value, "60");
    assert_eq!(r["replay.fps"].reason, Recommender::R_FPS);
    let kbps = Recommender::bitrate_kbps(1920, 1080, 60, "hevc");
    if kbps == Settings::default().replay.bitrate_kbps {
        assert!(!r.contains_key("replay.bitrateKbps"));
    } else {
        assert_eq!(r["replay.bitrateKbps"].value, kbps.to_string());
    }
}

#[test]
fn fps_over_the_cpu_budget_keeps_the_current_fps_when_it_keeps_up() {
    let _why = br_testwhy::why!("8e554f8: fps CPU budget is 1% of whole processor; exceeding CPU budget keeps current fps when it keeps up instead of churning");
    let mut rep = old_intel();
    for e in &mut rep.encoders {
        e.cpu_percent = 40.0;
    }
    let r = run(&rep, None);
    assert!(!r.contains_key("replay.fps"));
}

#[test]
fn no_hardware_encoder_disables_replay() {
    let _why = br_testwhy::why!("documented: missing hardware encoders emit replay.enabled false with R_replay_unsupported (agents.md 3.4)");
    let r = run(&no_encoder(), None);
    assert_eq!(r["replay.enabled"].value, "false");
    assert_eq!(r["replay.enabled"].reason, Recommender::R_UNSUPPORTED);
    assert!(!r.contains_key("replay.encoder"));
    assert!(!r.contains_key("inference.device"));
}

#[test]
fn encoders_that_all_fail_disable_replay() {
    let _why = br_testwhy::why!("documented: all-failing encoder bench rows emit replay.enabled false (agents.md 3.4)");
    let mut rep = old_intel();
    for e in &mut rep.encoders {
        e.ok = false;
        e.encode_ms_p95 = 0.0;
        e.error = Some("MFT init failed".to_string());
    }
    assert_eq!(run(&rep, None)["replay.enabled"].value, "false");
}

#[test]
fn slow_encoder_that_scales_to_720p15_keeps_replay() {
    let _why = br_testwhy::why!("documented: slow encoder downscales replay.resolution to 720p and lowers fps instead of disabling replay (agents.md 3.4)");
    let mut rep = old_intel();
    for e in &mut rep.encoders {
        e.encode_ms_p95 = 40.0;
    }
    let r = run(&rep, None);
    assert!(!r.contains_key("replay.enabled"));
    assert_eq!(r["replay.resolution"].value, "\"720p\"");
    assert_eq!(r["replay.fps"].value, "24");
}

#[test]
fn lower_resolution_when_native_fails() {
    let _why = br_testwhy::why!("documented: failing native composited resolution downscales to 1080p with R_resolution_realtime (agents.md 3.4)");
    let r = run(&ultrawide(), None);
    assert_eq!(r["replay.resolution"].value, "\"1080p\"");
    assert_eq!(r["replay.resolution"].reason, Recommender::R_RESOLUTION);
    assert!(!r.contains_key("replay.layout"));
    assert!(!r.contains_key("inference.device"));
}

#[test]
fn only_differences_are_emitted() {
    let _why = br_testwhy::why!("documented: applying all emitted recommendations leaves Recommender::recommend empty so no redundant changes are proposed (agents.md 3.4)");
    let rep = this_pc();
    let mut s = Settings::default();
    for rec in Recommender::recommend(&rep, &s) {
        apply(&mut s, &rec);
    }
    assert!(Recommender::recommend(&rep, &s).is_empty());
}

#[test]
fn per_monitor_downscales_to_720p_when_composited_fails_s4_12() {
    let _why = br_testwhy::why!("S4-12 (2086149): no replay recommendation was emitted when composited failed and only downscaled perMonitor passed; must try lower perMonitor sizes");
    let rep = report(
        HardwareInfo {
            cpu: "cpu".to_string(),
            cores: 8,
            threads: 8,
            ram_mb: 16384,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "iGPU".to_string(),
                vendor: "Intel".to_string(),
                integrated: true,
                vram_mb: 0,
                luid: "0x1".to_string(),
                driver: "1".to_string(),
                codecs: vec!["hevc".into()],
            }],
            npu: None,
            monitors: vec![
                MonitorInfo {
                    index: 0,
                    width: 2560,
                    height: 1440,
                    refresh_hz: 60,
                    adapter: "iGPU".to_string(),
                },
                MonitorInfo {
                    index: 1,
                    width: 2560,
                    height: 1440,
                    refresh_hz: 60,
                    adapter: "iGPU".to_string(),
                },
            ],
            os: "Windows 11".to_string(),
        },
        None,
        vec![
            enc("iGPU", "hevc", "composited", 5120, 1440, 30, 0.0, 0.0, false),
            enc("iGPU", "hevc", "perMonitor", 2560, 1440, 15, 80.0, 1.0, true),
        ],
    );
    let r = run(&rep, None);
    assert!(!r.contains_key("replay.enabled"));
    assert_eq!(r["replay.layout"].value, "\"perMonitor\"");
    assert_eq!(r["replay.resolution"].value, "\"720p\"");
    assert_eq!(r["replay.fps"].value, "24");
}

#[test]
fn more_conservative_user_settings_are_not_worsened_s4_14() {
    let _why = br_testwhy::why!("S4-14 (2086149): recommendations worsened more conservative user replay.seconds, index.dim, and capture.intervalMs values; directional guards stop regressions");
    let mut s = Settings::default();
    s.retention.days = 90;
    s.replay.seconds = 30;
    s.index.dim = 256;
    let r = run(&amd_laptop(), Some(&s));
    assert!(!r.contains_key("replay.seconds"));
    assert!(!r.contains_key("index.dim"));

    let mut no_enc = no_encoder();
    no_enc.hardware.ram_mb = 4096;
    let r_no_enc = run(&no_enc, None);
    assert_eq!(r_no_enc["replay.enabled"].value, "false");
    assert!(!r_no_enc.contains_key("replay.seconds"));

    let mut slow_s = Settings::default();
    slow_s.capture.interval_ms = 20000;
    let mut slow_rep = old_intel();
    if let Some(ref mut inf) = slow_rep.inference {
        inf.tokens = Some(vec![
            tok("GPU", 280, 30000.0),
            tok("GPU", 140, 20000.0),
            tok("GPU", 70, 15000.0),
        ]);
    }
    let r_slow = run(&slow_rep, Some(&slow_s));
    assert!(!r_slow.contains_key("capture.intervalMs"));
}

#[test]
fn resolve_image_tokens_handles_auto_bench_devices_and_explicit_budgets() {
    let _why = br_testwhy::why!("documented: resolve_image_tokens maps Auto 0 to max 280/140/70 in 50% duty (default 140 without bench) and preserves explicit budgets (agents.md 3.4, 752cf13)");
    let auto = Settings::default();
    assert_eq!(auto.inference.image_tokens, 0);

    assert_eq!(Recommender::resolve_image_tokens(&auto, None), 140);

    assert_eq!(Recommender::resolve_image_tokens(&auto, Some(&this_pc())), 280);

    assert_eq!(Recommender::resolve_image_tokens(&auto, Some(&old_intel())), 70);
    let mut only70 = this_pc();
    if let Some(ref mut inf) = only70.inference {
        inf.tokens = Some(vec![
            tok("NPU", 280, 4000.0),
            tok("NPU", 140, 3000.0),
            tok("NPU", 70, 500.0),
        ]);
    }
    assert_eq!(Recommender::resolve_image_tokens(&auto, Some(&only70)), 70);

    let mut gpu_setting = auto.clone();
    gpu_setting.inference.device = "gpu".to_string();
    assert_eq!(Recommender::resolve_image_tokens(&gpu_setting, Some(&only70)), 140);

    let mut fixed = auto.clone();
    fixed.inference.image_tokens = 140;
    assert_eq!(Recommender::resolve_image_tokens(&fixed, Some(&this_pc())), 140);
    fixed.inference.image_tokens = 70;
    assert_eq!(Recommender::resolve_image_tokens(&fixed, None), 70);
}

#[test]
fn automatic_image_tokens_emits_no_tokens_recommendation() {
    let _why = br_testwhy::why!("documented: Auto imageTokens 0 emits no inference.imageTokens recommendation while still advising capture.intervalMs (agents.md 3.4, 752cf13)");
    let auto = Settings::default();
    assert_eq!(auto.inference.image_tokens, 0);
    assert!(!run(&this_pc(), Some(&auto)).contains_key("inference.imageTokens"));
    assert!(!run(&nvidia_desktop(), Some(&auto)).contains_key("inference.imageTokens"));
    let slow = run(&old_intel(), Some(&auto));
    assert!(!slow.contains_key("inference.imageTokens"));
    assert_eq!(slow["capture.intervalMs"].value, "3000");
}

#[test]
fn recommends_runtime_from_target_ep() {
    let _why = br_testwhy::why!("documented: Recommender derives inference.runtime from target EP when valid_runtime_pair holds and skips when device stays auto (agents.md 3.4, fe95e06)");
    let r = run(&slow_npu(multi_gpu()), None);
    let dev = r["inference.device"].value.trim_matches('"').to_string();
    let rt = r["inference.runtime"].value.trim_matches('"').to_string();
    assert_eq!(Recommender::R_RUNTIME, r["inference.runtime"].reason);
    assert!(!r["inference.runtime"].needs_confirm);
    let pair = br_contracts::settings::InferenceSettings {
        runtime: rt.clone(),
        device: dev,
        ..Default::default()
    };
    assert!(br_contracts::settings::valid_runtime_pair(&pair), "{rt}");
    assert!(!run(&multi_gpu(), None).contains_key("inference.runtime"));
}

fn with_families(br_ms: f64, siglip_ms: f64) -> BenchReport {
    let mut rep = this_pc();
    if let Some(ref mut inf) = rep.inference {
        for d in &mut inf.devices {
            d.model = Some("embeddinggemma-2".to_string());
            d.image_ms = br_ms;
        }
        let mut sig = dev("NPU", "OpenVINO", true, siglip_ms, 5.0, 0.999, None);
        sig.model = Some("siglip2-base".to_string());
        inf.devices.push(sig);
    }
    rep
}

#[test]
fn recommends_siglip_only_when_betterrecall_too_slow() {
    let _why = br_testwhy::why!("documented: inference.embeddingModel recommends siglip2 only when BetterRecall exceeds 50% duty (agents.md 3.4, fe95e06)");
    let r = run(&with_families(9_000.0, 120.0), None);
    let rec = &r["inference.embeddingModel"];
    assert_eq!("\"siglip2\"", rec.value);
    assert_eq!(Recommender::R_FAMILY_SIGLIP, rec.reason);
    assert!(!run(&with_families(150.0, 120.0), None).contains_key("inference.embeddingModel"));
    assert!(!run(&this_pc(), None).contains_key("inference.embeddingModel"));
}

#[test]
fn family_recommendation_not_preselected() {
    let _why = br_testwhy::why!("documented: embeddingModel recommendations set needs_confirm true on space change and omit it when space is unchanged (agents.md 3.4, fe95e06)");
    let r = run(&with_families(9_000.0, 120.0), None);
    assert!(r["inference.embeddingModel"].needs_confirm);
    let mut s = Settings::default();
    s.inference.embedding_model = "siglip2".to_string();
    let back = run(&with_families(150.0, 120.0), Some(&s));
    assert_eq!("\"auto\"", back["inference.embeddingModel"].value);
    assert!(back["inference.embeddingModel"].needs_confirm);
    s.inference.embedding_model = "text".to_string();
    let text = run(&with_families(150.0, 120.0), Some(&s));
    assert!(!text["inference.embeddingModel"].needs_confirm);
    let json = serde_json::to_string(&text["inference.embeddingModel"]).unwrap();
    assert!(!json.contains("needsConfirm"), "{json}");
}

#[test]
fn recommend_with_limits_matches_recommend_at_normal() {
    let _why = br_testwhy::why!("documented: Recommender::recommend equals recommend_with using default Normal-mode RecLimits (agents.md 3.4, 0eacca9)");
    let s = Settings::default();
    let r = this_pc();
    assert_eq!(
        Recommender::recommend(&r, &s),
        Recommender::recommend_with(&r, &s, RecLimits::default())
    );
}

fn ocr_row(engine: &str, model: &str, precision: &str, device: &str, ms: f64, ok: bool, covered: bool) -> br_contracts::OcrBenchRow {
    br_contracts::OcrBenchRow {
        engine: engine.to_string(),
        model: Some(model.to_string()),
        precision: Some(precision.to_string()),
        device: device.to_string(),
        ms,
        ok,
        languages_covered: covered,
        ..Default::default()
    }
}

fn whisper_row(model: &str, rtf: f64) -> br_contracts::WhisperBenchRow {
    br_contracts::WhisperBenchRow {
        model: model.to_string(),
        device: "CPU".to_string(),
        rtf,
        ms: rtf * 10_000.0,
        ok: true,
        ..Default::default()
    }
}

fn with_whisper(rows: Vec<br_contracts::WhisperBenchRow>) -> BenchReport {
    let mut rep = this_pc();
    if let Some(ref mut inf) = rep.inference {
        inf.whisper = Some(rows);
    }
    rep
}

#[test]
fn whisper_download_offer_table() {
    let _why = br_testwhy::why!("documented: audio.whisperModel download and faster-model offers follow budget.whisper_rule, audio enabled state, and needs_confirm true (agents.md 3.4, 94a6e18)");
    let mut audio = Settings::default();
    audio.audio.system = true;

    let r = run(&with_whisper(vec![whisper_row("large-v3-turbo", 7.5)]), Some(&audio));
    let rec = &r["audio.whisperModel"];
    assert_eq!("\"small\"", rec.value);
    assert_eq!(Recommender::R_WHISPER_FASTER, rec.reason);
    assert_eq!(vec!["large-v3-turbo", "75.0", "small", "250"], rec.args);
    assert!(rec.needs_confirm, "a download is never preselected");

    let r = run(&with_whisper(vec![]), Some(&audio));
    assert_eq!(Recommender::R_WHISPER_DOWNLOAD, r["audio.whisperModel"].reason);
    assert_eq!(vec!["small", "250"], r["audio.whisperModel"].args);

    let r = run(&with_whisper(vec![whisper_row("small", 0.3)]), Some(&audio));
    assert!(!r.contains_key("audio.whisperModel"), "fast enough: no offer");

    let r = run(&with_whisper(vec![]), None);
    assert!(!r.contains_key("audio.whisperModel"), "audio off: no offer");

    let mut throttled = audio.clone();
    throttled.budget.whisper_rule = br_contracts::WhisperRule::Base;
    let r = run(&with_whisper(vec![]), Some(&throttled));
    assert_eq!("\"base\"", r["audio.whisperModel"].value);
}

fn with_ocr(rows: Vec<br_contracts::OcrBenchRow>) -> BenchReport {
    let mut rep = this_pc();
    if let Some(ref mut inf) = rep.inference {
        inf.ocr = Some(rows);
    }
    rep
}

#[test]
fn ocr_recommendation_table() {
    let _why = br_testwhy::why!("documented: ocr.engine and ocr.device recommendations follow OcrBenchRow timings, language coverage, and auto device rules (agents.md 3.4, 56c27fd)");
    let slow_br = || ocr_row("br", "medium", "fp32", "igpu", 13_100.0, true, true);
    let win = |covered: bool| ocr_row("windows", "en-US", "", "cpu", 186.0, true, covered);

    let r = run(&with_ocr(vec![slow_br(), win(true)]), None);
    assert_eq!("\"windows\"", r["ocr.engine"].value);
    assert_eq!(Recommender::R_OCR_WINDOWS, r["ocr.engine"].reason);
    assert_eq!(vec!["186".to_string(), "13100".to_string()], r["ocr.engine"].args);
    assert!(!r["ocr.engine"].needs_confirm);

    let r = run(&with_ocr(vec![slow_br(), win(false)]), None);
    assert!(!r.contains_key("ocr.engine"), "uncovered languages: no Windows OCR");

    let mut on_windows = Settings::default();
    on_windows.ocr.engine = "windows".to_string();
    let fast = ocr_row("br", "lite", "int8", "cpu", 90.0, true, true);
    let r = run(&with_ocr(vec![fast.clone(), win(true)]), Some(&on_windows));
    assert_eq!("\"onnx\"", r["ocr.engine"].value);
    assert_eq!(Recommender::R_OCR_ONNX, r["ocr.engine"].reason);
    let r = run(&with_ocr(vec![slow_br(), win(false)]), Some(&on_windows));
    assert_eq!(Recommender::R_OCR_ONNX_LANG, r["ocr.engine"].reason);

    let r = run(&with_ocr(vec![slow_br(), ocr_row("windows", "en-US", "", "cpu", 0.0, false, true)]), None);
    assert!(!r.contains_key("ocr.engine"), "one row failed: none");
    let r = run(&with_ocr(vec![ocr_row("br", "medium", "fp32", "igpu", 0.0, false, true), win(true)]), None);
    assert!(!r.contains_key("ocr.engine"));

    let mut on_igpu = Settings::default();
    on_igpu.ocr.device = "igpu".to_string();
    let cpu = ocr_row("br", "lite", "int8", "cpu", 600.0, true, true);
    let igpu = ocr_row("br", "medium", "fp32", "igpu", 1_300.0, true, true);
    let r = run(&with_ocr(vec![cpu.clone(), igpu.clone()]), Some(&on_igpu));
    assert_eq!("\"cpu\"", r["ocr.device"].value);
    assert_eq!(Recommender::R_OCR_DEVICE, r["ocr.device"].reason);
    let near = ocr_row("br", "medium", "fp32", "igpu", 800.0, true, true);
    assert!(!run(&with_ocr(vec![cpu.clone(), near]), Some(&on_igpu)).contains_key("ocr.device"));
    assert!(!run(&with_ocr(vec![cpu, igpu]), None).contains_key("ocr.device"), "auto follows the pick");
}

#[test]
fn ocr_pick_full_fp32_cpu_only_when_measured_fast() {
    let _why = br_testwhy::why!("documented: OCR bench_pick selects medium fp32 on CPU only when measured faster within target budget (agents.md 3.4, 45d28fd)");
    use br_contracts::ocr_models::bench_pick;
    let fast_full = vec![
        ocr_row("br", "lite", "int8", "cpu", 900.0, true, true),
        ocr_row("br", "medium", "fp32", "cpu", 400.0, true, true),
        ocr_row("br", "medium", "fp16", "igpu", 1_800.0, true, true),
    ];
    assert_eq!(Some(1), bench_pick(&fast_full, 1_333.0), "Full fp32 on the CPU is fastest here: picked");
    let slow_full = vec![
        ocr_row("br", "lite", "int8", "cpu", 300.0, true, true),
        ocr_row("br", "medium", "fp32", "cpu", 9_000.0, true, true),
        ocr_row("br", "medium", "int8", "cpu", 2_000.0, true, true),
    ];
    assert_eq!(Some(0), bench_pick(&slow_full, 1_333.0), "Full fp32 on the CPU is slowest here: not picked");
}

#[test]
fn ocr_pick_prefers_accuracy_within_the_target() {
    let _why = br_testwhy::why!("documented: OCR bench_pick and mark_pick prefer higher-accuracy models that meet the latency target (agents.md 3.4, 56c27fd)");
    use br_contracts::ocr_models::{bench_pick, mark_pick};
    let mut rows = vec![
        ocr_row("br", "lite", "int8", "cpu", 600.0, true, true),
        ocr_row("br", "medium", "int8", "cpu", 1_100.0, true, true),
        ocr_row("br", "medium", "fp32", "igpu", 13_000.0, true, true),
        ocr_row("windows", "en-US", "", "cpu", 180.0, true, true),
    ];
    assert_eq!(Some(1), bench_pick(&rows, 1_333.0));
    assert_eq!(Some(0), bench_pick(&rows, 500.0));
    assert_eq!(Some(1), mark_pick(&mut rows, 1_333.0));
    assert!(rows[1].picked && rows[1].meets_target && rows[0].meets_target);
    assert!(!rows[2].meets_target && !rows[3].picked);
}


#[test]
fn capture_interval_counts_the_picked_ocr_time() {
    let _why = br_testwhy::why!("d0599c3: capture.intervalMs ignored picked OCR time; slow OCR must add into per-keyframe duty and raise interval");
    let mut s = Settings::default();
    s.inference.image_tokens = 140;
    let mut rep = old_intel();
    let mut row = ocr_row("br", "lite", "fp32", "igpu", 6000.0, true, true);
    row.picked = true;
    rep.inference.as_mut().unwrap().ocr = Some(vec![row]);
    let r = run(&rep, Some(&s));
    let interval: i32 = r["capture.intervalMs"].value.parse().unwrap();
    assert!(interval > 3000, "slow text reading asks for a longer interval: {interval}");
    assert_eq!("8000", r["capture.intervalMs"].args[1]);
}

#[test]
fn capture_interval_is_advised_without_token_rows() {
    let _why = br_testwhy::why!("bf8d7f1: capture.intervalMs advice was skipped when token bench rows were absent; slow OCR must still advise interval up to 20 s");
    let mut rep = old_intel();
    let inf = rep.inference.as_mut().unwrap();
    inf.tokens = None;
    let mut row = ocr_row("br", "lite", "fp32", "cpu", 10_000.0, true, true);
    row.picked = true;
    inf.ocr = Some(vec![row]);
    let r = run(&rep, None);
    let interval: i32 = r["capture.intervalMs"].value.parse().unwrap();
    assert!(interval >= 15_000, "a 10 s text read per keyframe needs a long interval: {interval}");
}
