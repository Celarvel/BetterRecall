// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: unit tests for `ReindexRunner` pure helpers (ETA/rate, state mapping) and step flow.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_agent::capture::keyframe_pipeline::KeyframeReader;
use br_agent::scheduling::{
    Governance, GovernanceDecision, GovernanceInputs, META_REINDEX_ACTIVE, RateTracker,
    ReindexRunner, ReindexStore, UserNotificationState, map_gate_state, reindex_allowed,
};
use br_agent::seams::ImageDecoder;
use br_agent::worker::WorkerError;
use br_contracts::{OcrLine, OcrResult, Settings, ThumbData, WorkerHello};
use br_core::{CancelToken, StaleOcrRow};

#[test]
fn rate_tracker_requires_30s_window_and_computes_ewma_eta() {
    let _why = br_testwhy::why!("documented: 1c31ecf reindex RateTracker requires a 30 s measurement window, computes EWMA rate and ETA, preserves rate across pauses, and clears on reset (agents.md 3.2)");
    let mut rt = RateTracker::default();
    assert_eq!(None, rt.eta_secs(100, true));

    rt.on_running_tick(0, 0);
    rt.on_running_tick(20_000, 10);
    assert_eq!(None, rt.rate());
    assert_eq!(None, rt.eta_secs(100, true));

    rt.on_running_tick(30_000, 20);
    let r1 = rt.rate().expect("rate after 30s");
    assert!((r1 - 1.0).abs() < 1e-6);
    assert_eq!(Some(100), rt.eta_secs(100, true));
    assert_eq!(None, rt.eta_secs(100, false));
    assert_eq!(None, rt.eta_secs(0, true));

    rt.on_running_tick(60_000, 60);
    let r2 = rt.rate().expect("ewma rate");
    assert!((r2 - 1.3).abs() < 1e-6);
    assert_eq!(Some(77), rt.eta_secs(100, true));

    rt.on_running_tick(70_000, 5);
    rt.pause();
    assert!((rt.rate().unwrap() - 1.3).abs() < 1e-6);
    rt.reset();
    assert_eq!(None, rt.rate());
}

#[test]
fn map_gate_state_maps_paused_governance_and_laptop_deferral() {
    let _why = br_testwhy::why!("documented: 1c31ecf map_gate_state maps pause, battery, fullscreen, CPU/GPU load, and laptop battery deferral into reindex UI states (agents.md 3.2)");
    let ok = GovernanceDecision {
        run: true,
        reason: "ok",
        batch_size: 4,
        next_check: Duration::from_secs(3),
    };
    let idle = GovernanceDecision {
        run: true,
        reason: "idle-drain",
        batch_size: 32,
        next_check: Duration::from_millis(500),
    };
    let battery = GovernanceDecision::defer("battery", Duration::from_secs(30));
    let fullscreen = GovernanceDecision::defer("fullscreen", Duration::from_secs(15));
    let cpu = GovernanceDecision::defer("cpu", Duration::from_secs(10));
    let gpu = GovernanceDecision::defer("gpu", Duration::from_secs(10));

    assert_eq!(Some("paused"), map_gate_state(true, &ok, false, 0, false));
    assert_eq!(Some("battery"), map_gate_state(false, &battery, false, 0, false));
    assert_eq!(Some("busy"), map_gate_state(false, &fullscreen, false, 0, false));
    assert_eq!(Some("busy"), map_gate_state(false, &cpu, false, 0, false));
    assert_eq!(Some("busy"), map_gate_state(false, &gpu, false, 0, false));

    assert_eq!(Some("battery"), map_gate_state(false, &ok, true, 1_000, true));
    assert_eq!(None, map_gate_state(false, &ok, true, 1_000, false));
    assert_eq!(
        None,
        map_gate_state(false, &idle, true, Governance::IDLE_DRAIN_MS, true)
    );
    assert_eq!(None, map_gate_state(false, &ok, false, 0, true));
}

#[derive(Default)]
struct FakeStoreState {
    ocr_rows: Vec<(StaleOcrRow, Option<String>)>,
    keyframes: HashMap<String, ThumbData>,
    replaced: Vec<(i64, String, String, bool)>,
    marked: Vec<(i64, String)>,
    stale_vectors: i64,
    pending_jobs: i64,
    queued_calls: usize,
    meta: HashMap<String, String>,
    pending_count_fails: usize,
}

struct FakeReindexStore {
    st: Mutex<FakeStoreState>,
}

impl FakeReindexStore {
    fn new(st: FakeStoreState) -> Arc<Self> {
        Arc::new(Self { st: Mutex::new(st) })
    }
}

impl ReindexStore for FakeReindexStore {
    fn store_identity(&self) -> usize {
        (self as *const Self) as usize
    }

    fn count_stale_ocr(&self, cur: &str) -> Result<i64, String> {
        let st = self.st.lock().unwrap();
        Ok(st
            .ocr_rows
            .iter()
            .filter(|(_, rev)| rev.as_deref() != Some(cur))
            .count() as i64)
    }

    fn stale_ocr_batch(&self, cur: &str, limit: usize) -> Result<Vec<StaleOcrRow>, String> {
        let st = self.st.lock().unwrap();
        Ok(st
            .ocr_rows
            .iter()
            .filter(|(_, rev)| rev.as_deref() != Some(cur))
            .take(limit)
            .map(|(r, _)| r.clone())
            .collect())
    }

    fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, String> {
        Ok(self.st.lock().unwrap().keyframes.get(id).cloned())
    }

    fn replace_capture_text(
        &self,
        rid: i64,
        _id: &str,
        text: &str,
        ocr_rev: &str,
        requeue_embedding: bool,
    ) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        st.replaced
            .push((rid, text.to_string(), ocr_rev.to_string(), requeue_embedding));
        for (row, rev) in &mut st.ocr_rows {
            if row.rid == rid {
                *rev = Some(ocr_rev.to_string());
            }
        }
        if requeue_embedding {
            st.pending_jobs += 1;
        }
        Ok(())
    }

    fn mark_ocr_rev(&self, rid: i64, _id: &str, ocr_rev: &str) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        st.marked.push((rid, ocr_rev.to_string()));
        for (row, rev) in &mut st.ocr_rows {
            if row.rid == rid {
                *rev = Some(ocr_rev.to_string());
            }
        }
        Ok(())
    }

    fn count_stale_vectors(&self) -> Result<i64, String> {
        Ok(self.st.lock().unwrap().stale_vectors)
    }

    fn queue_stale_vectors(&self) -> Result<usize, String> {
        let mut st = self.st.lock().unwrap();
        st.queued_calls += 1;
        let n = st.stale_vectors as usize;
        st.pending_jobs += st.stale_vectors;
        Ok(n)
    }

    fn pending_embedding_count(&self) -> Result<i64, String> {
        let mut st = self.st.lock().unwrap();
        if st.pending_count_fails > 0 {
            st.pending_count_fails -= 1;
            return Err("database is locked".to_string());
        }
        Ok(st.pending_jobs)
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.st.lock().unwrap().meta.get(key).cloned())
    }

    fn set_meta(&self, key: &str, val: Option<&str>) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        match val {
            Some(v) => {
                st.meta.insert(key.to_string(), v.to_string());
            }
            None => {
                st.meta.remove(key);
            }
        }
        Ok(())
    }
}

struct FakeReader {
    text: String,
}

impl KeyframeReader for FakeReader {
    fn read(
        &self,
        _bgra: &[u8],
        _width: i32,
        _height: i32,
        _stride: i32,
        _entities: bool,
        _ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        Ok(OcrResult {
            lines: vec![OcrLine {
                text: self.text.clone(),
                x: 0,
                y: 0,
                w: 100,
                h: 20,
                confidence: 0.99,
                cuts: Vec::new(),
                entities: None,
            }],
            engine: "onnx".to_string(),
            ms: 5.0,
            entities_missing: false,
            model: None,
        })
    }
}

struct FakeDecoder;

impl ImageDecoder for FakeDecoder {
    fn decode_bgra(&self, _bytes: &[u8], _mime: &str) -> Result<(Vec<u8>, i32, i32), String> {
        Ok((vec![0u8; 4 * 4 * 4], 4, 4))
    }
}

fn idle_inputs() -> GovernanceInputs {
    GovernanceInputs {
        cpu_percent: 5.0,
        gpu_percent: Some(5.0),
        gpu_pending: false,
        on_battery: false,
        notification: UserNotificationState::AcceptsNotifications,
        user_idle_ms: Governance::IDLE_DRAIN_MS + 10_000,
    }
}

fn sample_hello(ocr_model: Option<&str>, image_embedding: Option<bool>) -> WorkerHello {
    WorkerHello {
        protocol: 1,
        device: "CPU".into(),
        ep: "fake".into(),
        model: "m".into(),
        revision: "r2".into(),
        dim: 768,
        asr: false,
        vad: false,
        missing: Vec::new(),
        nsfw_device: None,
        ocr_device: Some("onnx CPU".into()),
        image_embedding,
        ocr_model: ocr_model.map(String::from),
        text_revision: None,
        nsfw_level: None,
        nsfw_precision: None,
        embedding_model: None,
        nsfw_head: None,
        lanes: None,
    }
}

#[test]
fn runner_runs_ocr_then_embed_phase_and_clears_meta_on_finish() {
    let _why = br_testwhy::why!("documented: 1c31ecf ReindexRunner offers stale counts, persists META_REINDEX_ACTIVE, runs OCR then embed phase, marks missing keyframes, and clears meta on finish (agents.md 3.2)");
    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 2,
            id: "s_missing_kf".into(),
            title: "Gone".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    fs.stale_vectors = 2;
    let store = FakeReindexStore::new(fs);
    let clock = Arc::new(AtomicI64::new(1_000));
    let queue_signals = Arc::new(AtomicUsize::new(0));

    let s_for_r = store.clone();
    let q_sig = queue_signals.clone();
    let clk = clock.clone();
    let runner = ReindexRunner::with_clock(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        Some(Arc::new(FakeReader {
            text: "fresh ocr text".into(),
        })),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(move || {
            q_sig.fetch_add(1, Ordering::AcqRel);
        }),
        Arc::new(|| {}),
        Arc::new(move || clk.load(Ordering::Acquire)),
    );

    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), Some(false)));
    let ct = CancelToken::none();

    let _ = runner.step(&ct);
    let offer = runner.status().expect("offer status");
    assert!(!offer.active);
    assert_eq!(2, offer.offer_ocr);
    assert_eq!(2, offer.offer_embed);

    let started = runner.start_reindex().expect("start");
    assert!(started.active);
    assert_eq!(
        Some("1".to_string()),
        store.get_meta(META_REINDEX_ACTIVE).unwrap()
    );

    let _ = runner.step(&ct);
    {
        let st = store.st.lock().unwrap();
        assert_eq!(1, st.replaced.len());
        assert_eq!((1, "fresh ocr text".into(), "rec_v2.onnx@1234567890ab".into(), true), st.replaced[0]);
        assert_eq!(vec![(2, "rec_v2.onnx@1234567890ab".into())], st.marked);
    }

    let _ = runner.step(&ct);
    assert_eq!(Some("embed".to_string()), runner.status().unwrap().phase);

    let _ = runner.step(&ct);
    assert_eq!(1, store.st.lock().unwrap().queued_calls);
    assert!(queue_signals.load(Ordering::Acquire) >= 1);

    {
        let mut st = store.st.lock().unwrap();
        st.pending_jobs = 0;
        st.stale_vectors = 0;
    }
    let _ = runner.step(&ct);
    assert_eq!(None, runner.status());
    assert_eq!(None, store.get_meta(META_REINDEX_ACTIVE).unwrap());
}

struct FailingReader {
    error: Mutex<WorkerError>,
    calls: AtomicUsize,
}

impl KeyframeReader for FailingReader {
    fn read(
        &self,
        _bgra: &[u8],
        _width: i32,
        _height: i32,
        _stride: i32,
        _entities: bool,
        _ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Err(self.error.lock().unwrap().clone())
    }
}

#[test]
fn a_screenshot_that_crashes_the_worker_is_set_aside() {
    let _why = br_testwhy::why!("s20 A4: a screenshot whose OCR crashed the worker was read again every 15 s without end; 3 crashes or 5 worker errors set it aside, and errors of a worker that never got the request do not count");
    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    let store = FakeReindexStore::new(fs);
    let reader = Arc::new(FailingReader {
        error: Mutex::new(WorkerError::Transport(
            "Worker died while serving another request.".into(),
        )),
        calls: AtomicUsize::new(0),
    });
    let s_for_r = store.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        Some(reader.clone()),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), Some(false)));
    let ct = CancelToken::none();
    let _ = runner.start_reindex().expect("start");
    for _ in 0..6 {
        assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, runner.step(&ct));
    }
    *reader.error.lock().unwrap() = WorkerError::Reply("Model loading".into());
    for _ in 0..6 {
        assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, runner.step(&ct));
    }
    assert!(store.st.lock().unwrap().marked.is_empty());

    *reader.error.lock().unwrap() = WorkerError::Transport("Worker pipe closed.".into());
    let before = reader.calls.load(Ordering::Acquire);
    assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, runner.step(&ct));
    assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, runner.step(&ct));
    let _ = runner.step(&ct);
    assert_eq!(3, reader.calls.load(Ordering::Acquire) - before);
    assert_eq!(
        vec![(1, "rec_v2.onnx@1234567890ab".to_string())],
        store.st.lock().unwrap().marked
    );
    let _ = runner.step(&ct);
    assert_eq!(3, reader.calls.load(Ordering::Acquire) - before);
}

#[test]
fn stop_reindex_clears_meta_and_returns_remaining_as_offer() {
    let _why = br_testwhy::why!("documented: 1c31ecf stop_reindex clears META_REINDEX_ACTIVE and returns remaining stale work as an inactive offer (agents.md 3.2)");
    let fs = FakeStoreState {
        stale_vectors: 5,
        ..Default::default()
    };
    let store = FakeReindexStore::new(fs);
    let s_for_r = store.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        None,
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(None, None));
    let _ = runner.start_reindex().expect("start");
    assert_eq!(
        Some("1".to_string()),
        store.get_meta(META_REINDEX_ACTIVE).unwrap()
    );

    let stopped = runner.stop_reindex().expect("stop");
    assert!(!stopped.active);
    assert_eq!(5, stopped.offer_embed);
    assert_eq!(None, store.get_meta(META_REINDEX_ACTIVE).unwrap());
}

#[test]
fn persisted_reindex_waits_for_hello_before_deciding_ocr_phase() {
    let _why = br_testwhy::why!("37076dd: a persisted active reindex cleared itself before worker hello reported ocr_model; runner must wait 5 s for hello before deciding OCR phase (agents.md 5)");
    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.meta.insert(META_REINDEX_ACTIVE.to_string(), "1".to_string());
    let store = FakeReindexStore::new(fs);
    let s_for_r = store.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        Some(Arc::new(FakeReader {
            text: "fresh".into(),
        })),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let ct = CancelToken::none();

    let wait = runner.step(&ct);
    assert_eq!(Duration::from_secs(5), wait);
    assert_eq!(
        Some("1".to_string()),
        store.get_meta(META_REINDEX_ACTIVE).unwrap()
    );
    assert_eq!(None, runner.status());

    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), None));
    let _ = runner.step(&ct);
    let st = runner.status().expect("resumed status");
    assert!(st.active);
    assert_eq!(Some("ocr".to_string()), st.phase);
}

#[test]
fn reindex_ocr_backs_off_on_windows_ocr_stand_in() {
    let _why = br_testwhy::why!("37076dd: reindex overwrote history and stamped ONNX ocr_rev when worker fell back to Windows OCR; runner must back off without storing stand-in text (agents.md 5)");
    struct WindowsReader;
    impl KeyframeReader for WindowsReader {
        fn read(
            &self,
            _bgra: &[u8],
            _width: i32,
            _height: i32,
            _stride: i32,
            _entities: bool,
            _ct: &CancelToken,
        ) -> Result<OcrResult, WorkerError> {
            Ok(OcrResult {
                lines: vec![OcrLine {
                    text: "windows fallback text".into(),
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 20,
                    confidence: 0.9,
                    cuts: Vec::new(),
                    entities: None,
                }],
                engine: "windows".to_string(),
                ms: 3.0,
                entities_missing: false,
                model: None,
            })
        }
    }

    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    let store = FakeReindexStore::new(fs);
    let s_for_r = store.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        Some(Arc::new(WindowsReader)),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), None));
    let _ = runner.start_reindex().expect("start");

    let wait = runner.step(&CancelToken::none());
    assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, wait);
    let st = store.st.lock().unwrap();
    assert!(st.replaced.is_empty(), "must not store windows OCR output as ONNX");
    assert!(st.marked.is_empty(), "must not stamp ocr_rev on stand-in");
}

#[test]
fn reindex_ocr_backs_off_when_ner_detector_missing_and_names_wanted() {
    let _why = br_testwhy::why!("PRIVACY / B-2 (13ed5f9): reindex rewrote capture text without redacting names when NER was missing; runner must back off when redactNames is on and entities_missing is true");
    struct NoNerReader;
    impl KeyframeReader for NoNerReader {
        fn read(
            &self,
            _bgra: &[u8],
            _width: i32,
            _height: i32,
            _stride: i32,
            _entities: bool,
            _ct: &CancelToken,
        ) -> Result<OcrResult, WorkerError> {
            Ok(OcrResult {
                lines: vec![OcrLine {
                    text: "Jane Doe 12 Main Street".into(),
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 20,
                    confidence: 0.9,
                    cuts: Vec::new(),
                    entities: None,
                }],
                engine: "onnx".to_string(),
                ms: 3.0,
                entities_missing: true,
                model: None,
            })
        }
    }

    let run = |names: bool| {
        let mut fs = FakeStoreState::default();
        fs.ocr_rows.push((
            StaleOcrRow {
                rid: 1,
                id: "s_1".into(),
                title: "Doc".into(),
                app: "code.exe".into(),
            },
            None,
        ));
        fs.keyframes.insert(
            "s_1".into(),
            ThumbData {
                id: "s_1".into(),
                mime: "image/webp".into(),
                width: 4,
                height: 4,
                bytes: vec![1, 2, 3, 4],
            },
        );
        let store = FakeReindexStore::new(fs);
        let s_for_r = store.clone();
        let runner = ReindexRunner::new(
            Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
            Arc::new(move || {
                let mut s = Settings::default();
                s.privacy.redact_names = names;
                s
            }),
            Some(Arc::new(NoNerReader)),
            Arc::new(FakeDecoder),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), None));
        let _ = runner.start_reindex().expect("start");
        let wait = runner.step(&CancelToken::none());
        (wait, store)
    };

    let (wait, store) = run(true);
    assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, wait);
    let st = store.st.lock().unwrap();
    assert!(st.replaced.is_empty(), "must not rewrite text without NER");
    assert!(st.marked.is_empty(), "must not stamp ocr_rev without NER");
    drop(st);

    let (_, store) = run(false);
    assert_eq!(1, store.st.lock().unwrap().replaced.len());
}

#[test]
fn reindex_ocr_on_lite_requeues_embeddings() {
    let _why = br_testwhy::why!("37076dd: Lite edition re-OCR replaced capture text without requeuing text embeddings; replace_capture_text must set requeue_embedding = true and signal scheduler (agents.md 5)");
    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    let store = FakeReindexStore::new(fs);
    let queue_signals = Arc::new(AtomicUsize::new(0));
    let s_for_r = store.clone();
    let q_sig = queue_signals.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(|| {
            let mut s = Settings::default();
            s.inference.edition = "lite".into();
            s
        }),
        Some(Arc::new(FakeReader {
            text: "lite ocr text".into(),
        })),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(move || {
            q_sig.fetch_add(1, Ordering::AcqRel);
        }),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), None));
    let _ = runner.start_reindex().expect("start");
    let _ = runner.step(&CancelToken::none());

    let st = store.st.lock().unwrap();
    assert_eq!(1, st.replaced.len());
    assert!(st.replaced[0].3, "Lite re-OCR must requeue text embeddings");
    assert!(queue_signals.load(Ordering::Acquire) >= 1);
}

#[test]
fn reindex_allowed_truth_table() {
    let _why = br_testwhy::why!("S1 (f810c62, e5dd349): reindex_allowed must block reindexing whenever fake inference is active (requiring developer mode + HKLM flag in release) so fake outputs never overwrite history");
    let mut s = Settings::default();
    assert!(reindex_allowed(&s, false));
    assert!(reindex_allowed(&s, true));

    s.inference.fake = true;
    assert!(!reindex_allowed(&s, false));
    assert!(reindex_allowed(&s, true));

    s.developer.mode = true;
    br_contracts::developer::with_machine_flag_override(true, || {
        assert!(!reindex_allowed(&s, false));
        assert!(!reindex_allowed(&s, true));
    });
    br_contracts::developer::with_machine_flag_override(false, || {
        assert!(!reindex_allowed(&s, false));
        assert!(reindex_allowed(&s, true));
    });

    s.inference.fake = false;
    assert!(reindex_allowed(&s, false));
    assert!(reindex_allowed(&s, true));
}

#[test]
fn reindex_blocked_and_pauses_while_fake_inference_is_active() {
    let _why = br_testwhy::why!("f810c62: enabling inference.fake must refuse start_reindex and pause an active reindex without modifying rows until fake inference turns off (agents.md 3.2)");
    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    fs.stale_vectors = 2;
    let store = FakeReindexStore::new(fs);
    let settings = Arc::new(Mutex::new(Settings::default()));

    let s_for_r = store.clone();
    let cfg_for_r = settings.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(move || cfg_for_r.lock().unwrap().clone()),
        Some(Arc::new(FakeReader {
            text: "real ocr".into(),
        })),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), Some(true)));

    settings.lock().unwrap().inference.fake = true;
    assert!(runner.start_reindex().is_err());
    assert!(runner.status().is_none());

    settings.lock().unwrap().inference.fake = false;
    let started = runner.start_reindex().expect("start when fake is off");
    assert!(started.active);

    settings.lock().unwrap().inference.fake = true;
    let wait = runner.step(&CancelToken::none());
    assert_eq!(Duration::from_secs(5), wait);
    assert_eq!(
        Some("paused"),
        runner.status().and_then(|s| s.state).as_deref()
    );
    assert!(store.st.lock().unwrap().replaced.is_empty());
    assert_eq!(0, store.st.lock().unwrap().queued_calls);

    settings.lock().unwrap().inference.fake = false;
    let _ = runner.step(&CancelToken::none());
    assert_eq!(1, store.st.lock().unwrap().replaced.len());
}

#[test]
fn reindex_ocr_pauses_while_keyframe_waits() {
    let _why = br_testwhy::why!("P2 (0470c06): background reindex OCR must pause while a live keyframe waits on the worker write gate so reindexing never delays live screen redaction (agents.md 3.2)");
    use br_agent::worker::WorkerLane;
    use std::sync::atomic::AtomicBool;

    struct LaneReader {
        waiting: Arc<AtomicBool>,
        lanes: Arc<Mutex<Vec<WorkerLane>>>,
    }
    impl KeyframeReader for LaneReader {
        fn read(
            &self,
            bgra: &[u8],
            width: i32,
            height: i32,
            stride: i32,
            entities: bool,
            ct: &CancelToken,
        ) -> Result<OcrResult, WorkerError> {
            self.read_in(bgra, width, height, stride, entities, WorkerLane::Normal, ct)
        }

        fn read_in(
            &self,
            bgra: &[u8],
            width: i32,
            height: i32,
            stride: i32,
            entities: bool,
            lane: WorkerLane,
            ct: &CancelToken,
        ) -> Result<OcrResult, WorkerError> {
            self.lanes.lock().unwrap().push(lane);
            FakeReader {
                text: "hello world".into(),
            }
            .read(bgra, width, height, stride, entities, ct)
        }

        fn keyframe_waiting(&self) -> bool {
            self.waiting.load(Ordering::Acquire)
        }
    }

    let mut fs = FakeStoreState::default();
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 1,
            id: "s_1".into(),
            title: "Doc".into(),
            app: "code.exe".into(),
        },
        None,
    ));
    fs.keyframes.insert(
        "s_1".into(),
        ThumbData {
            id: "s_1".into(),
            mime: "image/webp".into(),
            width: 4,
            height: 4,
            bytes: vec![1, 2, 3, 4],
        },
    );
    let store = FakeReindexStore::new(fs);
    let s_for_r = store.clone();
    let waiting = Arc::new(AtomicBool::new(true));
    let lanes = Arc::new(Mutex::new(Vec::new()));
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        Some(Arc::new(LaneReader {
            waiting: waiting.clone(),
            lanes: lanes.clone(),
        })),
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(Some("rec_v2.onnx@1234567890ab"), None));
    let _ = runner.start_reindex().expect("start");

    let wait = runner.step(&CancelToken::none());
    assert_eq!(ReindexRunner::KEYFRAME_FIRST_RETRY, wait);
    assert!(lanes.lock().unwrap().is_empty(), "no OCR while a keyframe waits");
    assert!(store.st.lock().unwrap().replaced.is_empty());

    waiting.store(false, Ordering::Release);
    let _ = runner.step(&CancelToken::none());
    assert_eq!(vec![WorkerLane::Backlog], *lanes.lock().unwrap());
    assert_eq!(1, store.st.lock().unwrap().replaced.len());
}

#[test]
fn a_locked_store_does_not_end_a_running_reindex() {
    let _why = br_testwhy::why!("fix070-embed: a failed count of waiting embeddings was read as 0 and ended the reindex with jobs left; the count error waits and tries again");
    let store = FakeReindexStore::new(FakeStoreState {
        stale_vectors: 5,
        ..Default::default()
    });
    let s_for_r = store.clone();
    let runner = ReindexRunner::new(
        Arc::new(move || Some(s_for_r.clone() as Arc<dyn ReindexStore>)),
        Arc::new(Settings::default),
        None,
        Arc::new(FakeDecoder),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runner.on_hello(&sample_hello(None, None));
    let _ = runner.start_reindex().expect("start");
    store.st.lock().unwrap().pending_count_fails = 1;
    let mut waited = Duration::ZERO;
    for _ in 0..5 {
        waited = runner.step(&CancelToken::none());
        if store.st.lock().unwrap().pending_count_fails == 0 {
            break;
        }
    }
    assert_eq!(0, store.st.lock().unwrap().pending_count_fails);
    assert_eq!(ReindexRunner::TRANSIENT_BACKOFF, waited);
    assert_eq!(
        Some("1".to_string()),
        store.get_meta(META_REINDEX_ACTIVE).unwrap()
    );
}
