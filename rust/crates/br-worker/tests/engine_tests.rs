#![allow(
    clippy::type_complexity,
    clippy::too_many_arguments,
    clippy::identity_op,
    clippy::cloned_ref_to_slice_refs
)]



mod common;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use br_contracts::{
    BenchDevice, DataPaths, WorkerRequest,
};
use br_worker::audio::SileroVad;
use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::hosting::WorkerSettings;
use br_worker::inference::device_selection::{DeviceCache, DeviceCacheFile, DeviceCacheKey, DeviceChoice, DevicePolicy};
use br_worker::inference::onnx::OnnxBackend;
use br_worker::inference::openvino::OpenVinoBackend;
use br_worker::inference::{
    DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession, TensorSpec, TensorType,
};
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::embedder::Embedder;
use br_worker::models::image_pipeline::RgbImage;
use br_worker::models::manifest::{
    FilterThresholds, FusionGraph, HeadBuild, HeadCalibration, ModelManifest, NsfwFilterSpec,
    NsfwHeadSpec, Platt, PromptSpec, TextGraph, TokenizerSpec, VisionGraph,
};
use br_worker::protocol::{RequestHandler, WorkerError};
use br_worker::vectors::VectorMath;
use common::{
    PipeHarness, ScopedDir, bgra, copy_model_file, data_path,
    dev, dev_cpu, dev_igpu, dev_npu, install_embedding_gemma,
    install_embedding_gemma_table_layout, install_nsfw, install_siglip,
    install_vad, pcm_sine, persistent_npu_cache_dir, send_req, test_settings, write_manifest,
};



struct TwoGpuBackend {
    cpu: OnnxBackend,
    devices: Vec<DeviceInfo>,
}

impl TwoGpuBackend {
    fn new() -> Self {
        Self {
            cpu: OnnxBackend::new(true).expect("OnnxBackend"),
            devices: vec![
                dev(DeviceKind::Gpu, "GPU.0", "Fake iGPU", "OpenVINO", Some(true)),
                dev(DeviceKind::Gpu, "GPU.1", "Fake Arc dGPU", "OpenVINO", Some(false)),
                dev(DeviceKind::Cpu, "CPU", "CPU", "OpenVINO", None),
            ],
        }
    }
}

impl IInferenceBackend for TwoGpuBackend {
    fn name(&self) -> &str {
        "Fake"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }
    fn load(
        &self,
        model_path: &Path,
        _device: &DeviceInfo,
        _cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let cpu_dev = self.cpu.devices().last().unwrap();
        self.cpu.load(model_path, cpu_dev, None, static_shapes)
    }
}

#[test]
fn engine_bench_measures_each_gpu_and_picks_the_chosen_adapter() {
    let _why = br_testwhy::why!("documented: multi-GPU bench measures every adapter, picks inference.gpuAdapter or auto fallback, and persists device.json key (agents.md 3.3)");
    for (adapter, expected_id, expected_name) in [
        ("auto", "GPU.0", "Fake iGPU"),
        ("arc", "GPU.1", "Fake Arc dGPU"),
        ("nothing like it", "GPU.0", "Fake iGPU"),
    ] {
        let dir = ScopedDir::new("multigpu");
        let models = dir.path().join("models");
        install_embedding_gemma(&models, None);
        let s = test_settings(dir.path(), |x| {
            x.inference.device = "gpu".into();
            x.inference.gpu_adapter = adapter.into();
        });
        let engine = RealEngine::new_for_test_check(
            s,
            dir.path().to_path_buf(),
            Arc::new(TwoGpuBackend::new()),
            Arc::new(OnnxBackend::new(true).unwrap()),
        );
        let r = engine.bench().expect("bench");
        let mut gpu_rows: Vec<&BenchDevice> =
            r.devices.iter().filter(|d| d.device == "GPU").collect();
        gpu_rows.sort_by(|a, b| a.adapter.cmp(&b.adapter));
        let adapters: Vec<&str> = gpu_rows
            .iter()
            .map(|d| d.adapter.as_deref().unwrap())
            .collect();
        assert_eq!(vec!["Fake Arc dGPU", "Fake iGPU"], adapters);
        assert!(gpu_rows.iter().all(|d| d.ok));
        let autos: Vec<bool> = gpu_rows
            .iter()
            .map(|d| d.adapter_auto)
            .collect();
        
        assert_eq!(vec![false, true], autos);
        assert_eq!("GPU", r.chosen);
        assert_eq!(Some(expected_name), r.chosen_adapter.as_deref());
        assert_eq!(1, r.devices.iter().filter(|d| d.device == "CPU").count());

        let file: DeviceCacheFile = serde_json::from_slice(
            &fs::read(DataPaths::device_cache(dir.path())).unwrap(),
        )
        .unwrap();
        assert_eq!(expected_id, file.chosen.unwrap().device_id);
        assert_eq!(
            DeviceCacheKey::setting_of("gpu", adapter),
            file.key.unwrap().setting
        );
        for t in r.tokens.unwrap_or_default() {
            assert_eq!("GPU", t.device);
        }
    }
}

trait RealEngineTestExt {
    fn new_for_test_check(
        settings: WorkerSettings,
        home: PathBuf,
        main: Arc<dyn IInferenceBackend>,
        cpu: Arc<dyn IInferenceBackend>,
    ) -> RealEngine;
}

impl RealEngineTestExt for RealEngine {
    fn new_for_test_check(
        settings: WorkerSettings,
        home: PathBuf,
        main: Arc<dyn IInferenceBackend>,
        cpu: Arc<dyn IInferenceBackend>,
    ) -> RealEngine {
        RealEngine::with_backends(settings, home, main, cpu)
    }
}

#[test]
fn engine_bench_with_one_gpu_keeps_todays_rows() {
    let _why = br_testwhy::why!("documented: single-GPU or CPU bench omits per-adapter labels and chosenAdapter in BenchResult (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("onegpu");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    let r = engine.bench().expect("bench");
    assert!(r.devices.iter().all(|d| d.adapter.is_none()));
    assert!(r.chosen_adapter.is_none());
    assert_eq!("CPU", r.chosen);
}



#[test]
fn ort_and_openvino_cpu_agree_on_the_text_graph() {
    let _why = br_testwhy::why!("documented: ONNX Runtime and OpenVINO CPU backends must produce matching text embeddings (cosine > 0.99999) on the same graph (agents.md 3.3)");
    let dir = ScopedDir::new("agree");
    let path = dir.path().join("text_16.onnx");
    fs::copy(data_path("text_16.onnxt"), &path).unwrap();
    let mut ids = vec![0i64; 16];
    let mut mask = vec![0i64; 16];
    for i in 0..6 {
        ids[i] = 10 + i as i64;
        mask[i] = 1;
    }
    let ort = OnnxBackend::new(true).expect("OnnxBackend");
    let s1 = ort
        .load(&path, ort.devices().last().unwrap(), None, None)
        .unwrap();
    let a = s1
        .run(&[
            HostTensor::l("input_ids", ids.clone(), &[1, 16]),
            HostTensor::l("attention_mask", mask.clone(), &[1, 16]),
        ])
        .unwrap()
        .remove("embedding")
        .unwrap()
        .floats
        .take()
        .unwrap();

    let ov = OpenVinoBackend::try_create().expect("OpenVINO runtime available");
    let ov_cpu = ov
        .devices()
        .iter()
        .find(|d| d.kind == DeviceKind::Cpu)
        .unwrap();
    let s2 = ov.load(&path, ov_cpu, None, None).unwrap();
    assert_eq!(vec![1, 16], s2.inputs()[0].shape);
    let b = s2
        .run(&[
            HostTensor::l("input_ids", ids, &[1, 16]),
            HostTensor::l("attention_mask", mask, &[1, 16]),
        ])
        .unwrap()
        .remove("embedding")
        .unwrap()
        .floats
        .take()
        .unwrap();
    assert_eq!(768, a.len());
    assert!(VectorMath::cosine(&a, &b).unwrap() > 0.99999);
}

#[test]
fn real_engine_on_cpu_end_to_end_over_the_pipe() {
    let _why = br_testwhy::why!("documented: RealEngine end-to-end wire contract over named pipe for hello, embed_text, embed_image + NSFW drop, VAD transcribe, and bench (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("realcpu");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_nsfw(&models);
    install_vad(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.index.dim = 512;
        x.privacy.nsfw_level = "balanced".into();
    });
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = Arc::new(RealEngine::with_backends(
        s.clone(),
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    ));
    let mut h = PipeHarness::start_default(engine, s);

    let hello = h
        .call(
            WorkerRequest {
                op: "hello".into(),
                ..Default::default()
            },
            &[],
        )
        .0
        .hello
        .expect("hello");
    assert_eq!("CPU", hello.device);
    assert_eq!("synthetic/embeddinggemma-2", hello.model);
    assert_eq!(512, hello.dim);
    assert!(hello.vad);
    assert!(!hello.asr);
    assert_eq!(
        vec![
            ModelCatalog::SIGLIP,
            ModelCatalog::WHISPER,
            ModelCatalog::OCR,
            ModelCatalog::NER,
        ],
        hello.missing
    );
    assert!(DataPaths::device_cache(dir.path()).exists());

    let (q, qp) = h.call(
        WorkerRequest {
            op: "embed_text".into(),
            text: Some("quarterly sales".into()),
            kind: Some("query".into()),
            ..Default::default()
        },
        &[],
    );
    assert!(q.ok, "{:?}", q.error);
    assert_eq!(512 * 4, qp.len());
    let (_d, dp) = h.call(
        WorkerRequest {
            op: "embed_text".into(),
            text: Some("quarterly sales".into()),
            kind: Some("document".into()),
            ..Default::default()
        },
        &[],
    );
    assert_ne!(qp, dp);
    let long_txt = vec!["budget"; 200].join(" ");
    assert!(
        h.call(
            WorkerRequest {
                op: "embed_text".into(),
                text: Some(long_txt),
                kind: Some("document".into()),
                ..Default::default()
            },
            &[]
        )
        .0
        .ok
    );

    let blue = bgra(200, 120, 0, 0, 255);
    let (img, ip) = h.call(
        WorkerRequest {
            op: "embed_image".into(),
            format: Some("bgra8".into()),
            width: Some(200),
            height: Some(120),
            stride: Some(800),
            nsfw: Some(0.8),
            ..Default::default()
        },
        &blue,
    );
    assert!(img.ok, "{:?}", img.error);
    assert!(img.dropped.is_none());
    assert_eq!(512 * 4, ip.len());

    let red = bgra(200, 120, 255, 0, 0);
    let (drop_resp, dpay) = h.call(
        WorkerRequest {
            op: "embed_image".into(),
            format: Some("bgra8".into()),
            width: Some(200),
            height: Some(120),
            stride: Some(800),
            nsfw: Some(0.8),
            ..Default::default()
        },
        &red,
    );
    assert!(drop_resp.ok);
    assert_eq!(Some("nsfw"), drop_resp.dropped.as_deref());
    assert!(dpay.is_empty());
    assert!(
        h.call(
            WorkerRequest {
                op: "embed_image".into(),
                format: Some("bgra8".into()),
                width: Some(200),
                height: Some(120),
                stride: Some(800),
                ..Default::default()
            },
            &red
        )
        .0
        .dropped
        .is_none()
    );

    let (silence, _) = h.call(
        WorkerRequest {
            op: "transcribe".into(),
            format: Some("f32".into()),
            sample_rate: Some(16000),
            channels: Some(1),
            source: Some("mic".into()),
            language: Some("auto".into()),
            ..Default::default()
        },
        &pcm_sine(0.0, 16000),
    );
    assert!(silence.ok, "{:?}", silence.error);
    assert!(!silence.transcript.unwrap().speech);

    let (speech, _) = h.call(
        WorkerRequest {
            op: "transcribe".into(),
            format: Some("f32".into()),
            sample_rate: Some(16000),
            channels: Some(1),
            source: Some("mic".into()),
            language: Some("auto".into()),
            ..Default::default()
        },
        &pcm_sine(0.2, 16000),
    );
    assert!(!speech.ok, "a second of speech goes to Whisper, which is not installed here");
    assert_eq!(
        Some("Model not installed: whisper-large-v3-turbo."),
        speech.error.as_deref()
    );

    let bench = h
        .call(
            WorkerRequest {
                op: "bench".into(),
                ..Default::default()
            },
            &[],
        )
        .0
        .bench
        .expect("bench");
    assert_eq!("CPU", bench.chosen);
    assert!(bench.devices.iter().all(|b| b.ok));
}

#[test]
fn nsfw_filter_drops_red_and_passes_blue_without_head() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) balanced NSFW level reports nsfwDevice/nsfwLevel in hello and drops blocked frames with nsfwScores without head (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("nsfwfilt");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_nsfw(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.privacy.nsfw_device = "auto".into();
        x.privacy.nsfw_level = "balanced".into();
    });
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = Arc::new(RealEngine::with_backends(
        s.clone(),
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    ));
    let mut h = PipeHarness::start_default(engine, s);

    let hello = h
        .call(
            WorkerRequest {
                op: "hello".into(),
                ..Default::default()
            },
            &[],
        )
        .0
        .hello
        .unwrap();
    assert_eq!(Some("CPU"), hello.nsfw_device.as_deref());
    assert_eq!(Some("balanced"), hello.nsfw_level.as_deref());
    assert!(!hello.missing.contains(&ModelCatalog::NSFW_FILTER.to_string()));

    let blue = bgra(200, 120, 0, 0, 255);
    let red = bgra(200, 120, 255, 0, 0);
    let req = |nsfw: Option<f64>| WorkerRequest {
        op: "embed_image".into(),
        format: Some("bgra8".into()),
        width: Some(200),
        height: Some(120),
        stride: Some(800),
        nsfw,
        ..Default::default()
    };

    let (b, bp) = h.call(req(Some(0.8)), &blue);
    assert!(b.ok, "{:?}", b.error);
    assert!(b.dropped.is_none());
    assert_eq!(768 * 4, bp.len());

    let (r, rp) = h.call(req(Some(0.8)), &red);
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(Some("nsfw"), r.dropped.as_deref());
    assert!(rp.is_empty());
    assert!(r.nsfw_scores.is_some());
}

#[test]
fn missing_models_and_broken_models_give_the_wire_errors() {
    let _why = br_testwhy::why!("documented: missing models report Model not installed and corrupt ONNX files report Device failed wire errors (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("missing");
    let models = dir.path().join("models");
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    {
        let ort = Arc::new(OnnxBackend::new(true).unwrap());
        let engine = Arc::new(RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
            ort,
        ));
        let mut h = PipeHarness::start_default(engine, s.clone());
        let hello = h
            .call(
                WorkerRequest {
                    op: "hello".into(),
                    ..Default::default()
                },
                &[],
            )
            .0
            .hello
            .unwrap();
        assert_eq!(7, hello.missing.len());
        assert!(hello.ocr_device.is_none());
        assert_eq!(
            Some("Model not installed: ocr."),
            h.call(
                WorkerRequest {
                    op: "ocr".into(),
                    format: Some("bgra8".into()),
                    width: Some(2),
                    height: Some(2),
                    stride: Some(8),
                    ..Default::default()
                },
                &bgra(2, 2, 1, 2, 3)
            )
            .0
            .error
            .as_deref()
        );
        assert_eq!(
            Some("Model not installed: embeddinggemma-2."),
            h.call(
                WorkerRequest {
                    op: "embed_text".into(),
                    text: Some("x".into()),
                    kind: Some("query".into()),
                    ..Default::default()
                },
                &[]
            )
            .0
            .error
            .as_deref()
        );
        assert_eq!(
            Some("Model not installed: nsfw-filter."),
            h.call(
                WorkerRequest {
                    op: "embed_image".into(),
                    format: Some("bgra8".into()),
                    width: Some(2),
                    height: Some(2),
                    stride: Some(8),
                    nsfw: Some(0.8),
                    ..Default::default()
                },
                &bgra(2, 2, 1, 2, 3)
            )
            .0
            .error
            .as_deref()
        );
        assert_eq!(
            Some("Model not installed: silero-vad."),
            h.call(
                WorkerRequest {
                    op: "transcribe".into(),
                    format: Some("f32".into()),
                    sample_rate: Some(16000),
                    channels: Some(1),
                    source: Some("mic".into()),
                    ..Default::default()
                },
                &pcm_sine(0.2, 16000)
            )
            .0
            .error
            .as_deref()
        );
        assert_eq!(
            Some("Bad request."),
            h.call(
                WorkerRequest {
                    op: "embed_image".into(),
                    format: Some("png".into()),
                    ..Default::default()
                },
                &[1, 2, 3, 4]
            )
            .0
            .error
            .as_deref()
        );
    }

    install_embedding_gemma(&models, Some("this is not an onnx file"));
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = Arc::new(RealEngine::with_backends(
        s.clone(),
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    ));
    let mut h = PipeHarness::start_default(engine, s);
    let err = h
        .call(
            WorkerRequest {
                op: "embed_text".into(),
                text: Some("x".into()),
                kind: Some("query".into()),
                ..Default::default()
            },
            &[],
        )
        .0
        .error
        .unwrap();
    assert!(err.starts_with("Device failed: CPU "), "err={err}");
    assert!(err.ends_with('.'));
}

#[test]
fn siglip_fallback_when_primary_fails_everywhere() {
    let _why = br_testwhy::why!("documented: RealEngine falls back to SigLIP 2 when primary EmbeddingGemma fails to load on all devices (agents.md 3.3)");
    let dir = ScopedDir::new("siglip");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, Some("broken"));
    install_siglip(&models);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    let hello = engine.hello(768).unwrap();
    assert_eq!("synthetic/siglip2-base", hello.model);
    let v = engine.embed_text("Some Query", TextKind::Query).unwrap();
    assert_eq!(768, v.len());
    let bytes = bgra(64, 64, 9, 99, 199);
    let img_v = engine
        .embed_image(
            &ImageInput {
                format: "bgra8",
                width: 64,
                height: 64,
                stride: 256,
                bytes: &bytes,
            },
            None,
        )
        .unwrap()
        .vector;
    assert!(img_v.is_some());
}

#[test]
fn device_cache_is_reused_and_invalidated_by_model_change() {
    let _why = br_testwhy::why!("documented: device.json benchmark cache is reused across restarts and invalidated when model manifest revision changes (agents.md 3.3)");
    let dir = ScopedDir::new("reuse");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    {
        let e1 = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
            Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        );
        e1.hello(768).unwrap();
    }
    let path = DataPaths::device_cache(dir.path());
    let t1 = fs::metadata(&path).unwrap().modified().unwrap();
    thread::sleep(Duration::from_millis(50));
    {
        let e2 = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
            Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        );
        e2.hello(768).unwrap();
    }
    assert_eq!(t1, fs::metadata(&path).unwrap().modified().unwrap());

    let mpath = ModelCatalog::dir(&models, ModelCatalog::EMBEDDING_GEMMA).join("manifest.json");
    let txt = fs::read_to_string(&mpath).unwrap().replace("\"syn1\"", "\"syn2\"");
    fs::write(&mpath, txt).unwrap();
    let e3 = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    assert_eq!("syn2", e3.hello(768).unwrap().revision);
    assert_ne!(t1, fs::metadata(&path).unwrap().modified().unwrap());
}

#[test]
fn table_layout_agrees_across_runtimes_and_npu() {
    let _why = br_testwhy::why!("documented: external bf16 embedding table layout produces matching vectors (cosine > 0.999) across ORT CPU, OpenVINO CPU, and NPU (agents.md 3.3)");
    let dir = ScopedDir::new("table");
    let models = dir.path().join("models");
    install_embedding_gemma_table_layout(&models);
    let m = ModelCatalog::load(&models, ModelCatalog::EMBEDDING_GEMMA).expect("load table manifest");
    let rgb: Vec<u8> = (0..320 * 180 * 3).map(|i| (i * 31 % 251) as u8).collect();
    let img = RgbImage {
        width: 320,
        height: 180,
        rgb,
    };
    let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(true).unwrap());
    let ov: Arc<dyn IInferenceBackend> =
        Arc::new(OpenVinoBackend::try_create().expect("OpenVINO available"));

    let mut targets: Vec<(Arc<dyn IInferenceBackend>, DeviceInfo)> = vec![(
        Arc::clone(&ort),
        ort.devices().last().unwrap().clone(),
    )];
    for d in ov.devices() {
        if d.kind != DeviceKind::Gpu {
            targets.push((Arc::clone(&ov), d.clone()));
        }
    }

    let cache_root = persistent_npu_cache_dir("table-layout");
    let mut results = Vec::new();
    let long_doc = vec!["budget meeting"; 20].join(" ");
    for (backend, dev) in targets {
        let mut e = Embedder::new(
            Arc::clone(&backend),
            dev.clone(),
            m.clone(),
            140,
            Some(cache_root.join(&dev.id)),
            None,
        )
        .unwrap();
        e.load_all(true, true).unwrap();
        let t = e.embed_text("quarterly sales", TextKind::Query).unwrap();
        let lt = e.embed_text(&long_doc, TextKind::Document).unwrap();
        let im = e.embed_image(&img, None).unwrap();
        results.push((format!("{}/{}", backend.name(), dev.id), t, lt, im));
    }

    let cpu = &results[0];
    for r in &results {
        let c = [
            VectorMath::cosine(&r.1, &cpu.1).unwrap(),
            VectorMath::cosine(&r.2, &cpu.2).unwrap(),
            VectorMath::cosine(&r.3, &cpu.3).unwrap(),
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min);
        assert!(c > 0.999, "{} cosine {c}", r.0);
    }
    assert!(VectorMath::cosine(&cpu.1, &cpu.2).unwrap() < 0.999);
}

#[test]
fn openvino_auto_benchmark_uses_the_npu_when_present() {
    let _why = br_testwhy::why!("documented: OpenVINO auto benchmark tests and picks an accelerator (NPU/GPU) when present and produces finite embeddings (agents.md 3.3)");
    let ov = Arc::new(OpenVinoBackend::try_create().expect("OpenVINO available"));
    
    
    let home = persistent_npu_cache_dir("ovnpu-home");
    let _ = fs::remove_file(DataPaths::device_cache(&home));
    let models = home.join("models");
    install_embedding_gemma(&models, None);
    let s = test_settings(&home, |_| {});
    let has_npu = ov.devices().iter().any(|d| d.kind == DeviceKind::Npu);
    let engine = RealEngine::with_backends(
        s,
        home,
        ov as Arc<dyn IInferenceBackend>,
        Arc::new(OnnxBackend::new(true).unwrap()),
    );
    let bench = engine.bench().expect("bench");
    assert!(bench.devices.iter().any(|d| d.device == "CPU" && d.ok));
    if has_npu {
        let npu_rows: Vec<&BenchDevice> =
            bench.devices.iter().filter(|d| d.device == "NPU").collect();
        assert_eq!(1, npu_rows.len());
        assert!(npu_rows[0].ok, "{:?}", npu_rows[0].error);
        assert!(
            bench.chosen == "NPU" || bench.chosen == "GPU",
            "expected accelerator winner on auto, got {}",
            bench.chosen
        );
        let bytes = bgra(320, 180, 40, 90, 160);
        let v = engine
            .embed_image(
                &ImageInput {
                    format: "bgra8",
                    width: 320,
                    height: 180,
                    stride: 1280,
                    bytes: &bytes,
                },
                None,
            )
            .unwrap()
            .vector
            .unwrap();
        assert!(!VectorMath::has_non_finite(&v));
    }
}



struct FlakyState {
    broken: AtomicBool,
    cpu: OnnxBackend,
    devices: Vec<DeviceInfo>,
}

struct FlakySession {
    inner: Box<dyn IInferenceSession>,
    device: DeviceInfo,
    owner: Arc<FlakyState>,
}

impl IInferenceSession for FlakySession {
    fn device(&self) -> &DeviceInfo {
        &self.device
    }
    fn inputs(&self) -> &[TensorSpec] {
        self.inner.inputs()
    }
    fn outputs(&self) -> &[TensorSpec] {
        self.inner.outputs()
    }
    fn run(&self, inputs: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError> {
        if self.owner.broken.load(Ordering::Acquire) {
            return Err(WorkerError::DeviceFailed("GPU device removed".into()));
        }
        self.inner.run(inputs)
    }
}

struct FlakyGpuBackend {
    state: Arc<FlakyState>,
}

impl FlakyGpuBackend {
    fn new() -> Self {
        Self {
            state: Arc::new(FlakyState {
                broken: AtomicBool::new(false),
                cpu: OnnxBackend::new(true).unwrap(),
                devices: vec![
                    dev(DeviceKind::Gpu, "GPU.0", "Fake GPU", "OpenVINO", Some(true)),
                    dev(DeviceKind::Cpu, "CPU", "CPU", "OpenVINO", None),
                ],
            }),
        }
    }

    fn set_broken(&self, v: bool) {
        self.state.broken.store(v, Ordering::Release);
    }
}

impl IInferenceBackend for FlakyGpuBackend {
    fn name(&self) -> &str {
        "Fake"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.state.devices
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        _cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        if self.state.broken.load(Ordering::Acquire) && device.kind == DeviceKind::Gpu {
            return Err(WorkerError::DeviceFailed("GPU device removed".into()));
        }
        let cpu_dev = self.state.cpu.devices().last().unwrap();
        let inner = self
            .state
            .cpu
            .load(model_path, cpu_dev, None, static_shapes)?;
        if device.kind == DeviceKind::Gpu {
            Ok(Box::new(FlakySession {
                inner,
                device: device.clone(),
                owner: Arc::clone(&self.state),
            }))
        } else {
            Ok(inner)
        }
    }
}

struct ModelFailBackend {
    inner: Arc<FlakyGpuBackend>,
    eg_broken: AtomicBool,
}

impl ModelFailBackend {
    fn new() -> Self {
        Self {
            inner: Arc::new(FlakyGpuBackend::new()),
            eg_broken: AtomicBool::new(false),
        }
    }
    fn set_gpu_broken(&self, v: bool) {
        self.inner.set_broken(v);
    }
    fn set_eg_broken(&self, v: bool) {
        self.eg_broken.store(v, Ordering::Release);
    }
}

impl IInferenceBackend for ModelFailBackend {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn version(&self) -> &str {
        self.inner.version()
    }
    fn npu_driver_version(&self) -> &str {
        self.inner.npu_driver_version()
    }
    fn devices(&self) -> &[DeviceInfo] {
        self.inner.devices()
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        if self.eg_broken.load(Ordering::Acquire)
            && model_path
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains(ModelCatalog::EMBEDDING_GEMMA)
        {
            return Err(WorkerError::DeviceFailed("runtime broken".into()));
        }
        self.inner.load(model_path, device, cache_dir, static_shapes)
    }
}



#[test]
fn device_lost_after_load_is_planned_again_on_the_next_device() {
    let _why = br_testwhy::why!("documented: RUN_FAILURES_BEFORE_REPLAN consecutive DeviceFailed runs mark the GPU failed and replan onto CPU without overwriting device.json (agents.md 3.3)");
    let dir = ScopedDir::new("devlost");
    install_embedding_gemma(&dir.path().join("models"), None);
    let s = test_settings(dir.path(), |x| x.inference.device = "gpu".into());
    let gpu = Arc::new(FlakyGpuBackend::new());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&gpu) as Arc<dyn IInferenceBackend>,
        Arc::new(OnnxBackend::new(true).unwrap()),
    ).without_auto_placement();
    assert_eq!("GPU", engine.hello(768).unwrap().device);
    assert!(!engine.embed_text("before", TextKind::Query).unwrap().is_empty());

    gpu.set_broken(true);
    for _ in 0..br_worker::engine::real::RUN_FAILURES_BEFORE_REPLAN {
        assert!(matches!(
            engine.embed_text("lost", TextKind::Query),
            Err(WorkerError::DeviceFailed(_))
        ));
    }
    assert!(engine.failed_devices().contains(&"GPU.0".to_string()));
    assert!(!engine.embed_text("after", TextKind::Query).unwrap().is_empty());
    assert_eq!("CPU", engine.hello(768).unwrap().device);

    let file: DeviceCacheFile =
        serde_json::from_slice(&fs::read(DataPaths::device_cache(dir.path())).unwrap()).unwrap();
    assert_eq!("GPU.0", file.chosen.unwrap().device_id);
}

#[test]
fn one_failed_run_does_not_move_the_device() {
    let _why = br_testwhy::why!("documented: a single transient DeviceFailed run does not evict the chosen GPU or trigger replan when the next run succeeds (agents.md 3.3)");
    let dir = ScopedDir::new("devonce");
    install_embedding_gemma(&dir.path().join("models"), None);
    let s = test_settings(dir.path(), |x| x.inference.device = "gpu".into());
    let gpu = Arc::new(FlakyGpuBackend::new());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&gpu) as Arc<dyn IInferenceBackend>,
        Arc::new(OnnxBackend::new(true).unwrap()),
    );
    assert_eq!("GPU", engine.hello(768).unwrap().device);
    gpu.set_broken(true);
    assert!(matches!(
        engine.embed_text("glitch", TextKind::Query),
        Err(WorkerError::DeviceFailed(_))
    ));
    gpu.set_broken(false);
    assert!(!engine.embed_text("fine", TextKind::Query).unwrap().is_empty());
    assert!(engine.failed_devices().is_empty());
    assert_eq!("GPU", engine.hello(768).unwrap().device);
}



#[test]
fn replan_after_a_device_loss_keeps_the_model() {
    let _why = br_testwhy::why!("documented: runtime replan after device loss stays on the cached model family (SigLIP) when moving to CPU so vector spaces do not mix (agents.md 3.3)");
    let dir = ScopedDir::new("s4w-replan");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_siglip(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "gpu".into();
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });
    {
        let first = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::new(FlakyGpuBackend::new()),
            Arc::new(OnnxBackend::new(true).unwrap()),
        );
        assert_eq!("synthetic/embeddinggemma-2", first.hello(768).unwrap().model);
    }

    let cache_path = DataPaths::device_cache(dir.path());
    let mut cache: DeviceCacheFile =
        serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    assert_eq!("GPU.0", cache.chosen.as_ref().unwrap().device_id);
    cache.chosen.as_mut().unwrap().model = ModelCatalog::SIGLIP.to_string();
    DeviceCache::write(&cache_path, &cache).unwrap();

    let gpu = Arc::new(FlakyGpuBackend::new());
    let engine = RealEngine::with_backends(
        s.clone(),
        dir.path().to_path_buf(),
        Arc::clone(&gpu) as Arc<dyn IInferenceBackend>,
        Arc::new(OnnxBackend::new(true).unwrap()),
    );
    let h = RequestHandler::new(&engine, || s.clone());
    assert_eq!(
        "synthetic/siglip2-base",
        send_req(
            &h,
            &WorkerRequest {
                id: 1,
                op: "hello".into(),
                ..Default::default()
            },
            &[]
        )
        .hello
        .unwrap()
        .model
    );
    gpu.set_broken(true);
    for i in 0..br_worker::engine::real::RUN_FAILURES_BEFORE_REPLAN {
        assert!(
            !send_req(
                &h,
                &WorkerRequest {
                    id: 2 + i as i64,
                    op: "embed_text".into(),
                    text: Some("lost".into()),
                    kind: Some("query".into()),
                    ..Default::default()
                },
                &[]
            )
            .ok
        );
    }
    let after = send_req(
        &h,
        &WorkerRequest {
            id: 9,
            op: "embed_text".into(),
            text: Some("after".into()),
            kind: Some("query".into()),
            ..Default::default()
        },
        &[],
    );
    assert!(after.ok, "{:?}", after.error);
    assert_eq!(Some("synthetic/siglip2-base"), after.model.as_deref());
    assert_eq!(Some("CPU"), after.device.as_deref());
}

#[test]
fn the_index_version_of_the_manifest_reaches_hello_and_every_reply() {
    let _why = br_testwhy::why!("D-52: hello and every embed reply must name the index version of the manifest; without it a newer model counts as version 1 and writes into the old index");
    let dir = ScopedDir::new("index-version");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let file = ModelCatalog::dir(&models, ModelCatalog::EMBEDDING_GEMMA).join("manifest.json");
    let mut manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert!(manifest.get("indexVersion").is_none());
    let s = test_settings(dir.path(), |x| {
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });
    for want in [None, Some(7)] {
        if let Some(v) = want {
            manifest["indexVersion"] = v.into();
            std::fs::write(&file, manifest.to_string()).unwrap();
        }
        let engine = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::new(OnnxBackend::new(true).unwrap()),
            Arc::new(OnnxBackend::new(true).unwrap()),
        );
        let h = RequestHandler::new(&engine, || s.clone());
        let hello = WorkerRequest { id: 1, op: "hello".into(), ..Default::default() };
        assert_eq!(want, send_req(&h, &hello, &[]).hello.unwrap().index_version);
        let text = WorkerRequest { id: 2, op: "embed_text".into(), text: Some("a".into()), kind: Some("query".into()), ..Default::default() };
        let r = send_req(&h, &text, &[]);
        assert!(r.ok, "{:?}", r.error);
        assert_eq!((Some("synthetic/embeddinggemma-2"), want), (r.model.as_deref(), r.index_version));
    }
}

fn run_gpu_failure_replan_case(
    label: &str,
    break_eg_before_failures: bool,
    tail: impl FnOnce(&RealEngine, &RequestHandler<'_>, &ModelFailBackend),
) -> (ScopedDir, WorkerSettings) {
    let dir = ScopedDir::new(label);
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_siglip(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "gpu".into();
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });
    {
        let first = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::new(ModelFailBackend::new()),
            Arc::new(OnnxBackend::new(true).unwrap()),
        ).without_auto_placement();
        assert_eq!("synthetic/embeddinggemma-2", first.hello(768).unwrap().model);
    }

    let b = Arc::new(ModelFailBackend::new());
    {
        let engine = RealEngine::with_backends(
            s.clone(),
            dir.path().to_path_buf(),
            Arc::clone(&b) as Arc<dyn IInferenceBackend>,
            Arc::new(OnnxBackend::new(true).unwrap()),
        ).without_auto_placement();
        let h = RequestHandler::new(&engine, || s.clone());
        assert_eq!(
            "synthetic/embeddinggemma-2",
            send_req(
                &h,
                &WorkerRequest {
                    id: 1,
                    op: "hello".into(),
                    ..Default::default()
                },
                &[]
            )
            .hello
            .unwrap()
            .model
        );
        b.set_gpu_broken(true);
        if break_eg_before_failures {
            b.set_eg_broken(true);
        }
        for i in 0..br_worker::engine::real::RUN_FAILURES_BEFORE_REPLAN {
            assert!(
                !send_req(
                    &h,
                    &WorkerRequest {
                        id: 2 + i as i64,
                        op: "embed_text".into(),
                        text: Some("lost".into()),
                        kind: Some("query".into()),
                        ..Default::default()
                    },
                    &[]
                )
                .ok
            );
        }
        tail(&engine, &h, &b);
    }
    (dir, s)
}

#[test]
fn replan_switch_and_a5_bench_persist_device_cache() {
    let _why = br_testwhy::why!("documented: A5 runtime model failover and bench both persist the switched model choice to device.json across worker restarts (agents.md 3.3)");
    
    let (dir, s) = run_gpu_failure_replan_case("s4w-switch", true, |_engine, h, _b| {
        let after = send_req(
            h,
            &WorkerRequest {
                id: 9,
                op: "embed_text".into(),
                text: Some("after".into()),
                kind: Some("query".into()),
                ..Default::default()
            },
            &[],
        );
        assert!(after.ok, "{:?}", after.error);
        assert_eq!(Some("synthetic/siglip2-base"), after.model.as_deref());
    });
    let cache: DeviceCacheFile =
        serde_json::from_slice(&fs::read(DataPaths::device_cache(dir.path())).unwrap()).unwrap();
    assert_eq!(ModelCatalog::SIGLIP, cache.chosen.unwrap().model);
    let next = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(ModelFailBackend::new()),
        Arc::new(OnnxBackend::new(true).unwrap()),
    ).without_auto_placement();
    assert_eq!("synthetic/siglip2-base", next.hello(768).unwrap().model);

    
    let (dir, s) = run_gpu_failure_replan_case("s5w-a5", false, |engine, h, b| {
        assert!(engine.failed_devices().contains(&"GPU.0".to_string()));
        b.set_eg_broken(true);
        let bench = send_req(
            h,
            &WorkerRequest {
                id: 10,
                op: "bench".into(),
                ..Default::default()
            },
            &[],
        );
        assert!(bench.ok, "{:?}", bench.error);
        assert_eq!(Some("synthetic/siglip2-base"), bench.model.as_deref());
        assert_eq!(Some("CPU"), bench.device.as_deref());
    });
    let cache: DeviceCacheFile =
        serde_json::from_slice(&fs::read(DataPaths::device_cache(dir.path())).unwrap()).unwrap();
    let chosen = cache.chosen.unwrap();
    assert_eq!(ModelCatalog::SIGLIP, chosen.model);
    assert_eq!("CPU", chosen.device_id);
    let next = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(ModelFailBackend::new()),
        Arc::new(OnnxBackend::new(true).unwrap()),
    );
    let next_hello = next.hello(768).unwrap();
    assert_eq!("synthetic/siglip2-base", next_hello.model);
    assert_eq!("CPU", next_hello.device);
}



#[test]
fn a5_bench_retests_failed_accelerator_and_updates_device_cache_on_recovery() {
    let _why = br_testwhy::why!("documented: A5 bench clears failed_devices to retest a recovered GPU and updates device.json when it passes again (agents.md 3.3)");
    let dir = ScopedDir::new("s5w-a5-recover");
    install_embedding_gemma(&dir.path().join("models"), None);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "gpu".into();
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });

    let b = Arc::new(ModelFailBackend::new());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&b) as Arc<dyn IInferenceBackend>,
        Arc::new(OnnxBackend::new(true).unwrap()),
    ).without_auto_placement();
    assert_eq!("GPU", engine.hello(768).unwrap().device);

    b.set_gpu_broken(true);
    for _ in 0..br_worker::engine::real::RUN_FAILURES_BEFORE_REPLAN {
        assert!(matches!(
            engine.embed_text("lost", TextKind::Query),
            Err(WorkerError::DeviceFailed(_))
        ));
    }
    assert!(engine.failed_devices().contains(&"GPU.0".to_string()));

    assert!(!engine.embed_text("cpu-fallback", TextKind::Query).unwrap().is_empty());
    let cache_path = DataPaths::device_cache(dir.path());
    let mut stale: DeviceCacheFile =
        serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    stale.chosen = Some(DeviceChoice {
        device: "CPU".to_string(),
        device_id: "CPU".to_string(),
        ep: "OpenVINO".to_string(),
        model: ModelCatalog::EMBEDDING_GEMMA.to_string(),
        text_device_id: None,
        precision: None,
    });
    DeviceCache::write(&cache_path, &stale).unwrap();

    b.set_gpu_broken(false);
    let bench = engine.bench().expect("bench");
    assert_eq!("GPU", bench.chosen);
    assert!(!engine.failed_devices().contains(&"GPU.0".to_string()));

    let updated: DeviceCacheFile =
        serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    assert_eq!("GPU.0", updated.chosen.unwrap().device_id);
}



#[test]
fn whisper_auto_skips_the_gpu() {
    let _why = br_testwhy::why!("documented: Whisper auto device policy tries NPU then CPU and skips GPU unless inference.device=gpu is explicitly requested (agents.md 3.3)");
    let npu = dev_npu();
    let gpu = dev_igpu();
    let cpu = dev_cpu();

    let a1 = DevicePolicy::whisper_allowed("auto", &[npu.clone(), gpu.clone(), cpu.clone()]);
    assert_eq!(vec!["NPU", "CPU"], a1.iter().map(|d| d.id.as_str()).collect::<Vec<_>>());

    let a2 = DevicePolicy::whisper_allowed("auto", &[gpu.clone(), cpu.clone()]);
    assert_eq!(vec!["CPU"], a2.iter().map(|d| d.id.as_str()).collect::<Vec<_>>());

    let g = DevicePolicy::whisper_allowed("gpu", &[npu.clone(), gpu.clone(), cpu.clone()]);
    assert_eq!(vec!["GPU.0", "CPU"], g.iter().map(|d| d.id.as_str()).collect::<Vec<_>>());

    let c = DevicePolicy::whisper_allowed("cpu", &[npu, gpu, cpu]);
    assert_eq!(vec!["CPU"], c.iter().map(|d| d.id.as_str()).collect::<Vec<_>>());
}

#[test]
fn bench_drops_the_graphs_of_other_budgets() {
    let _why = br_testwhy::why!("documented: C13 embedder bench measures all token budgets (70/140/280) and drops sessions for non-selected budgets to save memory (agents.md 3.3)");
    let dir = ScopedDir::new("s3k-c13");
    let model_dir = dir.path().join("models");
    let gdir = ModelCatalog::dir(&model_dir, ModelCatalog::EMBEDDING_GEMMA);
    let files = vec![
        copy_model_file(&gdir, "sp.model", "tokenizer.model"),
        copy_model_file(&gdir, "text_16.onnxt", "text_16.onnx"),
        copy_model_file(&gdir, "text_32.onnxt", "text_32.onnx"),
        copy_model_file(&gdir, "vision_28.onnxt", "vision_70.onnx"),
        copy_model_file(&gdir, "fusion_28.onnxt", "fusion_70.onnx"),
        copy_model_file(&gdir, "vision_28.onnxt", "vision_140.onnx"),
        copy_model_file(&gdir, "fusion_28.onnxt", "fusion_140.onnx"),
        copy_model_file(&gdir, "vision_28.onnxt", "vision_280.onnx"),
        copy_model_file(&gdir, "fusion_28.onnxt", "fusion_280.onnx"),
    ];
    let mut ids = vec![300i64; 32];
    ids[0] = 2;
    ids[31] = 1;
    let vision = |tokens: i32, suffix: &str| VisionGraph {
        tokens,
        file: format!("vision_{suffix}.onnx"),
        height: 64,
        width: 112,
        output: "image_embeds".into(),
        fusion: Some(FusionGraph {
            file: format!("fusion_{suffix}.onnx"),
            input_ids_input: Some("input_ids".into()),
            attention_mask_input: Some("attention_mask".into()),
            input_ids: ids.clone(),
            ..FusionGraph::default()
        }),
        ..VisionGraph::default()
    };
    let manifest = ModelManifest {
        name: ModelCatalog::EMBEDDING_GEMMA.into(),
        id: "synthetic/embeddinggemma-2".into(),
        revision: "syn1".into(),
        dim: 768,
        tokenizer: Some(TokenizerSpec {
            file: "tokenizer.model".into(),
            add_bos: true,
            add_eos: true,
            bos_id: 2,
            eos_id: 1,
            pad_id: 0,
            ..TokenizerSpec::default()
        }),
        prompts: Some(PromptSpec {
            query: "task: search result | query: {text}".into(),
            document: "title: none | text: {text}".into(),
        }),
        text: vec![
            TextGraph {
                file: "text_16.onnx".into(),
                seq: 16,
                ..TextGraph::default()
            },
            TextGraph {
                file: "text_32.onnx".into(),
                seq: 32,
                ..TextGraph::default()
            },
        ],
        vision: vec![vision(70, "70"), vision(140, "140"), vision(280, "280")],
        files,
        ..ModelManifest::default()
    };
    write_manifest(&gdir, &manifest);

    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.image_tokens = 140;
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    let res = engine.bench().expect("bench");
    assert_eq!(3, res.tokens.as_ref().unwrap().len());

    let keys = engine.embedder_session_keys();
    assert!(keys.iter().any(|k| k.contains("vision_140.onnx")));
    assert!(keys.iter().any(|k| k.contains("fusion_140.onnx")));
    assert!(!keys.iter().any(|k| k.contains("70.onnx")));
    assert!(!keys.iter().any(|k| k.contains("280.onnx")));
}




#[test]
fn vad_segmenter_rules() {
    let _why = br_testwhy::why!("documented: Silero VAD segmenter enforces minimum speech duration, bridges brief gaps, ignores silence/blips, and separates distinct segments (agents.md 3.3)");
    
    let ort = OnnxBackend::new(true).unwrap();
    let vad = SileroVad::new(&ort, &data_path("vad.onnxt")).unwrap();
    let mut pcm = vec![0.0f32; 48_000];
    for (i, sample) in pcm.iter_mut().enumerate().take(32_000).skip(16_000) {
        *sample = 0.2 * ((i as f32) * 0.05).sin();
    }
    let segs = vad.segments(&pcm).unwrap();
    assert_eq!(1, segs.len());
    assert!((900..=1000).contains(&segs[0].0), "start={}", segs[0].0);
    assert!((2000..=2100).contains(&segs[0].1), "end={}", segs[0].1);

    assert!(vad.segments(&[0.0f32; 16_000]).unwrap().is_empty());

    
    let mut blip = vec![0.0f32; 16_000];
    blip[8000..9600].fill(0.2);
    assert!(vad.segments(&blip).unwrap().is_empty());

    
    assert!(SileroVad::segment_probs(&[0.0; 100], 100 * 512, 0.5, 250, 100, 30).is_empty());

    let mut short = vec![0.0f32; 40];
    short[5..10].fill(0.9);
    assert!(SileroVad::segment_probs(&short, 40 * 512, 0.5, 250, 100, 30).is_empty());

    let mut one = vec![0.0f32; 50];
    one[10..20].fill(0.9);
    one[15] = 0.4; 
    let rule_segs = SileroVad::segment_probs(&one, 50 * 512, 0.5, 250, 100, 30);
    assert_eq!(vec![(290, 670)], rule_segs);

    let mut two = vec![0.0f32; 80];
    two[5..16].fill(0.9);
    two[25..36].fill(0.9);
    let segs2 = SileroVad::segment_probs(&two, 80 * 512, 0.5, 250, 100, 30);
    assert_eq!(2, segs2.len());
    assert!(segs2[0].1 <= segs2[1].0);
}

#[test]
fn silero_vad_segment_probs_handles_long_audio_without_overflow_s5_7() {
    let _why = br_testwhy::why!("S5-7 (2086149): SileroVad::segment_probs overflowed integer math on long audio; 5000-window input must produce exact ms bounds without overflow");
    
    let windows = 5000usize;
    let total_samples = windows * SileroVad::WINDOW;
    let mut probs = vec![0.0f32; windows];
    
    probs[4500..4600].fill(0.9);
    let segs = SileroVad::segment_probs(&probs, total_samples, 0.5, 250, 100, 30);
    assert_eq!(vec![(143_970, 147_230)], segs);
}



#[test]
fn absent_graph_is_reported_and_the_model_still_loads() {
    let _why = br_testwhy::why!("documented: aa6adb8 absent pruned graph keeps manifest installed, writes models-needed.json on failover, while corrupt file invalidates manifest (agents.md 3.3)");
    let dir = ScopedDir::new("absent-graph");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_siglip(&models);
    fs::remove_file(
        models
            .join(ModelCatalog::EMBEDDING_GEMMA)
            .join("vision_70.onnx"),
    )
    .unwrap();
    let m = ModelCatalog::load(&models, ModelCatalog::EMBEDDING_GEMMA)
        .expect("a left-out file keeps the model installed");
    assert_eq!(m.absent, vec!["vision_70.onnx".to_string()]);

    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    let hello = engine.hello(768).unwrap();
    assert_eq!("synthetic/siglip2-base", hello.model);
    let needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(dir.path()));
    assert!(
        needed.components[ModelCatalog::EMBEDDING_GEMMA].contains("vision_70.onnx"),
        "{needed:?}"
    );

    
    fs::write(
        models
            .join(ModelCatalog::EMBEDDING_GEMMA)
            .join("text_16.onnx"),
        b"x",
    )
    .unwrap();
    assert!(ModelCatalog::load(&models, ModelCatalog::EMBEDDING_GEMMA).is_none());
}




#[test]
fn only_absent_graphs_is_model_not_installed_not_device_failed() {
    let _why = br_testwhy::why!("N5 (e3ee5ad): sweep 13 graphs omitted on this PC were reported as Device failed; absent graphs must return ModelNotInstalled");
    let dir = ScopedDir::new("absent-only");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    for f in ["vision_70.onnx", "fusion_70.onnx", "text_16.onnx", "text_32.onnx"] {
        fs::remove_file(models.join(ModelCatalog::EMBEDDING_GEMMA).join(f)).unwrap();
    }

    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    match engine.embed_text("query", TextKind::Query) {
        Err(WorkerError::ModelNotInstalled(_)) => {}
        other => panic!("expected ModelNotInstalled, got {other:?}"),
    }
}



fn laptop(on_battery: bool) -> br_contracts::PowerState {
    br_contracts::PowerState {
        power_limited: true,
        on_battery,
    }
}

fn laptop_engine(tag: &str, edit: impl FnOnce(&mut br_contracts::Settings), power: br_contracts::PowerState) -> (ScopedDir, RealEngine) {
    let dir = ScopedDir::new(tag);
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_nsfw(&models);
    let s = test_settings(dir.path(), edit);
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(FlakyGpuBackend::new()),
        Arc::new(OnnxBackend::new(true).unwrap()),
    ).without_auto_placement()
    .with_power(power);
    (dir, engine)
}

#[test]
fn laptop_mode_keeps_the_embedder_off_the_igpu() {
    let _why = br_testwhy::why!("documented: inference.laptopMode (npuElseCpu, igpuOnAcOnly, npuElseWindowsOcr) keeps embedder off iGPU on power-limited laptops unless explicit gpu (ca9babc, agents.md 3.3)");
    for (mode, battery, want) in [
        ("npuElseCpu", false, "CPU"),
        ("npuElseCpu", true, "CPU"),
        ("igpuOnAcOnly", false, "GPU"),
        ("igpuOnAcOnly", true, "CPU"),
        ("npuElseWindowsOcr", false, "CPU"),
    ] {
        let (_dir, engine) = laptop_engine(
            &format!("laptop-{mode}-{battery}"),
            |x| {
                x.inference.laptop_mode = mode.into();
                x.privacy.nsfw_filter = false;
            },
            laptop(battery),
        );
        assert_eq!(want, engine.hello(768).unwrap().device, "{mode} battery={battery}");
    }
    
    let (_d1, desk) = laptop_engine(
        "laptop-desk",
        |x| x.privacy.nsfw_filter = false,
        br_contracts::PowerState::default(),
    );
    assert_eq!("GPU", desk.hello(768).unwrap().device);
    
    let (_d2, explicit) = laptop_engine(
        "laptop-explicit",
        |x| {
            x.inference.device = "gpu".into();
            x.privacy.nsfw_filter = false;
        },
        laptop(true),
    );
    assert_eq!("GPU", explicit.hello(768).unwrap().device);
}

#[test]
fn npu_else_windows_ocr_without_an_npu_embeds_text_only() {
    let _why = br_testwhy::why!("documented: inference.laptopMode=npuElseWindowsOcr without an NPU sets imageEmbedding=false, refuses embed_image with laptop-mode message, and keeps text search (ca9babc, agents.md 3.3)");
    let (_dir, engine) = laptop_engine(
        "laptop-winocr",
        |x| x.inference.laptop_mode = "npuElseWindowsOcr".into(),
        laptop(false),
    );
    let hello = engine.hello(768).unwrap();
    assert_eq!(Some(false), hello.image_embedding);
    assert_eq!(Some("CPU"), hello.nsfw_device.as_deref());
    assert_eq!("CPU", hello.device);
    let bytes = bgra(64, 64, 10, 20, 30);
    let err = engine
        .embed_image(
            &ImageInput {
                format: "bgra8",
                width: 64,
                height: 64,
                stride: 256,
                bytes: &bytes,
            },
            Some(0.8),
        )
        .unwrap_err();
    assert_eq!(
        "Model not installed: image embedder (laptop mode: NPU only).",
        err.wire_message()
    );
    assert!(!engine.embed_text("text search", TextKind::Query).unwrap().is_empty());

    
    let (_d2, desk) = laptop_engine(
        "laptop-winocr-desk",
        |x| x.inference.laptop_mode = "npuElseWindowsOcr".into(),
        br_contracts::PowerState::default(),
    );
    let h = desk.hello(768).unwrap();
    assert_eq!(None, h.image_embedding);
    assert!(h.nsfw_device.is_some());
}

#[test]
fn hello_json_says_image_embedding_only_when_off() {
    let _why = br_testwhy::why!("documented: WorkerHello wire JSON omits imageEmbedding when None and serializes imageEmbedding:false only when disabled (ca9babc, agents.md 2.3)");
    let mut h = br_contracts::WorkerHello {
        protocol: 1,
        device: "CPU".into(),
        ep: "CPU".into(),
        model: "m".into(),
        revision: "r".into(),
        dim: 768,
        asr: false,
        vad: false,
        missing: Vec::new(),
        nsfw_device: None,
        ocr_device: None,
        image_embedding: None,
        ocr_model: None,
        text_revision: None,
        nsfw_level: None,
        nsfw_precision: None,
        embedding_model: None,
        nsfw_head: None,
        lanes: None,
        index_version: None,
    };
    assert!(!serde_json::to_string(&h).unwrap().contains("imageEmbedding"));
    h.image_embedding = Some(false);
    assert!(serde_json::to_string(&h).unwrap().contains("\"imageEmbedding\":false"));
}

#[test]
fn manifest_ocr_model_id_ignores_paddleocr_recognisers() {
    let _why = br_testwhy::why!("8e55c49: PaddleOCR recognisers were removed; ocr_model_id must return None for non-BetterRecall manifests");
    use br_worker::models::manifest::{ManifestFile, ModelManifest, OcrDetSpec, OcrRecSpec, OcrSpec};

    let mut m = ModelManifest {
        hash: "fedcba9876543210".into(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".into(),
                ..OcrDetSpec::default()
            },
            rec: vec![
                OcrRecSpec {
                    name: "main".into(),
                    file: "rec_main.onnx".into(),
                    dict: "dict_main.txt".into(),
                    replaces_main: false,
                    ..OcrRecSpec::default()
                },
                OcrRecSpec {
                    name: "korean".into(),
                    file: "rec_korean.onnx".into(),
                    dict: "dict_korean.txt".into(),
                    replaces_main: false,
                    ..OcrRecSpec::default()
                },
            ],
        }),
        files: vec![
            ManifestFile {
                file: "rec_main.onnx".into(),
                size: 10,
                sha256: "aaaaaaaaaaaaaaaa1111".into(),
                source: None,
            },
            ManifestFile {
                file: "rec_korean.onnx".into(),
                size: 10,
                sha256: "bbbbbbbbbbbb2222".into(),
                source: None,
            },
        ],
        ..ModelManifest::default()
    };

    assert_eq!(None, m.ocr_model_id(""));
    assert_eq!(None, m.ocr_model_id("medium"));
    m.absent = vec!["det.onnx".into()];
    assert_eq!(None, m.ocr_model_id(""));
}

#[test]
fn manifest_ocr_model_id_follows_the_chosen_betterrecall_model_045_part2() {
    let _why = br_testwhy::why!("documented: 702a737 ocr_model_id resolves BetterRecall medium/lite file@sha12 and keeps identity when only int8 twin is present (agents.md 3.3)");
    use br_worker::models::manifest::{ManifestFile, ModelManifest, OcrDetSpec, OcrRecSpec, OcrSpec};

    let file = |f: &str, sha: &str| ManifestFile {
        file: f.into(),
        size: 10,
        sha256: sha.into(),
        source: None,
    };
    let br = |name: &str, model: &str, f: &str| OcrRecSpec {
        name: name.into(),
        file: f.into(),
        dict: "dict-vi.txt".into(),
        replaces_main: true,
        model: model.into(),
        ..OcrRecSpec::default()
    };
    let mut m = ModelManifest {
        hash: "fedcba9876543210".into(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".into(),
                ..OcrDetSpec::default()
            },
            rec: vec![
                OcrRecSpec {
                    name: "main".into(),
                    file: "rec-en.onnx".into(),
                    dict: "dict-en.txt".into(),
                    ..OcrRecSpec::default()
                },
                br("br", "medium", "rec-br.onnx"),
                br("br-lite", "lite", "rec-br-lite.onnx"),
            ],
        }),
        files: vec![
            file("det.onnx", "d0"),
            file("rec-en.onnx", "aaaaaaaaaaaa11"),
            file("dict-en.txt", "d1"),
            file("dict-vi.txt", "d2"),
            file("rec-br.onnx", "bbbbbbbbbbbb22"),
            file("rec-br.int8.onnx", "cccccccccccc33"),
            file("rec-br-lite.onnx", "eeeeeeeeeeee44"),
            file("rec-br-lite.int8.onnx", "ffffffffffff55"),
        ],
        ..ModelManifest::default()
    };
    assert_eq!(Some("rec-br.onnx@bbbbbbbbbbbb".to_string()), m.ocr_model_id("medium"));
    assert_eq!(Some("rec-br-lite.onnx@eeeeeeeeeeee".to_string()), m.ocr_model_id("lite"));
    assert_eq!(None, m.ocr_model_id(""));
    
    m.absent = vec!["rec-br.onnx".into()];
    assert_eq!(Some("rec-br.onnx@bbbbbbbbbbbb".to_string()), m.ocr_model_id("medium"));
    
    m.absent = vec!["rec-br.onnx".into(), "rec-br.int8.onnx".into()];
    assert_eq!(None, m.ocr_model_id("medium"));
}

struct NsfwTestBackend {
    dev: DeviceInfo,
    filter_scores: (f32, f32),
    head_scores: (f32, f32),
    filter_runs: AtomicUsize,
    head_runs: AtomicUsize,
    embed_runs: AtomicUsize,
    text_runs: AtomicUsize,
    filter_hold: std::sync::Mutex<()>,
    text_hold: std::sync::Mutex<()>,
    last_head_len: std::sync::Mutex<Option<usize>>,
}

impl NsfwTestBackend {
    fn new(filter_scores: (f32, f32), head_scores: (f32, f32)) -> Arc<Self> {
        Arc::new(Self {
            dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "Fake CPU", "CPU", None),
            filter_scores,
            head_scores,
            filter_runs: AtomicUsize::new(0),
            head_runs: AtomicUsize::new(0),
            embed_runs: AtomicUsize::new(0),
            text_runs: AtomicUsize::new(0),
            filter_hold: std::sync::Mutex::new(()),
            text_hold: std::sync::Mutex::new(()),
            last_head_len: std::sync::Mutex::new(None),
        })
    }
}

#[derive(Clone, Copy)]
enum TestSessionKind {
    Filter,
    Head,
    Text,
    Vision,
    Fusion,
}

struct NsfwTestSession {
    backend: Arc<NsfwTestBackend>,
    kind: TestSessionKind,
    ins: Vec<TensorSpec>,
    outs: Vec<TensorSpec>,
}

impl IInferenceSession for NsfwTestSession {
    fn device(&self) -> &DeviceInfo {
        &self.backend.dev
    }
    fn inputs(&self) -> &[TensorSpec] {
        &self.ins
    }
    fn outputs(&self) -> &[TensorSpec] {
        &self.outs
    }
    fn run(&self, inputs: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError> {
        match self.kind {
            TestSessionKind::Filter => {
                let non_zero = inputs
                    .first()
                    .and_then(|t| t.floats.as_ref())
                    .is_some_and(|v| v.iter().any(|&x| x != 0.0));
                if non_zero {
                    self.backend.filter_runs.fetch_add(1, Ordering::Relaxed);
                    drop(self.backend.filter_hold.lock().unwrap());
                }
                Ok(HashMap::from([(
                    "frame".into(),
                    HostTensor::f(
                        "frame",
                        vec![self.backend.filter_scores.0, self.backend.filter_scores.1],
                        &[1, 2],
                    ),
                )]))
            }
            TestSessionKind::Head => {
                self.backend.head_runs.fetch_add(1, Ordering::Relaxed);
                *self.backend.last_head_len.lock().unwrap() =
                    inputs.first().and_then(|t| t.floats.as_ref()).map(Vec::len);
                Ok(HashMap::from([(
                    "scores".into(),
                    HostTensor::f(
                        "scores",
                        vec![self.backend.head_scores.0, self.backend.head_scores.1],
                        &[1, 2],
                    ),
                )]))
            }
            TestSessionKind::Vision => {
                self.backend.embed_runs.fetch_add(1, Ordering::Relaxed);
                Ok(HashMap::from([(
                    "image_embeds".into(),
                    HostTensor::f("image_embeds", vec![0.1; 28 * 32], &[1, 28, 32]),
                )]))
            }
            TestSessionKind::Text | TestSessionKind::Fusion => {
                self.backend.text_runs.fetch_add(1, Ordering::Relaxed);
                drop(self.backend.text_hold.lock().unwrap());
                let mut v = vec![0.0f32; 768];
                v[0] = 1.0;
                Ok(HashMap::from([(
                    "embedding".into(),
                    HostTensor::f("embedding", v, &[1, 768]),
                )]))
            }
        }
    }
}

struct NsfwBackendWrapper(Arc<NsfwTestBackend>);

impl IInferenceBackend for NsfwBackendWrapper {
    fn name(&self) -> &str {
        "Fake"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo] {
        std::slice::from_ref(&self.0.dev)
    }
    fn is_onnx_backend(&self) -> bool {
        true
    }
    fn load(
        &self,
        model_path: &Path,
        _device: &DeviceInfo,
        _cache_dir: Option<&Path>,
        _static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let fname = model_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (kind, ins, outs) = if fname.starts_with("nsfw_head") {
            (
                TestSessionKind::Head,
                vec![TensorSpec {
                    name: "vector".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 768],
                }],
                vec![TensorSpec {
                    name: "scores".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 2],
                }],
            )
        } else if fname.starts_with("model.") {
            (
                TestSessionKind::Filter,
                vec![TensorSpec {
                    name: "image".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 3, 736, 1280],
                }],
                vec![TensorSpec {
                    name: "frame".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 2],
                }],
            )
        } else if fname.starts_with("vision") {
            (
                TestSessionKind::Vision,
                vec![TensorSpec {
                    name: "pixel_values".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 3, 64, 112],
                }],
                vec![TensorSpec {
                    name: "image_embeds".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 28, 32],
                }],
            )
        } else if fname.starts_with("fusion") {
            (
                TestSessionKind::Fusion,
                vec![TensorSpec {
                    name: "image_embeds".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 28, 32],
                }],
                vec![TensorSpec {
                    name: "embedding".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 768],
                }],
            )
        } else {
            (
                TestSessionKind::Text,
                vec![TensorSpec {
                    name: "input_ids".into(),
                    ty: TensorType::Int64,
                    shape: vec![1, 16],
                }],
                vec![TensorSpec {
                    name: "embedding".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 768],
                }],
            )
        };
        Ok(Box::new(NsfwTestSession {
            backend: Arc::clone(&self.0),
            kind,
            ins,
            outs,
        }))
    }
}

fn install_synthetic_emb_and_filter(models: &Path, with_head: bool) {
    let emb_dir = ModelCatalog::dir(models, ModelCatalog::EMBEDDING_GEMMA);
    let mut files = vec![
        copy_model_file(&emb_dir, "sp.model", "tokenizer.model"),
        copy_model_file(&emb_dir, "text_16.onnxt", "text.fp16.onnx"),
        copy_model_file(&emb_dir, "vision_28.onnxt", "vision.fp16.onnx"),
        copy_model_file(&emb_dir, "fusion_28.onnxt", "fusion.fp16.onnx"),
    ];
    let nsfw_head = if with_head {
        files.push(copy_model_file(&emb_dir, "text_16.onnxt", "nsfw_head.fp32.onnx"));
        let mut cal = BTreeMap::new();
        cal.insert(
            "70".to_string(),
            HeadCalibration {
                yes: Platt { t: 0.0, a: 2.0 },
                border: Platt { t: 0.0, a: 2.0 },
            },
        );
        let mut builds = BTreeMap::new();
        builds.insert(
            "fp16".to_string(),
            HeadBuild {
                file: "nsfw_head.fp32.onnx".to_string(),
                calibration: cal,
            },
        );
        Some(NsfwHeadSpec {
            version: "1.1".into(),
            input: "vector".into(),
            output: "scores".into(),
            tokens: vec![70],
            block_borderline: true,
            builds,
        })
    } else {
        None
    };
    let emb_m = ModelManifest {
        name: ModelCatalog::EMBEDDING_GEMMA.into(),
        id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.into(),
        revision: "rev1".into(),
        precisions: vec!["fp16".into()],
        dim: 768,
        tokenizer: Some(TokenizerSpec {
            file: "tokenizer.model".into(),
            add_bos: true,
            add_eos: true,
            bos_id: 2,
            eos_id: 1,
            pad_id: 0,
            ..TokenizerSpec::default()
        }),
        prompts: Some(PromptSpec {
            query: "query: {text}".into(),
            document: "doc: {text}".into(),
        }),
        text: vec![TextGraph {
            file: "text.onnx".into(),
            seq: 16,
            ..TextGraph::default()
        }],
        vision: vec![VisionGraph {
            tokens: 70,
            file: "vision.onnx".into(),
            height: 64,
            width: 112,
            output: "image_embeds".into(),
            fusion: Some(FusionGraph {
                file: "fusion.onnx".into(),
                input_ids_input: Some("input_ids".into()),
                attention_mask_input: Some("attention_mask".into()),
                prefix_ids: vec![2],
                suffix_ids: vec![1],
                output: "embedding".into(),
                ..FusionGraph::default()
            }),
            ..VisionGraph::default()
        }],
        nsfw_head,
        files,
        ..ModelManifest::default()
    };
    write_manifest(&emb_dir, &emb_m);

    let filt_dir = ModelCatalog::dir(models, ModelCatalog::NSFW_FILTER);
    let filt_files = vec![copy_model_file(&filt_dir, "nsfw.onnxt", "model.fp32.onnx")];
    let mut thresholds = BTreeMap::new();
    thresholds.insert(
        "fp32".to_string(),
        FilterThresholds {
            nsfw: 0.7,
            border: 0.8,
        },
    );
    let filt_m = ModelManifest {
        name: ModelCatalog::NSFW_FILTER.into(),
        id: "Celarvel/Celarvel-NSFW-Filter-1.0".into(),
        precisions: vec!["fp32".into()],
        filter: Some(NsfwFilterSpec {
            thresholds,
            ..NsfwFilterSpec::default()
        }),
        files: filt_files,
        ..ModelManifest::default()
    };
    write_manifest(&filt_dir, &filt_m);
}

fn make_nsfw_engine(
    dir: &ScopedDir,
    level: &str,
    dim: i32,
    with_head: bool,
    filter_scores: (f32, f32),
    head_scores: (f32, f32),
) -> (Arc<NsfwTestBackend>, RealEngine) {
    install_synthetic_emb_and_filter(&dir.path().join("models"), with_head);
    let backend = NsfwTestBackend::new(filter_scores, head_scores);
    let w1: Arc<dyn IInferenceBackend> = Arc::new(NsfwBackendWrapper(Arc::clone(&backend)));
    let w2: Arc<dyn IInferenceBackend> = Arc::new(NsfwBackendWrapper(Arc::clone(&backend)));
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.image_tokens = 70;
        x.index.dim = dim;
        x.privacy.nsfw_level = level.into();
        x.privacy.nsfw_precision = "fp32".into();
    });
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), w1, w2);
    (backend, engine)
}

#[test]
fn balanced_runs_filter_only() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) privacy.nsfwLevel=balanced runs the CNN NSFW filter only and never runs the embedding head (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-bal");
    let (b, e) = make_nsfw_engine(&dir, "balanced", 768, true, (0.1, 0.1), (5.0, 5.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let out = e.embed_image(&img, Some(0.8)).unwrap();
    assert!(out.dropped.is_none());
    assert_eq!(1, b.filter_runs.load(Ordering::Relaxed));
    assert_eq!(0, b.head_runs.load(Ordering::Relaxed));
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(20), "timed out: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn state_line(e: &Arc<RealEngine>) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let e = Arc::clone(e);
    thread::spawn(move || {
        let _ = tx.send(e.models_line_for_test());
    });
    rx.recv_timeout(Duration::from_secs(3)).ok()
}

#[test]
fn a_running_nsfw_filter_leaves_the_engine_free_and_is_never_skipped() {
    let _why = br_testwhy::why!("K8 the NSFW filter ran while holding the engine lock, so the OCR lane waited; it is checked out now, and a second frame waits for it instead of passing unchecked");
    let dir = ScopedDir::new("k8-nsfw");
    let (b, e) = make_nsfw_engine(&dir, "balanced", 768, true, (0.95, 0.1), (5.0, 5.0));
    let e = Arc::new(e);
    let hold = b.filter_hold.lock().unwrap();
    let check = |embed: bool| {
        let e = Arc::clone(&e);
        thread::spawn(move || {
            let px = bgra(8, 8, 10, 20, 30);
            let img = ImageInput {
                format: "bgra8",
                width: 8,
                height: 8,
                stride: 32,
                bytes: &px,
            };
            if embed {
                let r = e.embed_image(&img, Some(0.8)).unwrap();
                r.dropped.is_some() && r.vector.is_none()
            } else {
                e.nsfw_check(&img, 0.8).unwrap().dropped
            }
        })
    };
    let first = check(false);
    wait_for("the filter runs", || b.filter_runs.load(Ordering::Relaxed) == 1);
    let line = state_line(&e);
    let second = check(true);
    thread::sleep(Duration::from_millis(300));
    let (early, runs) = (second.is_finished(), b.filter_runs.load(Ordering::Relaxed));
    drop(hold);
    assert!(first.join().unwrap(), "the first frame is blocked");
    assert!(second.join().unwrap(), "the second frame is blocked too");
    assert!(line.expect("engine state is free while the filter runs").contains("nsfw checked out"));
    assert!(!early, "the second frame waits for the filter");
    assert_eq!((1, 2), (runs, b.filter_runs.load(Ordering::Relaxed)));
}

#[test]
fn a_running_text_embed_leaves_the_engine_free() {
    let _why = br_testwhy::why!("K8 text embedding ran while holding the engine lock, so the OCR lane waited; the embedder is checked out now");
    let dir = ScopedDir::new("k8-text");
    let (b, e) = make_nsfw_engine(&dir, "balanced", 768, true, (0.1, 0.1), (5.0, 5.0));
    let e = Arc::new(e);
    let want = e.embed_text("a", TextKind::Query).unwrap();
    let before = b.text_runs.load(Ordering::Relaxed);
    let hold = b.text_hold.lock().unwrap();
    let run = {
        let e = Arc::clone(&e);
        thread::spawn(move || e.embed_text("a", TextKind::Query).unwrap())
    };
    wait_for("the text model runs", || b.text_runs.load(Ordering::Relaxed) > before);
    let line = state_line(&e);
    drop(hold);
    assert_eq!(want, run.join().unwrap());
    assert!(line.expect("engine state is free while text is embedded").contains("embedder checked out"));
}

#[test]
fn fast_runs_head_only() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) privacy.nsfwLevel=fast runs the embedding NSFW head only and skips the CNN filter when head is installed (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-fast");
    let (b, e) = make_nsfw_engine(&dir, "fast", 768, true, (0.95, 0.95), (5.0, -5.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let out = e.embed_image(&img, Some(0.8)).unwrap();
    assert_eq!(Some("nsfw"), out.dropped.as_deref());
    assert_eq!(0, b.filter_runs.load(Ordering::Relaxed));
    assert_eq!(1, b.head_runs.load(Ordering::Relaxed));
}

#[test]
fn strongest_filter_block_skips_embed() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) privacy.nsfwLevel=strongest runs CNN filter before embedding and skips embed+head when filter blocks (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-str-filt");
    let (b, e) = make_nsfw_engine(&dir, "strongest", 768, true, (0.9, 0.1), (-5.0, -5.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let out = e.embed_image(&img, Some(0.8)).unwrap();
    assert_eq!(Some("nsfw"), out.dropped.as_deref());
    assert_eq!(1, b.filter_runs.load(Ordering::Relaxed));
    assert_eq!(0, b.embed_runs.load(Ordering::Relaxed));
    assert_eq!(0, b.head_runs.load(Ordering::Relaxed));
}

#[test]
fn strongest_head_block_after_filter_pass() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) privacy.nsfwLevel=strongest runs head after filter passes and returns both filter and head scores on head block (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-str-head");
    let (b, e) = make_nsfw_engine(&dir, "strongest", 768, true, (0.1, 0.1), (5.0, -5.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let out = e.embed_image(&img, Some(0.8)).unwrap();
    assert_eq!(Some("nsfw"), out.dropped.as_deref());
    assert_eq!(1, b.filter_runs.load(Ordering::Relaxed));
    assert!(b.embed_runs.load(Ordering::Relaxed) >= 1);
    assert_eq!(1, b.head_runs.load(Ordering::Relaxed));
    let sc = out.nsfw_scores.unwrap();
    assert!(sc.filter_nsfw.is_some());
    assert!(sc.head_yes.is_some());
}

#[test]
fn strongest_without_head_fails_closed() {
    let _why = br_testwhy::why!("documented: PRIVACY (engine/real.rs) X1e (06f4a63) privacy.nsfwLevel=strongest fails closed with ModelNotInstalled when vision NSFW head is missing (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-nohead-str");
    let (_b, e) = make_nsfw_engine(&dir, "strongest", 768, false, (0.1, 0.1), (0.0, 0.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let err = e.embed_image(&img, Some(0.8)).unwrap_err();
    assert!(matches!(err, WorkerError::ModelNotInstalled(_)), "{err:?}");
}

#[test]
fn fast_without_head_runs_filter() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) privacy.nsfwLevel=fast falls back to the CNN NSFW filter when the embedding head is absent (agents.md 3.3)");
    let dir = ScopedDir::new("x1e-nohead-fast");
    let (b, e) = make_nsfw_engine(&dir, "fast", 768, false, (0.9, 0.1), (0.0, 0.0));
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    let out = e.embed_image(&img, Some(0.8)).unwrap();
    assert_eq!(Some("nsfw"), out.dropped.as_deref());
    assert_eq!(1, b.filter_runs.load(Ordering::Relaxed));
    assert_eq!(0, b.head_runs.load(Ordering::Relaxed));
}

#[test]
fn nsfw_check_returns_no_vector_and_scores_in_reply() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) nsfw_check op returns no vector/dim and populates nsfwScores from active gates (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("x1e-check");
    let (_b, e) = make_nsfw_engine(&dir, "strongest", 768, true, (0.1, 0.1), (-5.0, -5.0));
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.image_tokens = 70;
        x.privacy.nsfw_level = "strongest".into();
        x.privacy.nsfw_precision = "fp32".into();
    });
    let h = RequestHandler::new(&e, move || s.clone());
    let px = bgra(8, 8, 10, 20, 30);
    let r = send_req(
        &h,
        &WorkerRequest {
            id: 1,
            op: "nsfw_check".into(),
            format: Some("bgra8".into()),
            width: Some(8),
            height: Some(8),
            stride: Some(32),
            nsfw: Some(0.8),
            ..Default::default()
        },
        &px,
    );
    assert!(r.ok, "{:?}", r.error);
    assert!(r.dropped.is_none());
    assert!(r.dim.is_none());
    let sc = r.nsfw_scores.expect("scores present on nsfw_check");
    assert!(sc.filter_nsfw.is_some());
    assert!(sc.head_yes.is_some());
}

#[test]
fn head_receives_768d_vector_when_index_dim_is_256() {
    let _why = br_testwhy::why!("documented: X1e (06f4a63) NSFW head receives the full 768-dim vector before Matryoshka truncation to index.dim=256 (agents.md 3.3)");
    let dir = ScopedDir::new("x1d-dim256");
    let (b, e) = make_nsfw_engine(&dir, "fast", 256, true, (0.1, 0.1), (-5.0, -5.0));
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.image_tokens = 70;
        x.index.dim = 256;
        x.privacy.nsfw_level = "fast".into();
        x.privacy.nsfw_precision = "fp32".into();
    });
    let mut h = PipeHarness::start_default(Arc::new(e), s);
    let px = bgra(8, 8, 10, 20, 30);
    let (resp, payload) = h.call(
        WorkerRequest {
            op: "embed_image".into(),
            format: Some("bgra8".into()),
            width: Some(8),
            height: Some(8),
            stride: Some(32),
            nsfw: Some(0.8),
            ..Default::default()
        },
        &px,
    );
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(Some(256), resp.dim);
    assert_eq!(256 * 4, payload.len());
    assert_eq!(Some(768), *b.last_head_len.lock().unwrap());
    assert!(resp.nsfw_scores.is_some());
}

#[test]
fn missing_family_falls_back_to_auto() {
    let _why = br_testwhy::why!("documented: X3a (1a19709) explicit inference.embeddingModel family missing on disk falls back to auto and reports the missing component in hello (agents.md 3.3)");
    let dir = ScopedDir::new("x3a-missing-fam");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.embedding_model = "siglip2".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    let _ = engine.bench().expect("falls back cleanly to auto");
    let h = engine.hello(768).unwrap();
    assert!(h.missing.contains(&"siglip2-base".to_string()), "{:?}", h.missing);
    assert_eq!(Some("betterrecall"), h.embedding_model.as_deref());
}

#[test]
fn text_family_reports_image_embedding_false() {
    let _why = br_testwhy::why!("documented: X3a (1a19709) inference.embeddingModel=text runs text-only and reports imageEmbedding=false and embeddingModel=text in hello (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("x3a-text-fam");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.embedding_model = "text".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    let _ = engine.bench().expect("text-only bench");
    let h = engine.hello(768).unwrap();
    assert_eq!(Some(false), h.image_embedding);
    assert_eq!(Some("text"), h.embedding_model.as_deref());
}

#[test]
fn lite_without_models_reports_only_lite_components() {
    let _why = br_testwhy::why!("A-13 (ac6e8f6): sweep 15 Lite without models reported Full-only components as missing; hello.missing must list only Lite components");
    let dir = ScopedDir::new("a13-lite-missing");
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.edition = "lite".into();
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    let h = engine.hello(768).unwrap();
    assert!(h.missing.contains(&ModelCatalog::EMBEDDING_GEMMA_LITE.to_string()), "{:?}", h.missing);
    assert!(h.missing.contains(&ModelCatalog::OCR.to_string()), "{:?}", h.missing);
    for full in [ModelCatalog::EMBEDDING_GEMMA, ModelCatalog::SIGLIP, ModelCatalog::WHISPER, ModelCatalog::VAD, ModelCatalog::NER] {
        assert!(!h.missing.contains(&full.to_string()), "{:?}", h.missing);
    }
}

#[test]
fn missing_does_not_list_whisper_with_only_whisper_small() {
    let _why = br_testwhy::why!("documented: M3 (fc836ea) having whisper-small installed satisfies audio transcription so hello.missing does not list whisper-large-v3-turbo (agents.md 3.3)");
    let dir = ScopedDir::new("m3-whisper-small");
    let small = dir.path().join("models").join("whisper-small");
    fs::create_dir_all(&small).unwrap();
    for f in [
        "openvino_encoder_model.xml",
        "openvino_decoder_model.xml",
        "openvino_tokenizer.xml",
        "openvino_detokenizer.xml",
    ] {
        fs::write(small.join(f), b"<net/>").unwrap();
    }
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    let h = engine.hello(768).unwrap();
    assert!(!h.missing.contains(&ModelCatalog::WHISPER.to_string()), "{:?}", h.missing);
    assert!(!h.missing.contains(&ModelCatalog::WHISPER_SMALL.to_string()), "{:?}", h.missing);
}

#[test]
fn models_line_names_every_model_slot_and_residency() {
    let _why = br_testwhy::why!("documented: 77a8273 hourly models-in-use diagnostic log line formats every model slot and residency state (MODELS_LOG_EVERY = 3600 s)");
    let dir = ScopedDir::new("models-line");
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    let line = engine.models_line_for_test();
    assert!(line.starts_with("models in use: embedder not loaded; ocr off; nsfw off; whisper not loaded; ner not loaded; vad not loaded; resident=["), "{line}");
    assert_eq!(Duration::from_secs(3600), br_worker::engine::real::MODELS_LOG_EVERY);
}

#[test]
fn embedder_users_wait_for_a_checked_out_embedder_instead_of_loading_a_copy() {
    let _why = br_testwhy::why!("b260773: concurrent callers loaded a duplicate embedder copy while one was checked out; callers must wait for checkout return");
    let dir = ScopedDir::new("embedder-back");
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = Arc::new(RealEngine::new(s, dir.path().to_path_buf()));
    engine.check_out_embedder_for_test();
    let back = Arc::clone(&engine);
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        back.return_embedder_for_test();
    });
    let started = std::time::Instant::now();
    assert!(!engine.embedder_out_after_wait_for_test(), "the waiter sees the embedder back");
    assert!(started.elapsed() >= Duration::from_millis(250), "it waited for the return");
    t.join().unwrap();
    assert!(!engine.embedder_out_after_wait_for_test(), "no wait when nothing is checked out");
}

#[test]
fn whisper_loading_reply_names_the_model_being_loaded() {
    let _why = br_testwhy::why!("S19 Optiplex ce0d0ea: first transcribe after each worker start said 'Model loading: whisper-large-v3-turbo.' while whisper-base was loading; the Loading reply now names the Whisper model being loaded, else plain 'Whisper'");
    let dir = ScopedDir::new("whisper-loading-label");
    let s = test_settings(dir.path(), |x| {
        x.audio.whisper_model = "base".into();
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::new(s, dir.path().to_path_buf());
    assert_eq!("Whisper", engine.whisper_loading_label_for_test());
    let base = ModelCatalog::dir(&dir.path().join("models"), ModelCatalog::WHISPER_BASE);
    fs::create_dir_all(&base).unwrap();
    for f in [
        "openvino_encoder_model.xml",
        "openvino_decoder_model.xml",
        "openvino_tokenizer.xml",
        "openvino_detokenizer.xml",
    ] {
        fs::write(base.join(f), b"").unwrap();
    }
    assert_eq!("whisper-base", engine.whisper_loading_label_for_test());
    assert_eq!(
        "Model loading: whisper-base.",
        WorkerError::Loading(engine.whisper_loading_label_for_test()).to_string()
    );
}
