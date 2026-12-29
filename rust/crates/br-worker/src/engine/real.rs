// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod bench;
mod checks;
mod devices;
mod loading;
mod moving;
mod placed;
mod requests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_contracts::{
    BenchDevice, BenchResult, CpuThreadsBench, DataPaths, LaptopMode, NsfwScores, OcrEntity, OcrLine, OcrResult, PowerState,
    TokenBench, TranscribeResult, WorkerHello,
};
use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR};
use br_contracts::ocr_models::{OcrDeviceClass, OcrModel, OcrPrecision};
use br_contracts::run_times::RUNS_SEARCH_TEXT;
use chrono::{SecondsFormat, Utc};

use crate::audio::{SileroVad, WhisperGenAi, WhisperModel};
use crate::engine::residency::{Residency, Slot};
use crate::engine::{
    EmbedderIdentity, IWorkerEngine, ImageEmbedding, ImageInput, NsfwVerdict, TextKind,
};
use crate::hosting::{CpuTopology, FullSpeed, Log, PowerWatch, WorkerSettings};
use crate::inference::card_watch;
use crate::inference::device_selection::{
    BenchOutcome, DeviceCache, DeviceCacheFile, DeviceCacheKey, DeviceChoice, DevicePolicy,
    DevicePreference, PrecisionCandidate, PrecisionRef,
};
use crate::inference::dxgi::{DxgiAdapter, DxgiAdapters};
use crate::inference::gpu_selection::GpuSelection;
use crate::inference::nsfw_plan::NsfwDevicePlan;
use crate::inference::nsfw_precision::{NsfwCache, NsfwCacheFile, NsfwCacheKey};
use crate::inference::onnx::OnnxBackend;
use crate::inference::openvino::OpenVinoBackend;
use crate::inference::{DeviceInfo, DeviceKind, IInferenceBackend};
use crate::models::catalog::ModelCatalog;
use crate::models::embedder::Embedder;
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{ModelManifest, OcrRecSpec, OcrSpec};
use crate::models::ner::{NerGate, PiiNer};
use crate::models::nsfw_gate::{NsfwCandidate, NsfwGate};
use crate::models::nsfw_head::NsfwHead;
use crate::models::ocr::windows_ocr::user_profile_languages;
use crate::models::ocr::{PaddleOcr, WindowsOcr};
use crate::protocol::{WorkerError, WorkerErrors};
use crate::vectors::VectorMath;

pub const RUN_FAILURES_BEFORE_REPLAN: usize = 2;
pub const OCR_LOAD_WAIT: Duration = Duration::from_secs(20);
const WHISPER_RETRY_AFTER: Duration = Duration::from_secs(60);
const WHISPER_FAILS_BEFORE_ALERT: u32 = 3;
pub const MODELS_LOG_EVERY: Duration = Duration::from_secs(3600);
const EMBEDDER_LOADING: &str = "embedder";
const NSFW_LOADING: &str = "nsfw gate";
const WHISPER_LOADING: &str = "Whisper";
pub const BENCH_TEXT: &str =
    "BetterRecall benchmark: quarterly sales spreadsheet, Tabelle mit Umsatzzahlen, bảng doanh thu.";

type OutcomeKey = (String, String, String, Option<String>, Option<String>);

fn outcome_key(o: &BenchOutcome) -> OutcomeKey {
    (
        o.model.clone(),
        o.device.id.clone(),
        o.device.ep.clone(),
        o.text_device.as_ref().map(|d| d.id.clone()),
        o.precision.clone(),
    )
}

struct TokenRow {
    model: String,
    row: TokenBench,
}

struct ExpectedEmbedder {
    model: String,
    revision: String,
    text_revision: Option<String>,
    index_version: Option<i32>,
    ep: Option<String>,
}

impl ExpectedEmbedder {
    fn of(m: &ModelManifest, ep: Option<String>) -> Self {
        Self {
            model: m.id.clone(),
            revision: m.revision.clone(),
            text_revision: m.text_revision.clone(),
            index_version: m.index_version,
            ep,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Preload {
    pub ocr: bool,
    pub embedder: bool,
    pub nsfw: bool,
    pub whisper: bool,
}

impl Preload {
    pub fn pending(&self) -> bool {
        self.ocr || self.embedder || self.nsfw || self.whisper
    }

    fn set(&mut self, step: PreloadStep, on: bool) {
        match step {
            PreloadStep::Ocr => self.ocr = on,
            PreloadStep::Embedder => self.embedder = on,
            PreloadStep::Nsfw => self.nsfw = on,
            PreloadStep::Whisper => self.whisper = on,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreloadStep {
    Ocr,
    Embedder,
    Nsfw,
    Whisper,
}

impl PreloadStep {
    fn name(self) -> &'static str {
        match self {
            Self::Ocr => "ocr",
            Self::Embedder => "embedder",
            Self::Nsfw => "nsfw gate",
            Self::Whisper => "whisper",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrRoute {
    Windows,
    WindowsForPower,
    Paddle,
    WaitForPaddle,
}

struct RealState {
    s: WorkerSettings,
    home: PathBuf,
    main: Option<Arc<dyn IInferenceBackend>>,
    cpu_ort: Option<Arc<dyn IInferenceBackend>>,
    gpu_ort: Option<Arc<dyn IInferenceBackend>>,
    adapters: Option<Vec<DxgiAdapter>>,
    dml: Option<bool>,
    gpus: Option<Vec<DeviceInfo>>,
    embedder: Option<Embedder>,
    choice: Option<DeviceChoice>,
    nsfw: Option<NsfwGate>,
    nsfw_head: Option<NsfwHead>,
    vad: Option<SileroVad>,
    whisper: Option<WhisperGenAi>,
    whisper_device: Option<DeviceInfo>,
    whisper_model: Option<WhisperModel>,
    whisper_loading: Arc<Mutex<Option<&'static str>>>,
    pending_picks: Vec<(PathBuf, br_contracts::model_pick::ModelPick)>,
    deferred_writes: Option<Vec<Box<dyn FnOnce() + Send>>>,
    amd_bench_kind: Option<&'static str>,
    whisper_failed: Option<(Instant, String)>,
    ocr: Option<PaddleOcr>,
    win_ocr: Option<WindowsOcr>,
    ner: Option<PiiNer>,
    ner_missing_noted: bool,
    probe_dml: bool,
    failed_devices: HashSet<String>,
    run_failures: HashMap<String, usize>,
    replan_model: Option<String>,
    preload: Preload,
    preload_started: bool,
    preload_trimmed: bool,
    win_ocr_missing: bool,
    win_ocr_lacks: Option<bool>,
    power: Arc<PowerWatch>,
    paddle_deferred: bool,
    paddle_npu_failed: bool,
    fallbacks: std::collections::BTreeMap<String, br_contracts::ActiveFallback>,
    fallback_gen: u64,
    whisper_fail_streak: u32,
    residency: Residency,
    ocr_loaded_model: Option<OcrModel>,
    ocr_id_cache: Option<(OcrModel, Option<String>)>,
    ocr_fallback_logged: Option<(OcrModel, OcrModel)>,
    last_ocr_err: Option<String>,
    out: Vec<Slot>,
    ocr_precision_loaded: Option<&'static str>,
    ner_precision_loaded: Option<&'static str>,
    placement: br_contracts::Placement,
    drop_on_return: Vec<Slot>,
    running: std::collections::BTreeMap<String, br_contracts::RunningModel>,
    report_seq: u64,
    reported_generation: u64,
    cards: Option<Vec<br_contracts::GraphicsCard>>,
    runs: placed::RunBook,
    by_hand: Vec<&'static str>,
    told_troubles: u64,
    tests: checks::TestBook,
    moves: moving::MoveBook,
}

type ImageVector = (crate::ZeroOnDrop<Vec<f32>>, i32);

type BalancePickFn = dyn Fn(&[BenchOutcome]) -> Option<usize>;

fn ocr_device_class(d: &DeviceInfo) -> OcrDeviceClass {
    match d.kind {
        DeviceKind::Cpu => OcrDeviceClass::Cpu,
        _ if d.ep == "DirectML" => OcrDeviceClass::DirectMl,
        _ => OcrDeviceClass::OpenVino,
    }
}

fn is_out_of_memory(avail_mb: f64, total_mb: f64) -> bool {
    total_mb > 0.0 && avail_mb < (total_mb * 0.08).max(1024.0)
}

struct IdleTracker {
    started: Instant,
    last_activity_ms: AtomicU64,
    in_flight: AtomicUsize,
    stop: (Mutex<bool>, Condvar),
}

impl IdleTracker {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            stop: (Mutex::new(false), Condvar::new()),
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn touch(&self) {
        self.last_activity_ms.store(self.now_ms(), Ordering::Release);
    }

    fn begin_request(&self) -> RequestGuard<'_> {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        RequestGuard(self)
    }

    fn is_busy(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) > 0
    }

    fn stop(&self) {
        let (lock, cv) = &self.stop;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

struct RequestGuard<'a>(&'a IdleTracker);

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
struct DeviceTurns {
    busy: bool,
    high_waiting: usize,
    low_waiting: usize,
    low_is_next: bool,
}

#[derive(Default)]
struct DeviceGate {
    turns: Mutex<HashMap<String, DeviceTurns>>,
    cv: Condvar,
}

struct DeviceTurn<'a> {
    gate: &'a DeviceGate,
    key: String,
}

impl DeviceGate {
    fn key(d: &DeviceInfo) -> String {
        if d.kind == DeviceKind::Cpu {
            "cpu".to_string()
        } else {
            d.id.clone()
        }
    }

    // LOCK: OCR and Whisper (high) go first, but a waiting low user gets in after at most one more high turn; every turn end wakes all waiters.
    fn enter(&self, key: String, high: bool) -> DeviceTurn<'_> {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        let t = turns.entry(key.clone()).or_default();
        if high {
            t.high_waiting += 1;
        } else {
            t.low_waiting += 1;
        }
        let mut turns = self
            .cv
            .wait_while(turns, |turns| {
                let t = turns.entry(key.clone()).or_default();
                t.busy || if high { t.low_is_next } else { t.high_waiting > 0 && !t.low_is_next }
            })
            .unwrap_or_else(|e| e.into_inner());
        let t = turns.entry(key.clone()).or_default();
        t.busy = true;
        if high {
            t.high_waiting -= 1;
            t.low_is_next = t.low_waiting > 0;
        } else {
            t.low_waiting -= 1;
            t.low_is_next = false;
        }
        drop(turns);
        DeviceTurn { gate: self, key }
    }
}

impl Drop for DeviceTurn<'_> {
    fn drop(&mut self) {
        let mut turns = self.gate.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.entry(self.key.clone()).or_default().busy = false;
        self.gate.cv.notify_all();
    }
}

pub struct RealEngine {
    state: Arc<Mutex<RealState>>,
    loaded: Arc<Condvar>,
    slot_back: Arc<Condvar>,
    ner_gate: Mutex<NerGate>,
    idle: Arc<IdleTracker>,
    background: bool,
    devices: DeviceGate,
}

impl Drop for RealEngine {
    fn drop(&mut self) {
        self.idle.stop();
    }
}

impl RealEngine {
    pub fn new(settings: WorkerSettings, home: PathBuf) -> Self {
        crate::models::needs::init(home.clone());
        crate::inference::onnx::set_amd_experimental(settings.amd_experimental);
        if settings.amd_experimental {
            crate::inference::winml_catalog::set_status_path(DataPaths::amd_ep_status(&home));
        }
        let mode = LaptopMode::parse(&settings.laptop_mode);
        let mut st = RealState::fresh(settings, home, None, None, true);
        if st.runs.on {
            card_watch::start();
        }
        st.power = Arc::new(PowerWatch::probe(mode));
        let engine = Self::from_state(st, true);
        engine.spawn_idle_trim_thread();
        engine
    }

    pub fn prepare_models(&self) -> Result<(), WorkerError> {
        let mut st = self.state.lock().expect("real engine lock").scratch();
        let missing = st.missing();
        let steps = st.preload_plan(&missing, false, false);
        if steps.contains(&PreloadStep::Embedder) {
            st.ensure_embedder()?;
        }
        if steps.contains(&PreloadStep::Nsfw)
            && let Err(e) = st.ensure_nsfw()
        {
            Log::warn(&format!("prepare-models: nsfw not prepared: {}", e.wire_message()));
        }
        Ok(())
    }

    pub fn with_backends(
        settings: WorkerSettings,
        home: PathBuf,
        main: Arc<dyn IInferenceBackend>,
        cpu: Arc<dyn IInferenceBackend>,
    ) -> Self {
        crate::models::needs::init(home.clone());
        Self::from_state(
            RealState::fresh(settings, home, Some(main), Some(cpu), false),
            false,
        )
    }

    pub fn with_background_preload(mut self) -> Self {
        self.background = true;
        self
    }

    #[doc(hidden)]
    pub fn without_auto_placement(self) -> Self {
        self.state.lock().expect("real engine lock").runs.on = false;
        self
    }

    pub fn with_power(self, state: PowerState) -> Self {
        {
            let mut st = self.state.lock().expect("real engine lock");
            let mode = LaptopMode::parse(&st.s.laptop_mode);
            st.power = Arc::new(PowerWatch::fixed(mode, state));
        }
        self
    }

    pub fn with_power_watch(self, watch: PowerWatch) -> Self {
        self.state.lock().expect("real engine lock").power = Arc::new(watch);
        self
    }

    fn from_state(state: RealState, background: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
            loaded: Arc::new(Condvar::new()),
            slot_back: Arc::new(Condvar::new()),
            ner_gate: Mutex::new(NerGate::new()),
            idle: Arc::new(IdleTracker::new()),
            background,
            devices: DeviceGate::default(),
        }
    }

    const SLOT_BACK_WAIT: Duration = Duration::from_secs(60);

    fn wait_slot_back<'a>(&self, st: MutexGuard<'a, RealState>, slot: Slot) -> MutexGuard<'a, RealState> {
        if !st.out.contains(&slot) {
            return st;
        }
        let (st, waited) = self
            .slot_back
            .wait_timeout_while(st, Self::SLOT_BACK_WAIT, |s| s.out.contains(&slot))
            .unwrap_or_else(|e| e.into_inner());
        if waited.timed_out() {
            Log::warn(&format!("{} model still checked out after 60 s", slot.label()));
        }
        st
    }

    #[doc(hidden)]
    pub fn whisper_loading_label_for_test(&self) -> String {
        self.state.lock().expect("real engine lock").whisper_loading_label()
    }

    #[doc(hidden)]
    pub fn check_out_embedder_for_test(&self) {
        self.state.lock().expect("real engine lock").out.push(Slot::TextTower);
    }

    #[doc(hidden)]
    pub fn return_embedder_for_test(&self) {
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::TextTower);
        self.slot_back.notify_all();
    }

    #[doc(hidden)]
    pub fn embedder_out_after_wait_for_test(&self) -> bool {
        let st = self.state.lock().expect("real engine lock");
        self.wait_slot_back(st, Slot::TextTower).out.contains(&Slot::TextTower)
    }

    fn spawn_idle_trim_thread(&self) {
        let state = Arc::clone(&self.state);
        let idle = Arc::clone(&self.idle);
        let _ = std::thread::Builder::new()
            .name("BetterRecall.IdleTrim".to_string())
            .spawn(move || {
                const IDLE_MS: u64 = 120_000;
                const CHECK_EVERY: Duration = Duration::from_secs(15);
                let mut trimmed_for_ms: Option<u64> = None;
                let mut last_diag = Instant::now();
                let mut last_models: Option<Instant> = None;
                let mut pressure = (0u32, 0u32);
                loop {
                    let (lock, cv) = &idle.stop;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g, _) = cv
                        .wait_timeout(g, CHECK_EVERY)
                        .unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    drop(g);
                    Self::models_line_step(&state, Instant::now(), &mut last_models);
                    if idle.is_busy() {
                        continue;
                    }
                    Self::idle_residency_step(&state, Instant::now(), &mut last_diag);
                    Self::memory_pressure_step(&state, &mut pressure);
                    let last = idle.last_activity_ms.load(Ordering::Acquire);
                    let now = idle.now_ms();
                    if now.saturating_sub(last) >= IDLE_MS && trimmed_for_ms != Some(last) {
                        let preloading = state
                            .lock()
                            .map(|st| st.preload.pending())
                            .unwrap_or(true);
                        if !preloading && !idle.is_busy() {
                            crate::memory::trim_working_set("idle");
                            trimmed_for_ms = Some(last);
                        }
                    }
                }
            });
    }

    fn memory_pressure_step(state: &Mutex<RealState>, streaks: &mut (u32, u32)) {
        const SHRINK_AFTER: u32 = 3;
        const GROW_AFTER: u32 = 40;
        let Ok(mut st) = state.try_lock() else {
            return;
        };
        if st.s.lite_edition || !st.s.residency_enabled {
            return;
        }
        let (avail, total) = crate::memory::system_memory_mb();
        if st.has_one_limit() {
            streaks.0 = if is_out_of_memory(avail, total) { streaks.0 + 1 } else { 0 };
            if streaks.0 >= SHRINK_AFTER {
                streaks.0 = 0;
                let busy = st.out.clone();
                for slot in st.residency.oldest(&busy) {
                    Log::info(&format!("free memory is low ({avail:.0} of {total:.0} MB): {} leaves the memory", slot.label()));
                    st.unload(slot);
                }
            }
            return;
        }
        let worker = crate::memory::process_memory_mb().1 as f64;
        let target = br_contracts::hw_balance::ram_budget_now_mb(total, avail, worker);
        let current = f64::from(st.residency.budget_mb);
        let (low, calm) = streaks;
        if target < current * 0.9 {
            *low += 1;
            *calm = 0;
        } else if target > current * 1.1 {
            *calm += 1;
            *low = 0;
        } else {
            *low = 0;
            *calm = 0;
            return;
        }
        if *low < SHRINK_AFTER && *calm < GROW_AFTER {
            return;
        }
        *low = 0;
        *calm = 0;
        st.residency.budget_mb = target as u32;
        Log::info(&format!(
            "memory pressure: model budget {current:.0} -> {target:.0} MB (free {avail:.0} of {total:.0} MB, worker {worker:.0} MB)"
        ));
        for slot in st.eviction(0, Slot::Vad) {
            st.unload(slot);
        }
    }

    fn models_line_step(state: &Mutex<RealState>, now: Instant, last: &mut Option<Instant>) {
        if last.is_some_and(|t| now.saturating_duration_since(t) < MODELS_LOG_EVERY) {
            return;
        }
        let Ok(st) = state.try_lock() else {
            return;
        };
        *last = Some(now);
        Log::info(&st.models_line());
    }

    #[doc(hidden)]
    pub fn models_line_for_test(&self) -> String {
        self.state.lock().expect("real engine lock").models_line()
    }

    fn idle_residency_step(state: &Mutex<RealState>, now: Instant, last_diag: &mut Instant) {
        let Ok(st) = state.try_lock() else {
            return;
        };
        if !st.s.residency_enabled {
            return;
        }
        if Log::debug_enabled() && now.saturating_duration_since(*last_diag) >= Duration::from_secs(60)
        {
            *last_diag = now;
            let dev = br_contracts::usage::sample_gpu_memory(std::process::id()).log_tail();
            Log::debug(&format!("residency: {} {dev}", st.residency.summary()));
        }
    }

    pub fn preload(&self) -> Preload {
        self.state.lock().expect("real engine lock").preload
    }

    pub fn wait_preloaded(&self, timeout: Duration) -> bool {
        let st = self.state.lock().expect("real engine lock");
        let (st, _) = self
            .loaded
            .wait_timeout_while(st, timeout, |st| st.preload.pending())
            .expect("real engine lock");
        !st.preload.pending()
    }

    pub fn ocr_route(
        engine_setting: &str,
        paddle_ready: bool,
        paddle_loading: bool,
        windows_ocr: Option<bool>,
    ) -> OcrRoute {
        Self::ocr_route_for_power(engine_setting, false, paddle_ready, paddle_loading, windows_ocr)
    }

    pub fn ocr_route_for_power(
        engine_setting: &str,
        prefer_windows: bool,
        paddle_ready: bool,
        paddle_loading: bool,
        windows_ocr: Option<bool>,
    ) -> OcrRoute {
        if engine_setting == "windows" {
            OcrRoute::Windows
        } else if prefer_windows && windows_ocr != Some(false) {
            OcrRoute::WindowsForPower
        } else if paddle_ready || !paddle_loading {
            OcrRoute::Paddle
        } else {
            // PRIVACY: Windows OCR leaves out some lines without an error (B20: 4111 1111 1111 1111), so it must not stand in for the engine that redaction relies on.
            OcrRoute::WaitForPaddle
        }
    }

    pub fn windows_lacks_language(
        codes: &[String],
        paddle: &[String],
        supports: impl Fn(&str) -> bool,
    ) -> Option<String> {
        codes
            .iter()
            .find(|c| {
                let base = c.split('-').next().unwrap_or("").to_ascii_lowercase();
                !base.is_empty() && paddle.contains(&base) && !supports(c)
            })
            .cloned()
    }

    pub fn ner_device_setting(ocr_device: &str, inference_device: &str) -> &'static str {
        br_contracts::ner_models::device_setting(ocr_device, inference_device)
    }

    pub fn failed_devices(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("real engine lock")
            .failed_devices
            .iter()
            .cloned()
            .collect()
    }

    pub fn embedder_session_keys(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("real engine lock")
            .embedder
            .as_ref()
            .map(|e| e.session_keys().into_iter().collect())
            .unwrap_or_default()
    }

    pub fn bench_image() -> RgbImage {
        const W: i32 = 1280;
        const H: i32 = 720;
        let mut rgb = vec![0u8; (W * H * 3) as usize];
        for y in 0..H {
            for x in 0..W {
                let o = ((y * W + x) * 3) as usize;
                let grid = x % 64 == 0 || y % 48 == 0;
                let block = (x / 160 + y / 120) % 3 == 0;
                rgb[o] = if grid {
                    30
                } else if block {
                    220
                } else {
                    ((x * 255) / W) as u8
                };
                rgb[o + 1] = if grid {
                    30
                } else if block {
                    230
                } else {
                    ((y * 255) / H) as u8
                };
                rgb[o + 2] = if grid {
                    30
                } else if block {
                    240
                } else {
                    ((x + y) % 256) as u8
                };
            }
        }
        RgbImage {
            width: W,
            height: H,
            rgb,
        }
    }

    pub fn to_bench_device(
        o: &BenchOutcome,
        gpus: &[DeviceInfo],
        auto_gpu: Option<&DeviceInfo>,
    ) -> BenchDevice {
        let named =
            o.device.is_experimental() || (o.device.kind == DeviceKind::Gpu && gpus.len() > 1);
        BenchDevice {
            device: o.device.label().to_string(),
            ep: o.device.ep.clone(),
            ok: o.ok,
            image_ms: round_dp(o.image_ms, 1),
            text_ms: round_dp(o.text_ms, 1),
            cosine: if o.cosine.is_nan() {
                0.0
            } else {
                round_dp(o.cosine, 6)
            },
            error: o.error.clone(),
            model: Some(o.model.clone()),
            text_device: if o.split() {
                o.text_device.as_ref().map(|d| d.label().to_string())
            } else {
                None
            },
            compile_ms: if o.compile_cached || o.compile_ms <= 0.0 {
                None
            } else {
                Some(o.compile_ms.round_ties_even())
            },
            adapter: if named {
                Some(o.device.name.clone())
            } else {
                None
            },
            adapter_auto: named && auto_gpu.is_some_and(|a| a.id == o.device.id),
            mem_mb: o.mem_mb,
        }
    }
}

impl RealState {
    fn fresh(
        s: WorkerSettings,
        home: PathBuf,
        main: Option<Arc<dyn IInferenceBackend>>,
        cpu_ort: Option<Arc<dyn IInferenceBackend>>,
        probe_dml: bool,
    ) -> Self {
        let lite_edition = s.lite_edition;
        let by_hand = br_contracts::placement::models_set_by_hand(&s.ocr_device, &s.device, &s.nsfw_device);
        Self {
            s,
            home,
            main,
            cpu_ort,
            gpu_ort: None,
            adapters: None,
            dml: None,
            gpus: None,
            embedder: None,
            choice: None,
            nsfw: None,
            nsfw_head: None,
            vad: None,
            whisper: None,
            whisper_device: None,
            whisper_model: None,
            whisper_loading: Arc::new(Mutex::new(None)),
            pending_picks: Vec::new(),
            deferred_writes: None,
            amd_bench_kind: None,
            whisper_failed: None,
            ocr: None,
            win_ocr: None,
            ner: None,
            ner_missing_noted: false,
            probe_dml,
            failed_devices: HashSet::new(),
            run_failures: HashMap::new(),
            replan_model: None,
            preload: Preload::default(),
            preload_started: false,
            preload_trimmed: false,
            win_ocr_missing: false,
            win_ocr_lacks: None,
            power: Arc::new(PowerWatch::fixed(LaptopMode::default(), PowerState::default())),
            paddle_deferred: false,
            paddle_npu_failed: false,
            fallbacks: std::collections::BTreeMap::new(),
            fallback_gen: 0,
            whisper_fail_streak: 0,
            residency: Residency::for_edition(lite_edition),
            ocr_loaded_model: None,
            ocr_id_cache: None,
            ocr_fallback_logged: None,
            last_ocr_err: None,
            out: Vec::new(),
            ocr_precision_loaded: None,
            ner_precision_loaded: None,
            placement: br_contracts::Placement::default(),
            drop_on_return: Vec::new(),
            running: std::collections::BTreeMap::new(),
            report_seq: 0,
            reported_generation: 0,
            cards: None,
            runs: placed::RunBook::default(),
            by_hand,
            told_troubles: 0,
            tests: checks::TestBook::default(),
            moves: moving::MoveBook::default(),
        }
    }

    fn scratch(&self) -> Self {
        let mut s = Self::fresh(
            self.s.clone(),
            self.home.clone(),
            self.main.clone(),
            self.cpu_ort.clone(),
            self.probe_dml,
        );
        s.gpu_ort = self.gpu_ort.clone();
        s.adapters = self.adapters.clone();
        s.dml = self.dml;
        s.gpus = self.gpus.clone();
        s.failed_devices = self.failed_devices.clone();
        s.replan_model = self.replan_model.clone();
        s.ocr_fallback_logged = self.ocr_fallback_logged;
        s.last_ocr_err = self.last_ocr_err.clone();
        s.power = Arc::clone(&self.power);
        s.runs.on = self.runs.on;
        s.whisper_loading = Arc::clone(&self.whisper_loading);
        s.placement = self.placement.clone();
        s.tests = self.tests.clone();
        s
    }

    fn absorb(&mut self, o: &mut Self) {
        let mut absorbed: Option<Slot> = None;
        if self.tests.absorb(std::mem::take(&mut o.tests)) {
            self.report_seq += 1;
        }
        o.drop_moved_models(&self.placement);
        if self.main.is_none() {
            self.main = o.main.take();
        }
        if self.cpu_ort.is_none() {
            self.cpu_ort = o.cpu_ort.take();
        }
        if self.gpu_ort.is_none() {
            self.gpu_ort = o.gpu_ort.take();
        }
        if self.adapters.is_none() {
            self.adapters = o.adapters.take();
        }
        if self.dml.is_none() {
            self.dml = o.dml;
        }
        if self.gpus.is_none() {
            self.gpus = o.gpus.take();
        }
        if self.ocr.is_none() && o.ocr.is_some() {
            self.ocr = o.ocr.take();
            if self.ocr.is_some() {
                self.residency
                    .loaded(Slot::Ocr, Residency::estimate_mb(Slot::Ocr), Instant::now());
                absorbed = Some(Slot::Ocr);
            }
            self.ocr_loaded_model = o.ocr_loaded_model.take();
            self.ocr_precision_loaded = o.ocr_precision_loaded.take();
        }
        self.ocr_fallback_logged = o.ocr_fallback_logged;
        self.last_ocr_err = o.last_ocr_err.take();
        if self.embedder.is_none()
            && let Some(e) = o.embedder.take()
        {
            let has_v = e.has_vision();
            self.embedder = Some(e);
            self.choice = o.choice.take();
            self.replan_model = o.replan_model.take();
            self.nsfw_head = o.nsfw_head.take();
            let now = Instant::now();
            self.residency
                .loaded(Slot::TextTower, Residency::estimate_mb(Slot::TextTower), now);
            absorbed = Some(Slot::TextTower);
            if has_v {
                self.residency
                    .loaded(Slot::VisionTower, Residency::estimate_mb(Slot::VisionTower), now);
            }
        }
        if self.nsfw.is_none() {
            self.nsfw = o.nsfw.take();
            if self.nsfw.is_some() {
                self.residency
                    .loaded(Slot::Nsfw, Residency::estimate_mb(Slot::Nsfw), Instant::now());
                absorbed = Some(Slot::Nsfw);
            }
        }
        if self.whisper.is_none()
            && let Some(w) = o.whisper.take()
        {
            self.whisper = Some(w);
            self.whisper_device = o.whisper_device.take();
            self.whisper_model = o.whisper_model.take();
            self.residency.loaded(
                Slot::Whisper,
                Residency::estimate_mb(Slot::Whisper),
                Instant::now(),
            );
            absorbed = Some(Slot::Whisper);
        }
        self.paddle_npu_failed |= o.paddle_npu_failed;
        if let Some(in_use) = absorbed {
            self.evict_over_budget(in_use);
        }
    }

    fn preload_plan(
        &mut self,
        missing: &[String],
        windows_reads: bool,
        _image_models_off: bool,
    ) -> Vec<PreloadStep> {
        let mut steps = Vec::new();
        if self.s.ocr_enabled
            && self.s.ocr_engine != "windows"
            && !windows_reads
            && !missing.iter().any(|m| m == ModelCatalog::OCR)
            && self.ocr.is_none()
        {
            steps.push(PreloadStep::Ocr);
        }
        if self.embedder.is_none()
            && (ModelCatalog::load_embedder_for(&self.s.model_dir, self.s.lite_edition).is_some()
                || ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP).is_some())
        {
            steps.push(PreloadStep::Embedder);
        }
        let head_avail = self.head_available();
        let eff_level = br_contracts::nsfw::effective_level(&self.s.nsfw_level, head_avail);
        if self.s.nsfw_filter
            && matches!(eff_level, "balanced" | "strongest")
            && self.nsfw.is_none()
            && ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER).is_some()
        {
            steps.push(PreloadStep::Nsfw);
        }
        steps
    }

    fn effective_text_only(&mut self) -> bool {
        self.s.lite_edition
            || self.image_models_off()
            || (self.s.embedding_model == "text"
                && ModelCatalog::load_embedder_for(&self.s.model_dir, true).is_some())
    }

    fn resolve_models(&self) -> (Option<ModelManifest>, Option<ModelManifest>, bool) {
        let auto_pair = |dir: &Path, lite: bool| {
            let primary = ModelCatalog::load_embedder_for(dir, lite);
            let fallback = if primary.as_ref().is_some_and(ModelManifest::is_text_only) {
                None
            } else {
                ModelCatalog::load(dir, ModelCatalog::SIGLIP)
            };
            (primary, fallback)
        };
        if self.s.lite_edition {
            let (p, f) = auto_pair(&self.s.model_dir, true);
            return (p, f, false);
        }
        match self.s.embedding_model.as_str() {
            "betterrecall" => {
                if let Some(m) = ModelCatalog::load(&self.s.model_dir, ModelCatalog::EMBEDDING_GEMMA)
                {
                    (Some(m), None, false)
                } else {
                    let (p, f) = auto_pair(&self.s.model_dir, false);
                    (p, f, true)
                }
            }
            "siglip2" => {
                if let Some(m) = ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP) {
                    (Some(m), None, false)
                } else {
                    let (p, f) = auto_pair(&self.s.model_dir, false);
                    (p, f, true)
                }
            }
            "text" => {
                if let Some(m) = ModelCatalog::load_embedder_for(&self.s.model_dir, true) {
                    (Some(m), None, false)
                } else {
                    let (p, f) = auto_pair(&self.s.model_dir, false);
                    (p, f, true)
                }
            }
            _ => {
                let (p, f) = auto_pair(&self.s.model_dir, false);
                (p, f, false)
            }
        }
    }

    fn expected_family(&self) -> Option<String> {
        let (primary, fallback, _) = self.resolve_models();
        let m = match (primary, fallback) {
            (Some(m), None) | (None, Some(m)) => m,
            _ => return None,
        };
        if m.is_text_only() {
            Some("text".to_string())
        } else {
            br_contracts::embedding_models::family_of_component(&m.name).map(str::to_string)
        }
    }

    fn expected_embedder(&mut self) -> Option<ExpectedEmbedder> {
        let (primary, fallback, key) = self.models().ok()?;
        if let Some(cached) = DeviceCache::read(&DataPaths::device_cache(&self.home), &key)
            && let Some(cc) = cached.chosen
        {
            let m = if cc.model == ModelCatalog::SIGLIP {
                fallback.as_ref()
            } else {
                primary.as_ref()
            }?;
            return Some(ExpectedEmbedder::of(m, Some(cc.ep)));
        }
        match (primary, fallback) {
            (Some(m), None) | (None, Some(m)) => Some(ExpectedEmbedder::of(&m, None)),
            _ => None,
        }
    }

    fn windows_ocr_state(&self) -> Option<bool> {
        if self.win_ocr.is_some() {
            Some(true)
        } else if self.win_ocr_missing {
            Some(false)
        } else {
            None
        }
    }

    fn has_npu(&mut self) -> bool {
        self.main_backend()
            .map(|b| b.devices().iter().any(|d| d.kind == DeviceKind::Npu))
            .unwrap_or(false)
    }

    fn embedder_setting(&mut self) -> String {
        if self.s.runtime != "auto" {
            return self.s.device.clone();
        }
        let plan = self.power.plan();
        let npu = self.has_npu();
        plan.embedder_device(&self.s.device, npu).to_string()
    }

    fn image_models_off(&mut self) -> bool {
        self.power.plan().image_models_npu_only && !self.has_npu()
    }

    fn ocr_prefers_windows(&mut self) -> bool {
        if !self.s.ocr_enabled || self.s.ocr_engine == "windows" || self.s.ocr_device != "auto" {
            return false;
        }
        let plan = self.power.plan();
        let refused = self.runs.on && self.tests.is_bad(br_contracts::model_pick::KIND_OCR, &br_contracts::DeviceId::npu());
        let failed = self.paddle_npu_failed || refused;
        let wants = plan.paddle_npu_only && (failed || !self.has_npu());
        let windows = wants && !self.windows_ocr_lacks_language();
        if windows && failed {
            self.fallback_on(
                "ocr-windows",
                "Windows OCR stands in for BetterRecall OCR after NPU failures".to_string(),
                None,
                RUN_FAILURES_BEFORE_REPLAN as u32,
            );
        } else {
            self.fallback_off("ocr-windows");
        }
        windows
    }

    fn windows_ocr_lacks_language(&mut self) -> bool {
        if let Some(v) = self.win_ocr_lacks {
            return v;
        }
        let codes = self.ocr_language_codes();
        let in_use = self.ocr_model_in_use();
        let paddle: Vec<String> = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR)
            .and_then(|m| m.ocr.clone())
            .map(|o| {
                let own = |r: &&OcrRecSpec| r.model.is_empty() || r.model == in_use.manifest_model();
                o.rec.iter().filter(own).flat_map(|r| r.languages.clone()).collect()
            })
            .unwrap_or_default();
        let lacks = RealEngine::windows_lacks_language(&codes, &paddle, WindowsOcr::supports);
        if let Some(code) = lacks.as_ref() {
            Log::info(&format!(
                "ocr: Windows OCR has no {code} pack here; BetterRecall OCR keeps reading in laptop mode"
            ));
        }
        self.win_ocr_lacks = Some(lacks.is_some());
        lacks.is_some()
    }

    fn missing(&self) -> Vec<String> {
        let mut m = Vec::new();
        if self.s.lite_edition || ModelCatalog::text_only_for(&self.s.model_dir, self.s.lite_edition) {
            if self.s.lite_edition && ModelCatalog::load_embedder_for(&self.s.model_dir, true).is_none() {
                m.push(ModelCatalog::EMBEDDING_GEMMA_LITE.to_string());
            }
            if ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR).is_none() {
                m.push(ModelCatalog::OCR.to_string());
            }
            if self.s.nsfw_filter
                && ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER).is_none()
            {
                m.push(ModelCatalog::NSFW_FILTER.to_string());
            }
            return m;
        }
        if ModelCatalog::load(&self.s.model_dir, ModelCatalog::EMBEDDING_GEMMA).is_none() {
            m.push(ModelCatalog::EMBEDDING_GEMMA.to_string());
        }
        if ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP).is_none() {
            m.push(ModelCatalog::SIGLIP.to_string());
        }
        if !ModelCatalog::whisper_present(&self.s.model_dir) {
            m.push(ModelCatalog::WHISPER.to_string());
        }
        if ModelCatalog::vad_path(&self.s.model_dir).is_none() {
            m.push(ModelCatalog::VAD.to_string());
        }
        if ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER).is_none() {
            m.push(ModelCatalog::NSFW_FILTER.to_string());
        }
        if ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR).is_none() {
            m.push(ModelCatalog::OCR.to_string());
        }
        if ModelCatalog::load(&self.s.model_dir, ModelCatalog::NER).is_none() {
            m.push(ModelCatalog::NER.to_string());
        }
        let req_missing = match self.s.embedding_model.as_str() {
            "betterrecall"
                if ModelCatalog::load(&self.s.model_dir, ModelCatalog::EMBEDDING_GEMMA).is_none() =>
            {
                Some(ModelCatalog::EMBEDDING_GEMMA)
            }
            "siglip2" if ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP).is_none() => {
                Some(ModelCatalog::SIGLIP)
            }
            "text" if ModelCatalog::load_embedder_for(&self.s.model_dir, true).is_none() => {
                Some(ModelCatalog::EMBEDDING_GEMMA_LITE)
            }
            _ => None,
        };
        if let Some(comp) = req_missing
            && !m.iter().any(|x| x == comp)
        {
            m.push(comp.to_string());
        }
        m
    }

    fn models(
        &mut self,
    ) -> Result<(Option<ModelManifest>, Option<ModelManifest>, DeviceCacheKey), WorkerError> {
        let (primary, fallback, fell_back) = self.resolve_models();
        if primary.is_none() && fallback.is_none() {
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::EMBEDDING_GEMMA.to_string(),
            ));
        }
        if fell_back && self.s.embedding_model != "auto" {
            let actual = primary
                .as_ref()
                .or(fallback.as_ref())
                .map(|m| m.name.as_str())
                .unwrap_or("none");
            Log::warn(&format!(
                "embedding model {} not installed; using {actual}",
                self.s.embedding_model
            ));
        }
        let eff_family = if fell_back {
            "auto".to_string()
        } else {
            self.s.embedding_model.clone()
        };
        let embedder_setting = self.embedder_setting();
        let b = self.main_backend()?;
        let model_hash = format!(
            "{}+{}",
            primary.as_ref().map(|m| m.hash.as_str()).unwrap_or("none"),
            fallback.as_ref().map(|m| m.hash.as_str()).unwrap_or("none")
        );
        let key = DeviceCacheKey {
            runtime: b.name().to_string(),
            runtime_version: b.version().to_string(),
            npu_driver: b.npu_driver_version().to_string(),
            model_hash,
            setting: amd_tagged(
                DeviceCacheKey::setting_of_full(
                    &embedder_setting,
                    &self.s.gpu_adapter,
                    &self.s.embedding_precision,
                    &eff_family,
                    &self.s.runtime,
                ),
                self.s.amd_experimental,
            ),
            image_tokens: self.s.image_tokens,
            policy: DeviceCacheKey::POLICY_VERSION,
        };
        Ok((primary, fallback, key))
    }

    fn load_chosen_embedder(
        &mut self,
        c: &BenchOutcome,
        primary: Option<&ModelManifest>,
        fallback: Option<&ModelManifest>,
        key: &DeviceCacheKey,
    ) -> Option<Embedder> {
        let m = [primary, fallback].into_iter().flatten().find(|m| m.name == c.model)?.clone();
        let text_dev = c.text_device.clone().unwrap_or_else(|| c.device.clone());
        let started = Instant::now();
        let res = (|| -> Result<Embedder, WorkerError> {
            let backend = self.embedder_backend(&c.device, m.is_text_only(), c.precision.as_deref())?;
            let mut e = Embedder::with_precision(
                backend,
                c.device.clone(),
                m.clone(),
                self.s.image_tokens,
                Some(self.compiled_dir(&m, key)),
                Some(text_dev),
                c.precision.clone(),
            )?;
            e.load_all(true, true)?;
            Ok(e)
        })();
        crate::memory::log_step("load_chosen_embedder");
        match res {
            Ok(e) => {
                Log::info(&format!(
                    "bench winner {} {} loaded in {} ms",
                    c.model,
                    c.device.label(),
                    started.elapsed().as_millis()
                ));
                Some(e)
            }
            Err(ex) => {
                Log::warn(&format!(
                    "bench winner {} {} failed to load: {}",
                    c.model,
                    c.device.label(),
                    ex.wire_message()
                ));
                None
            }
        }
    }

    fn compiled_dir(&self, m: &ModelManifest, key: &DeviceCacheKey) -> PathBuf {
        let gpu_drv = self
            .main
            .as_ref()
            .map(|b| b.gpu_driver_version())
            .unwrap_or("");
        let driver = if gpu_drv.is_empty() {
            key.npu_driver.clone()
        } else if key.npu_driver.is_empty() {
            format!("gpu={gpu_drv}")
        } else {
            format!("{}|gpu={gpu_drv}", key.npu_driver)
        };
        let sub_key = DeviceCacheKey {
            runtime: key.runtime.clone(),
            runtime_version: key.runtime_version.clone(),
            npu_driver: driver,
            model_hash: m.hash.clone(),
            setting: String::new(),
            image_tokens: 0,
            policy: 0,
        };
        DeviceCache::compiled_dir(
            &DataPaths::compiled_cache(&self.home),
            &m.name,
            &sub_key.compiled_id(),
        )
    }

    fn mark_vision_tower(&mut self) -> bool {
        if !self.s.residency_enabled || self.residency.has(Slot::VisionTower) {
            return false;
        }
        self.make_room_for(Slot::VisionTower);
        self.residency.loaded(
            Slot::VisionTower,
            Residency::estimate_mb(Slot::VisionTower),
            Instant::now(),
        );
        true
    }

    fn has_one_limit(&self) -> bool {
        self.runs.on && self.placement.memory_limit_mb.is_some()
    }

    fn eviction(&self, need_mb: u32, in_use: Slot) -> Vec<Slot> {
        if self.has_one_limit() {
            return Vec::new();
        }
        let mut busy = self.out.clone();
        busy.push(in_use);
        self.residency.make_room_except(need_mb, &busy)
    }

    fn bench_isolated<T>(&mut self, bench: impl FnOnce(&mut Self) -> T) -> T {
        let failed = self.failed_devices.clone();
        let runs = self.run_failures.clone();
        let out = bench(self);
        self.failed_devices = failed;
        self.run_failures = runs;
        out
    }

    fn make_room_for(&mut self, slot: Slot) {
        if !self.s.residency_enabled {
            return;
        }
        let evict = self.eviction(Residency::estimate_mb(slot), slot);
        for s in evict {
            self.unload(s);
        }
    }

    fn evict_over_budget(&mut self, in_use: Slot) {
        if !self.s.residency_enabled {
            return;
        }
        for slot in self.eviction(0, in_use) {
            self.unload(slot);
        }
    }

    fn write_or_defer(&mut self, write: Box<dyn FnOnce() + Send>) {
        match self.deferred_writes.as_mut() {
            Some(list) => list.push(write),
            None => write(),
        }
    }

    fn record_amd_checked(&mut self, kind: &'static str, model_hash: &str, passed: Vec<String>) {
        let path = DataPaths::amd_checked(&self.home);
        let hash = model_hash.to_string();
        self.write_or_defer(Box::new(move || {
            if let Err(e) = crate::inference::amd_checked::AmdChecked::record(&path, kind, &hash, passed) {
                Log::warn(&format!("amd-checked.json write failed: {}", e.kind()));
            }
        }));
    }

    fn record_used(&mut self, m: &ModelManifest, files: &[&str]) {
        let m = m.clone();
        let files: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
        self.write_or_defer(Box::new(move || {
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            crate::models::needs::used(&m, &refs);
        }));
    }

    fn note_residency_load(&mut self, slot: Slot, priv_before: i64) {
        if !self.s.residency_enabled {
            return;
        }
        let (_, priv_after) = crate::memory::process_memory_mb();
        let delta = (priv_after - priv_before).max(0) as u32;
        let cost = if delta > 0 {
            delta
        } else {
            Residency::estimate_mb(slot)
        };
        self.residency.loaded(slot, cost, Instant::now());
    }

    fn unload(&mut self, slot: Slot) {
        if self.out.contains(&slot) {
            return;
        }
        match slot {
            Slot::TextTower => {}
            Slot::VisionTower => {
                if let Some(ref mut e) = self.embedder {
                    e.drop_vision();
                }
            }
            Slot::Nsfw => {
                self.nsfw = None;
            }
            Slot::Ocr => {
                self.ocr = None;
                self.ocr_loaded_model = None;
            }
            Slot::Ner => {
                self.ner = None;
            }
            Slot::Whisper => {
                self.whisper = None;
                self.whisper_device = None;
                self.whisper_model = None;
            }
            Slot::Vad => {
                self.vad = None;
            }
        }
        self.residency.unloaded(slot);
        let label = slot.label();
        crate::memory::log_step(&format!("unload_{label}"));
        crate::memory::trim_working_set(&format!("unload {label}"));
    }

    fn load_embedder(&mut self) -> Result<(), WorkerError> {
        if self.embedder.is_none() {
            let (_, p0) = crate::memory::process_memory_mb();
            if self.s.residency_enabled {
                let vision = if self.effective_text_only() {
                    0
                } else {
                    Residency::estimate_mb(Slot::VisionTower)
                };
                let need = Residency::estimate_mb(Slot::TextTower) + vision;
                for s in self.eviction(need, Slot::TextTower) {
                    self.unload(s);
                }
            }
            self.select_device(false)?;
            if self.s.residency_enabled {
                let (_, p1) = crate::memory::process_memory_mb();
                let delta = (p1 - p0).max(0) as u32;
                let vision = if self.embedder.as_ref().is_some_and(Embedder::has_vision) {
                    Residency::estimate_mb(Slot::VisionTower)
                } else {
                    0
                };
                let text = if delta > 0 {
                    delta.saturating_sub(vision).max(1)
                } else {
                    Residency::estimate_mb(Slot::TextTower)
                };
                let now = Instant::now();
                self.residency.loaded(Slot::TextTower, text, now);
                if vision > 0 {
                    self.residency.loaded(Slot::VisionTower, vision, now);
                }
            }
        }
        self.ensure_nsfw_head();
        Ok(())
    }

    fn head_available(&mut self) -> bool {
        if self.effective_text_only() {
            return false;
        }
        if let Some(ref e) = self.embedder {
            return e.has_vision() && e.manifest.nsfw_head.is_some();
        }
        if self.s.embedding_model == "siglip2"
            && ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP).is_some()
        {
            return false;
        }
        ModelCatalog::load_embedder_for(&self.s.model_dir, false)
            .is_some_and(|m| !m.is_text_only() && m.nsfw_head.is_some())
    }

    fn is_betterrecall_vision(&mut self) -> bool {
        if self.effective_text_only() {
            return false;
        }
        if let Some(ref e) = self.embedder {
            return e.has_vision() && e.manifest.name != ModelCatalog::SIGLIP;
        }
        if self.s.embedding_model == "siglip2"
            && ModelCatalog::load(&self.s.model_dir, ModelCatalog::SIGLIP).is_some()
        {
            return false;
        }
        ModelCatalog::load_embedder_for(&self.s.model_dir, false)
            .is_some_and(|m| !m.is_text_only() && m.name != ModelCatalog::SIGLIP)
    }

    fn ensure_nsfw_head(&mut self) {
        let Some(ref emb) = self.embedder else {
            self.nsfw_head = None;
            return;
        };
        if !emb.has_vision() || emb.manifest.nsfw_head.is_none() {
            self.nsfw_head = None;
            return;
        }
        let want_prec = emb.precision.clone();
        if let Some(ref cur) = self.nsfw_head
            && cur.manifest_hash == emb.manifest.hash
            && want_prec.as_deref().is_none_or(|p| p == cur.build)
        {
            return;
        }
        let manifest = emb.manifest.clone();
        let cpu = match self.cpu_ort_backend() {
            Ok(c) => c,
            Err(e) => {
                Log::warn(&format!(
                    "nsfw head cpu backend unavailable: {}",
                    e.wire_message()
                ));
                self.nsfw_head = None;
                return;
            }
        };
        match NsfwHead::load(cpu.as_ref(), &manifest, want_prec.as_deref()) {
            Ok(Some(h)) => {
                Log::info(&format!("nsfw head [{}] loaded on CPU", h.build));
                self.nsfw_head = Some(h);
            }
            Ok(None) => self.nsfw_head = None,
            Err(e) => {
                Log::warn(&format!("nsfw head not loaded: {}", e.wire_message()));
                self.nsfw_head = None;
            }
        }
    }

    fn without_failed(&self, devices: &[DeviceInfo]) -> Vec<DeviceInfo> {
        devices
            .iter()
            .filter(|d| !self.failed_devices.contains(&d.id))
            .cloned()
            .collect()
    }

    fn ocr_model_in_use(&mut self) -> OcrModel {
        if let Some(m) = self.ocr_loaded_model {
            return m;
        }
        let pick = if self.s.ocr_model.trim() == "auto" { self.ocr_pick() } else { None };
        let (want, ..) = br_contracts::ocr_models::apply_pick(
            &self.s.ocr_model,
            &self.s.ocr_precision,
            &self.s.ocr_device,
            pick.as_ref(),
        );
        OcrModel::resolve(&want, self.s.lite_edition)
    }

    fn whisper_cache_dir(&self, main: &dyn IInferenceBackend, comp: &str, model_dir: &Path) -> PathBuf {
        let key = DeviceCacheKey {
            runtime: main.name().to_string(),
            runtime_version: main.version().to_string(),
            npu_driver: main.npu_driver_version().to_string(),
            model_hash: folder_hash(model_dir),
            setting: String::new(),
            image_tokens: 0,
            policy: 0,
        }
        .compiled_id();
        DeviceCache::compiled_dir(&DataPaths::compiled_cache(&self.home), comp, &key)
    }

    fn whisper_models_hash(&self, installed: &[WhisperModel]) -> String {
        installed
            .iter()
            .map(|m| folder_hash(&ModelCatalog::dir(&self.s.model_dir, m.component_id())))
            .collect::<Vec<_>>()
            .join("+")
    }

    fn run_ner(&mut self, texts: &[String]) -> Result<Vec<Option<Vec<OcrEntity>>>, WorkerError> {
        for attempt in 0..2 {
            self.ensure_ner()?;
            self.residency.touch(Slot::Ner, Instant::now());
            let dev = self.ner.as_ref().expect("ner").device().clone();
            let dev_label = NsfwDevicePlan::label(&dev);
            let (res, ms) = run_timed("ner", ModelCatalog::NER, &dev_label, || {
                self.ner.as_ref().expect("ner").find(texts)
            });
            match res {
                Ok(ents) => {
                    self.run_failures.remove("ner");
                    let first = !std::mem::replace(&mut self.ner.as_mut().expect("ner").ran, true);
                    self.count_run(KIND_NER, ms, first, 0);
                    return Ok(ents);
                }
                Err(e @ WorkerError::DeviceFailed(_)) if attempt == 0 && dev.kind != DeviceKind::Cpu => {
                    self.run_failures.insert("ner".to_string(), RUN_FAILURES_BEFORE_REPLAN - 1);
                    let _ = self.record_failure("ner", e, &[dev]);
                }
                Err(e) => return Err(self.record_failure("ner", e, &[dev])),
            }
        }
        unreachable!("the second attempt always returns")
    }

    fn whisper_loading_label(&self) -> String {
        self.whisper_model
            .map(WhisperModel::component_id)
            .or_else(|| *self.whisper_loading.lock().unwrap_or_else(|e| e.into_inner()))
            .or_else(|| {
                WhisperModel::from_setting(&self.s.whisper_model)
                    .filter(|m| WhisperModel::installed(&self.s.model_dir).contains(m))
                    .map(WhisperModel::component_id)
            })
            .unwrap_or(WHISPER_LOADING)
            .to_string()
    }

    fn fallback_on(&mut self, id: &str, fallback: String, device: Option<String>, failures: u32) {
        if let Some(f) = self.fallbacks.get_mut(id) {
            if f.fallback != fallback || f.device != device {
                f.fallback = fallback;
                f.device = device;
                f.failures = failures;
                self.fallback_gen += 1;
            }
            return;
        }
        Log::warn(&format!(
            "fallback start: {id} | {fallback} | device {} | {failures} failures",
            device.as_deref().unwrap_or("-")
        ));
        self.fallbacks.insert(
            id.to_string(),
            br_contracts::ActiveFallback {
                id: id.to_string(),
                component: id.to_string(),
                fallback,
                device,
                failures,
                since_unix_ms: chrono::Utc::now().timestamp_millis(),
            },
        );
        self.fallback_gen += 1;
    }

    fn fallback_off(&mut self, id: &str) {
        if let Some(f) = self.fallbacks.remove(id) {
            let secs = (chrono::Utc::now().timestamp_millis() - f.since_unix_ms).max(0) / 1000;
            Log::info(&format!("fallback end: {id} after {secs} s"));
            self.fallback_gen += 1;
        }
    }

    fn sync_device_fallbacks(&mut self) {
        let stale: Vec<String> = self
            .fallbacks
            .values()
            .filter(|f| f.id.starts_with("device-"))
            .filter(|f| {
                !f.device
                    .as_deref()
                    .unwrap_or("")
                    .split('+')
                    .any(|d| self.failed_devices.contains(d))
            })
            .map(|f| f.id.clone())
            .collect();
        for id in stale {
            self.fallback_off(&id);
        }
    }

    fn record_failure(&mut self, component: &str, err: WorkerError, devices: &[DeviceInfo]) -> WorkerError {
        if let WorkerError::DeviceFailed(ref detail) = err {
            self.count_failure(component);
            self.leave_reset_card(component, devices);
            let n = self.run_failures.get(component).copied().unwrap_or(0) + 1;
            if n < RUN_FAILURES_BEFORE_REPLAN {
                self.run_failures.insert(component.to_string(), n);
                return err;
            }
            self.run_failures.remove(component);
            let mut ids = Vec::new();
            for d in devices {
                if d.kind != DeviceKind::Cpu {
                    if self.runs.on {
                        self.out_for_model(component, d, detail);
                    } else {
                        self.failed_devices.insert(d.id.clone());
                    }
                }
                if !ids.contains(&d.id) {
                    ids.push(d.id.clone());
                }
            }
            Log::warn(&format!(
                "{component} failed {n} times in a row on {} ({}); unloaded, the next request picks another device",
                ids.join("+"),
                WorkerErrors::clean(detail)
            ));
            let moved: Vec<String> = devices
                .iter()
                .filter(|d| d.kind != DeviceKind::Cpu)
                .map(|d| d.id.clone())
                .collect();
            let told_by_agent = self.runs.on && devices.iter().any(|d| self.device_id(d).is_amd_card());
            if !moved.is_empty() && !told_by_agent {
                self.fallback_on(
                    &format!("device-{component}"),
                    format!("{component} moved off {}", moved.join("+")),
                    Some(moved.join("+")),
                    n as u32,
                );
            }
            match component {
                "embedder" => self.drop_embedder(),
                "nsfw" => self.unload(Slot::Nsfw),
                "ocr" => self.unload(Slot::Ocr),
                "ner" => self.unload(Slot::Ner),
                "whisper" => {
                    if !self.out.contains(&Slot::Whisper)
                        && self.whisper_device.as_ref().is_some_and(|d| d.kind != DeviceKind::Cpu)
                        && let Some(w) = self.whisper.take()
                    {
                        std::mem::forget(w);
                        self.residency.forgotten(Slot::Whisper);
                        Log::warn(
                            "whisper: the failed graphics pipeline is kept in memory until the worker restarts (freeing it after a device error ends the worker)",
                        );
                    }
                    self.unload(Slot::Whisper)
                }
                _ => {}
            }
        }
        err
    }

    fn drop_embedder(&mut self) {
        if let Some(ref c) = self.choice {
            self.replan_model = Some(c.model.clone());
        }
        self.embedder = None;
        self.choice = None;
        self.residency.unloaded(Slot::TextTower);
        self.residency.unloaded(Slot::VisionTower);
        if self.nsfw_head.take().is_some() {
            crate::memory::log_step("drop_nsfw_head");
        }
        crate::memory::log_step("drop_embedder");
        crate::memory::trim_working_set("drop embedder");
    }
}

impl RealEngine {
    fn paddle_read<'g>(
        &'g self,
        mut st: MutexGuard<'g, RealState>,
        rgb: &RgbImage,
    ) -> (MutexGuard<'g, RealState>, Result<Vec<OcrLine>, WorkerError>) {
        st = self.wait_slot_back(st, Slot::Ocr);
        if st.out.contains(&Slot::Ocr) {
            return (st, Err(WorkerError::Loading(ModelCatalog::OCR.to_string())));
        }
        if let Err(e) = st.ensure_ocr() {
            return (st, Err(e));
        }
        st.residency.touch(Slot::Ocr, Instant::now());
        let Some(mut ocr) = st.ocr.take() else {
            return (st, Err(WorkerError::Loading(ModelCatalog::OCR.to_string())));
        };
        st.out.push(Slot::Ocr);
        drop(st);
        let dev = ocr.device.clone();
        let dev_label = NsfwDevicePlan::label(&dev);
        let (res, ms) = {
            let _turn = self.devices.enter(DeviceGate::key(&dev), true);
            run_timed("ocr", ModelCatalog::OCR, &dev_label, || ocr.read(rgb))
        };
        let first = !ocr.ran;
        ocr.ran |= res.is_ok();
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Ocr);
        self.slot_back.notify_all();
        if st.keep_returned(Slot::Ocr) && st.ocr.is_none() {
            st.ocr = Some(ocr);
        }
        let res = match res {
            Ok(lines) => {
                st.run_failures.remove("ocr");
                st.count_run(KIND_OCR, ms, first, 0);
                Ok(lines)
            }
            Err(e) => Err(st.record_failure("ocr", e, &[dev])),
        };
        st.evict_over_budget(Slot::Ocr);
        (st, res)
    }

    // PRIVACY: true means blocked; every failure is an error, and a filter that is checked out is waited for, never skipped.
    fn run_cnn_gate<'g>(
        &'g self,
        st: MutexGuard<'g, RealState>,
        rgb: &RgbImage,
        scores: &mut NsfwScores,
    ) -> (MutexGuard<'g, RealState>, Result<bool, WorkerError>) {
        let mut st = self.wait_slot_back(st, Slot::Nsfw);
        if st.preload.nsfw {
            return (st, Err(WorkerError::Loading(NSFW_LOADING.to_string())));
        }
        if let Err(e) = st.ensure_nsfw() {
            return (st, Err(e));
        }
        st.residency.touch(Slot::Nsfw, Instant::now());
        let Some(mut gate) = st.nsfw.take() else {
            return (st, Err(WorkerError::Loading(NSFW_LOADING.to_string())));
        };
        st.out.push(Slot::Nsfw);
        drop(st);
        let dev = gate.device.clone();
        let label = gate.device_label.clone();
        let (res, ms) = {
            let _turn = self.devices.enter(DeviceGate::key(&dev), false);
            run_timed("nsfw_filter", ModelCatalog::NSFW_FILTER, &label, || gate.filter.score(rgb))
        };
        let first = !gate.filter.ran;
        gate.filter.ran |= res.is_ok();
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Nsfw);
        if st.keep_returned(Slot::Nsfw) && st.nsfw.is_none() {
            st.nsfw = Some(gate);
        }
        self.slot_back.notify_all();
        let res = match res {
            Ok(s) => {
                st.run_failures.remove("nsfw");
                st.count_run(KIND_NSFW, ms, first, 0);
                scores.filter_nsfw = Some(round_dp(s.nsfw, 3));
                scores.filter_border = Some(round_dp(s.border, 3));
                Ok(s.blocked)
            }
            Err(e) => Err(st.record_failure("nsfw", e, &[dev])),
        };
        st.evict_over_budget(Slot::Nsfw);
        (st, res)
    }

    fn embedder_ready<'g>(
        &'g self,
        st: MutexGuard<'g, RealState>,
        nsfw: bool,
    ) -> (MutexGuard<'g, RealState>, Result<(), WorkerError>) {
        let mut st = self.wait_slot_back(st, Slot::TextTower);
        let mut res = st.ensure_embedder();
        if res.is_ok() && nsfw {
            res = st.refuse_if_head_missing();
        }
        (st, res)
    }

    fn cnn_gate_after_fallback<'g>(
        &'g self,
        mut st: MutexGuard<'g, RealState>,
        pre_level: &str,
        rgb: &RgbImage,
        scores: &mut NsfwScores,
    ) -> (MutexGuard<'g, RealState>, Result<Option<&'static str>, WorkerError>) {
        let head = st.head_available();
        let level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head);
        if !br_contracts::nsfw::filter_needed_after_load(pre_level, level) {
            return (st, Ok(None));
        }
        let (st, blocked) = self.run_cnn_gate(st, rgb, scores);
        match blocked {
            Ok(true) => (st, Ok(Some(level))),
            Ok(false) => {
                let (st, ready) = self.embedder_ready(st, true);
                (st, ready.map(|()| None))
            }
            Err(e) => (st, Err(e)),
        }
    }

    fn run_embedder<'g, T>(
        &'g self,
        mut st: MutexGuard<'g, RealState>,
        image: bool,
        run: impl FnOnce(&mut Embedder) -> Result<T, WorkerError>,
    ) -> (MutexGuard<'g, RealState>, Result<T, WorkerError>) {
        let vision_marked = image && st.mark_vision_tower();
        let (op, slot) = if image { ("embed_image", Slot::VisionTower) } else { ("embed_text", Slot::TextTower) };
        st.residency.touch(slot, Instant::now());
        let Some(mut emb) = st.embedder.take() else {
            return (st, Err(WorkerError::Loading(EMBEDDER_LOADING.to_string())));
        };
        st.out.extend([Slot::TextTower, Slot::VisionTower]);
        drop(st);
        let devs = [emb.device.clone(), emb.text_device.clone()];
        let model_id = if Log::debug_enabled() {
            emb.manifest.id.clone()
        } else {
            String::new()
        };
        let (res, ms) = {
            let _turn = image.then(|| self.devices.enter(DeviceGate::key(&devs[0]), false));
            let label = devs[usize::from(!image)].label();
            run_timed(op, &model_id, label, || run(&mut emb))
        };
        let ran = if image { &mut emb.image_ran } else { &mut emb.text_ran };
        let first = !*ran;
        *ran |= res.is_ok();
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| !matches!(s, Slot::TextTower | Slot::VisionTower));
        if st.keep_returned(Slot::TextTower) && st.embedder.is_none() {
            st.embedder = Some(emb);
        }
        self.slot_back.notify_all();
        let res = match res {
            Ok(v) => {
                st.run_failures.remove("embedder");
                st.count_run(if image { KIND_EMBEDDER } else { RUNS_SEARCH_TEXT }, ms, first, 0);
                Ok(v)
            }
            Err(e) => {
                if vision_marked {
                    st.residency.unloaded(Slot::VisionTower);
                }
                Err(st.record_failure("embedder", e, &devs))
            }
        };
        st.evict_over_budget(slot);
        (st, res)
    }

    fn run_image_embedder<'g>(
        &'g self,
        st: MutexGuard<'g, RealState>,
        rgb: &RgbImage,
    ) -> (MutexGuard<'g, RealState>, Result<ImageVector, WorkerError>) {
        self.run_embedder(st, true, |emb| {
            let tokens = emb.image_tokens();
            Ok((crate::ZeroOnDrop::new(emb.embed_image(rgb, None)?), tokens))
        })
    }

    fn windows_read<'g>(
        &'g self,
        mut st: MutexGuard<'g, RealState>,
        rgb: &RgbImage,
    ) -> (MutexGuard<'g, RealState>, Result<Vec<OcrLine>, WorkerError>) {
        let Some(win) = st.win_ocr.take() else {
            return (st, Err(WorkerError::Loading("Windows OCR".to_string())));
        };
        drop(st);
        let res = {
            let _turn = self.devices.enter("cpu".to_string(), true);
            win.read(rgb)
        };
        let mut st = self.state.lock().expect("real engine lock");
        if st.win_ocr.is_none() {
            st.win_ocr = Some(win);
        }
        (st, res)
    }

    fn spawn_preload(&self, steps: Vec<PreloadStep>) {
        let state = Arc::clone(&self.state);
        let loaded = Arc::clone(&self.loaded);
        let idle = Arc::clone(&self.idle);
        let home = state.lock().expect("real engine lock").home.clone();
        let bg_steps = steps.clone();
        let spawned = std::thread::Builder::new()
            .name("BetterRecall.WorkerPreload".to_string())
            .spawn(move || {
                crate::models::needs::init_thread(home);
                preload_run(&state, &loaded, &idle, &bg_steps);
            });
        if let Err(e) = spawned {
            Log::warn(&format!("no preload thread ({e}); loading now"));
            preload_run(&self.state, &self.loaded, &self.idle, &steps);
        }
    }
}

fn preload_run(
    state: &Mutex<RealState>,
    loaded: &Condvar,
    idle: &IdleTracker,
    steps: &[PreloadStep],
) {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for &step in steps {
            preload_step(state, loaded, step);
        }
    }));
    if res.is_err() {
        Log::error("preload thread panicked");
    }
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    for &step in steps {
        st.preload.set(step, false);
    }
    let should_trim = !st.preload_trimmed && !st.preload.pending();
    if should_trim {
        st.preload_trimmed = true;
    }
    drop(st);
    loaded.notify_all();
    if should_trim && !idle.is_busy() {
        crate::memory::trim_working_set("preload done");
    }
}

fn preload_step(state: &Mutex<RealState>, loaded: &Condvar, step: PreloadStep) {
    let started = Instant::now();
    let mut scratch = state.lock().expect("real engine lock").scratch();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match step {
        PreloadStep::Ocr => scratch.ensure_ocr(),
        PreloadStep::Embedder => scratch.ensure_embedder(),
        PreloadStep::Nsfw => scratch.ensure_nsfw(),
        PreloadStep::Whisper => scratch.load_whisper(),
    }));
    let mut st = state.lock().expect("real engine lock");
    st.absorb(&mut scratch);
    if step == PreloadStep::Whisper {
        st.whisper_failed = match &res {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some((Instant::now(), e.wire_message())),
            Err(_) => Some((Instant::now(), "whisper load panicked".to_string())),
        };
        let not_installed = matches!(&res, Ok(Err(WorkerError::ModelNotInstalled(_))));
        if st.whisper_failed.is_some() && !not_installed {
            st.whisper_fail_streak += 1;
            if st.whisper_fail_streak >= WHISPER_FAILS_BEFORE_ALERT {
                let n = st.whisper_fail_streak;
                st.fallback_on("whisper-off", "speech model does not load; audio is not transcribed".to_string(), None, n);
            }
        } else {
            st.whisper_fail_streak = 0;
            st.fallback_off("whisper-off");
        }
    }
    let name = step.name();
    match res {
        Ok(Ok(())) => Log::info(&format!(
            "preload: {name} ready in {} ms",
            started.elapsed().as_millis()
        )),
        Ok(Err(WorkerError::ModelNotInstalled(_))) if step == PreloadStep::Embedder => {}
        Ok(Err(e)) if step == PreloadStep::Embedder => {
            Log::error(&format!("preload: no usable device: {}", e.wire_message()));
        }
        Ok(Err(e)) => Log::warn(&format!("preload: {name} not loaded: {}", e.wire_message())),
        Err(_) => Log::error(&format!("preload: loading the {name} panicked")),
    }
    st.preload.set(step, false);
    drop(st);
    drop(scratch);
    let mem_step = match step {
        PreloadStep::Ocr => "preload_ocr",
        PreloadStep::Embedder => "preload_embedder",
        PreloadStep::Nsfw => "preload_nsfw",
        PreloadStep::Whisper => "preload_whisper",
    };
    crate::memory::log_step(mem_step);
    loaded.notify_all();
}

fn lite_tagged(setting: String, lite: bool) -> String {
    if lite {
        format!("{setting}|lite")
    } else {
        setting
    }
}

fn amd_tagged(setting: String, amd: bool) -> String {
    if amd {
        format!("{setting}|amd")
    } else {
        setting
    }
}

fn open_adapters() -> Vec<DxgiAdapter> {
    let mut list = DxgiAdapters::enumerate();
    list.retain(|a| a.vendor_id != card_watch::VENDOR_AMD || !card_watch::amd_closed());
    list
}

fn dml_device(adapter_setting: &str, what: &str) -> Option<DeviceInfo> {
    if !OnnxBackend::dml_available() {
        return None;
    }
    let adapters = open_adapters();
    let pick = DxgiAdapters::pick(Some(adapter_setting), &adapters);
    let desc: Vec<String> = adapters
        .iter()
        .map(|a| {
            format!(
                "{} {} {} MB",
                a.index,
                a.description,
                a.dedicated_video_memory >> 20
            )
        })
        .collect();
    let picked = pick
        .as_ref()
        .map(|p| format!("{} {}", p.index, p.description))
        .unwrap_or_else(|| "no DirectML adapter, other devices are tried".to_string());
    Log::info(&format!(
        "{what}: DXGI adapters [{}], DirectML setting '{adapter_setting}' -> {picked}",
        desc.join("; ")
    ));
    pick.map(|p| {
        DeviceInfo::new(
            DeviceKind::Gpu,
            format!("DML:{}", p.index),
            p.description,
            "DirectML",
            None,
        )
    })
}

fn bench_budgets(e: &mut Embedder, o: &BenchOutcome, tokens: &mut Vec<TokenRow>) {
    let image = RealEngine::bench_image();
    let runs = if o.device.kind == DeviceKind::Cpu { 1 } else { 3 };
    let configured = e.session_keys();
    for b in e.budgets() {
        if b == e.image_tokens() {
            tokens.push(TokenRow {
                model: o.model.clone(),
                row: TokenBench {
                    device: o.device.label().to_string(),
                    image_tokens: b,
                    image_ms: round_dp(o.image_ms, 1),
                },
            });
            continue;
        }
        let started = Instant::now();
        match time_fn(|| e.embed_image(&image, Some(b)), runs) {
            Ok((_, ms)) => {
                tokens.push(TokenRow {
                    model: o.model.clone(),
                    row: TokenBench {
                        device: o.device.label().to_string(),
                        image_tokens: b,
                        image_ms: round_dp(ms, 1),
                    },
                });
                Log::info(&format!(
                    "bench {} {} tokens={b}: image={ms:.1}ms (with compile {} ms)",
                    o.model,
                    o.device.id,
                    started.elapsed().as_millis()
                ));
            }
            Err(ex) => {
                Log::warn(&format!(
                    "bench {} {} tokens={b} failed: {}",
                    o.model,
                    o.device.id,
                    ex.wire_message()
                ));
            }
        }
    }
    e.drop_sessions_except(&configured);
}

fn count_files(dir: &Path) -> usize {
    fn walk(p: &Path, acc: &mut usize) {
        let Ok(entries) = std::fs::read_dir(p) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, acc);
            } else {
                *acc += 1;
            }
        }
    }
    let mut n = 0;
    walk(dir, &mut n);
    n
}

fn time_fn<F>(mut f: F, runs: usize) -> Result<(Vec<f32>, f64), WorkerError>
where
    F: FnMut() -> Result<Vec<f32>, WorkerError>,
{
    let mut v = f()?;
    let n = runs.max(1);
    let mut times = Vec::with_capacity(n);
    for _ in 0..n {
        let sw = Instant::now();
        v = f()?;
        times.push(sw.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    Ok((v, times[times.len() / 2]))
}

struct BackendCandidate {
    device: DeviceInfo,
    backend: Arc<dyn IInferenceBackend>,
    cache_dir: Option<PathBuf>,
    precision: Option<String>,
}

fn whisper_ov_devices(main: &dyn IInferenceBackend) -> Vec<DeviceInfo> {
    if main.is_openvino_backend() {
        main.devices().to_vec()
    } else {
        vec![DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "OpenVINO", None)]
    }
}

fn folder_hash(dir: &Path) -> String {
    let mut entries: Vec<(String, u64)> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                Some((name, meta.len()))
            })
            .collect(),
        Err(_) => return String::new(),
    };
    entries.sort_by_key(|a| a.0.to_ascii_lowercase());
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (name, len) in entries {
        h.update(format!("{name}:{len}|").as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn run_usage<T>(component: &str, model: &str, device: &str, f: impl FnOnce() -> T) -> T {
    run_timed(component, model, device, f).0
}

fn run_timed<T>(component: &str, model: &str, device: &str, f: impl FnOnce() -> T) -> (T, f64) {
    let kind = match component {
        "ocr" => KIND_OCR,
        "ner" => KIND_NER,
        "nsfw_filter" => KIND_NSFW,
        "embed_image" | "embed_text" => KIND_EMBEDDER,
        _ => "",
    };
    let _working = card_watch::working(kind, false);
    if !Log::debug_enabled() {
        let started = Instant::now();
        let out = f();
        return (out, started.elapsed().as_secs_f64() * 1000.0);
    }
    let pid = std::process::id();
    let before = br_contracts::usage::sample_process(pid);
    let started = Instant::now();
    let out = f();
    let wall = started.elapsed().as_secs_f64() * 1000.0;
    let after = br_contracts::usage::sample_process(pid);
    let cpu = (after.cpu_ms - before.cpu_ms).max(0.0);
    let gpu = (after.gpu_ms - before.gpu_ms).max(0.0);
    let npu = (after.npu_ms - before.npu_ms).max(0.0);
    let dpriv = after.private_mb - before.private_mb;
    Log::debug(&format!(
        "run {component} {model} on {device}: wall={wall:.1} cpu={cpu:.1} gpu={gpu:.1} npu={npu:.1} private={} ({dpriv:+}) ws={}",
        after.private_mb, after.ws_mb
    ));
    (out, wall)
}

fn round_dp(v: f64, digits: i32) -> f64 {
    let factor = 10.0f64.powi(digits);
    (v * factor).round_ties_even() / factor
}

fn log_nsfw_drop(scores: &NsfwScores, level: &str, tokens: i32, precision: &str) {
    let fmt = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |x| format!("{x:.3}"));
    Log::info(&format!(
        "nsfw drop: head {}/{} filter {}/{} level {level} tokens {tokens} precision {precision}",
        fmt(scores.head_yes),
        fmt(scores.head_border),
        fmt(scores.filter_nsfw),
        fmt(scores.filter_border),
    ));
}

impl RealState {
    fn paddle_model_id(&mut self) -> Option<String> {
        let model = self
            .ocr_loaded_model
            .unwrap_or_else(|| OcrModel::resolve(&self.s.ocr_model, self.s.lite_edition));
        if let Some((m, id)) = &self.ocr_id_cache
            && *m == model
        {
            return id.clone();
        }
        let id = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR)
            .and_then(|c| c.ocr_model_id(model.manifest_model()));
        self.ocr_id_cache = Some((model, id.clone()));
        id
    }

    fn models_line(&self) -> String {
        let embedder = match (&self.choice, &self.embedder) {
            (Some(c), Some(e)) => format!(
                "{} rev {} on {} ({}{})",
                e.manifest.id,
                e.manifest.revision,
                c.shown_device(),
                c.ep,
                if e.has_vision() { "" } else { ", text only" }
            ),
            _ if self.out.contains(&Slot::TextTower) => "checked out by a running job".to_string(),
            _ => "not loaded".to_string(),
        };
        let ocr = if !self.s.ocr_enabled {
            "off".to_string()
        } else if self.out.contains(&Slot::Ocr) {
            format!(
                "onnx {} checked out by a running job",
                self.ocr_loaded_model.map_or("?".to_string(), |m| format!("{m:?}"))
            )
        } else if let Some(o) = self.ocr.as_ref() {
            format!(
                "onnx {} on {}",
                self.ocr_loaded_model.map_or("?".to_string(), |m| format!("{m:?}")),
                NsfwDevicePlan::label(&o.device)
            )
        } else if let Some(w) = self.win_ocr.as_ref() {
            format!("windows {}", w.language)
        } else {
            "not loaded".to_string()
        };
        let nsfw = if !self.s.nsfw_filter {
            "off".to_string()
        } else {
            match self.nsfw.as_ref() {
                None if self.out.contains(&Slot::Nsfw) => "checked out by a running job".to_string(),
                Some(g) => format!(
                    "{} on {}, head {}",
                    g.filter.precision,
                    g.device_label,
                    if self.nsfw_head.is_some() { "loaded" } else { "not loaded" }
                ),
                None => "not loaded".to_string(),
            }
        };
        let busy = self.out.contains(&Slot::Whisper);
        let whisper = match (&self.whisper, self.whisper_model, &self.whisper_device) {
            (None, Some(m), Some(d)) if busy => {
                format!("{m:?} on {} checked out by a running job", d.name)
            }
            (None, _, _) if busy => "checked out by a running job".to_string(),
            (Some(_), Some(m), Some(d)) => format!("{m:?} on {}", d.name),
            (Some(_), Some(m), None) => format!("{m:?}"),
            (Some(_), None, _) => "loaded".to_string(),
            (None, ..) => "not loaded".to_string(),
        };
        let ner = if self.ner.is_some() { "loaded" } else { "not loaded" };
        format!(
            "models in use: embedder {embedder}; ocr {ocr}; nsfw {nsfw}; whisper {whisper}; ner {ner}; vad {}; {}",
            if self.vad.is_some() { "loaded" } else { "not loaded" },
            self.residency.summary()
        )
    }

    fn nsfw_precision(&self) -> &str {
        self.nsfw
            .as_ref()
            .map_or("none", |g| g.filter.precision.as_str())
    }

    // PRIVACY: fail closed when strongest NSFW checking is configured and the vision head is missing rather than letting frames pass unchecked.
    fn refuse_if_head_missing(&mut self) -> Result<(), WorkerError> {
        if self.s.nsfw_level == "strongest" && self.is_betterrecall_vision() && !self.head_available() {
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::EMBEDDING_GEMMA.to_string(),
            ));
        }
        Ok(())
    }

    fn check_embed_image(&mut self, nsfw: bool) -> Result<&'static str, WorkerError> {
        let text_only = match self.embedder.as_ref() {
            Some(e) => !e.has_vision(),
            None => self.effective_text_only(),
        };
        if text_only {
            return Err(Embedder::no_image_model());
        }
        if self.image_models_off() {
            return Err(WorkerError::ModelNotInstalled(
                "image embedder (laptop mode: NPU only)".to_string(),
            ));
        }
        if self.preload.embedder {
            return Err(WorkerError::Loading(EMBEDDER_LOADING.to_string()));
        }
        let head = self.head_available();
        let level = br_contracts::nsfw::effective_level(&self.s.nsfw_level, head);
        if self.preload.nsfw && nsfw && br_contracts::nsfw::runs_filter(level) {
            return Err(WorkerError::Loading(NSFW_LOADING.to_string()));
        }
        Ok(level)
    }

    fn run_head_gate(
        &mut self,
        vec768: &[f32],
        tokens: i32,
        threshold: f64,
        scores: &mut NsfwScores,
    ) -> Result<bool, WorkerError> {
        self.ensure_nsfw_head();
        let Some(ref head) = self.nsfw_head else {
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::EMBEDDING_GEMMA.to_string(),
            ));
        };
        let s = run_usage("nsfw_head", ModelCatalog::EMBEDDING_GEMMA, "CPU", || {
            head.score(vec768, tokens, threshold)
        })?;
        scores.head_yes = Some(round_dp(s.p_yes, 3));
        scores.head_border = Some(round_dp(s.p_border, 3));
        Ok(s.blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_budget_state() -> RealState {
        let home = std::env::temp_dir().join("br-no-such-home");
        let mut s = WorkerSettings::from(&br_contracts::Settings::default(), &home);
        s.residency_enabled = true;
        let mut st = RealState::fresh(s, home, None, None, false);
        st.residency.budget_mb = 700;
        let start = Instant::now();
        st.residency.loaded(Slot::VisionTower, 450, start);
        st.residency.loaded(Slot::Vad, 250, start + Duration::from_secs(1));
        st
    }

    #[test]
    fn a_missing_model_pushes_no_other_model_out_x5() {
        let _why = br_testwhy::why!("X5: room was made for a model before it was known to be installed, so every read without the OCR model pushed other models out; the files are checked first");
        let mut st = full_budget_state();
        assert!(matches!(st.ensure_ocr(), Err(WorkerError::ModelNotInstalled(_))));
        assert!(matches!(st.ensure_ner(), Err(WorkerError::ModelNotInstalled(_))));
        assert!(matches!(st.ensure_nsfw(), Err(WorkerError::ModelNotInstalled(_))));
        assert!(matches!(st.load_whisper(), Err(WorkerError::ModelNotInstalled(_))));
        assert_eq!(700, st.residency.resident_mb());
    }

    #[test]
    fn a_model_that_was_busy_goes_when_its_run_ends_s22_w2() {
        let _why = br_testwhy::why!("s22 W2: a model in use cannot be pushed out while another one loads, and nothing did it later, so the worker stayed over its budget; it is checked again when a run ends");
        let mut st = full_budget_state();
        st.out.extend([Slot::VisionTower, Slot::Vad]);
        st.make_room_for(Slot::Ocr);
        st.residency.loaded(Slot::Ocr, 400, Instant::now() + Duration::from_secs(2));
        assert_eq!(1100, st.residency.resident_mb());
        st.out.clear();
        st.evict_over_budget(Slot::Ocr);
        assert_eq!(650, st.residency.resident_mb());
    }

    #[test]
    fn siglip_on_the_npu_goes_before_the_balancer() {
        let _why = br_testwhy::why!("C15 the balancer only sees rows of the primary model and overruled SigLIP on the NPU when EmbeddingGemma fails there; the NPU fallback rule is applied first");
        let gemma = ModelCatalog::EMBEDDING_GEMMA;
        let device = |kind, id: &str| DeviceInfo::new(kind, id, id, "OpenVINO", None);
        let row = |kind, id: &str, model: &str, ok| BenchOutcome {
            device: device(kind, id),
            model: model.to_string(),
            ok,
            image_ms: 100.0,
            text_ms: 10.0,
            cosine: 1.0,
            error: None,
            compile_ms: 0.0,
            text_device: None,
            compile_cached: false,
            precision: None,
            mem_mb: Some(500.0),
            vram_mb: 0.0,
        };
        let mut rows = vec![
            row(DeviceKind::Cpu, "CPU", gemma, true),
            row(DeviceKind::Npu, "NPU", gemma, false),
            row(DeviceKind::Cpu, "CPU", ModelCatalog::SIGLIP, true),
            row(DeviceKind::Npu, "NPU", ModelCatalog::SIGLIP, true),
        ];
        let devices = [device(DeviceKind::Npu, "NPU"), device(DeviceKind::Cpu, "CPU")];
        let allowed: HashSet<(String, String)> =
            devices.iter().map(|d| (d.id.clone(), d.ep.clone())).collect();
        let balancer =
            |c: &[BenchOutcome]| c.iter().position(|o| o.ok && o.model == ModelCatalog::EMBEDDING_GEMMA);
        let chosen = |rows: &[BenchOutcome], budget_mb| {
            RealState::build_bench_result(
                rows, &allowed, gemma, None, &devices, &[], None, budget_mb, Some(&balancer), None,
            )
            .0
            .map(|c| (c.model, c.device.id))
        };
        let on_npu = Some((ModelCatalog::SIGLIP.to_string(), "NPU".to_string()));
        let on_cpu = Some((gemma.to_string(), "CPU".to_string()));
        assert_eq!(on_npu, chosen(&rows, 1000.0));
        rows[1].mem_mb = Some(5000.0);
        assert_eq!(on_npu, chosen(&rows, 1000.0), "a failed row over the budget still counts as failed");
        assert_eq!(
            Some(3),
            DevicePolicy::choose_in_budget(&rows, gemma, ModelCatalog::SIGLIP, 1000.0)
                .and_then(|p| rows.iter().position(|o| std::ptr::eq(o, p)))
        );
        rows[3].mem_mb = Some(5000.0);
        assert_eq!(on_cpu, chosen(&rows, 1000.0), "over the memory budget");
        rows[3].ok = false;
        assert_eq!(on_cpu, chosen(&rows, f64::INFINITY));
    }

    #[test]
    fn a_low_user_gets_the_device_after_one_high_turn_s22_w1() {
        let _why = br_testwhy::why!("s22 W1: OCR and Whisper handed the device turn to each other and the image filter or image embedding never ran; a waiting low user gets in after at most one high turn");
        let gate = Arc::new(DeviceGate::default());
        let order = Arc::new(Mutex::new(Vec::new()));
        let (done, finished) = std::sync::mpsc::channel();
        let g = Arc::clone(&gate);
        assert!(
            std::thread::spawn(move || {
                let _turn = g.enter("cpu".to_string(), true);
                std::panic::resume_unwind(Box::new("failed run"));
            })
            .join()
            .is_err()
        );
        let first = gate.enter("cpu".to_string(), true);
        drop(gate.enter("gpu".to_string(), false));
        for high in [false, true, true, true, false] {
            let (g, order, done) = (Arc::clone(&gate), Arc::clone(&order), done.clone());
            std::thread::spawn(move || {
                let turn = g.enter("cpu".to_string(), high);
                order.lock().unwrap().push(high);
                drop(turn);
                done.send(()).unwrap();
            });
        }
        let started = Instant::now();
        loop {
            let ready = gate.turns.lock().unwrap().get("cpu").is_some_and(|t| t.high_waiting == 3 && t.low_waiting == 2);
            if ready {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "the waiters did not start");
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(first);
        for _ in 0..5 {
            finished.recv_timeout(Duration::from_secs(20)).expect("a waiter was never woken");
        }
        assert_eq!(vec![true, false, true, false, true], *order.lock().unwrap());
    }
}
