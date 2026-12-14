// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Setup's `--bench-once <out.json> --home <dir>` argument parsing.

use br_worker::parse_bench_once;

#[test]
fn bench_once_takes_out_and_home() {
    let _why = br_testwhy::why!("documented: worker --bench-once <out.json> --home <dir> CLI interface for installer stage-2 check (f6f0d84, agents.md 3.3, 3.8)");
    let (out, home) = parse_bench_once(&[r"C:\t\bench.json", "--home", r"C:\t\home"]).unwrap();
    assert_eq!(out, std::path::PathBuf::from(r"C:\t\bench.json"));
    assert_eq!(home, std::path::PathBuf::from(r"C:\t\home"));
}

#[test]
fn bench_once_rejects_anything_else() {
    let _why = br_testwhy::why!("documented: worker --bench-once rejects missing, blank, or unexpected flags to avoid misparsed CLI args (f6f0d84, agents.md 3.3)");
    assert!(parse_bench_once::<&str>(&[]).is_none());
    assert!(parse_bench_once(&["out.json"]).is_none());
    assert!(parse_bench_once(&["out.json", "--pipe", "x"]).is_none());
    assert!(parse_bench_once(&["", "--home", r"C:\h"]).is_none());
    assert!(parse_bench_once(&["o.json", "--home", " "]).is_none());
    assert!(parse_bench_once(&["o.json", "--home", r"C:\h", "--extra"]).is_none());
}

#[test]
fn bench_once_writes_partial_after_each_device() {
    let _why = br_testwhy::why!("documented: C7b (912fcc7) --bench-once writes partial JSON after each device for 300 s installer timeout recovery and deletes it on finish (agents.md 3.3)");
    use br_contracts::{BenchDevice, BenchResult, OcrResult, TranscribeResult, WorkerHello};
    use br_worker::engine::{IWorkerEngine, ImageInput, ImageEmbedding, NsfwVerdict, TextKind};
    use br_worker::protocol::WorkerError;
    use br_worker::{bench_once_with, partial_bench_path};

    struct PartialRecordingEngine {
        partial_path: std::path::PathBuf,
        saw_setup: std::sync::atomic::AtomicBool,
        snapshots: std::sync::Mutex<Vec<BenchResult>>,
    }

    impl IWorkerEngine for PartialRecordingEngine {
        fn hello(&self, _: i32) -> Result<WorkerHello, WorkerError> {
            unreachable!()
        }
        fn embed_image(
            &self,
            _: &ImageInput<'_>,
            _: Option<f64>,
        ) -> Result<ImageEmbedding, WorkerError> {
            unreachable!()
        }
        fn nsfw_check(&self, _: &ImageInput<'_>, _: f64) -> Result<NsfwVerdict, WorkerError> {
            unreachable!()
        }
        fn embed_text(&self, _: &str, _: TextKind) -> Result<Vec<f32>, WorkerError> {
            unreachable!()
        }
        fn transcribe(&self, _: &[f32], _: &str, _: &str) -> Result<TranscribeResult, WorkerError> {
            unreachable!()
        }
        fn bench(&self) -> Result<BenchResult, WorkerError> {
            unreachable!()
        }
        fn bench_with_options(
            &self,
            setup: bool,
            mut on_partial: Option<&mut dyn FnMut(&BenchResult)>,
        ) -> Result<BenchResult, WorkerError> {
            self.saw_setup
                .store(setup, std::sync::atomic::Ordering::Release);
            let row = |dev: &str, ms: f64| BenchDevice {
                device: dev.to_string(),
                ep: "OpenVINO".to_string(),
                ok: true,
                image_ms: ms,
                text_ms: 5.0,
                cosine: 0.9999,
                error: None,
                model: Some("embeddinggemma-2".to_string()),
                text_device: None,
                compile_ms: None,
                adapter: None,
                adapter_auto: false,
                mem_mb: None,
            };
            let first = BenchResult {
                chosen: "CPU".to_string(),
                devices: vec![row("CPU", 1500.0)],
                tokens: None,
                chosen_adapter: None,
                nsfw: None,
                ocr: None,
                whisper: None,
                ner: None,
            };
            if let Some(cb) = on_partial.as_deref_mut() {
                cb(&first);
            }
            let raw1 = std::fs::read_to_string(&self.partial_path).expect("partial after 1st");
            self.snapshots
                .lock()
                .unwrap()
                .push(serde_json::from_str(&raw1).unwrap());

            let second = BenchResult {
                chosen: "GPU".to_string(),
                devices: vec![row("CPU", 1500.0), row("GPU", 380.0)],
                tokens: None,
                chosen_adapter: None,
                nsfw: None,
                ocr: None,
                whisper: None,
                ner: None,
            };
            if let Some(cb) = on_partial.as_mut() {
                cb(&second);
            }
            let raw2 = std::fs::read_to_string(&self.partial_path).expect("partial after 2nd");
            self.snapshots
                .lock()
                .unwrap()
                .push(serde_json::from_str(&raw2).unwrap());

            Ok(second)
        }
        fn ocr(&self, _: &ImageInput<'_>, _: bool) -> Result<OcrResult, WorkerError> {
            unreachable!()
        }
    }

    let root = std::env::temp_dir().join(format!("br-c7b-worker-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&root);
    let out = root.join("setup-bench.json");
    let partial = partial_bench_path(&out);
    let engine = PartialRecordingEngine {
        partial_path: partial.clone(),
        saw_setup: std::sync::atomic::AtomicBool::new(false),
        snapshots: std::sync::Mutex::new(Vec::new()),
    };

    let final_res = bench_once_with(&engine, &out).expect("bench_once_with");
    assert!(engine.saw_setup.load(std::sync::atomic::Ordering::Acquire));
    let snaps = engine.snapshots.lock().unwrap();
    assert_eq!(2, snaps.len());
    assert_eq!(1, snaps[0].devices.len());
    assert_eq!("CPU", snaps[0].chosen);
    assert_eq!(2, snaps[1].devices.len());
    assert_eq!("GPU", snaps[1].chosen);
    assert_eq!("GPU", final_res.chosen);
    assert!(!partial.exists(), "partial file should be removed on completion");

    let _ = std::fs::remove_dir_all(&root);
}
