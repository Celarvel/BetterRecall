// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

#![allow(clippy::too_many_arguments, clippy::identity_op, clippy::cloned_ref_to_slice_refs)]

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use br_worker::engine::{IWorkerEngine, RealEngine};
use br_worker::hosting::FullSpeed;
use br_worker::inference::compile_cache::{CompileCache, CompileCacheUse};
use br_worker::inference::device_selection::{
    DeviceCache, DeviceCacheFile, DeviceCacheKey, DeviceChoice, DevicePolicy,
};
use br_worker::inference::dxgi::{DxgiAdapter, DxgiAdapters};
use br_worker::inference::gpu_selection::GpuSelection;
use br_worker::inference::nsfw_plan::NsfwDevicePlan;
use br_worker::inference::nsfw_precision::{NsfwCache, NsfwCacheFile, NsfwCacheKey, NsfwChosen};
use br_worker::inference::onnx::OnnxBackend;
use br_worker::inference::openvino::OpenVinoBackend;
use br_worker::inference::{DeviceInfo, DeviceKind, IInferenceBackend};
use br_worker::models::manifest::ModelManifest;
use br_worker::protocol::WorkerError;
use common::{ScopedDir, adapter, dev};

#[test]
fn device_order_matches_setting_and_available_devices() {
    let _why = br_testwhy::why!("documented: NsfwDevicePlan::order maps privacy.nsfwDevice (auto, npu, igpu, gpu, cpu, bogus) to documented device priority order (agents.md 3.3)");
    let npu = dev(DeviceKind::Npu, "NPU", "Intel(R) AI Boost", "OpenVINO", None);
    let igpu = dev(
        DeviceKind::Gpu,
        "GPU.0",
        "Intel(R) Arc(TM) Graphics (iGPU)",
        "OpenVINO",
        Some(true),
    );
    let ov_dgpu = dev(
        DeviceKind::Gpu,
        "GPU.1",
        "Intel(R) Arc(TM) A770 (dGPU)",
        "OpenVINO",
        Some(false),
    );
    let dml = dev(
        DeviceKind::Gpu,
        "DML:1",
        "NVIDIA GeForce RTX 3050",
        "DirectML",
        None,
    );
    let ov_cpu = dev(DeviceKind::Cpu, "CPU", "Intel CPU", "OpenVINO", None);
    let cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None);

    let all = [
        cpu.clone(),
        dml,
        ov_dgpu.clone(),
        igpu.clone(),
        npu,
        ov_cpu,
    ];
    let missing = [igpu, ov_dgpu, cpu];

    let cases: &[(&[DeviceInfo], &str, &str)] = &[
        (&all, "auto", "NPU,GPU.0,DML:1,CPU"),
        (&all, "npu", "NPU,CPU"),
        (&all, "igpu", "GPU.0,CPU"),
        (&all, "gpu", "DML:1,CPU"),
        (&all, "cpu", "CPU"),
        (&all, "bogus", "NPU,GPU.0,DML:1,CPU"),
        (&missing, "auto", "GPU.0,CPU"),
        (&missing, "npu", "CPU"),
        (&missing, "gpu", "CPU"),
        (&missing, "igpu", "GPU.0,CPU"),
    ];
    for &(avail, setting, expected) in cases {
        let ids: Vec<String> = NsfwDevicePlan::order(setting, avail)
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(expected, ids.join(","), "setting={setting}");
    }
}

#[test]
fn device_order_skips_unknown_gpu_type_and_openvino_cpu() {
    let _why = br_testwhy::why!("documented: NsfwDevicePlan skips OpenVINO GPUs with unknown integrated flag and OpenVINO CPU, and formats device labels (agents.md 3.3)");
    let npu = dev(DeviceKind::Npu, "NPU", "Intel(R) AI Boost", "OpenVINO", None);
    let igpu = dev(
        DeviceKind::Gpu,
        "GPU.0",
        "Intel(R) Arc(TM) Graphics (iGPU)",
        "OpenVINO",
        Some(true),
    );
    let dml = dev(
        DeviceKind::Gpu,
        "DML:1",
        "NVIDIA GeForce RTX 3050",
        "DirectML",
        None,
    );
    let ov_cpu = dev(DeviceKind::Cpu, "CPU", "Intel CPU", "OpenVINO", None);
    let cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None);
    let unknown = dev(
        DeviceKind::Gpu,
        "GPU",
        "Intel(R) Graphics",
        "OpenVINO",
        None,
    );

    let eps: Vec<String> = NsfwDevicePlan::order("igpu", &[unknown, cpu.clone()])
        .into_iter()
        .map(|d| d.ep)
        .collect();
    assert_eq!("CPU", eps.join(","));
    assert!(NsfwDevicePlan::order("cpu", &[ov_cpu]).is_empty());
    let labels: Vec<String> = [npu, igpu, dml, cpu]
        .iter()
        .map(NsfwDevicePlan::label)
        .collect();
    assert_eq!(
        vec!["NPU", "iGPU", "GPU (NVIDIA GeForce RTX 3050)", "CPU"],
        labels
    );
}

#[test]
fn dxgi_pick_matches_setting_and_auto_skips_software_and_igpu() {
    let _why = br_testwhy::why!("documented: DxgiAdapters::pick skips software/WARP and Intel iGPU on auto and matches substring adapter names explicitly (agents.md 3.3)");
    let rx6600 = adapter(0, "AMD Radeon RX 6600", 8u64 << 30, 0, 0x1002);
    let rtx3050 = adapter(1, "NVIDIA GeForce RTX 3050", 6u64 << 30, 0, 0x10DE);
    let intel_igpu = adapter(2, "Intel(R) Arc(TM) Graphics", 128u64 << 20, 0, 0x8086);
    let basic = adapter(
        3,
        "Microsoft Basic Render Driver",
        0,
        DxgiAdapter::FLAG_SOFTWARE,
        0x1414,
    );
    let arc = adapter(4, "Intel(R) Arc(TM) A770 Graphics", 16u64 << 30, 0, 0x8086);
    let warp = adapter(
        5,
        "Some software adapter",
        0,
        DxgiAdapter::FLAG_SOFTWARE,
        0x1234,
    );
    let full = [rx6600.clone(), rtx3050.clone(), intel_igpu.clone(), basic.clone()];
    let igpu_and_basic = [intel_igpu.clone(), basic];
    let igpu_then_discrete = [intel_igpu.clone(), rtx3050, rx6600];
    let igpu_then_arc = [intel_igpu, arc];
    let warp_only = [warp];

    let cases: &[(&[DxgiAdapter], &str, i32)] = &[
        (&full, "auto", 0),
        (&full, "AUTO", 0),
        (&full, "", 0),
        (&full, "rtx 3050", 1),
        (&full, "  RTX  ", 1),
        (&full, "Intel", 2),
        (&full, "Basic Render", 3),
        (&full, "Quadro", -1),
        (&igpu_and_basic, "auto", -1),
        (&igpu_then_discrete, "auto", 1),
        (&igpu_then_arc, "auto", 4),
        (&warp_only, "auto", -1),
    ];
    for &(list, setting, expected) in cases {
        let got = DxgiAdapters::pick(Some(setting), list)
            .map(|a| a.index)
            .unwrap_or(-1);
        assert_eq!(expected, got, "setting={setting}");
    }
}

#[test]
fn dml_device_id() {
    let _why = br_testwhy::why!("documented: OnnxBackend::dml_device_id parses DML:<n> indices and falls back to 0 on invalid or non-DML ids (agents.md 3.3)");
    for (id, expected) in [
        ("DML:0", 0),
        ("DML:3", 3),
        ("DML:x", 0),
        ("DML:-1", 0),
        ("CPU", 0),
    ] {
        assert_eq!(expected, OnnxBackend::dml_device_id(id));
    }
}

#[test]
fn nsfw_cache_key_changes_with_manifest_hash_and_precision() {
    let _why = br_testwhy::why!("documented: nsfw.json cache persists the chosen precision, reads entries with old benchmark rows, and invalidates on manifest hash or precision change (40815cd, 2561807, agents.md 3.3)");
    let dir = ScopedDir::new("nsfw-cache");
    let path = dir.path().join("nsfw.json");
    let k1 = NsfwCacheKey {
        runtime: "OpenVINO".into(),
        runtime_version: "2026.4".into(),
        npu_driver: "32.0".into(),
        model_hash: "aaaa".into(),
        setting: NsfwCacheKey::setting_of("auto", "auto", "auto"),
    };
    let file = NsfwCacheFile {
        key: Some(k1.clone()),
        chosen: Some(NsfwChosen {
            device_id: "NPU".into(),
            ep: "OpenVINO".into(),
            precision: "fp16".into(),
        }),
        written_utc: "2026-12-09T00:00:00Z".into(),
    };
    NsfwCache::write(&path, &file).unwrap();
    let back = NsfwCache::read(&path, &k1).expect("nsfw cache");
    assert_eq!(Some("fp16"), back.chosen.as_ref().map(|c| c.precision.as_str()));
    let old: NsfwCacheFile = serde_json::from_str(r#"{"rows":[],"writtenUtc":"","pick":null,"chosen":{"deviceId":"NPU","ep":"OpenVINO","precision":"fp16","ms":25.0}}"#).unwrap();
    assert_eq!(Some("fp16"), old.chosen.as_ref().map(|c| c.precision.as_str()), "nsfw.json with benchmark rows still reads");

    let mut k_hash = k1.clone();
    k_hash.model_hash = "bbbb".into();
    assert!(NsfwCache::read(&path, &k_hash).is_none());

    let mut k_prec = k1;
    k_prec.setting = NsfwCacheKey::setting_of("auto", "auto", "int8");
    assert!(NsfwCache::read(&path, &k_prec).is_none());
}

#[test]
fn manifest_onnx_map_picks_the_onnx_twin_only_on_onnx_runtime() {
    let _why = br_testwhy::why!("documented: ModelManifest::file_for resolves onnx twin map only on ONNX Runtime and keeps OpenVINO IR xml otherwise (agents.md 3.3)");
    let m: ModelManifest = serde_json::from_str(
        r#"{"name":"embeddinggemma-2","onnx":{"text.xml":"text.onnx","vision_70.xml":"vision.onnx"}}"#,
    )
    .unwrap();
    assert_eq!("text.onnx", m.file_for("text.xml", true));
    assert_eq!("vision.onnx", m.file_for("vision_70.xml", true));
    assert_eq!("text.xml", m.file_for("text.xml", false));
    assert_eq!("vision_140.xml", m.file_for("vision_140.xml", true));
    assert_eq!("text.xml", ModelManifest::default().file_for("text.xml", true));
}

#[test]
fn allowed_devices_respects_setting_and_resolved_gpu() {
    let _why = br_testwhy::why!("documented: DevicePolicy::allowed orders devices for auto, npu, gpu, and cpu settings respecting resolved GPU adapter (agents.md 3.3)");
    let npu = dev(DeviceKind::Npu, "NPU", "Intel(R) AI Boost", "OpenVINO", None);
    let gpu = dev(
        DeviceKind::Gpu,
        "GPU.0",
        "Intel(R) Arc(TM) 140T GPU (16GB) (iGPU)",
        "OpenVINO",
        Some(true),
    );
    let cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "OpenVINO", None);
    let rtx = GpuSelection::dml(&adapter(
        1,
        "NVIDIA GeForce RTX 3050",
        6u64 << 30,
        0,
        0x10DE,
    ));

    for (setting, has_npu, has_gpu, resolved, expected) in [
        ("auto", true, true, None, "NPU,GPU.0,DML:1,CPU"),
        ("auto", false, true, None, "GPU.0,DML:1,CPU"),
        ("auto", false, false, None, "CPU"),
        ("npu", true, true, None, "NPU,CPU"),
        ("npu", false, true, None, "CPU"),
        ("gpu", true, true, None, "GPU.0,CPU"),
        ("cpu", true, true, None, "CPU"),
        ("gpu", true, true, Some(&rtx), "DML:1,CPU"),
        ("auto", true, true, Some(&rtx), "NPU,GPU.0,DML:1,CPU"),
        ("cpu", true, true, Some(&rtx), "CPU"),
    ] {
        let mut avail = Vec::new();
        if has_npu {
            avail.push(npu.clone());
        }
        let mut gpus = Vec::new();
        if has_gpu {
            avail.push(gpu.clone());
            gpus.push(gpu.clone());
            gpus.push(rtx.clone());
        }
        avail.push(cpu.clone());
        let ids: Vec<String> = DevicePolicy::allowed(setting, &avail, resolved, &gpus)
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(expected, ids.join(","), "setting={setting}");
    }
}

#[test]
fn accept_rejects_low_cosine_and_nan() {
    let _why = br_testwhy::why!("documented: embedder golden-check gate requires cosine >= 0.999 and finite outputs against CPU reference (agents.md 3.3)");
    for (cos, nan, ok) in [
        (0.999, false, true),
        (0.9999, false, true),
        (0.9989, false, false),
        (1.0, true, false),
        (f64::NAN, false, false),
        (0.67, false, false),
    ] {
        assert_eq!(ok, DevicePolicy::accept(cos, nan));
    }
}

#[test]
fn roundtrip_and_invalidation() {
    let _why = br_testwhy::why!("documented: device.json cache round-trips and invalidates on runtime, runtimeVersion, npuDriver, modelHash, or corrupt JSON, and stays valid over a new device setting or image detail (agents.md 3.3)");
    let dir = ScopedDir::new("devcache");
    let path = dir.path().join("cache").join("device.json");
    let key = DeviceCacheKey {
        runtime: "OpenVINO".to_string(),
        runtime_version: "2026.4.1-22982".to_string(),
        npu_driver: "1005540".to_string(),
        model_hash: "abc+def".to_string(),
        setting: "auto".to_string(),
        image_tokens: 140,
        policy: DeviceCacheKey::POLICY_VERSION,
    };
    assert!(DeviceCache::read(&path, &key).is_none());
    let file = DeviceCacheFile {
        key: Some(key.clone()),
        chosen: Some(DeviceChoice {
            device: "NPU".to_string(),
            device_id: "NPU".to_string(),
            ep: "OpenVINO".to_string(),
            model: "embeddinggemma-2".to_string(),
            text_device_id: None,
            precision: None,
        }),
        written_utc: "2026-01-01T00:00:00Z".to_string(),
    };
    DeviceCache::write(&path, &file).expect("write device cache");
    let back = DeviceCache::read(&path, &key).expect("read cache back");
    assert_eq!("NPU", back.chosen.as_ref().unwrap().device);

    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                runtime_version: "2026.5.0".to_string(),
                ..key.clone()
            }
        )
        .is_none()
    );
    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                npu_driver: "1005600".to_string(),
                ..key.clone()
            }
        )
        .is_none()
    );
    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                model_hash: "abc+zzz".to_string(),
                ..key.clone()
            }
        )
        .is_none()
    );
    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                setting: "cpu".to_string(),
                ..key.clone()
            }
        )
        .is_some()
    );
    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                image_tokens: 70,
                ..key.clone()
            }
        )
        .is_some()
    );
    assert!(
        DeviceCache::read(
            &path,
            &DeviceCacheKey {
                runtime: "ONNX Runtime".to_string(),
                ..key.clone()
            }
        )
        .is_none()
    );

    fs::write(&path, "{ not json").unwrap();
    assert!(DeviceCache::read(&path, &key).is_none());
}

#[test]
fn key_ids_change_with_every_part_and_adapter_setting() {
    let _why = br_testwhy::why!("documented: DeviceCacheKey::compiled_id ignores setting/imageTokens/policy while id() varies with setting and GPU adapter (agents.md 3.3)");
    let key = DeviceCacheKey {
        runtime: "OpenVINO".to_string(),
        runtime_version: "2026.4.1-22982".to_string(),
        npu_driver: "1005540".to_string(),
        model_hash: "abc+def".to_string(),
        setting: "auto".to_string(),
        image_tokens: 140,
        policy: DeviceCacheKey::POLICY_VERSION,
    };
    let ids: HashSet<String> = [
        key.clone(),
        DeviceCacheKey {
            runtime_version: "x".to_string(),
            ..key.clone()
        },
        DeviceCacheKey {
            npu_driver: "x".to_string(),
            ..key.clone()
        },
        DeviceCacheKey {
            model_hash: "x".to_string(),
            ..key.clone()
        },
    ]
    .iter()
    .map(DeviceCacheKey::compiled_id)
    .collect();
    assert_eq!(4, ids.len());
    assert_eq!(
        key.compiled_id(),
        DeviceCacheKey {
            setting: "cpu".to_string(),
            image_tokens: 70,
            policy: 0,
            ..key.clone()
        }
        .compiled_id()
    );
    assert_ne!(
        key.id(),
        DeviceCacheKey {
            setting: "cpu".to_string(),
            ..key
        }
        .id()
    );

    assert_eq!("gpu", DeviceCacheKey::setting_of("gpu", "auto"));
    assert_eq!("auto", DeviceCacheKey::setting_of("auto", "AUTO"));
    assert_eq!("gpu|RTX 3050", DeviceCacheKey::setting_of("gpu", " RTX 3050 "));
    let k = DeviceCacheKey {
        runtime: "OpenVINO".to_string(),
        runtime_version: "1".to_string(),
        npu_driver: "2".to_string(),
        model_hash: "h".to_string(),
        setting: DeviceCacheKey::setting_of("gpu", "auto"),
        image_tokens: 140,
        policy: DeviceCacheKey::POLICY_VERSION,
    };
    assert_ne!(
        k.id(),
        DeviceCacheKey {
            setting: DeviceCacheKey::setting_of("gpu", "RTX 3050"),
            ..k.clone()
        }
        .id()
    );
    assert_ne!(
        DeviceCacheKey {
            setting: DeviceCacheKey::setting_of("gpu", "RX 6600"),
            ..k.clone()
        }
        .id(),
        DeviceCacheKey {
            setting: DeviceCacheKey::setting_of("gpu", "RTX 3050"),
            ..k
        }
        .id()
    );
}

#[test]
fn compiled_dir_prunes_stale_blobs_of_the_same_model() {
    let _why = br_testwhy::why!("documented: DeviceCache::compiled_dir removes stale compiled cache folders of the same model while keeping other models (agents.md 3.3)");
    let root = ScopedDir::new("compiled");
    let old = DeviceCache::compiled_dir(root.path(), "embeddinggemma-2", "1111111111111111");
    fs::write(old.join("blob"), "x").unwrap();
    let other =
        DeviceCache::compiled_dir(root.path(), "whisper-large-v3-turbo", "3333333333333333");
    let now = DeviceCache::compiled_dir(root.path(), "embeddinggemma-2", "2222222222222222");
    assert!(now.exists());
    assert!(!old.exists());
    assert!(other.exists());
}

#[test]
fn compiled_dir_prunes_only_its_own_model_ids() {
    let _why = br_testwhy::why!("589a139: compiled cache prune matched prefix substrings and deleted nsfw-detector and embeddinggemma-2-lite folders; prune must match exact model tag");
    let root = ScopedDir::new("compiled-names");
    let detector = DeviceCache::compiled_dir(root.path(), "nsfw-detector", "aaaaaaaaaaaaaaaa");
    let lite = DeviceCache::compiled_dir(root.path(), "embeddinggemma-2-lite", "bbbbbbbbbbbbbbbb");
    let odd = root.path().join("nsfw-notes");
    fs::create_dir_all(&odd).unwrap();
    let stale = DeviceCache::compiled_dir(root.path(), "nsfw", "1111111111111111");
    let now = DeviceCache::compiled_dir(root.path(), "nsfw", "2222222222222222");
    let gemma = DeviceCache::compiled_dir(root.path(), "embeddinggemma-2", "cccccccccccccccc");
    assert!(now.exists());
    assert!(!stale.exists());
    assert!(detector.exists(), "tag nsfw must not prune nsfw-detector-<id>");
    assert!(odd.exists());
    assert!(gemma.exists());
    assert!(lite.exists(), "embeddinggemma-2 must not prune embeddinggemma-2-lite-<id>");
}

#[test]
fn stale_sibling_needs_the_model_name_and_sixteen_hex_digits() {
    let _why = br_testwhy::why!("589a139: compiled cache prune must require exact <model>-<16 hex digits> sibling naming so unrelated directories are never deleted");
    let keep = "nsfw-2222222222222222";
    assert!(DeviceCache::is_stale_sibling("nsfw-1111111111111111", "nsfw", keep));
    assert!(DeviceCache::is_stale_sibling("NSFW-ABCDEF0123456789", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling(keep, "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("nsfw-detector-1111111111111111", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("nsfw-111111111111111", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("nsfw-11111111111111111", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("nsfw-11111111111111zz", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("ocr-1111111111111111", "nsfw", keep));
    assert!(!DeviceCache::is_stale_sibling("nsfw_1111111111111111", "nsfw", keep));
}


fn dev_id(d: Option<&DeviceInfo>) -> String {
    match d {
        None => "none".to_string(),
        Some(x) => format!("{}:{}", x.ep, x.id),
    }
}

fn gpu_selection_fixture() -> ([DeviceInfo; 3], [DxgiAdapter; 4]) {
    let npu = dev(DeviceKind::Npu, "NPU", "Intel(R) AI Boost", "OpenVINO", None);
    let igpu = dev(
        DeviceKind::Gpu,
        "GPU.0",
        "Intel(R) Arc(TM) 140T GPU (16GB) (iGPU)",
        "OpenVINO",
        Some(true),
    );
    let ov_cpu = dev(
        DeviceKind::Cpu,
        "CPU",
        "Intel(R) Core(TM) Ultra 7",
        "OpenVINO",
        None,
    );
    let dxgi = [
        adapter(0, "AMD Radeon RX 6600", 8u64 << 30, 0, 0x1002),
        adapter(1, "NVIDIA GeForce RTX 3050", 6u64 << 30, 0, 0x10DE),
        adapter(2, "Intel(R) Arc(TM) 140T GPU (16GB)", 128u64 << 20, 0, 0x8086),
        adapter(
            3,
            "Microsoft Basic Render Driver",
            0,
            DxgiAdapter::FLAG_SOFTWARE,
            0x1414,
        ),
    ];
    ([npu, igpu, ov_cpu], dxgi)
}

#[test]
fn resolve_matches_openvino_then_dxgi() {
    let _why = br_testwhy::why!("documented: GpuSelection::resolve prefers OpenVINO Intel GPU on auto/Intel and resolves explicit non-Intel GPU names via DirectML DXGI (agents.md 3.3)");
    let (ov_main, dxgi) = gpu_selection_fixture();

    for (setting, expected) in [
        ("auto", "OpenVINO:GPU.0"),
        ("AUTO", "OpenVINO:GPU.0"),
        ("", "OpenVINO:GPU.0"),
        ("Intel", "OpenVINO:GPU.0"),
        ("iGPU", "OpenVINO:GPU.0"),
        ("rtx 3050", "DirectML:DML:1"),
        (" RX 6600 ", "DirectML:DML:0"),
        ("NVIDIA GeForce RTX 3050", "DirectML:DML:1"),
    ] {
        let (picked, warning) = GpuSelection::resolve(Some(setting), &ov_main, &dxgi, true);
        assert_eq!(expected, dev_id(picked.as_ref()));
        assert!(warning.is_none());
    }
}

#[test]
fn resolve_no_match_warns_and_falls_back_to_auto() {
    let _why = br_testwhy::why!("documented: unmatched or software inference.gpuAdapter names warn and fall back to automatic GPU selection (agents.md 3.3)");
    let (ov_main, dxgi) = gpu_selection_fixture();

    for setting in ["Quadro", "Basic Render"] {
        let (picked, warning) = GpuSelection::resolve(Some(setting), &ov_main, &dxgi, true);
        assert_eq!("OpenVINO:GPU.0", dev_id(picked.as_ref()));
        assert!(warning.unwrap_or_default().contains("matches no GPU"));
    }
}

#[test]
fn resolve_edge_cases() {
    let _why = br_testwhy::why!("documented: GpuSelection::resolve handles Intel alias matching, missing DirectML provider warning, ORT-only GPUs, and CPU-only hosts (agents.md 3.3)");
    let (ov_main, dxgi) = gpu_selection_fixture();
    let ov_cpu = ov_main[2].clone();
    let rx6600 = dxgi[0].clone();

    let arc = adapter(2, "Intel(R) Graphics Family", 128u64 << 20, 0, 0x8086);
    let (p1, w1) = GpuSelection::resolve(Some("Graphics Family"), &ov_main, &[rx6600, arc], true);
    assert_eq!("OpenVINO:GPU.0", dev_id(p1.as_ref()));
    assert!(w1.is_none());

    let (p2, w2) = GpuSelection::resolve(Some("RTX 3050"), &ov_main, &dxgi, false);
    assert_eq!("OpenVINO:GPU.0", dev_id(p2.as_ref()));
    assert!(w2.unwrap_or_default().contains("no DirectML provider"));

    let ort_main = [
        dev(
            DeviceKind::Gpu,
            "DML:0",
            "DirectML default adapter",
            "DirectML",
            None,
        ),
        dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
    ];
    let (p3, _) = GpuSelection::resolve(Some("auto"), &ort_main, &dxgi, true);
    assert_eq!("DirectML:DML:0", dev_id(p3.as_ref()));
    let (p4, _) = GpuSelection::resolve(Some("3050"), &ort_main, &dxgi, true);
    assert_eq!("DirectML:DML:1", dev_id(p4.as_ref()));

    assert!(GpuSelection::resolve(Some("auto"), &[ov_cpu.clone()], &[], true).0.is_none());
    let (p5, w3) = GpuSelection::resolve(Some("RTX"), &[ov_cpu], &[], true);
    assert!(p5.is_none());
    assert!(w3.is_some());

    let (p6, _) = GpuSelection::resolve(Some("3050"), &ov_main, &dxgi, true);
    assert_eq!("NVIDIA GeForce RTX 3050", p6.unwrap().name);
}

#[test]
fn all_lists_every_gpu_once_preferring_openvino_for_intel() {
    let _why = br_testwhy::why!("documented: GpuSelection::all deduplicates Intel GPUs in favor of OpenVINO and lists every discrete DXGI GPU via DirectML once (agents.md 3.3)");
    let (ov_main, dxgi) = gpu_selection_fixture();

    let join_ids = |v: Vec<DeviceInfo>| -> String {
        v.iter().map(|d| format!("{}:{}", d.ep, d.id)).collect::<Vec<_>>().join(",")
    };
    assert_eq!(
        "OpenVINO:GPU.0,DirectML:DML:0,DirectML:DML:1",
        join_ids(GpuSelection::all(&ov_main, &dxgi, true))
    );
    assert_eq!(
        "OpenVINO:GPU.0",
        join_ids(GpuSelection::all(&ov_main, &dxgi, false))
    );
    let ort_main = [
        dev(
            DeviceKind::Gpu,
            "DML:0",
            "DirectML default adapter",
            "DirectML",
            None,
        ),
        dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
    ];
    assert_eq!(
        "DirectML:DML:0",
        join_ids(GpuSelection::all(&ort_main, &[], true))
    );
    assert_eq!(
        "DirectML:DML:0,DirectML:DML:1,DirectML:DML:2",
        join_ids(GpuSelection::all(&ort_main, &dxgi, true))
    );
}

#[test]
fn onnx_runtime_refuses_openvino_ir_with_a_clear_message() {
    let _why = br_testwhy::why!("documented: OnnxBackend refuses OpenVINO IR .xml files with a clear DeviceFailed message naming OpenVINO IR (agents.md 3.3)");
    let ort = OnnxBackend::new(true).expect("OnnxBackend");
    let cpu = ort.devices().last().unwrap();
    let err = ort
        .load(Path::new(r"Z:\no-such-dir\text.xml"), cpu, None, None)
        .err()
        .expect("expected DeviceFailed");
    assert!(err.wire_message().contains("OpenVINO IR"));
}


fn shapes(items: &[(&str, &[i64])]) -> std::collections::HashMap<String, Vec<i64>> {
    items.iter().map(|(k, v)| (k.to_string(), v.to_vec())).collect()
}

#[test]
fn compile_marker_names_graph_device_and_shapes() {
    let _why = br_testwhy::why!("documented: d169825 compile cache .compiled marker and .blob names include graph stem, device, and order-independent static shapes (agents.md 3.3)");
    let dir = Path::new("C:/cache/compiled/embeddinggemma-2-0123456789abcdef");
    let model = Path::new("C:/models/embeddinggemma-2/text.xml");
    let s64 = shapes(&[("inputs_embeds", &[1, 64, 512]), ("attention_mask", &[1, 64])]);
    let s64_again = shapes(&[("attention_mask", &[1, 64]), ("inputs_embeds", &[1, 64, 512])]);
    let s256 = shapes(&[("inputs_embeds", &[1, 256, 512]), ("attention_mask", &[1, 256])]);
    let a = CompileCache::marker(dir, model, "GPU.0", Some(&s64));
    assert_eq!(dir, a.parent().unwrap());
    let name = a.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("text-GPU.0-"), "{name}");
    assert!(name.ends_with(".compiled"), "{name}");
    assert_eq!(a, CompileCache::marker(dir, model, "GPU.0", Some(&s64_again)));
    assert_ne!(a, CompileCache::marker(dir, model, "GPU.0", Some(&s256)));
    assert_ne!(a, CompileCache::marker(dir, model, "CPU", Some(&s64)));
    let vision = CompileCache::marker(dir, Path::new("C:/m/embeddinggemma-2/vision_140.xml"), "GPU.0", None);
    assert_eq!("vision_140-GPU.0.compiled", vision.file_name().unwrap().to_string_lossy());
    let blob = CompileCache::blob(dir, model, "GPU.0", Some(&s64));
    assert_eq!(a.with_extension("blob"), blob);
    assert_eq!(blob, CompileCache::blob(dir, model, "GPU.0", Some(&s64_again)));
    assert_ne!(blob, CompileCache::blob(dir, model, "GPU.0", Some(&s256)));
    assert_eq!(
        "embeddinggemma-2/text.xml [attention_mask=1x64, inputs_embeds=1x64x512]",
        CompileCache::graph_label(model, Some(&s64))
    );
    assert_eq!("ocr/det.onnx", CompileCache::graph_label(Path::new("C:/m/ocr/det.onnx"), None));
}

#[test]
fn compile_cache_use_from_marker_and_time() {
    let _why = br_testwhy::why!("documented: d169825 CompileCache::classify distinguishes First, Reused, MarkerPresentButSlow, and None and enables full speed only on first compile (agents.md 3.3)");
    use std::time::Duration;
    let quick = Duration::from_millis(900);
    let slow = CompileCache::SLOW_REUSE;
    assert_eq!(CompileCacheUse::First, CompileCache::classify(true, false, slow));
    assert_eq!(CompileCacheUse::Reused, CompileCache::classify(true, true, quick));
    assert_eq!(CompileCacheUse::MarkerPresentButSlow, CompileCache::classify(true, true, slow));
    assert_eq!(CompileCacheUse::None, CompileCache::classify(false, false, slow));
    assert_eq!("marker-present-but-slow", CompileCacheUse::MarkerPresentButSlow.label());
    assert!(CompileCache::full_speed(true, false));
    assert!(!CompileCache::full_speed(true, true));
    assert!(!CompileCache::full_speed(false, false));
}

#[test]
fn full_speed_lifts_on_the_first_guard_and_restores_on_the_last() {
    let _why = br_testwhy::why!("documented: LOCK (hosting/hardening.rs) d169825 FullSpeed ref-count lifts worker throttle on first guard and restores only when depth returns to zero (agents.md 3.3)");
    assert_eq!(Some(false), FullSpeed::transition(0, true));
    assert_eq!(None, FullSpeed::transition(1, true));
    assert_eq!(None, FullSpeed::transition(2, false));
    assert_eq!(Some(true), FullSpeed::transition(1, false));
    let before = FullSpeed::depth();
    {
        let _a = FullSpeed::begin("test a");
        let _b = FullSpeed::begin("test b");
        assert!(FullSpeed::depth() >= before + 2);
    }
    assert_eq!(before, FullSpeed::depth());
}

fn topo(classes: &[u8]) -> br_worker::hosting::CpuTopology {
    br_worker::hosting::CpuTopology::from_classes(classes, 8)
}

fn prop<'a>(p: &'a [(&'static str, String)], key: &str) -> Option<&'a str> {
    p.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
}

#[test]
fn cpu_topology_counts_efficiency_classes() {
    let _why = br_testwhy::why!("49264ac: worker assumed all CPUs were hybrid; CpuTopology::from_classes must count efficiency cores on hybrid CPUs and report 0 on uniform CPUs");
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    let t = topo(&hybrid);
    assert!(t.hybrid());
    assert_eq!((20, 12, 2), (t.logical, t.efficiency, t.classes));
    assert_eq!("cpu: hybrid, 20 logical, 12 efficiency", t.log_line());
    let mtl = topo(&[2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0]);
    assert!(mtl.hybrid());
    assert_eq!(2, mtl.efficiency);
    let ryzen = topo(&[0u8; 16]);
    assert!(!ryzen.hybrid());
    assert_eq!((16, 0), (ryzen.logical, ryzen.efficiency));
    assert_eq!("cpu: uniform, 16 logical, 0 efficiency", ryzen.log_line());
    let unknown = topo(&[]);
    assert!(!unknown.hybrid());
    assert_eq!(8, unknown.logical);
}

#[test]
fn background_threads_follow_the_topology() {
    let _why = br_testwhy::why!("49264ac: background thread counts assumed hybrid E-cores; uniform CPUs must scale threads from logical core count (min 2)");
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    assert_eq!(12, topo(&hybrid).background_threads());
    assert_eq!(2, topo(&[2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0]).background_threads());
    assert_eq!(2, topo(&[0u8; 4]).background_threads());
    assert_eq!(2, topo(&[0u8; 8]).background_threads());
    assert_eq!(4, topo(&[0u8; 16]).background_threads());
    assert_eq!(8, topo(&[0u8; 32]).background_threads());
    assert_eq!(2, topo(&[0u8; 1]).background_threads());
}

#[test]
fn cpu_threads_setting_and_auto_resolve_per_cpu() {
    let _why = br_testwhy::why!("documented: 14e8115 inference.cpuThreads resolves AutoHybrid, AutoDefault, and clamped explicit Setting per CPU topology (agents.md 3.3)");
    use br_worker::hosting::ThreadSource;
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    let uniform = topo(&[0u8; 16]);
    assert_eq!((12, ThreadSource::AutoHybrid), topo(&hybrid).resolve_threads(0));
    assert_eq!((8, ThreadSource::AutoDefault), uniform.resolve_threads(0));
    assert_eq!((2, ThreadSource::AutoDefault), topo(&[0u8; 2]).resolve_threads(0));
    assert_eq!((3, ThreadSource::Setting), topo(&hybrid).resolve_threads(3));
    assert_eq!((10, ThreadSource::Setting), uniform.resolve_threads(10));
    assert_eq!((16, ThreadSource::Setting), uniform.resolve_threads(64));
    assert_eq!((8, ThreadSource::AutoDefault), uniform.resolve_threads(-1));
}

#[test]
fn ecore_only_unless_the_user_wants_more_threads_than_efficiency_cores() {
    let _why = br_testwhy::why!("documented: 14e8115 ECORE_ONLY scheduling applies on hybrid CPUs only when requested threads do not exceed efficiency core count (agents.md 3.3)");
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    let h = topo(&hybrid);
    assert!(h.ecore_only_with(12));
    assert!(h.ecore_only_with(4));
    assert!(!h.ecore_only_with(16));
    let two = topo(&[2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0]);
    assert!(two.ecore_only_with(two.background_threads()));
    assert!(!topo(&[0u8; 16]).ecore_only_with(4));
}

#[test]
fn cpu_threads_log_line_names_the_reason() {
    let _why = br_testwhy::why!("documented: 14e8115 CpuTopology::threads_log_line formats thread count and selection source (auto-hybrid, auto-default, setting) for diagnostics");
    use br_worker::hosting::{CpuTopology, ThreadSource};
    assert_eq!(
        "cpu threads: 12 (auto-hybrid)",
        CpuTopology::threads_log_line(12, ThreadSource::AutoHybrid)
    );
    assert_eq!(
        "cpu threads: 4 (auto-default)",
        CpuTopology::threads_log_line(4, ThreadSource::AutoDefault)
    );
    assert_eq!("cpu threads: 3 (setting)", CpuTopology::threads_log_line(3, ThreadSource::Setting));
}

#[test]
fn openvino_cpu_props_use_ecore_only_on_hybrid_cpus_only() {
    let _why = br_testwhy::why!("49264ac: OpenVINO CPU config set ECORE_ONLY on uniform CPUs; SCHEDULING_CORE_TYPE=ECORE_ONLY must be emitted on hybrid CPUs only");
    use br_worker::inference::openvino::OpenVinoBackend;
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    let h = OpenVinoBackend::properties_for_cpu(DeviceKind::Cpu, None, &topo(&hybrid));
    assert_eq!(Some("ECORE_ONLY"), prop(&h, "SCHEDULING_CORE_TYPE"));
    assert_eq!(Some("12"), prop(&h, "INFERENCE_NUM_THREADS"));
    assert_eq!(Some("NO"), prop(&h, "ENABLE_CPU_PINNING"));
    let u = OpenVinoBackend::properties_for_cpu(DeviceKind::Cpu, None, &topo(&[0u8; 12]));
    assert_eq!(None, prop(&u, "SCHEDULING_CORE_TYPE"));
    assert_eq!(Some("3"), prop(&u, "INFERENCE_NUM_THREADS"));
    assert_eq!(Some("NO"), prop(&u, "ENABLE_CPU_PINNING"));
    for kind in [DeviceKind::Npu, DeviceKind::Gpu] {
        let a = OpenVinoBackend::properties_for_cpu(kind, None, &topo(&hybrid));
        assert_eq!(None, prop(&a, "SCHEDULING_CORE_TYPE"));
        assert_eq!(None, prop(&a, "INFERENCE_NUM_THREADS"));
    }
}

#[test]
fn whisper_props_cap_cpu_threads_by_topology() {
    let _why = br_testwhy::why!("49264ac: Whisper CPU properties assumed hybrid CPUs; WhisperGenAi::properties must set ECORE_ONLY only on hybrid CPUs and NPU_TURBO=NO on NPU");
    use br_worker::audio::WhisperGenAi;
    let dir = Path::new(r"C:\cache\whisper-1");
    let mut hybrid = vec![1u8; 8];
    hybrid.extend([0u8; 12]);
    let h = WhisperGenAi::properties("CPU", Some(dir), &topo(&hybrid));
    assert!(h.len() <= 4);
    assert_eq!(Some(r"C:\cache\whisper-1"), prop(&h, "CACHE_DIR"));
    assert_eq!(Some("ECORE_ONLY"), prop(&h, "SCHEDULING_CORE_TYPE"));
    assert_eq!(Some("12"), prop(&h, "INFERENCE_NUM_THREADS"));
    let u = WhisperGenAi::properties("CPU", Some(dir), &topo(&[0u8; 8]));
    assert_eq!(None, prop(&u, "SCHEDULING_CORE_TYPE"));
    assert_eq!(Some("2"), prop(&u, "INFERENCE_NUM_THREADS"));
    assert_eq!(Some("NO"), prop(&u, "ENABLE_CPU_PINNING"));
    let n = WhisperGenAi::properties("NPU", None, &topo(&hybrid));
    assert_eq!(vec![("NPU_TURBO", "NO".to_string())], n);
}

#[test]
fn cpu_topology_probe_reads_this_pc() {
    let _why = br_testwhy::why!("49264ac: CPU topology probe must report logical >= 1, efficiency < logical, and background_threads >= 2 without assuming hybrid hardware");
    let t = br_worker::hosting::CpuTopology::probe();
    println!("{}", t.log_line());
    assert!(t.logical >= 1);
    assert!(t.efficiency < t.logical);
    assert!(t.background_threads() >= 2);
}

#[test]
fn openvino_onnx_path_uses_null_weights_and_per_budget_compile_cache_markers() {
    let _why = br_testwhy::why!("documented: c629c26 OpenVINO passes null weights for .onnx models, .bin for .xml, and produces distinct compile cache markers per vision token budget (agents.md 3.3)");
    use br_worker::inference::compile_cache::CompileCache;
    use br_worker::models::embedder::Embedder;
    use br_worker::models::manifest::VisionGraph;
    use std::collections::HashMap;

    let tmp = ScopedDir::new("ov-onnx-cache");
    let onnx = tmp.path().join("vision.fp16.onnx");
    let xml = tmp.path().join("vision_140.xml");
    let bin = tmp.path().join("vision_140.bin");
    fs::write(&onnx, b"onnx").unwrap();
    fs::write(&xml, b"xml").unwrap();
    fs::write(&bin, b"bin").unwrap();

    assert_eq!(None, OpenVinoBackend::weights_path_for(&onnx));
    assert_eq!(Some(bin), OpenVinoBackend::weights_path_for(&xml));

    let cache = tmp.path().join("compiled");
    let mut markers = HashSet::new();
    for (tokens, max_patches) in [(70, 630), (140, 1260), (280, 2520)] {
        let vg = VisionGraph {
            tokens,
            file: "vision.onnx".to_string(),
            input: "pixel_values".to_string(),
            positions_input: Some("position_ids".to_string()),
            pool_input: Some("pool_weights".to_string()),
            patch_size: 16,
            pool: 3,
            max_patches,
            ..VisionGraph::default()
        };
        let shapes = Embedder::vision_shapes(&vg).expect("static shapes for onnx vision");
        assert_eq!(shapes.get("pixel_values"), Some(&vec![1, max_patches as i64, 768]));
        assert_eq!(shapes.get("position_ids"), Some(&vec![1, max_patches as i64, 2]));
        assert_eq!(
            shapes.get("pool_weights"),
            Some(&vec![1, tokens as i64, max_patches as i64])
        );
        let map: HashMap<String, Vec<i64>> = shapes.into_iter().collect();
        let m = CompileCache::marker(&cache, &onnx, "NPU", Some(&map));
        assert!(markers.insert(m), "budget {tokens} must have a distinct marker");
    }
    assert_eq!(3, markers.len());
}

#[test]
fn auto_with_npu_lists_npu_then_every_gpu_then_cpu() {
    let _why = br_testwhy::why!("documented: C7a (66d1a91) device=auto with NPU lists NPU then every available GPU then CPU so all GPUs compete in bench (agents.md 3.3)");
    let (ov_main, dxgi) = gpu_selection_fixture();
    let gpus = GpuSelection::all(&ov_main, &dxgi[..3], true);
    let ids: Vec<String> = DevicePolicy::allowed("auto", &ov_main, None, &gpus)
        .into_iter()
        .map(|d| d.id)
        .collect();
    assert_eq!("NPU,GPU.0,DML:0,DML:1,CPU", ids.join(","));
}

#[test]
fn cache_key_policy_change_keeps_the_last_used_model() {
    let _why = br_testwhy::why!("documented: C7a (66d1a91) a new DeviceCacheKey::POLICY_VERSION keeps the last used model of an old device.json and its compiled_id blobs (agents.md 3.3)");
    let dir = ScopedDir::new("policy-cache");
    let path = dir.path().join("device.json");
    let old_json = serde_json::json!({
        "key": {
            "runtime": "OpenVINO",
            "runtimeVersion": "2026.4.1-22982",
            "npuDriver": "1005540",
            "modelHash": "abc+def",
            "setting": "auto",
            "imageTokens": 140
        },
        "chosen": {
            "device": "GPU",
            "deviceId": "GPU.0",
            "ep": "OpenVINO",
            "model": "embeddinggemma-2"
        },
        "writtenUtc": "2026-01-01T00:00:00Z"
    });
    fs::write(&path, serde_json::to_vec_pretty(&old_json).unwrap()).unwrap();

    let key = DeviceCacheKey {
        runtime: "OpenVINO".to_string(),
        runtime_version: "2026.4.1-22982".to_string(),
        npu_driver: "1005540".to_string(),
        model_hash: "abc+def".to_string(),
        setting: "auto".to_string(),
        image_tokens: 140,
        policy: DeviceCacheKey::POLICY_VERSION,
    };
    assert!(DeviceCache::read(&path, &key).is_some());

    let old_key = DeviceCacheKey { policy: 0, ..key.clone() };
    assert_ne!(old_key.id(), key.id());
    assert_eq!(old_key.compiled_id(), key.compiled_id());
}

struct NpuFailForGemmaBackend {
    cpu: OnnxBackend,
    devices: Vec<DeviceInfo>,
}

impl NpuFailForGemmaBackend {
    fn new() -> Self {
        Self {
            cpu: OnnxBackend::new(true).expect("OnnxBackend"),
            devices: vec![
                dev(DeviceKind::Npu, "NPU", "Fake NPU", "OpenVINO", None),
                dev(DeviceKind::Cpu, "CPU", "CPU", "OpenVINO", None),
            ],
        }
    }
}

impl IInferenceBackend for NpuFailForGemmaBackend {
    fn name(&self) -> &str {
        "FakeOV"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        "1"
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        _cache_dir: Option<&Path>,
        static_shapes: Option<&std::collections::HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn br_worker::inference::IInferenceSession>, WorkerError> {
        let s = model_path.to_string_lossy();
        if device.kind == DeviceKind::Npu && s.contains("embeddinggemma-2") {
            return Err(WorkerError::DeviceFailed("gemma fails on NPU".into()));
        }
        let cpu_dev = self.cpu.devices().last().unwrap();
        self.cpu.load(model_path, cpu_dev, None, static_shapes)
    }
}

#[test]
fn explicit_betterrecall_never_takes_siglip() {
    let _why = br_testwhy::why!("documented: X3a (1a19709) explicit inference.embeddingModel=betterrecall falls back to CPU instead of switching to SigLIP when NPU fails (agents.md 3.3)");
    let dir = ScopedDir::new("x3a-betterrecall");
    let models = dir.path().join("models");
    common::install_embedding_gemma(&models, None);
    common::install_siglip(&models);

    let s = common::test_settings(dir.path(), |x| {
        x.inference.embedding_model = "betterrecall".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        std::sync::Arc::new(NpuFailForGemmaBackend::new()),
        std::sync::Arc::new(OnnxBackend::new(true).unwrap()),
    );
    let h = engine.hello(768).unwrap();
    assert_eq!("CPU", h.device);
    assert_eq!(Some("betterrecall"), h.embedding_model.as_deref());
    assert!(h.model.contains("BetterRecall") || h.model.contains("embeddinggemma"), "{}", h.model);
}

#[test]
fn explicit_siglip_is_primary() {
    let _why = br_testwhy::why!("documented: X3a (1a19709) explicit inference.embeddingModel=siglip2 loads SigLIP as primary without testing EmbeddingGemma (agents.md 3.3)");
    let dir = ScopedDir::new("x3a-siglip");
    let models = dir.path().join("models");
    common::install_embedding_gemma(&models, None);
    common::install_siglip(&models);

    let s = common::test_settings(dir.path(), |x| {
        x.inference.embedding_model = "siglip2".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        std::sync::Arc::new(NpuFailForGemmaBackend::new()),
        std::sync::Arc::new(OnnxBackend::new(true).unwrap()),
    )
    .without_auto_placement();
    let h = engine.hello(768).unwrap();
    assert_eq!("NPU", h.device);
    assert_eq!(Some("siglip2"), h.embedding_model.as_deref());
    assert!(h.model.contains("siglip2"), "{}", h.model);
}

#[test]
fn runtime_filters_devices() {
    let _why = br_testwhy::why!("documented: X3b (0d24076) inference.runtime (openvino, ort, directml, auto) restricts allowed devices to the selected execution provider (agents.md 3.3)");
    let npu = dev(DeviceKind::Npu, "NPU", "Intel NPU", "OpenVINO", None);
    let igpu = dev(DeviceKind::Gpu, "GPU.0", "Intel iGPU", "OpenVINO", Some(true));
    let ov_cpu = dev(DeviceKind::Cpu, "CPU", "Intel CPU", "OpenVINO", None);
    let ort_cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None);
    let dml = dev(DeviceKind::Gpu, "DML:1", "RTX 3050", "DirectML", None);
    let all = [npu, igpu, ov_cpu, ort_cpu, dml.clone()];

    let ov_npu = DevicePolicy::allowed_for_runtime("openvino", "npu", &all, None, &[]);
    assert_eq!(
        vec![("NPU", "OpenVINO"), ("CPU", "OpenVINO")],
        ov_npu
            .iter()
            .map(|d| (d.id.as_str(), d.ep.as_str()))
            .collect::<Vec<_>>()
    );

    let ort = DevicePolicy::allowed_for_runtime("ort", "cpu", &all, None, &[]);
    assert_eq!(vec![("CPU", "CPU")], ort.iter().map(|d| (d.id.as_str(), d.ep.as_str())).collect::<Vec<_>>());

    let dml_list = DevicePolicy::allowed_for_runtime("directml", "gpu", &all, Some(&dml), &[]);
    assert_eq!(
        vec![("DML:1", "DirectML")],
        dml_list
            .iter()
            .map(|d| (d.id.as_str(), d.ep.as_str()))
            .collect::<Vec<_>>()
    );

    let auto_npu = DevicePolicy::allowed_for_runtime("auto", "npu", &all, None, &[]);
    assert!(auto_npu.iter().any(|d| d.ep == "OpenVINO"));
}

#[test]
fn graph_inputs_match_by_name_then_by_unique_rank_and_type() {
    let _why = br_testwhy::why!("7ffb856: OpenVINO bound inputs strictly by name and failed on renamed ONNX inputs; match_input must match by name then unique rank/type and reject ambiguous");
    use br_worker::inference::{HostTensor, TensorSpec, TensorType, match_input};
    let spec = |name: &str, ty: TensorType, shape: &[i64]| TensorSpec {
        name: name.to_string(),
        ty,
        shape: shape.to_vec(),
    };
    let named = [
        spec("attention_mask", TensorType::Int64, &[1, 512]),
        spec("inputs_embeds", TensorType::Float32, &[1, 512, 768]),
    ];
    let embeds = HostTensor::f("inputs_embeds", vec![0.0; 4], &[1, 2, 2]);
    let mask = HostTensor::l("attention_mask", vec![1, 1], &[1, 2]);
    assert_eq!(Some(1), match_input(&named, &embeds));
    assert_eq!(Some(0), match_input(&named, &mask));

    let renamed = [
        spec("in0", TensorType::Float16, &[1, 512, 768]),
        spec("in1", TensorType::Int64, &[1, 512]),
    ];
    assert_eq!(Some(0), match_input(&renamed, &embeds));
    assert_eq!(Some(1), match_input(&renamed, &mask));

    let ambiguous = [
        spec("a", TensorType::Float32, &[1, 2, 2]),
        spec("b", TensorType::Float32, &[1, 2, 2]),
    ];
    assert_eq!(None, match_input(&ambiguous, &embeds));
}

#[test]
fn auto_skips_amd_and_large_intel_integrated_graphics() {
    let _why = br_testwhy::why!("J1 the worker knew only small Intel integrated graphics, so Automatic picked an AMD APU over the graphics card; it uses the shared rule and falls back to the old choice");
    let apu = adapter(0, "AMD Radeon 780M Graphics", 4u64 << 30, 0, 0x1002);
    let small_apu = adapter(0, "AMD Radeon(TM) Graphics", 512u64 << 20, 0, 0x1002);
    let lunar = adapter(1, "Intel(R) Arc(TM) 140V GPU (16GB)", 2u64 << 30, 0, 0x8086);
    let rtx = adapter(2, "NVIDIA GeForce RTX 4060 Laptop GPU", 8u64 << 30, 0, 0x10DE);
    let index = |list: &[DxgiAdapter]| DxgiAdapters::pick(Some("auto"), list).map(|a| a.index);
    assert_eq!(Some(2), index(&[apu.clone(), lunar.clone(), rtx.clone()]));
    assert_eq!(Some(2), index(&[small_apu, rtx]));
    assert_eq!(Some(0), index(&[apu]), "only integrated graphics: as before");
    assert_eq!(None, index(&[lunar]));
}
