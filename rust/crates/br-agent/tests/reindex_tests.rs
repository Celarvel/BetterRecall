// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: unit tests for `ReindexRunner` pure helpers (ETA/rate, state mapping) and step flow.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_agent::capture::keyframe_pipeline::KeyframeReader;
use br_agent::capture::{ImageCodec, ImageCodecDecoder};
use br_agent::scheduling::{
    EmbeddingScheduler, EmbeddingStore, Governance, GovernanceDecision, GovernanceInputs, META_REINDEX_ACTIVE, PictureWrite, RateTracker,
    ReindexRunner, ReindexStore, UserNotificationState, map_gate_state, reindex_allowed,
};
use br_agent::seams::ImageDecoder;
use br_agent::worker::{WorkerClient, WorkerError, WorkerSupervisor};
use br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0;
use br_contracts::{OcrLine, OcrResult, Settings, ThumbData, WorkerHello};
use br_core::{CancelToken, RedactedPicture, StaleOcrRow};

use common::{FakeWorker, default_hello, resp_ok};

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
fn map_gate_state_maps_pause_and_governance() {
    let _why = br_testwhy::why!("documented: 1c31ecf map_gate_state maps pause, battery, fullscreen and CPU/GPU load into reindex UI states (agents.md 3.2)");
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

    assert_eq!(Some("paused"), map_gate_state(true, &ok));
    assert_eq!(Some("battery"), map_gate_state(false, &battery));
    assert_eq!(Some("busy"), map_gate_state(false, &fullscreen));
    assert_eq!(Some("busy"), map_gate_state(false, &cpu));
    assert_eq!(Some("busy"), map_gate_state(false, &gpu));

    assert_eq!(None, map_gate_state(false, &idle));
    assert_eq!(None, map_gate_state(false, &ok));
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

    fn picture_damaged(&self, _id: &str) -> bool {
        false
    }

    fn redact_unread_capture(
        &self,
        _rid: i64,
        _id: &str,
        _title: &str,
        _picture: Option<&RedactedPicture<'_>>,
    ) -> Result<PictureWrite, String> {
        Ok(PictureWrite::Stored)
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
                icon_chars: 0,
                text: self.text.clone(),
                x: 0,
                y: 0,
                w: 100,
                h: 20,
                confidence: 0.99,
                cuts: Vec::new(),
                edges: Vec::new(),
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
        index_version: None,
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
            unread: false,
        },
        None,
    ));
    fs.ocr_rows.push((
        StaleOcrRow {
            rid: 2,
            id: "s_missing_kf".into(),
            title: "Gone".into(),
            app: "code.exe".into(),
            unread: false,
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
            unread: false,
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
            unread: false,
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
                    icon_chars: 0,
                    text: "windows fallback text".into(),
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 20,
                    confidence: 0.9,
                    cuts: Vec::new(),
                    edges: Vec::new(),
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
            unread: false,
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
                    icon_chars: 0,
                    text: "Jane Doe 12 Main Street".into(),
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 20,
                    confidence: 0.9,
                    cuts: Vec::new(),
                    edges: Vec::new(),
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
                unread: false,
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
            unread: false,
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
            unread: false,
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
            unread: false,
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

const CARD: &str = "4111 1111 1111 1111";
const MODEL_A: &str = "rec_v2.onnx@1234567890ab";
const W: i32 = 400;
const H: i32 = 120;

type ReadFn = Box<dyn Fn(bool) -> Result<OcrResult, WorkerError> + Send + Sync>;

struct ScriptReader(ReadFn);

impl KeyframeReader for ScriptReader {
    fn read(
        &self,
        _bgra: &[u8],
        width: i32,
        _height: i32,
        _stride: i32,
        _entities: bool,
        _ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        (self.0)(width != W)
    }
}

fn card_read() -> OcrResult {
    let line = |text: &str, y: i32| OcrLine {
        icon_chars: 0,
        text: text.to_string(),
        x: 20,
        y,
        w: 200,
        h: 20,
        confidence: 0.99,
        cuts: Vec::new(),
        edges: Vec::new(),
        entities: None,
    };
    OcrResult {
        lines: vec![line("Invoice total", 20), line(CARD, 70)],
        engine: "onnx".to_string(),
        ms: 5.0,
        entities_missing: false,
        model: None,
    }
}

struct Unread {
    real: common::RealStore,
    id: String,
    settings: Arc<Mutex<Settings>>,
    changed: Arc<AtomicUsize>,
    runner: Arc<ReindexRunner>,
}

impl Unread {
    fn new(cards: bool, read: impl Fn(&Mutex<Settings>, bool) -> Result<OcrResult, WorkerError> + Send + Sync + 'static) -> Self {
        let real = common::RealStore::new("unread");
        let white = vec![255u8; (W * H * 4) as usize];
        // SAFETY: `white` holds `H * W * 4` readable BGRA bytes with stride `W * 4`.
        let webp = unsafe { ImageCodec::encode_bgra(white.as_ptr(), W, H, W * 4, "webp", 90) }.expect("encode");
        let mut cap = common::new_screen_capture(webp);
        cap.ts = chrono::Utc::now() - chrono::Duration::minutes(5);
        cap.ocr_rev = Some("unread".to_string());
        let id = real.store.add_screen_capture(&cap).expect("add");
        real.store.settle_without_vector(&id).expect("settle");
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.keyframes.format = "webp".into();
        s.privacy.redact_cards = cards;
        s.privacy.redact_passwords = false;
        s.privacy.redact_ids = false;
        s.privacy.redact_birth_dates = false;
        s.privacy.redact_emails = false;
        s.privacy.redact_phones = false;
        s.privacy.redact_names = false;
        s.privacy.redact_addresses = false;
        let settings = Arc::new(Mutex::new(s));
        let (for_runner, for_reader, store) = (settings.clone(), settings.clone(), real.store.clone());
        let runner = ReindexRunner::new(
            Arc::new(move || Some(store.clone() as Arc<dyn ReindexStore>)),
            Arc::new(move || for_runner.lock().unwrap().clone()),
            Some(Arc::new(ScriptReader(Box::new(move |blank| read(&for_reader, blank))))),
            Arc::new(ImageCodecDecoder),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let changed = Arc::new(AtomicUsize::new(0));
        let c = changed.clone();
        runner.set_on_picture(Arc::new(|_| {}), Arc::new(move || {
            c.fetch_add(1, Ordering::AcqRel);
        }));
        runner.on_hello(&sample_hello(Some(MODEL_A), None));
        Self { real, id, settings, changed, runner }
    }

    fn steps(&self, n: usize) {
        assert_eq!(1, self.runner.start_reindex().expect("start").total);
        for _ in 0..n {
            let _ = self.runner.step(&CancelToken::none());
        }
    }

    fn picture(&self) -> Vec<u8> {
        self.real.store.get_keyframe(&self.id).expect("kf").expect("some").bytes
    }

    fn card_is_black(&self) -> bool {
        let (px, w, _) = ImageCodec::decode_bgra(&self.picture(), "image/webp").expect("decode");
        let at = |x: i32, y: i32| px[((y * w + x) * 4) as usize];
        assert!(at(100, 30) > 200, "text without a secret stays visible");
        at(100, 80) < 40
    }

    fn offered(&self, cur: &str) -> i64 {
        self.real.store.count_stale_ocr(cur).expect("count")
    }

    fn text(&self) -> String {
        self.real.store.get(&self.id).expect("get").expect("row").text
    }
}

#[test]
fn an_old_unread_screen_gets_its_picture_redacted_too_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: Update older captures stored only the redacted text, so the card number of a screen that was never read stayed in its picture; the picture is redacted and stored first");
    let u = Unread::new(true, |_, _| Ok(card_read()));
    assert!(!u.card_is_black());
    u.steps(1);
    assert!(u.card_is_black());
    assert_eq!(1, u.changed.load(Ordering::Acquire), "cached thumbnails must go");
    assert_eq!(0, u.offered(MODEL_A));
    assert!(u.text().contains("Invoice total") && !u.text().contains("4111"));
    assert_eq!(1, u.real.pending(), "the search vector of the old picture is made again");

    let u = Unread::new(false, |_, _| Ok(card_read()));
    let before = u.picture();
    u.steps(1);
    assert_eq!(before, u.picture(), "no redaction on: the picture stays as it is");
    assert_eq!(0, u.offered(MODEL_A));
    assert!(u.text().contains("4111"));
}

#[test]
fn a_stop_between_picture_and_text_leaves_the_screen_unread_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: a screen that loses its unread mark before picture and text are stored is never repaired; the picture goes first and the mark goes with the text");
    let u = Unread::new(true, |_, _| Ok(card_read()));
    let db = u.real.raw_store_db();
    db.exec_batch("CREATE TRIGGER crash BEFORE UPDATE OF text ON captures BEGIN SELECT RAISE(ABORT, 'crash'); END")
        .expect("trigger");
    u.steps(1);
    assert!(u.card_is_black(), "the picture is stored before the text");
    assert!(u.real.store.stale_ocr_batch(MODEL_A, 10).expect("batch")[0].unread);
    db.exec_batch("DROP TRIGGER crash").expect("drop");
    let _ = u.runner.step(&CancelToken::none());
    assert_eq!(0, u.offered(MODEL_A));
    assert!(!u.text().contains("4111"));
}

#[test]
fn a_redaction_turned_on_during_the_read_is_used_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: a screen read before a redaction was turned on would be stored as read without it; the outdated result is dropped and the screen is read again");
    let u = Unread::new(false, |s, _| {
        s.lock().unwrap().privacy.redact_cards = true;
        Ok(card_read())
    });
    u.steps(1);
    assert!(u.real.store.stale_ocr_batch(MODEL_A, 10).expect("batch")[0].unread);
    assert!(u.settings.lock().unwrap().privacy.redact_cards);
    let _ = u.runner.step(&CancelToken::none());
    assert!(u.card_is_black());
    assert_eq!(0, u.offered(MODEL_A));
}

#[test]
fn only_a_picture_that_cannot_be_read_stops_being_offered_g5() {
    let _why = br_testwhy::why!("0.7.1 G5 + 344fc44: a picture that can never be read must not be offered for ever, but a broken worker, a loading or a missing model must not write it off; a test picture is read first to tell them apart");
    let failing = |blank_works: bool, err: &'static str| {
        let u = Unread::new(true, move |_, blank| {
            if blank && blank_works {
                Ok(card_read())
            } else if err.starts_with("Worker") {
                Err(WorkerError::Transport(err.to_string()))
            } else {
                Err(WorkerError::Reply(err.to_string()))
            }
        });
        u.steps(20);
        (u.offered(MODEL_A), u.offered("rec_v3.onnx@333333333333"))
    };
    assert_eq!((0, 1), failing(true, "Device failed: x."), "its own fault: only a new model tries again");
    assert_eq!((0, 1), failing(true, "Worker pipe closed."));
    assert_eq!((1, 1), failing(false, "Device failed: x."));
    assert_eq!((1, 1), failing(false, "Worker pipe closed."));
    assert_eq!((1, 1), failing(true, "Model loading: ocr."));
    assert_eq!((1, 1), failing(true, "Model not installed: ocr."));
}

#[test]
fn a_damaged_month_file_is_left_alone_and_does_not_block_the_update_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: a picture in a damaged month file was tried every 15 s for ever and blocked the whole update; the screen is left as it is for this run");
    let u = Unread::new(true, |_, _| Ok(card_read()));
    let month = (chrono::Utc::now() - chrono::Duration::minutes(5)).format("%Y-%m").to_string();
    u.real.store.exec_month_for_test(&month, "ALTER TABLE kf RENAME TO gone").expect("damage");
    u.steps(4);
    assert!(u.runner.status().is_none_or(|s| !s.active && s.offer_ocr == 0), "no loop and no new offer");
    assert!(u.real.store.stale_ocr_batch(MODEL_A, 10).expect("batch")[0].unread);
}

#[test]
fn a_recogniser_that_finds_no_text_at_all_writes_no_screen_off_g5_3() {
    let _why = br_testwhy::why!("0.7.1 G5-3: the test picture was empty, so a recogniser that fails only while reading passed the test and every unread screen was written off; the picture holds a word and at least one line must come back");
    let u = Unread::new(true, |_, test_picture| {
        if test_picture {
            Ok(OcrResult { lines: Vec::new(), ..card_read() })
        } else {
            Err(WorkerError::Reply("Device failed: x.".to_string()))
        }
    });
    u.steps(20);
    assert_eq!(1, u.offered(MODEL_A));
}

struct IndexRig {
    dir: common::TempDir,
    app: i32,
    model: Arc<Mutex<(String, i32)>>,
}

struct IndexRun {
    store: Arc<br_core::EncryptedStore>,
    sup: Arc<WorkerSupervisor>,
    sched: Arc<EmbeddingScheduler>,
    runner: Arc<ReindexRunner>,
}

impl IndexRig {
    fn start(&self, paused: bool) -> IndexRun {
        let store = Arc::new(br_core::EncryptedStore::open_as_index_version(self.dir.path(), || vec![0x42u8; 32], self.app).unwrap());
        let launcher = FakeWorker::new();
        let model = self.model.clone();
        launcher.set_handler(move |req, _| {
            let (revision, version) = model.lock().unwrap().clone();
            let mut r = resp_ok(req.id);
            if req.op == "hello" {
                let mut h = default_hello(&revision, 4, "CPU");
                h.model = MODEL_ID_BETTERRECALL_1_0.to_string();
                h.index_version = Some(version);
                r.hello = Some(h);
                return Some((r, Vec::new()));
            }
            if !req.op.starts_with("embed") {
                return None;
            }
            r.dim = Some(4);
            r.ms = Some(1.0);
            r.model = Some(MODEL_ID_BETTERRECALL_1_0.to_string());
            r.revision = Some(revision);
            r.index_version = Some(version);
            r.device = Some("CPU".to_string());
            Some((r, br_contracts::BinaryFrame::floats_to_bytes(&[version as f32, 1.0, 0.0, 0.0])))
        });
        let sup = WorkerSupervisor::new(launcher, self.dir.path().to_path_buf(), || 120);
        let (for_sched, for_runner) = (store.clone(), store.clone());
        let sched = EmbeddingScheduler::new(
            Arc::new(move || Some(for_sched.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(Settings::default),
            Arc::new(WorkerClient::new(sup.clone())),
            Arc::new(idle_inputs),
            Arc::new(move || paused),
            Some(Arc::new(|| 4)),
        );
        let runner = ReindexRunner::new(
            Arc::new(move || Some(for_runner.clone() as Arc<dyn ReindexStore>)),
            Arc::new(Settings::default),
            None,
            Arc::new(FakeDecoder),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let weak = Arc::downgrade(&runner);
        sched.set_on_space_ensured(Arc::new(move || {
            if let Some(r) = weak.upgrade() {
                r.on_space_changed();
            }
        }));
        IndexRun { store, sup, sched, runner }
    }
}

impl IndexRun {
    fn add(&self, n: u8) {
        for i in 0..n {
            let mut c = common::new_screen_capture(vec![1, 2, i]);
            c.ts = chrono::Utc::now() - chrono::Duration::minutes(i64::from(i) + 1);
            c.title = format!("title{i}");
            self.store.add_screen_capture(&c).unwrap();
        }
    }

    fn end(self) {
        self.runner.shutdown();
        self.sched.stop();
        self.sup.dispose();
        self.store.close();
    }
}

#[test]
fn a_raised_index_version_indexes_again_by_itself_and_goes_on_after_a_crash() {
    let _why = br_testwhy::why!("D-52: an update of our search model offered a re-index at every release; with the same index version nothing starts, with a higher one the runner starts by itself, survives a stop and leaves no old vector");
    let ct = CancelToken::none();
    let mut rig = IndexRig { dir: common::TempDir::new("index-raise"), app: 1, model: Arc::new(Mutex::new(("rev-1.1".to_string(), 1))) };
    let run = rig.start(false);
    run.add(12);
    for _ in 0..4 {
        run.sched.step(&ct);
    }
    assert_eq!((12, 0), (run.store.stats().unwrap().vectors, run.store.count_stale_vectors().unwrap()));
    run.end();

    rig.app = 2;
    *rig.model.lock().unwrap() = ("rev-1.2".to_string(), 1);
    let run = rig.start(false);
    run.sched.step(&ct);
    run.runner.step(&ct);
    run.sched.step(&ct);
    run.runner.step(&ct);
    assert!(run.runner.status().is_none(), "the same number: nothing runs and nothing is offered");
    assert_eq!(0, run.sched.processed());
    run.end();

    *rig.model.lock().unwrap() = ("rev-2.0".to_string(), 2);
    let run = rig.start(false);
    run.runner.step(&ct);
    let _ = WorkerClient::new(run.sup.clone()).prewarm(&ct);
    run.sched.step(&ct);
    assert_eq!(2, run.store.index_version().unwrap());
    run.runner.step(&ct);
    let s = run.runner.status().expect("runs without a click");
    assert_eq!((true, Some("embed"), 12), (s.active, s.phase.as_deref(), s.total));
    run.runner.step(&ct);
    run.sched.step(&ct);
    let left = run.store.count_stale_vectors().unwrap();
    assert!(left > 0 && left < 12, "stopped in the middle: {left}");
    run.end();

    let run = rig.start(false);
    for _ in 0..8 {
        run.runner.step(&ct);
        run.sched.step(&ct);
    }
    assert_eq!((12, 0), (run.store.stats().unwrap().vectors, run.store.count_stale_vectors().unwrap()));
    assert_eq!(12, run.store.stats().unwrap().rows);
    assert!(run.runner.status().is_none());
    assert_eq!(None, run.store.get_meta(META_REINDEX_ACTIVE).unwrap());
    run.end();
}

#[test]
fn a_search_model_with_the_wrong_index_version_is_not_used() {
    let _why = br_testwhy::why!("D-52: a changed manifest with a higher number, or an older model next to a newer index, must not write one vector; new screens wait until the right model is there");
    let ct = CancelToken::none();
    let mut rig = IndexRig { dir: common::TempDir::new("index-wrong"), app: 1, model: Arc::new(Mutex::new(("rev-1.1".to_string(), 1))) };
    let run = rig.start(false);
    run.add(2);
    run.sched.step(&ct);
    run.end();
    for (app, history, wrong) in [(1, 1, 2), (2, 2, 1)] {
        rig.app = app;
        if history == 2 {
            *rig.model.lock().unwrap() = ("rev-2.0".to_string(), 2);
            let run = rig.start(true);
            let _ = WorkerClient::new(run.sup.clone()).prewarm(&ct);
            run.sched.step(&ct);
            assert_eq!(2, run.store.index_version().unwrap(), "also while indexing is paused");
            run.end();
        }
        *rig.model.lock().unwrap() = ("rev-x".to_string(), wrong);
        let run = rig.start(false);
        let (id, before) = (run.store.space(), run.store.stats().unwrap());
        run.add(1);
        run.sched.step(&ct);
        run.sched.step(&ct);
        assert_eq!("space-refused", run.sched.last_decision());
        assert!(run.sched.search_model_unfit());
        assert_eq!((id, history), (run.store.space(), run.store.index_version().unwrap()));
        assert_eq!((0, before.vectors, before.rows), (run.sched.processed(), run.store.stats().unwrap().vectors, run.store.stats().unwrap().rows));
        assert_eq!(1, run.store.pending_new_count().unwrap(), "the new screen waits");
        *rig.model.lock().unwrap() = ("rev-ok".to_string(), history);
        run.end();
        let run = rig.start(false);
        run.sched.step(&ct);
        run.sched.step(&ct);
        assert_eq!(0, run.store.pending_new_count().unwrap());
        assert!(!run.sched.search_model_unfit());
        run.end();
    }
}

#[test]
fn after_delete_everything_the_right_model_ends_the_refusal_of_a_newer_one() {
    let _why = br_testwhy::why!("review of U2, 1: after Delete everything a version 2 model still in the models folder was refused by the empty history, so every new screen stayed hidden and nothing said why; it is told, and the right model indexes the waiting screens without a restart");
    let ct = CancelToken::none();
    let rig = IndexRig { dir: common::TempDir::new("index-unfit"), app: 1, model: Arc::new(Mutex::new(("rev-2.0".to_string(), 2))) };
    let run = rig.start(false);
    run.add(3);
    run.sched.step(&ct);
    run.sched.step(&ct);
    assert!(run.sched.search_model_unfit());
    assert_eq!((0, 3), (run.store.stats().unwrap().vectors, run.store.pending_new_count().unwrap()));

    *rig.model.lock().unwrap() = ("rev-1.2".to_string(), 1);
    drop(run.sup.hold_stopped());
    let _ = WorkerClient::new(run.sup.clone()).prewarm(&ct);
    run.sched.step(&ct);
    run.sched.step(&ct);
    assert!(!run.sched.search_model_unfit());
    assert_eq!((3, 0), (run.store.stats().unwrap().vectors, run.store.pending_new_count().unwrap()));
    run.end();
}
