// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall Lite (plan 0.4.2 item 9): a text-only embedder folder `embeddinggemma-2-lite` with the same model id
//! and revision as the full EmbeddingGemma 2. Synthetic graphs from the test data, no real weights.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::inference::onnx::OnnxBackend;
use br_worker::inference::{DeviceInfo, DeviceKind, IInferenceBackend, IInferenceSession};
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::embedder::Embedder;
use br_worker::models::image_pipeline::RgbImage;
use br_worker::models::manifest::{
    EmbeddingTableSpec, ModelManifest, PromptSpec, TextGraph, TokenizerSpec,
};
use br_worker::protocol::WorkerError;
use common::{
    ScopedDir, bgra, copy_model_file, dev, install_embedding_gemma, install_nsfw, test_settings,
    write_manifest,
};

const LITE_ID: &str = "synthetic/embeddinggemma-2";
const LITE_REV: &str = "syn1";

/// Lite folder in the shape `Scripts\models\export_lite.py` writes: text entries keep the IR name and the
/// `onnx` map points them at the int8 `text.onnx`; no vision graphs, no IR files.
fn install_lite(model_dir: &Path) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::EMBEDDING_GEMMA_LITE);
    let files = vec![
        copy_model_file(&dir, "sp.model", "tokenizer.model"),
        copy_model_file(&dir, "embed_tokens.bf16", "embed_tokens.bf16"),
        copy_model_file(&dir, "text_dyn.onnxt", "text.onnx"),
    ];
    let text = |seq: i32| TextGraph {
        file: "text.xml".to_string(),
        seq,
        inputs_embeds: Some("inputs_embeds".to_string()),
        ..TextGraph::default()
    };
    let m = ModelManifest {
        name: ModelCatalog::EMBEDDING_GEMMA_LITE.to_string(),
        id: LITE_ID.to_string(),
        revision: LITE_REV.to_string(),
        variant: Some("text-int8".to_string()),
        dim: 768,
        tokenizer: Some(TokenizerSpec {
            file: "tokenizer.model".to_string(),
            add_bos: true,
            add_eos: true,
            bos_id: 2,
            eos_id: 1,
            pad_id: 0,
            ..TokenizerSpec::default()
        }),
        embeddings: Some(EmbeddingTableSpec {
            file: "embed_tokens.bf16".to_string(),
            rows: 320,
            dim: 32,
            dtype: "bf16".to_string(),
            scale: 1.5,
        }),
        prompts: Some(PromptSpec {
            query: "task: search result | query: {text}".to_string(),
            document: "title: none | text: {text}".to_string(),
        }),
        text: vec![text(16), text(64)],
        vision: Vec::new(),
        onnx: Some(HashMap::from([(
            "text.xml".to_string(),
            "text.onnx".to_string(),
        )])),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

/// Main backend like OpenVINO on an Intel PC: it lists an NPU and a CPU but must never be asked to load the
/// Lite graph (int8 ONNX runs on ONNX Runtime).
struct RefusingMainBackend {
    devices: Vec<DeviceInfo>,
}

impl RefusingMainBackend {
    fn new() -> Self {
        Self {
            devices: vec![
                dev(DeviceKind::Npu, "NPU", "Fake NPU", "OpenVINO", None),
                dev(DeviceKind::Cpu, "CPU", "Fake CPU", "OpenVINO", None),
            ],
        }
    }
}

impl IInferenceBackend for RefusingMainBackend {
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
        _static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        Err(WorkerError::DeviceFailed(format!(
            "main backend asked to load {}",
            model_path.display()
        )))
    }
}

fn lite_engine(dir: &ScopedDir, device: &str) -> RealEngine {
    let device = device.to_string();
    let s = test_settings(dir.path(), |x| {
        x.inference.device = device;
        x.privacy.nsfw_filter = true;
        x.ocr.enabled = true;
    });
    RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(RefusingMainBackend::new()),
        Arc::new(OnnxBackend::new(true).unwrap()),
    )
}

#[test]
fn text_only_manifest_loads_into_embedder() {
    let dir = ScopedDir::new("lite-embedder");
    let models = dir.path().join("models");
    install_lite(&models);
    let m = ModelCatalog::load(&models, ModelCatalog::EMBEDDING_GEMMA_LITE).expect("lite manifest");
    assert!(m.is_text_only());
    assert_eq!(Some("text-int8"), m.variant.as_deref());

    let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(true).unwrap());
    let cpu = ort.devices().last().unwrap().clone();
    let mut e =
        Embedder::new(Arc::clone(&ort), cpu, m, 140, None, None).expect("text-only embedder");
    assert!(!e.has_vision());
    assert_eq!(0, e.image_tokens());
    assert!(e.budgets().is_empty());
    e.load_all(true, true).expect("load text only");
    // ONNX Runtime ignores static shapes: both text lengths share one session.
    assert_eq!(1, e.session_keys().len());

    let short = e.embed_text("quarterly sales", TextKind::Query).unwrap();
    let long = e
        .embed_text(&["budget meeting"; 12].join(" "), TextKind::Document)
        .unwrap();
    assert_eq!(768, short.len());
    assert_eq!(768, long.len());
    assert!(short.iter().all(|x| x.is_finite()));

    let img = RgbImage {
        width: 4,
        height: 4,
        rgb: vec![128; 4 * 4 * 3],
    };
    let err = e.embed_image(&img, None).unwrap_err();
    // Sweep 10 M1: "model not installed", so the agent waits instead of failing the screen.
    assert!(matches!(err, WorkerError::ModelNotInstalled(_)), "{err:?}");
    assert_eq!("Model not installed: image embedder.", err.wire_message());
    assert!(e.embed_image(&img, Some(70)).is_err());
}

#[test]
fn lite_folder_is_the_embedder_only_without_the_full_one() {
    let dir = ScopedDir::new("lite-pick");
    let models = dir.path().join("models");
    assert!(ModelCatalog::load_embedder(&models).is_none());
    assert!(!ModelCatalog::lite_installed(&models));

    install_lite(&models);
    let picked = ModelCatalog::load_embedder(&models).expect("lite picked");
    assert_eq!(ModelCatalog::EMBEDDING_GEMMA_LITE, picked.name);
    assert!(ModelCatalog::lite_installed(&models));

    install_embedding_gemma(&models, None);
    let picked = ModelCatalog::load_embedder(&models).expect("full picked");
    assert_eq!(ModelCatalog::EMBEDDING_GEMMA, picked.name);
    assert!(!picked.is_text_only());
    assert!(!ModelCatalog::lite_installed(&models));
}

#[test]
fn lite_hello_reports_the_full_space_and_only_lite_components() {
    let dir = ScopedDir::new("lite-hello");
    install_lite(&dir.path().join("models"));
    let engine = lite_engine(&dir, "auto");
    let hello = engine.hello(768).expect("hello");
    assert_eq!(
        vec![
            ModelCatalog::OCR.to_string(),
            ModelCatalog::NSFW_FILTER.to_string(),
        ],
        hello.missing
    );
    assert_eq!("CPU", hello.device);
    assert_eq!("CPU", hello.ep);
    assert_eq!(LITE_ID, hello.model);
    assert_eq!(LITE_REV, hello.revision);
    assert_eq!(768, hello.dim);
    assert!(hello.nsfw_device.is_none());
    assert!(!hello.asr);
    assert!(!hello.vad);

    let id = engine.embedder().expect("embedder identity");
    assert_eq!(LITE_ID, id.model);
    assert_eq!(LITE_REV, id.revision);
    assert_eq!(
        768,
        engine.embed_text("hello", TextKind::Query).unwrap().len()
    );
}

#[test]
fn lite_embed_image_is_model_not_installed_and_keeps_the_embedder() {
    let dir = ScopedDir::new("lite-image");
    install_lite(&dir.path().join("models"));
    let engine = lite_engine(&dir, "auto");
    let px = bgra(8, 8, 10, 20, 30);
    let img = ImageInput {
        format: "bgra8",
        width: 8,
        height: 8,
        stride: 32,
        bytes: &px,
    };
    // Before the embedder is loaded: refused ahead of the NSFW gate.
    let err = engine.embed_image(&img, Some(0.8)).unwrap_err();
    assert!(matches!(err, WorkerError::ModelNotInstalled(_)), "{err:?}");
    assert!(engine.embedder().is_none());

    assert!(
        !engine
            .embed_text("loaded", TextKind::Document)
            .unwrap()
            .is_empty()
    );
    for _ in 0..3 {
        let err = engine.embed_image(&img, None).unwrap_err();
        assert!(matches!(err, WorkerError::ModelNotInstalled(_)), "{err:?}");
    }
    assert!(engine.failed_devices().is_empty());
    assert!(engine.embedder().is_some());
    assert!(
        !engine
            .embed_text("still here", TextKind::Document)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn lite_bench_measures_text_on_the_cpu_and_the_cache_is_reused() {
    let dir = ScopedDir::new("lite-bench");
    install_lite(&dir.path().join("models"));
    for device in ["npu", "gpu", "cpu"] {
        let engine = lite_engine(&dir, device);
        let res = engine.bench().expect("bench");
        assert_eq!("CPU", res.chosen, "{device}");
        assert_eq!(1, res.devices.len(), "{device}");
        let row = &res.devices[0];
        assert!(row.ok);
        assert_eq!("CPU", row.ep);
        assert_eq!(0.0, row.image_ms);
        assert_eq!(
            Some(ModelCatalog::EMBEDDING_GEMMA_LITE),
            row.model.as_deref()
        );
        assert!(res.tokens.is_none());

        // A new worker with the same settings loads the cached choice.
        let again = lite_engine(&dir, device);
        assert_eq!("CPU", again.hello(768).unwrap().device);
        assert!(
            !again
                .embed_text("cached", TextKind::Query)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn full_install_still_reports_every_component_missing() {
    let dir = ScopedDir::new("lite-missing-full");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    install_lite(&models);
    let ort = Arc::new(OnnxBackend::new(true).unwrap());
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.privacy.nsfw_filter = false;
        x.ocr.enabled = false;
    });
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::clone(&ort) as Arc<dyn IInferenceBackend>,
        ort,
    );
    let hello = engine.hello(768).unwrap();
    assert!(hello.missing.contains(&ModelCatalog::SIGLIP.to_string()));
    assert!(hello.missing.contains(&ModelCatalog::NSFW_FILTER.to_string()));
    assert!(
        !hello
            .missing
            .contains(&ModelCatalog::EMBEDDING_GEMMA.to_string())
    );
    assert_eq!("synthetic/embeddinggemma-2", hello.model);
    assert_eq!(
        ModelCatalog::EMBEDDING_GEMMA,
        engine.bench().unwrap().devices[0].model.as_deref().unwrap()
    );
}

#[test]
fn lite_loads_lite_embedder_even_with_full_installed() {
    let dir = ScopedDir::new("lite-edition-pick");
    let models = dir.path().join("models");
    install_lite(&models);
    install_embedding_gemma(&models, None);
    let picked = ModelCatalog::load_embedder_for(&models, true).expect("lite picked");
    assert_eq!(ModelCatalog::EMBEDDING_GEMMA_LITE, picked.name);
    assert!(picked.is_text_only());
    // Full keeps the full embedder.
    let picked = ModelCatalog::load_embedder_for(&models, false).expect("full picked");
    assert_eq!(ModelCatalog::EMBEDDING_GEMMA, picked.name);
    assert!(!picked.is_text_only());
}

#[test]
fn lite_without_lite_embedder_uses_full_text_only() {
    let dir = ScopedDir::new("lite-edition-full-only");
    let models = dir.path().join("models");
    install_embedding_gemma(&models, None);
    let picked = ModelCatalog::load_embedder_for(&models, true).expect("full text tower");
    assert_eq!(ModelCatalog::EMBEDDING_GEMMA, picked.name);
    assert!(picked.vision.is_empty());
    assert!(ModelCatalog::text_only_for(&models, true));
    assert!(!ModelCatalog::text_only_for(&models, false));
}

#[test]
fn embed_image_refused_in_lite_with_full_installed() {
    let dir = ScopedDir::new("lite-edition-no-image");
    install_embedding_gemma(&dir.path().join("models"), None);
    let s = test_settings(dir.path(), |x| {
        x.inference.edition = "lite".to_string();
        x.privacy.nsfw_filter = true;
    });
    let e = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(RefusingMainBackend::new()),
        Arc::new(OnnxBackend::new(true).unwrap()),
    );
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
    assert!(e.embedder().is_none());
}

#[test]
fn lite_worker_answers_nsfw_check_and_refuses_embed_image() {
    let dir = ScopedDir::new("lite-nsfw-check");
    let models = dir.path().join("models");
    install_lite(&models);
    install_nsfw(&models);
    let e = lite_engine(&dir, "cpu");

    let red = bgra(224, 224, 255, 0, 0);
    let blue = bgra(224, 224, 0, 0, 255);
    let img_red = ImageInput {
        format: "bgra8",
        width: 224,
        height: 224,
        stride: 224 * 4,
        bytes: &red,
    };
    let img_blue = ImageInput {
        format: "bgra8",
        width: 224,
        height: 224,
        stride: 224 * 4,
        bytes: &blue,
    };
    assert!(e.nsfw_check(&img_red, 0.8).unwrap().dropped);
    assert!(!e.nsfw_check(&img_blue, 0.8).unwrap().dropped);
    assert!(e.embed_image(&img_blue, Some(0.8)).is_err());
}
