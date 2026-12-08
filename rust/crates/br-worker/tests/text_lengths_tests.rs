// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.6 M1: OpenVINO keeps only the chosen text lengths (one compiled copy per length); ONNX Runtime
//! keeps them all in one dynamic session. Mock backends, synthetic table-layout model, no real weights.
//! No test here calls `set_text_lengths_for_test`, so every embedder sees the default layout.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use br_worker::inference::{DeviceInfo, IInferenceBackend, IInferenceSession};
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::embedder::{
    Embedder, OPENVINO_TEXT_LAYOUT, OPENVINO_TEXT_LENGTHS, TextLayout, fusion_seq_in,
    kept_lengths, parse_text_lengths,
};
use br_worker::models::manifest::{FusionGraph, ModelManifest, TextGraph};
use br_worker::protocol::WorkerError;
use common::{FnSession, MockBackend, ScopedDir, dev_igpu, install_embedding_gemma_table_layout};

const MANIFEST_SEQS: [i32; 4] = [64, 256, 320, 512];

type Loads = Arc<Mutex<Vec<(String, Option<HashMap<String, Vec<i64>>>)>>>;

fn text_graph(seq: i32) -> TextGraph {
    TextGraph {
        file: "text.onnx".to_string(),
        seq,
        inputs_embeds: Some("inputs_embeds".to_string()),
        ..TextGraph::default()
    }
}

/// The synthetic table-layout manifest with the four EmbeddingGemma 2 text lengths (unsorted).
fn four_length_manifest(dir: &ScopedDir) -> ModelManifest {
    let models = dir.path().join("models");
    install_embedding_gemma_table_layout(&models);
    let mut m =
        ModelCatalog::load(&models, ModelCatalog::EMBEDDING_GEMMA).expect("load table manifest");
    m.text = [320, 64, 512, 256].into_iter().map(text_graph).collect();
    m
}

fn ok_session(device: &DeviceInfo) -> Box<dyn IInferenceSession> {
    Box::new(FnSession {
        device: device.clone(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        handler: Box::new(|_| Ok(HashMap::new())),
    })
}

/// Mock backend recording every load; `fail_seq` makes the text graph at that length fail to compile.
fn recording_backend(is_ov: bool, fail_seq: Option<i64>) -> (Arc<dyn IInferenceBackend>, Loads) {
    let loads: Loads = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::clone(&loads);
    let backend = MockBackend {
        name: if is_ov { "OpenVINO" } else { "ONNX Runtime" },
        is_ov,
        devices: vec![dev_igpu()],
        loader: Box::new(
            move |path: &Path, device: &DeviceInfo, shapes: Option<&HashMap<String, Vec<i64>>>| {
                let file = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                rec.lock().unwrap().push((file, shapes.cloned()));
                let seq = shapes
                    .and_then(|s| s.get("inputs_embeds"))
                    .and_then(|d| d.get(1).copied());
                if fail_seq.is_some() && seq == fail_seq {
                    return Err(WorkerError::DeviceFailed(format!(
                        "text length {} does not compile",
                        seq.unwrap_or_default()
                    )));
                }
                Ok(ok_session(device))
            },
        ),
    };
    (Arc::new(backend), loads)
}

#[test]
fn kept_lengths_ort_keeps_all() {
    assert_eq!(
        MANIFEST_SEQS.to_vec(),
        kept_lengths(&MANIFEST_SEQS, false, OPENVINO_TEXT_LENGTHS)
    );
    assert_eq!(MANIFEST_SEQS.to_vec(), kept_lengths(&MANIFEST_SEQS, false, &[100]));
}

#[test]
fn kept_lengths_openvino_keeps_512() {
    assert_eq!(vec![512], kept_lengths(&MANIFEST_SEQS, true, TextLayout::B.lengths()));
}

#[test]
fn kept_lengths_openvino_keeps_512_320() {
    assert_eq!(
        vec![320, 512],
        kept_lengths(&MANIFEST_SEQS, true, TextLayout::D.lengths())
    );
}

#[test]
fn kept_lengths_openvino_keeps_512_64() {
    assert_eq!(
        vec![64, 512],
        kept_lengths(&MANIFEST_SEQS, true, TextLayout::C.lengths())
    );
}

#[test]
fn kept_lengths_openvino_layout_a_keeps_all() {
    assert_eq!(
        MANIFEST_SEQS.to_vec(),
        kept_lengths(&MANIFEST_SEQS, true, TextLayout::A.lengths())
    );
}

#[test]
fn kept_lengths_openvino_unknown_falls_back_to_longest() {
    assert_eq!(vec![512], kept_lengths(&MANIFEST_SEQS, true, &[100]));
    assert_eq!(vec![512], kept_lengths(&MANIFEST_SEQS, true, &[]));
}

#[test]
fn openvino_default_layout_is_512_only() {
    assert_eq!(TextLayout::B, OPENVINO_TEXT_LAYOUT);
    assert_eq!(&[512], OPENVINO_TEXT_LENGTHS);
}

#[test]
fn parse_text_lengths_reads_comma_lists() {
    assert_eq!(Some(vec![512, 64]), parse_text_lengths("512,64"));
    assert_eq!(
        Some(vec![64, 256, 320, 512]),
        parse_text_lengths(" 64, 256 ,320,512 ")
    );
    assert_eq!(None, parse_text_lengths(""));
    assert_eq!(None, parse_text_lengths("512,abc"));
    assert_eq!(None, parse_text_lengths("-1"));
}

#[test]
fn openvino_embedder_compiles_one_text_shape() {
    let dir = ScopedDir::new("m1-ov-one");
    let m = four_length_manifest(&dir);
    let (ov, loads) = recording_backend(true, None);
    let mut e = Embedder::new(Arc::clone(&ov), dev_igpu(), m, 28, None, None).expect("embedder");
    assert_eq!(vec![512], e.text_lengths());
    e.load_all(true, false).expect("load text");
    let loads = loads.lock().unwrap();
    assert_eq!(1, loads.len(), "{loads:?}");
    assert_eq!("text.onnx", loads[0].0);
    let shapes = loads[0].1.as_ref().expect("static shapes on OpenVINO");
    assert_eq!(Some(&vec![1i64, 512, 32]), shapes.get("inputs_embeds"));
    assert_eq!(1, e.session_keys().len());
    assert!(e.dropped_lengths.is_empty());
}

#[test]
fn ort_embedder_keeps_one_dynamic_session() {
    let dir = ScopedDir::new("m1-ort-one");
    let m = four_length_manifest(&dir);
    let (ort, loads) = recording_backend(false, None);
    let mut e = Embedder::new(Arc::clone(&ort), dev_igpu(), m, 28, None, None).expect("embedder");
    assert_eq!(MANIFEST_SEQS.to_vec(), e.text_lengths());
    e.load_all(true, false).expect("load text");
    assert_eq!(1, loads.lock().unwrap().len());
    assert_eq!(1, e.session_keys().len());
}

#[test]
fn single_length_compile_failure_fails_device() {
    let dir = ScopedDir::new("m1-ov-fail");
    let m = four_length_manifest(&dir);
    let (ov, _loads) = recording_backend(true, Some(512));
    let mut e = Embedder::new(Arc::clone(&ov), dev_igpu(), m, 28, None, None).expect("embedder");
    let err = e.load_all(true, false).expect_err("512 must not compile");
    assert!(matches!(err, WorkerError::DeviceFailed(_)), "{err:?}");
    assert!(e.dropped_lengths.is_empty());
    assert_eq!(vec![512], e.text_lengths());
}

#[test]
fn fusion_seq_lands_on_kept_length() {
    let fusion = FusionGraph {
        file: "text.onnx".to_string(),
        inputs_embeds: Some("inputs_embeds".to_string()),
        prefix_ids: vec![2, 300],
        suffix_ids: vec![301, 1],
        ..FusionGraph::default()
    };
    let cases = [
        (TextLayout::B, [512, 512, 512]),
        (TextLayout::C, [512, 512, 512]),
        (TextLayout::D, [320, 320, 320]),
        // Layout A (before 0.4.6): fusion lengths 74 and 144 land on 256, 284 on 320.
        (TextLayout::A, [256, 256, 320]),
    ];
    for (layout, want) in cases {
        let kept = kept_lengths(&MANIFEST_SEQS, true, layout.lengths());
        let text: Vec<TextGraph> = kept.into_iter().map(text_graph).collect();
        for (budget, want_seq) in [70, 140, 280].into_iter().zip(want) {
            assert_eq!(
                want_seq,
                fusion_seq_in(&text, &fusion, budget),
                "layout {layout:?} budget {budget}"
            );
        }
    }
}

#[test]
fn openvino_fusion_uses_the_kept_512_length() {
    let dir = ScopedDir::new("m1-ov-fusion");
    let m = four_length_manifest(&dir);
    let (ov, _loads) = recording_backend(true, None);
    // The synthetic fused vision graph (28 soft tokens, fusion length 32) lands on the kept 512,
    // so the fusion pass and the text pass share one compiled session.
    let e = Embedder::new(Arc::clone(&ov), dev_igpu(), m, 28, None, None).expect("embedder");
    assert_eq!(Some(512), e.fusion_text_seq());
}
