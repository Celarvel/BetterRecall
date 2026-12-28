// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_contracts::{
    BenchDevice, BenchResult, CpuThreadsBench, DataPaths, LaptopMode, NsfwScores, OcrEntity, OcrLine, OcrResult, PowerState,
    TokenBench, TranscribeResult, WorkerHello,
};
use br_contracts::ocr_models::{OcrDeviceClass, OcrModel, OcrPrecision};
use chrono::{SecondsFormat, Utc};

use crate::audio::{SileroVad, WhisperGenAi, WhisperModel};
use crate::engine::residency::{Residency, Slot};
use crate::engine::{
    EmbedderIdentity, IWorkerEngine, ImageEmbedding, ImageInput, NsfwVerdict, TextKind,
};
use crate::hosting::{CpuTopology, FullSpeed, Log, PowerWatch, WorkerSettings};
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
    slot_back: Condvar,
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
        st.power = Arc::new(PowerWatch::probe(mode));
        let engine = Self::from_state(st, true);
        engine.spawn_idle_trim_thread();
        engine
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
            slot_back: Condvar::new(),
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
            Log::warn(&format!("{} model still checked out after 60 s; loading another copy", slot.label()));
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
        s.whisper_loading = Arc::clone(&self.whisper_loading);
        s
    }

    fn absorb(&mut self, o: &mut Self) {
        let mut absorbed: Option<Slot> = None;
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
        let wants = plan.paddle_npu_only && (self.paddle_npu_failed || !self.has_npu());
        let windows = wants && !self.windows_ocr_lacks_language();
        if windows && self.paddle_npu_failed {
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

    fn main_devices(&mut self) -> Vec<DeviceInfo> {
        self.main_backend().map(|b| b.devices().to_vec()).unwrap_or_default()
    }

    fn main_backend(&mut self) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if let Some(ref b) = self.main {
            return Ok(Arc::clone(b));
        }
        if let Some(ov) = OpenVinoBackend::try_create()
            && ov.devices().iter().any(|d| {
                d.kind != DeviceKind::Cpu || d.name.to_ascii_lowercase().contains("intel")
            })
        {
            let arc: Arc<dyn IInferenceBackend> = Arc::new(ov);
            self.main = Some(Arc::clone(&arc));
            return Ok(arc);
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false)?);
        self.main = Some(Arc::clone(&ort));
        Ok(ort)
    }

    fn cpu_ort_backend(&mut self) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if let Some(ref b) = self.cpu_ort {
            return Ok(Arc::clone(b));
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(true)?);
        self.cpu_ort = Some(Arc::clone(&ort));
        Ok(ort)
    }

    fn amd_backend(&mut self) -> Option<Arc<dyn IInferenceBackend>> {
        let main = self.main_backend().ok()?;
        if main.is_onnx_backend() && main.devices().iter().any(DeviceInfo::is_experimental) {
            return Some(main);
        }
        if !self.s.amd_experimental || !self.probe_dml {
            return None;
        }
        if main.is_onnx_backend() {
            return Some(main);
        }
        if let Some(ref b) = self.gpu_ort {
            return Some(Arc::clone(b));
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false).ok()?);
        self.gpu_ort = Some(Arc::clone(&ort));
        Some(ort)
    }

    fn amd_devices(&mut self) -> Vec<DeviceInfo> {
        let Some(b) = self.amd_backend() else {
            return Vec::new();
        };
        self.note_amd();
        b.devices()
            .iter()
            .filter(|d| d.is_experimental() && !crate::inference::onnx::amd_device_failed(&d.id))
            .cloned()
            .collect()
    }

    fn note_amd(&self) {
        static NOTED: AtomicBool = AtomicBool::new(false);
        let Some(st) = crate::inference::onnx::amd_state() else {
            return;
        };
        if NOTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let devices: Vec<serde_json::Value> = st
            .devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "id": d.id,
                    "name": d.name,
                    "ep": d.ep,
                    "kind": d.label(),
                })
            })
            .collect();
        let doc = serde_json::json!({
            "providers": st.providers,
            "registered": st.registered,
            "devices": devices,
            "errors": st.errors,
            "writtenUtc": Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
        });
        let path = DataPaths::amd_ep_cache(&self.home);
        if let Err(e) = serde_json::to_vec_pretty(&doc)
            .map_err(std::io::Error::other)
            .and_then(|json| br_contracts::atomic_file::write_unsynced(&path, &json))
        {
            Log::warn(&format!("amd-ep.json write failed: {}", e.kind()));
        }
    }

    fn backend_for(&mut self, d: &DeviceInfo) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if d.is_experimental() {
            return self.amd_backend().ok_or_else(|| {
                WorkerError::DeviceFailed(format!("{} {} is off", d.label(), d.ep))
            });
        }
        if d.ep == "CPU"
            && self
                .main_backend()
                .ok()
                .is_none_or(|m| m.is_openvino_backend())
        {
            return self.cpu_ort_backend();
        }
        let main = self.main_backend()?;
        if d.ep == "DirectML" && !main.is_onnx_backend() {
            if let Some(ref b) = self.gpu_ort {
                return Ok(Arc::clone(b));
            }
            let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false)?);
            self.gpu_ort = Some(Arc::clone(&ort));
            return Ok(ort);
        }
        Ok(main)
    }

    fn embedder_backend(
        &mut self,
        d: &DeviceInfo,
        text_only: bool,
        precision: Option<&str>,
    ) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if (text_only || precision == Some("int8")) && d.kind == DeviceKind::Cpu {
            return self.cpu_ort_backend();
        }
        self.backend_for(d)
    }

    fn precision_allowed_on(&mut self, d: &DeviceInfo, precision: &str) -> bool {
        precision != "int8"
            || d.kind == DeviceKind::Cpu
            || self.backend_for(d).is_ok_and(|b| b.is_onnx_backend())
    }

    fn text_only_devices(
        &mut self,
        gpu: Option<&DeviceInfo>,
    ) -> Result<Vec<DeviceInfo>, WorkerError> {
        let cpu = self
            .cpu_ort_backend()?
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
            .ok_or_else(|| WorkerError::DeviceFailed("no CPU device".to_string()))?;
        let mut list = Vec::new();
        if self.s.device == "gpu"
            && let Some(g) = gpu
            && g.ep == "DirectML"
        {
            list.push(g.clone());
        }
        list.push(cpu);
        Ok(list)
    }

    fn adapters(&mut self) -> &[DxgiAdapter] {
        if self.adapters.is_none() {
            self.adapters = Some(if self.probe_dml {
                DxgiAdapters::enumerate()
            } else {
                Vec::new()
            });
        }
        self.adapters.as_deref().unwrap_or(&[])
    }

    fn dml_available(&mut self) -> bool {
        if let Some(d) = self.dml {
            return d;
        }
        let v = if self.probe_dml {
            OnnxBackend::dml_available()
        } else {
            false
        };
        self.dml = Some(v);
        v
    }

    fn gpus(&mut self) -> Vec<DeviceInfo> {
        if let Some(ref g) = self.gpus {
            return g.clone();
        }
        let main_devs = self
            .main_backend()
            .map(|b| b.devices().to_vec())
            .unwrap_or_default();
        let dml = self.dml_available();
        let adapters = self.adapters().to_vec();
        let mut gpus = GpuSelection::all(&main_devs, &adapters, dml);
        for d in self.amd_devices() {
            if d.kind == DeviceKind::Gpu && !gpus.iter().any(|g| g.id == d.id) {
                gpus.push(d);
            }
        }
        let desc: Vec<String> = gpus.iter().map(|g| format!("{} {}", g.id, g.name)).collect();
        Log::info(&format!("GPUs: [{}]", desc.join("; ")));
        self.gpus = Some(gpus.clone());
        gpus
    }

    fn resolve_gpu(&mut self) -> Option<DeviceInfo> {
        let main_devs = self
            .main_backend()
            .map(|b| b.devices().to_vec())
            .unwrap_or_default();
        if GpuSelection::is_auto(Some(&self.s.gpu_adapter)) {
            return GpuSelection::auto(&main_devs);
        }
        let dml = self.dml_available();
        let adapters = self.adapters().to_vec();
        let setting = self.s.gpu_adapter.clone();
        let (gpu, warning) = GpuSelection::resolve(Some(&setting), &main_devs, &adapters, dml);
        if let Some(w) = warning {
            Log::warn(&w);
        } else {
            let ep = gpu.as_ref().map(|g| g.ep.as_str()).unwrap_or("");
            let id = gpu.as_ref().map(|g| g.id.as_str()).unwrap_or("");
            let name = gpu.as_ref().map(|g| g.name.as_str()).unwrap_or("");
            Log::info(&format!(
                "inference.gpuAdapter '{}' -> {ep} {id} {name}",
                setting
            ));
        }
        gpu
    }

    fn find_device_ep(&mut self, id: &str, ep: Option<&str>) -> Option<DeviceInfo> {
        if ep == Some("CPU")
            && let Ok(ort) = self.cpu_ort_backend()
            && let Some(d) = ort.devices().iter().find(|d| d.id == id)
        {
            return Some(d.clone());
        }
        if id.starts_with("DML:") || ep == Some("DirectML") {
            return self.gpus().into_iter().find(|d| d.id == id);
        }
        if ep.is_some_and(|e| e.starts_with(crate::inference::PLUGIN_EP_PREFIX)) {
            return self.amd_devices().into_iter().find(|d| d.id == id);
        }
        if let Ok(main) = self.main_backend()
            && let Some(d) = main.devices().iter().find(|d| d.id == id)
        {
            return Some(d.clone());
        }
        None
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

    fn eviction(&self, need_mb: u32, in_use: Slot) -> Vec<Slot> {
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

    fn ensure_embedder(&mut self) -> Result<(), WorkerError> {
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

    fn bench_threads(&mut self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        let cpu = *CpuTopology::current();
        if cpu.hybrid() {
            Log::info("cpu threads bench: hybrid CPU, Auto uses the efficiency cores");
            return Ok(None);
        }
        let counts = CpuThreadsBench::candidates(cpu.logical);
        if counts.is_empty() {
            return Ok(None);
        }
        let (primary, fallback, _key) = self.models()?;
        let use_fallback = self
            .choice
            .as_ref()
            .is_some_and(|c| c.model == ModelCatalog::SIGLIP);
        let Some(m) = (if use_fallback {
            fallback.or(primary)
        } else {
            primary.or(fallback)
        }) else {
            return Ok(None);
        };
        let text_only = m.is_text_only();
        let precision = self
            .choice
            .as_ref()
            .and_then(|c| c.precision.clone())
            .or_else(|| m.available_precisions().into_iter().next());
        let backend = if text_only || precision.as_deref() == Some("int8") {
            self.cpu_ort_backend()?
        } else {
            self.main_backend()?
        };
        let Some(dev) = backend
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
        else {
            return Ok(None);
        };
        let image = RealEngine::bench_image();
        let before = cpu.session_threads();
        let mut runs: Vec<(usize, f64)> = Vec::new();
        for n in counts {
            CpuTopology::set_session_threads(n);
            let timed = (|| -> Result<f64, WorkerError> {
                let mut e = Embedder::with_precision(
                    Arc::clone(&backend),
                    dev.clone(),
                    m.clone(),
                    self.s.image_tokens,
                    None,
                    Some(dev.clone()),
                    precision.clone(),
                )?;
                e.load_all(true, true)?;
                let (_, ms) = if text_only {
                    time_fn(|| e.embed_text(BENCH_TEXT, TextKind::Query), 3)?
                } else {
                    time_fn(|| e.embed_image(&image, None), 3)?
                };
                Ok(ms)
            })();
            match timed {
                Ok(ms) => {
                    Log::info(&format!("cpu threads bench: {n} threads {ms:.1} ms"));
                    runs.push((n, ms));
                }
                Err(e) => Log::warn(&format!(
                    "cpu threads bench: {n} threads failed ({})",
                    e.wire_message()
                )),
            }
        }
        CpuTopology::set_session_threads(before);
        let Some(bench) = CpuThreadsBench::from_runs(&runs, cpu.logical) else {
            return Ok(None);
        };
        if let Err(e) = crate::hosting::cpu_topology::write_bench(&self.home, &bench) {
            Log::warn(&format!("cpu threads bench not stored: {}", e.kind()));
        }
        Log::info(&format!(
            "cpu threads bench: {} logical, recommended {}",
            bench.logical, bench.recommended
        ));
        if self.s.cpu_threads == 0 {
            let (auto_n, source) =
                cpu.resolve_threads(self.s.cpu_threads, Some(bench.recommended as usize));
            let n = br_contracts::performance::threads(self.s.cpu_threads_rule, auto_n, cpu.logical);
            CpuTopology::set_session_threads(n);
            Log::info(&CpuTopology::threads_log_line(n, source));
        }
        Ok(Some(bench))
    }

    fn select_device(&mut self, force: bool) -> Result<BenchResult, WorkerError> {
        self.select_device_with_options(force, false, &mut |_| {})
    }

    fn select_device_with_options(
        &mut self,
        force: bool,
        setup: bool,
        on_partial: &mut dyn FnMut(&BenchResult),
    ) -> Result<BenchResult, WorkerError> {
        let res = self.select_device_inner(force, setup, on_partial);
        crate::memory::log_step("select_device");
        crate::memory::trim_working_set("bench done");
        res
    }

    fn select_device_inner(
        &mut self,
        force: bool,
        setup: bool,
        on_partial: &mut dyn FnMut(&BenchResult),
    ) -> Result<BenchResult, WorkerError> {
        let (primary, fallback, key) = self.models()?;
        let text_only = primary.as_ref().is_some_and(ModelManifest::is_text_only);
        let primary_name = primary
            .as_ref()
            .map_or(ModelCatalog::EMBEDDING_GEMMA.to_string(), |m| {
                m.name.clone()
            });
        let cache_path = DataPaths::device_cache(&self.home);
        let main_devs = self.main_devices();
        let budget_mb = crate::engine::balance::model_budget_mb(&self.home, &main_devs, self.s.lite_edition);
        let gpu = if self.s.device == "gpu" {
            self.resolve_gpu()
        } else {
            None
        };

        if !force
            && let Some(cached) = DeviceCache::read(&cache_path, &key)
            && let Some(cc) = cached.chosen
        {
            if let Some(p) = &cached.pick {
                Log::info(&p.diag_line(br_contracts::model_pick::PickSource::Auto));
            }
            let lite_devices = if text_only {
                self.text_only_devices(gpu.as_ref())?
            } else {
                Vec::new()
            };
            let find = |st: &mut Self, id: &str| {
                if text_only {
                    lite_devices.iter().find(|d| d.id == id).cloned()
                } else {
                    st.find_device_ep(id, Some(&cc.ep))
                }
            };
            let mut dev = find(self, &cc.device_id);
            let text_dev = match cc.text_device_id.as_deref() {
                Some(tid) => find(self, tid),
                None => dev.clone(),
            };
            let m = if cc.model == ModelCatalog::SIGLIP {
                fallback.as_ref()
            } else {
                primary.as_ref()
            };
            if let Some(ref d) = dev
                && d.kind == DeviceKind::Gpu
                && let Some(ref g) = gpu
                && d.id != g.id
            {
                dev = None;
            }
            if dev
                .as_ref()
                .is_some_and(|d| self.failed_devices.contains(&d.id))
                || text_dev
                    .as_ref()
                    .is_some_and(|td| self.failed_devices.contains(&td.id))
            {
                dev = None;
            }
            if let (Some(d), Some(td), Some(manifest)) = (dev, text_dev, m) {
                let started = Instant::now();
                let compiled = self.compiled_dir(manifest, &key);
                let backend = self.embedder_backend(&d, text_only, cc.precision.as_deref())?;
                let mut e = Embedder::with_precision(
                    backend,
                    d,
                    manifest.clone(),
                    self.s.image_tokens,
                    Some(compiled),
                    Some(td),
                    cc.precision.clone(),
                )?;
                match e.load_all(true, true) {
                    Ok(()) => {
                        let ms = started.elapsed().as_millis();
                        let prec_note = cc
                            .precision
                            .as_deref()
                            .map(|p| format!(" [{p}]"))
                            .unwrap_or_default();
                        Log::info(&format!(
                            "device from cache: {} {} {}{prec_note}, load {ms} ms",
                            cc.device, cc.ep, cc.model
                        ));
                        self.embedder = Some(e);
                        self.choice = Some(cc.clone());
                        self.ensure_nsfw_head();
                        return Ok(cached.bench.unwrap_or(BenchResult {
                            chosen: cc.device,
                            devices: Vec::new(),
                            tokens: None,
                            chosen_adapter: None,
                            nsfw: None,
                            ocr: None,
                            whisper: None,
                            ner: None,
                        }));
                    }
                    Err(ex) => {
                        drop(e);
                        crate::memory::log_step("drop_cached_embedder");
                        Log::warn(&format!(
                            "cached device failed to load ({}); benchmarking again",
                            ex.wire_message()
                        ));
                    }
                }
            }
        }

        let main = self.main_backend()?;
        let main_devices = main.devices().to_vec();
        let main_is_ov = main.is_openvino_backend();
        let all_gpus = self.gpus();
        let ort_cpu = if main_is_ov {
            self.cpu_ort_backend()
                .ok()
                .and_then(|b| b.devices().iter().find(|d| d.kind == DeviceKind::Cpu).cloned())
        } else {
            None
        };
        let mut outcomes: Vec<BenchOutcome> = Vec::new();
        let mut keep: HashMap<OutcomeKey, Embedder> = HashMap::new();
        let mut tokens: Option<Vec<TokenRow>> = if force { Some(Vec::new()) } else { None };
        let base_allowed = if text_only {
            self.text_only_devices(gpu.as_ref())?
        } else {
            let mut pool = main_devices.clone();
            if matches!(self.s.runtime.as_str(), "directml" | "ort") {
                for g in &all_gpus {
                    if !pool.iter().any(|d| d.id == g.id && d.ep == g.ep) {
                        pool.push(g.clone());
                    }
                }
                if let Some(ref oc) = ort_cpu
                    && !pool.iter().any(|d| d.id == oc.id && d.ep == oc.ep)
                {
                    pool.push(oc.clone());
                }
            }
            let setting = self.embedder_setting();
            let picked =
                DevicePolicy::allowed_for_runtime(&self.s.runtime, &setting, &pool, gpu.as_ref(), &all_gpus);
            if picked.is_empty() && self.s.runtime != "auto" {
                Log::warn(&format!(
                    "runtime {} + device {} unavailable on this PC; falling back to auto",
                    self.s.runtime, self.s.device
                ));
                let auto_setting = {
                    let plan = self.power.plan();
                    let npu = self.has_npu();
                    plan.embedder_device("auto", npu).to_string()
                };
                DevicePolicy::allowed_for_runtime("auto", &auto_setting, &main_devices, gpu.as_ref(), &all_gpus)
            } else {
                picked
            }
        };
        let mut allowed = if force {
            base_allowed
        } else {
            self.without_failed(&base_allowed)
        };
        if !text_only && allowed.iter().any(|d| d.ep == "DirectML") {
            allowed = allowed
                .into_iter()
                .map(|d| {
                    all_gpus
                        .iter()
                        .find(|g| g.id == d.id)
                        .cloned()
                        .unwrap_or(d)
                })
                .collect();
        }
        let allowed_keys: HashSet<(String, String)> =
            allowed.iter().map(|d| (d.id.clone(), d.ep.clone())).collect();
        let keep_none: HashSet<String> = HashSet::new();
        let mut measured = if force && !text_only && !setup {
            DevicePolicy::bench_devices(&allowed, &all_gpus)
        } else {
            allowed.clone()
        };
        if force
            && !text_only
            && main_is_ov
            && let Some(ref oc) = ort_cpu
            && !measured.iter().any(|d| d.id == oc.id && d.ep == oc.ep)
        {
            measured.push(oc.clone());
        }

        let mut bal_rows: Vec<br_contracts::hw_balance::BalanceOption> = Vec::new();
        let mut fp16_cpu_ref: Option<PrecisionRef> = primary
            .as_ref()
            .and_then(|p| DeviceCache::read_fp16_ref(&cache_path, &p.hash));

        let preferred = if text_only {
            None
        } else {
            DevicePolicy::preference(&self.embedder_setting(), self.keyframes_per_second())
        };
        let stages = DevicePolicy::preferred_stages(&measured, preferred.filter(|_| !force).map(|p| p.kind));
        if let Some(ref p) = primary {
            for (i, stage) in stages.iter().enumerate() {
                if i > 0 && DevicePolicy::preferred_pick(&outcomes, &primary_name, preferred).is_some() {
                    break;
                }
                self.bench_model(
                    p,
                    stage,
                    &key,
                    &mut outcomes,
                    &mut keep,
                    &keep_none,
                    &mut fp16_cpu_ref,
                    &mut bal_rows,
                    &mut |partial_outcomes| {
                        let (_, partial) = Self::build_bench_result(
                            partial_outcomes,
                            &allowed_keys,
                            &primary_name,
                            None,
                            &main_devices,
                            &all_gpus,
                            None,
                            budget_mb,
                            None,
                            preferred,
                        );
                        on_partial(&partial);
                    },
                )?;
            }
        }
        let npu_primary_failed = outcomes
            .iter()
            .any(|o| o.model == primary_name && o.device.kind == DeviceKind::Npu && !o.ok);
        let primary_all_failed = primary.is_none()
            || !outcomes.iter().any(|o| {
                o.model == primary_name
                    && o.ok
                    && allowed_keys.contains(&(o.device.id.clone(), o.device.ep.clone()))
            });
        if fallback.is_none()
            && self.s.embedding_model == "auto"
            && npu_primary_failed
            && primary.as_ref().is_some_and(|p| !p.is_text_only())
        {
            crate::models::needs::need_component(ModelCatalog::SIGLIP);
        }
        let keep_fallback =
            !force && self.replan_model.as_deref() == Some(ModelCatalog::SIGLIP);
        if let Some(ref fb) = fallback
            && (npu_primary_failed || primary_all_failed || keep_fallback)
        {
            let fb_devices: Vec<DeviceInfo> = if npu_primary_failed {
                allowed
                    .iter()
                    .filter(|d| matches!(d.kind, DeviceKind::Npu | DeviceKind::Cpu))
                    .cloned()
                    .collect()
            } else {
                allowed.clone()
            };
            let mut no_ref: Option<PrecisionRef> = None;
            self.bench_model(
                fb,
                &fb_devices,
                &key,
                &mut outcomes,
                &mut keep,
                &keep_none,
                &mut no_ref,
                &mut bal_rows,
                &mut |partial_outcomes| {
                    let (_, partial) = Self::build_bench_result(
                        partial_outcomes,
                        &allowed_keys,
                        &primary_name,
                        None,
                        &main_devices,
                        &all_gpus,
                        None,
                        budget_mb,
                        None,
                        preferred,
                    );
                    on_partial(&partial);
                },
            )?;
        }

        let replan_keep = if !force {
            self.replan_model.as_deref()
        } else {
            None
        };
        let bal_home = self.home.clone();
        let bal_settings = self.s.clone();
        let bal_kps = self.keyframes_per_second();
        let bal_primary = primary_name.clone();
        let bal_main = main_devices.clone();
        let balance_pick = move |c: &[BenchOutcome]| {
            crate::engine::balance::pick_embedder(&bal_home, &bal_main, &bal_settings, bal_kps, c, &bal_primary)
        };
        let forced_precision = matches!(self.s.embedding_precision.as_str(), "fp16" | "int8");
        let (chosen, mut result) = Self::build_bench_result(
            &outcomes,
            &allowed_keys,
            &primary_name,
            replan_keep,
            &main_devices,
            &all_gpus,
            None,
            budget_mb,
            (!forced_precision).then_some(&balance_pick as &BalancePickFn),
            preferred,
        );
        let used_model = chosen.as_ref().map_or(primary_name.as_str(), |c| c.model.as_str());
        bal_rows.retain(|r| r.variant == used_model);
        crate::engine::balance::BalanceStore::record(
            &self.home,
            &crate::engine::balance::store_key(&main_devices),
            br_contracts::model_pick::KIND_EMBEDDER,
            bal_rows,
        );

        let mut chosen_embedder = chosen.as_ref().and_then(|c| keep.remove(&outcome_key(c)));
        if chosen_embedder.is_none()
            && let Some(c) = chosen.as_ref()
        {
            chosen_embedder = self.load_chosen_embedder(c, primary.as_ref(), fallback.as_ref(), &key);
        }
        drop(keep);
        crate::memory::log_step("drop_bench_embedders");

        if let (Some(tok_rows), Some(c), Some(emb)) =
            (tokens.as_mut(), chosen.as_ref(), chosen_embedder.as_mut())
        {
            bench_budgets(emb, c, tok_rows);
        }

        result.tokens = tokens
            .map(|rows| {
                rows.into_iter()
                    .filter(|t| chosen.as_ref().is_some_and(|c| c.model == t.model))
                    .map(|t| t.row)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let Some(chosen) = chosen else {
            let why = outcomes
                .iter()
                .find_map(|o| o.error.clone())
                .unwrap_or_else(|| "no device passed".to_string());
            if !outcomes.is_empty()
                && outcomes.iter().all(|o| {
                    o.error
                        .as_deref()
                        .is_some_and(|e| e.ends_with(crate::models::embedder::ABSENT_GRAPH))
                })
            {
                let model = outcomes
                    .first()
                    .map(|o| o.model.clone())
                    .unwrap_or_default();
                return Err(WorkerError::ModelNotInstalled(model));
            }
            return Err(WorkerError::DeviceFailed(why));
        };
        let Some(chosen_embedder) = chosen_embedder else {
            return Err(WorkerError::DeviceFailed(format!(
                "{}: the chosen device {} did not load after the bench",
                chosen.model,
                chosen.device.label()
            )));
        };
        let new_choice = DeviceChoice {
            device: chosen.device.label().to_string(),
            device_id: chosen.device.id.clone(),
            ep: chosen.device.ep.clone(),
            model: chosen.model.clone(),
            text_device_id: if chosen.split() {
                chosen.text_device.as_ref().map(|d| d.id.clone())
            } else {
                None
            },
            precision: chosen.precision.clone(),
        };
        if force {
            self.failed_devices.remove(&new_choice.device_id);
            if let Some(ref tid) = new_choice.text_device_id {
                self.failed_devices.remove(tid);
            }
            self.sync_device_fallbacks();
        }
        let model_switched = !force
            && self
                .replan_model
                .as_ref()
                .is_some_and(|was| was != &new_choice.model);
        if model_switched {
            Log::warn(&format!(
                "replan switched the embedding model {} -> {}; device.json keeps it",
                self.replan_model.as_deref().unwrap_or(""),
                new_choice.model
            ));
        }
        if force || self.failed_devices.is_empty() || model_switched {
            let pick = self.embedder_pick(&new_choice, &result, &key.model_hash);
            if let Some(p) = &pick {
                Log::info(&p.diag_line(br_contracts::model_pick::PickSource::Auto));
            }
            let file = DeviceCacheFile {
                key: Some(key),
                chosen: Some(new_choice.clone()),
                bench: Some(result.clone()),
                fp16_cpu_ref,
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
                others: Vec::new(),
            };
            let path = cache_path.clone();
            self.write_or_defer(Box::new(move || {
                if let Err(e) = DeviceCache::write(&path, &file) {
                    Log::warn(&format!("device cache write failed: {e}"));
                }
            }));
        }
        if model_switched {
            self.replan_model = Some(new_choice.model.clone());
        }
        let text_note = new_choice
            .text_device_id
            .as_deref()
            .map(|t| format!(" text on {t}"))
            .unwrap_or_default();
        Log::info(&format!(
            "device chosen: {} ({} {}) {}{}",
            new_choice.device,
            new_choice.device_id,
            chosen.device.name,
            new_choice.model,
            text_note
        ));
        self.embedder = Some(chosen_embedder);
        self.choice = Some(new_choice);
        self.ensure_nsfw_head();
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_bench_result(
        outcomes: &[BenchOutcome],
        allowed_keys: &HashSet<(String, String)>,
        primary_name: &str,
        replan_keep: Option<&str>,
        main_devices: &[DeviceInfo],
        all_gpus: &[DeviceInfo],
        tokens: Option<Vec<TokenRow>>,
        budget_mb: f64,
        balanced: Option<&BalancePickFn>,
        preferred: Option<DevicePreference>,
    ) -> (Option<BenchOutcome>, BenchResult) {
        let mut candidates: Vec<BenchOutcome> = outcomes
            .iter()
            .filter(|o| allowed_keys.contains(&(o.device.id.clone(), o.device.ep.clone())))
            .cloned()
            .collect();
        if let Some(km) = replan_keep
            && candidates.iter().any(|o| o.ok && o.model == km)
        {
            candidates.retain(|o| o.model == km);
        }
        let chosen = DevicePolicy::preferred_pick(&candidates, primary_name, preferred)
            .or_else(|| {
                DevicePolicy::npu_fallback_pick(&candidates, primary_name, ModelCatalog::SIGLIP, budget_mb)
            })
            .or_else(|| balanced.and_then(|f| f(&candidates)))
            .and_then(|i| candidates.get(i).cloned())
            .or_else(|| {
                DevicePolicy::choose_in_budget(&candidates, primary_name, ModelCatalog::SIGLIP, budget_mb)
                    .cloned()
            });
        let token_rows: Option<Vec<TokenBench>> = tokens.map(|rows| {
            rows.into_iter()
                .filter(|t| chosen.as_ref().is_some_and(|c| c.model == t.model))
                .map(|t| t.row)
                .collect()
        });
        let gpus_for_report: Vec<DeviceInfo> =
            if outcomes.iter().any(|o| o.device.kind == DeviceKind::Gpu) {
                all_gpus.to_vec()
            } else {
                Vec::new()
            };
        let auto_gpu = GpuSelection::auto(main_devices);
        let devices_out: Vec<BenchDevice> = outcomes
            .iter()
            .map(|o| RealEngine::to_bench_device(o, &gpus_for_report, auto_gpu.as_ref()))
            .collect();
        let result = BenchResult {
            chosen: chosen
                .as_ref()
                .map(|c| c.device.label().to_string())
                .unwrap_or_else(|| "none".to_string()),
            devices: devices_out,
            tokens: token_rows.filter(|v| !v.is_empty()),
            chosen_adapter: chosen.as_ref().and_then(|c| {
                if c.device.kind == DeviceKind::Gpu && gpus_for_report.len() > 1 {
                    Some(c.device.name.clone())
                } else {
                    None
                }
            }),
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        };
        (chosen, result)
    }

    #[allow(clippy::too_many_arguments)]
    fn bench_model(
        &mut self,
        m: &ModelManifest,
        devices: &[DeviceInfo],
        key: &DeviceCacheKey,
        outcomes: &mut Vec<BenchOutcome>,
        keep: &mut HashMap<OutcomeKey, Embedder>,
        keep_ids: &HashSet<String>,
        fp16_cpu_ref: &mut Option<PrecisionRef>,
        bal_rows: &mut Vec<br_contracts::hw_balance::BalanceOption>,
        on_outcome: &mut dyn FnMut(&[BenchOutcome]),
    ) -> Result<(), WorkerError> {
        let image = RealEngine::bench_image();
        let mut ref_img: Option<Vec<f32>> = None;
        let mut ref_txt: Option<Vec<f32>> = None;
        let mut order: Vec<DeviceInfo> = devices
            .iter()
            .filter(|d| d.kind == DeviceKind::Cpu)
            .cloned()
            .collect();
        order.extend(
            devices
                .iter()
                .filter(|d| d.kind != DeviceKind::Cpu)
                .cloned(),
        );
        let cpu = devices.iter().find(|d| d.kind == DeviceKind::Cpu).cloned();

        if m.has_precisions() {
            if fp16_cpu_ref
                .as_ref()
                .is_none_or(|r| r.model_hash != m.hash)
                && m.precision_present("fp16")
                && let Some(ref c) = cpu
            {
                let mut tmp_img = None;
                let mut tmp_txt = None;
                let _ = self.bench_one_precision(
                    m,
                    c,
                    c,
                    key,
                    &image,
                    Some("fp16"),
                    true,
                    &mut tmp_img,
                    &mut tmp_txt,
                    None,
                );
                if let Some(rt) = tmp_txt {
                    *fp16_cpu_ref = Some(PrecisionRef {
                        model_hash: m.hash.clone(),
                        image: tmp_img.unwrap_or_default(),
                        text: rt,
                    });
                }
            }
            if let Some(ref r) = *fp16_cpu_ref
                && r.model_hash == m.hash
            {
                if !r.image.is_empty() {
                    ref_img = Some(r.image.clone());
                }
                if !r.text.is_empty() {
                    ref_txt = Some(r.text.clone());
                }
            }

            let pref = self.s.embedding_precision.clone();
            let forced = matches!(pref.as_str(), "fp16" | "int8");
            let mut try_precisions: Vec<String> = if forced {
                let mut v = Vec::new();
                if m.precision_present(&pref) {
                    v.push(pref.clone());
                } else {
                    let missing_files: Vec<String> = m
                        .text
                        .iter()
                        .map(|t| t.file.as_str())
                        .chain(m.vision.iter().map(|v| v.file.as_str()))
                        .map(|f| br_contracts::embedding_models::precision_file(f, &pref))
                        .filter(|f| m.is_absent(f))
                        .collect();
                    if !missing_files.is_empty() {
                        let refs: Vec<&str> = missing_files.iter().map(String::as_str).collect();
                        crate::models::needs::need(m, &refs);
                    }
                    Log::warn(&format!(
                        "{}: forced precision {pref} is not on disk; trying fallback",
                        m.name
                    ));
                }
                for p in m.available_precisions() {
                    if p != pref {
                        v.push(p);
                    }
                }
                v
            } else {
                m.available_precisions()
            };
            if try_precisions.is_empty() {
                try_precisions = m.precisions.clone();
            }

            let lite_target_ms = br_contracts::model_pick::duty_target_ms(
                br_contracts::model_pick::EMBEDDER_DUTY,
                self.keyframes_per_second(),
            );
            let mut lite_cpu_enough = false;
            let bal_main: Vec<DeviceInfo> = self
                .main_backend()
                .map(|b| b.devices().to_vec())
                .unwrap_or_default();
            let bal_kps = self.keyframes_per_second();
            for dev in order {
                if lite_cpu_enough {
                    Log::info(&format!(
                        "{}: Lite, CPU meets the speed target; {} not probed",
                        m.name, dev.id
                    ));
                    continue;
                }
                let should_keep = keep_ids.contains(&dev.id);
                let mut dev_outcomes: Vec<BenchOutcome> = Vec::new();
                for prec in &try_precisions {
                    if !self.precision_allowed_on(&dev, prec) {
                        continue;
                    }
                    let o = self.bench_one_precision(
                        m,
                        &dev,
                        &dev,
                        key,
                        &image,
                        Some(prec.as_str()),
                        false,
                        &mut ref_img,
                        &mut ref_txt,
                        if should_keep { Some(keep) } else { None },
                    );
                    let passed = o.ok;
                    dev_outcomes.push(o);
                    if forced && prec == &pref && passed {
                        break;
                    }
                }
                let candidates: Vec<PrecisionCandidate> = dev_outcomes
                    .iter()
                    .map(|o| PrecisionCandidate {
                        precision: o.precision.clone().unwrap_or_default(),
                        ok: o.ok,
                        total_ms: o.image_ms + o.text_ms,
                        cosine: o.cosine,
                        error: o.error.clone(),
                        mem_mb: o.mem_mb,
                    })
                    .collect();
                let main_devs = self.main_devices();
                let budget_mb = crate::engine::balance::model_budget_mb(&self.home, &main_devs, self.s.lite_edition);
                let picked = if self.s.lite_edition {
                    DevicePolicy::choose_precision_small_first(
                        &pref,
                        &candidates,
                        budget_mb,
                        br_contracts::model_pick::duty_target_ms(
                            br_contracts::model_pick::EMBEDDER_DUTY,
                            self.keyframes_per_second(),
                        ),
                    )
                } else {
                    DevicePolicy::choose_precision_in_budget(&pref, &candidates, budget_mb)
                };
                bal_rows.extend(
                    crate::engine::balance::embedder_rows(&dev_outcomes, &m.name)
                        .into_iter()
                        .map(|(_, r)| r),
                );
                let balanced = if forced {
                    None
                } else {
                    crate::engine::balance::pick_embedder(
                        &self.home,
                        &bal_main,
                        &self.s,
                        bal_kps,
                        &dev_outcomes,
                        &m.name,
                    )
                };
                let winner = match (balanced, picked) {
                    (Some(i), _) => Some(dev_outcomes.swap_remove(i)),
                    (None, Some((cand, fell_back))) => {
                        if fell_back {
                            Log::warn(&format!(
                                "{}: forced precision {pref} failed on {}; falling back to {}",
                                m.name, dev.id, cand.precision
                            ));
                        }
                        dev_outcomes
                            .into_iter()
                            .find(|o| o.precision.as_deref() == Some(cand.precision.as_str()) && o.ok)
                    }
                    (None, None) => dev_outcomes.into_iter().next(),
                };
                if let Some(o) = winner {
                    let try_split = !o.ok
                        && dev.kind != DeviceKind::Cpu
                        && ref_img.is_some()
                        && m.vision
                            .iter()
                            .any(|v| v.fusion.as_ref().is_some_and(|f| f.inputs_embeds.is_some()));
                    let split_prec = o.precision.clone();
                    lite_cpu_enough = self.s.lite_edition
                        && dev.kind == DeviceKind::Cpu
                        && o.ok
                        && o.image_ms + o.text_ms <= lite_target_ms;
                    outcomes.push(o);
                    if try_split && let Some(ref c) = cpu {
                        let same_backend = match (self.backend_for(&dev), self.backend_for(c)) {
                            (Ok(b1), Ok(b2)) => Arc::ptr_eq(&b1, &b2),
                            _ => false,
                        };
                        if same_backend {
                            let split_o = self.bench_one_precision(
                                m,
                                &dev,
                                c,
                                key,
                                &image,
                                split_prec.as_deref(),
                                false,
                                &mut ref_img,
                                &mut ref_txt,
                                if should_keep { Some(keep) } else { None },
                            );
                            outcomes.push(split_o);
                        }
                    }
                }
                on_outcome(outcomes);
            }
            return Ok(());
        }

        for dev in order {
            let should_keep = keep_ids.contains(&dev.id);
            let o = self.bench_one(
                m,
                &dev,
                &dev,
                key,
                &image,
                &mut ref_img,
                &mut ref_txt,
                if should_keep { Some(keep) } else { None },
            );
            let try_split = !o.ok
                && dev.kind != DeviceKind::Cpu
                && ref_img.is_some()
                && m.vision
                    .iter()
                    .any(|v| v.fusion.as_ref().is_some_and(|f| f.inputs_embeds.is_some()));
            bal_rows.extend(
                crate::engine::balance::embedder_rows(std::slice::from_ref(&o), &m.name)
                    .into_iter()
                    .map(|(_, r)| r),
            );
            outcomes.push(o);
            if try_split && let Some(ref c) = cpu {
                let same_backend = match (self.backend_for(&dev), self.backend_for(c)) {
                    (Ok(b1), Ok(b2)) => Arc::ptr_eq(&b1, &b2),
                    _ => false,
                };
                if same_backend {
                    let split_o = self.bench_one(
                        m,
                        &dev,
                        c,
                        key,
                        &image,
                        &mut ref_img,
                        &mut ref_txt,
                        if should_keep { Some(keep) } else { None },
                    );
                    outcomes.push(split_o);
                }
            }
            on_outcome(outcomes);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn bench_one(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        key: &DeviceCacheKey,
        image: &RgbImage,
        ref_img: &mut Option<Vec<f32>>,
        ref_txt: &mut Option<Vec<f32>>,
        keep: Option<&mut HashMap<OutcomeKey, Embedder>>,
    ) -> BenchOutcome {
        self.bench_one_precision(
            m, dev, text_dev, key, image, None, false, ref_img, ref_txt, keep,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bench_one_precision(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        key: &DeviceCacheKey,
        image: &RgbImage,
        precision: Option<&str>,
        computing_fp16_ref: bool,
        ref_img: &mut Option<Vec<f32>>,
        ref_txt: &mut Option<Vec<f32>>,
        keep: Option<&mut HashMap<OutcomeKey, Embedder>>,
    ) -> BenchOutcome {
        let where_str = if dev.id == text_dev.id {
            dev.id.clone()
        } else {
            format!("{}+text:{}", dev.id, text_dev.id)
        };
        let prec_tag = precision.map(|p| format!(" [{p}]")).unwrap_or_default();
        let dir = self.compiled_dir(m, key);
        let blobs_before = count_files(&dir);
        let text_only = m.is_text_only();
        let is_multi_prec = precision.is_some();
        let attempt = (|| -> Result<(Embedder, BenchOutcome), WorkerError> {
            let started = Instant::now();
            let mut probe = crate::memory::MemProbe::start();
            let backend = self.embedder_backend(dev, text_only, precision)?;
            let is_ov = backend.is_openvino_backend();
            let target_tokens = if computing_fp16_ref {
                140
            } else {
                self.s.image_tokens
            };
            let mut e = Embedder::with_precision(
                backend,
                dev.clone(),
                m.clone(),
                target_tokens,
                Some(dir.clone()),
                Some(text_dev.clone()),
                precision.map(str::to_string),
            )?;
            e.load_all(true, true)?;
            probe.sample();
            let compile_ms = started.elapsed().as_secs_f64() * 1000.0;
            let cached = is_ov && count_files(&dir) == blobs_before;
            let runs = if dev.kind == DeviceKind::Cpu || computing_fp16_ref {
                1
            } else {
                3
            };
            let (img, img_ms) = if text_only {
                (Vec::new(), 0.0)
            } else if is_multi_prec && target_tokens != 140 {
                let (_, ms) = time_fn(|| e.embed_image(image, None), runs)?;
                let self_img = e.embed_image(image, Some(140))?;
                (self_img, ms)
            } else {
                time_fn(|| e.embed_image(image, None), runs)?
            };
            let text_runs = if dev.kind == text_dev.kind { runs } else { 1 };
            let (txt, txt_ms) = time_fn(|| e.embed_text(BENCH_TEXT, TextKind::Query), text_runs)?;
            let mem = probe.sample();
            let mem_mb = mem.map(|c| c.ram_mb);
            let vram_mb = mem.map_or(0.0, |c| c.vram_mb);
            let nan = VectorMath::has_non_finite(&img) || VectorMath::has_non_finite(&txt);
            let checked = computing_fp16_ref
                || !is_multi_prec
                || (ref_txt.is_some() && (text_only || ref_img.is_some()));
            let cos = if computing_fp16_ref
                || (!is_multi_prec && dev.kind == DeviceKind::Cpu && text_dev.kind == DeviceKind::Cpu)
            {
                if nan {
                    return Err(WorkerError::DeviceFailed(
                        "CPU reference output contains NaN".to_string(),
                    ));
                }
                *ref_img = Some(img);
                *ref_txt = Some(txt);
                1.0
            } else if is_multi_prec {
                match (ref_img.as_deref(), ref_txt.as_deref()) {
                    (ri, Some(rt)) => {
                        let c1 = if text_only {
                            1.0
                        } else if let Some(ri) = ri {
                            VectorMath::cosine(&img, ri).unwrap_or(f64::NAN)
                        } else {
                            1.0
                        };
                        let c2 = VectorMath::cosine(&txt, rt).unwrap_or(f64::NAN);
                        c1.min(c2)
                    }
                    _ => 1.0,
                }
            } else {
                let (Some(ri), Some(rt)) = (ref_img.as_deref(), ref_txt.as_deref()) else {
                    return Err(WorkerError::DeviceFailed("no CPU reference".to_string()));
                };
                let c1 = if text_only {
                    1.0
                } else {
                    VectorMath::cosine(&img, ri).unwrap_or(f64::NAN)
                };
                let c2 = VectorMath::cosine(&txt, rt).unwrap_or(f64::NAN);
                c1.min(c2)
            };
            let (ok, min_cos) = if is_multi_prec {
                (
                    DevicePolicy::accept_precision(cos, nan),
                    DevicePolicy::PRECISION_MIN_COSINE,
                )
            } else {
                (DevicePolicy::accept(cos, nan), DevicePolicy::MIN_COSINE)
            };
            let ok = DevicePolicy::accept_checked(ok, checked, &[dev, text_dev]);
            let err = if ok {
                None
            } else if nan {
                Some("output contains NaN".to_string())
            } else if !checked {
                Some("no CPU reference to check against".to_string())
            } else {
                Some(format!("cosine {cos:.4} below {min_cos}"))
            };
            let o = BenchOutcome {
                device: dev.clone(),
                model: m.name.clone(),
                ok,
                image_ms: img_ms,
                text_ms: txt_ms,
                cosine: cos,
                error: err,
                compile_ms,
                text_device: Some(text_dev.clone()),
                compile_cached: cached,
                precision: precision.map(str::to_string),
                mem_mb,
                vram_mb,
            };
            let dropped = if e.dropped_lengths.is_empty() {
                String::new()
            } else {
                let items: Vec<String> = e.dropped_lengths.iter().map(i32::to_string).collect();
                format!(" dropped lengths [{}]", items.join(","))
            };
            Log::info(&format!(
                "bench {} {where_str}{prec_tag}: ok={ok} compile={compile_ms:.0}ms image={img_ms:.1}ms text={txt_ms:.1}ms cos={cos:.6}{dropped}",
                m.name
            ));
            Ok((e, o))
        })();

        match attempt {
            Ok((e, o)) => {
                if o.ok
                    && let Some(map) = keep
                {
                    map.insert(outcome_key(&o), e);
                }
                o
            }
            Err(ex) => {
                let msg = match &ex {
                    WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
                    other => other.wire_message(),
                };
                Log::warn(&format!("bench {} {where_str}{prec_tag} failed: {msg}", m.name));
                BenchOutcome {
                    device: dev.clone(),
                    model: m.name.clone(),
                    ok: false,
                    image_ms: 0.0,
                    text_ms: 0.0,
                    cosine: f64::NAN,
                    error: Some(msg),
                    compile_ms: 0.0,
                    text_device: Some(text_dev.clone()),
                    compile_cached: false,
                    precision: precision.map(str::to_string),
                    mem_mb: None,
                    vram_mb: 0.0,
                }
            }
        }
    }

    fn ensure_nsfw(&mut self) -> Result<(), WorkerError> {
        if self.nsfw.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.ensure_nsfw_inner();
        crate::memory::log_step("load_nsfw");
        if res.is_ok() {
            self.note_residency_load(Slot::Nsfw, p0);
        }
        res
    }

    fn nsfw_cache_key(&mut self, model_hash: &str) -> Result<NsfwCacheKey, WorkerError> {
        let main = self.main_backend()?;
        Ok(NsfwCacheKey {
            runtime: main.name().to_string(),
            runtime_version: main.version().to_string(),
            npu_driver: main.npu_driver_version().to_string(),
            model_hash: model_hash.to_string(),
            setting: lite_tagged(
                amd_tagged(
                    NsfwCacheKey::setting_of(
                        &self.s.nsfw_device,
                        &self.s.nsfw_gpu_adapter,
                        &self.s.nsfw_precision,
                    ),
                    self.s.amd_experimental,
                ),
                self.s.lite_edition,
            ),
        })
    }

    fn nsfw_candidates(&mut self, model_hash: &str) -> Result<Vec<NsfwCandidate>, WorkerError> {
        let setting = self.s.nsfw_device.clone();
        let gpu_adapter = self.s.nsfw_gpu_adapter.clone();
        let cands = self.candidates(&setting, &gpu_adapter, "nsfw", model_hash, true, true)?;
        Ok(cands
            .into_iter()
            .map(|c| NsfwCandidate {
                device: c.device,
                backend: c.backend,
                cache_dir: c.cache_dir,
            })
            .collect())
    }

    fn ensure_nsfw_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::NSFW_FILTER.to_string()))?;
        self.make_room_for(Slot::Nsfw);
        if self.nsfw.take().is_some() {
            crate::memory::log_step("drop_nsfw");
            crate::memory::trim_working_set("drop nsfw");
        }
        let key = self.nsfw_cache_key(&m.hash)?;
        let cache_path = DataPaths::nsfw_cache(&self.home);
        let cached = if self.s.nsfw_precision == "auto" {
            NsfwCache::read(&cache_path, &key).and_then(|f| f.chosen)
        } else {
            None
        };
        let nsfw_cands = self.nsfw_candidates(&m.hash)?;
        let bench_img = RealEngine::bench_image();
        let fp32_ref = if self.s.nsfw_precision == "auto" && cached.is_none() {
            let cpu_cand = nsfw_cands.iter().find(|c| c.device.kind == DeviceKind::Cpu);
            NsfwGate::fp32_cpu_reference(cpu_cand, &m, &bench_img)
        } else {
            None
        };
        let loaded = NsfwGate::load(
            &nsfw_cands,
            &m,
            &self.s.nsfw_precision,
            cached.as_ref(),
            &bench_img,
            fp32_ref,
        )?;
        if let Some((chosen, rows)) = loaded.probed {
            let pick = self.nsfw_pick(&chosen, &m.hash);
            let f = NsfwCacheFile {
                key: Some(key),
                chosen: Some(chosen),
                rows,
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            };
            if let Err(e) = NsfwCache::write(&cache_path, &f) {
                Log::warn(&format!("nsfw cache write failed: {e}"));
            }
        }
        self.record_used(&m, &[&loaded.gate.filter.file]);
        if self.s.nsfw_precision == "auto" {
            crate::models::needs::not_needed(&m);
        }
        self.nsfw = Some(loaded.gate);
        Ok(())
    }

    fn balance_measured(
        &mut self,
        kind: &str,
        cands: &[(usize, br_contracts::model_pick::PickCandidate)],
        ms_per_cost: f64,
    ) -> Option<usize> {
        let main: Vec<DeviceInfo> = self
            .main_backend()
            .map(|b| b.devices().to_vec())
            .unwrap_or_default();
        let kps = self.keyframes_per_second();
        crate::engine::balance::pick_measured(&self.home, &main, &self.s, kps, kind, cands, ms_per_cost)
    }

    fn keyframes_per_second(&self) -> f64 {
        br_contracts::model_pick::keyframes_per_second(self.s.capture_monitors, self.s.capture_interval_ms)
    }

    fn embedder_pick(
        &mut self,
        choice: &DeviceChoice,
        result: &BenchResult,
        model_hash: &str,
    ) -> Option<br_contracts::model_pick::ModelPick> {
        use br_contracts::model_pick as mp;
        let row = result
            .devices
            .iter()
            .filter(|d| d.ok && d.ep == choice.ep && d.model.as_deref().is_none_or(|m| m == choice.model))
            .find(|d| d.device == choice.device)?;
        let target = mp::duty_target_ms(mp::EMBEDDER_DUTY, self.keyframes_per_second());
        let cand = mp::PickCandidate {
            class: choice.model.clone(),
            precision: choice.precision.clone(),
            device: choice.device_id.clone(),
            class_rank: 1,
            cost: row.image_ms,
            mem_mb: row.mem_mb,
            ok: true,
            headroom_ok: true,
            capped: false,
        };
        let key = self.pick_key(model_hash)?;
        Some(mp::ModelPick::of(
            mp::KIND_EMBEDDER,
            &cand,
            target,
            key,
            Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
        ))
    }

    fn nsfw_pick(
        &mut self,
        chosen: &crate::inference::nsfw_precision::NsfwChosen,
        model_hash: &str,
    ) -> Option<br_contracts::model_pick::ModelPick> {
        use br_contracts::model_pick as mp;
        let target = mp::duty_target_ms(mp::NSFW_DUTY, self.keyframes_per_second());
        let cand = mp::PickCandidate {
            class: self.s.nsfw_level.clone(),
            precision: Some(chosen.precision.clone()),
            device: chosen.device_id.clone(),
            class_rank: 1,
            cost: chosen.ms,
            mem_mb: chosen.mem_mb,
            ok: true,
            headroom_ok: true,
            capped: false,
        };
        let key = self.pick_key(model_hash)?;
        let pick = mp::ModelPick::of(
            mp::KIND_NSFW,
            &cand,
            target,
            key,
            Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
        );
        Log::info(&pick.diag_line(mp::PickSource::Auto));
        Some(pick)
    }

    fn pick_key(&mut self, model_hash: &str) -> Option<br_contracts::model_pick::PickKey> {
        let main = self.main_backend().ok()?;
        let mut ids: Vec<String> = main.devices().iter().map(|d| format!("{}:{}", d.id, d.ep)).collect();
        ids.sort();
        let (_, total) = crate::memory::system_memory_mb();
        Some(br_contracts::model_pick::PickKey {
            runtime: main.name().to_string(),
            runtime_version: main.version().to_string(),
            npu_driver: main.npu_driver_version().to_string(),
            model_hash: model_hash.to_string(),
            devices: ids.join(","),
            ram_mb: (total / 1024.0).round() as i64 * 1024,
        })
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

    fn ocr_pick(&mut self) -> Option<br_contracts::model_pick::ModelPick> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR)?;
        let key = self.pick_key(&m.hash)?;
        br_contracts::model_pick::read_pick(
            &DataPaths::ocr_cache(&self.home),
            br_contracts::model_pick::KIND_OCR,
            &key,
        )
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

    fn whisper_pick(&mut self, installed: &[WhisperModel]) -> Option<br_contracts::model_pick::ModelPick> {
        let key = self.pick_key("")?;
        let model_dir = self.s.model_dir.clone();
        let installed: Vec<&'static str> = installed.iter().map(|m| m.component_id()).collect();
        br_contracts::model_pick::read_pick_of_part(
            &DataPaths::whisper_cache(&self.home),
            br_contracts::model_pick::KIND_WHISPER,
            &key,
            &|p| {
                let comp = br_contracts::whisper_models::component_id(&p.class);
                installed
                    .contains(&comp)
                    .then(|| folder_hash(&ModelCatalog::dir(&model_dir, comp)))
            },
        )
    }

    fn bench_ner(&mut self) -> Option<Vec<br_contracts::NerBenchRow>> {
        use crate::models::ner::bench::{self as nb, NerBenchInput, NerBenchTarget};

        struct Target<'a> {
            backend: Arc<dyn IInferenceBackend>,
            device: DeviceInfo,
            manifest: &'a ModelManifest,
            file: String,
            cache_dir: Option<PathBuf>,
            loaded: Option<PiiNer>,
            reference: Option<Option<Vec<(i32, i32)>>>,
            seen: Option<Vec<(i32, i32)>>,
        }
        impl NerBenchTarget for Target<'_> {
            fn cpu_reference(&self) -> Option<Option<Vec<(i32, i32)>>> {
                self.reference.clone()
            }
            fn first_find(&mut self, spans: &[(i32, i32)]) {
                self.seen = Some(spans.to_vec());
            }
            fn load(&mut self) -> Result<(), String> {
                self.loaded = None;
                let n = PiiNer::new_with_file(
                    self.backend.as_ref(),
                    &self.device,
                    self.manifest,
                    &self.file,
                    self.cache_dir.as_deref(),
                )
                .map_err(|e| e.wire_message())?;
                self.loaded = Some(n);
                Ok(())
            }
            fn find(&mut self, text: &str) -> Result<Vec<(i32, i32)>, String> {
                let found = self
                    .loaded
                    .as_ref()
                    .ok_or_else(|| "NER not loaded".to_string())?
                    .find(&[text.to_string()])
                    .map_err(|e| e.wire_message())?;
                Ok(found
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| (e.start, e.length))
                    .collect())
            }
        }

        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NER)?;
        let spec = m.ner.clone()?;
        if !spec.tokenizer.is_empty() && m.is_absent(&spec.tokenizer) {
            return None;
        }
        if self.ner.is_some() {
            self.unload(Slot::Ner);
        }
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = NerBenchInput {
            private_mb: &mem,
            headroom_ok: &headroom,
        };
        let gpu_adapter = self.s.gpu_adapter.clone();
        let mut seen: HashSet<String> = HashSet::new();
        let mut rows = Vec::new();
        let mut cpu_reference: Option<Vec<(i32, i32)>> = None;
        for setting in br_contracts::ner_models::NER_BENCH_DEVICES {
            let Ok(cands) = self.candidates(setting, &gpu_adapter, "ner", &m.hash, false, false) else {
                continue;
            };
            let Some(c) = cands.into_iter().find(|c| {
                (c.device.kind == DeviceKind::Cpu) == (setting == "cpu") && !c.device.is_experimental()
            }) else {
                continue;
            };
            if !seen.insert(c.device.id.clone()) {
                continue;
            }
            let mut files = vec![spec.file.clone()];
            if setting == "cpu" && !spec.cpu_file.is_empty() {
                files.insert(0, spec.cpu_file.clone());
            }
            for file in files.into_iter().filter(|f| m.has_file(f)) {
                let mut target = Target {
                    backend: Arc::clone(&c.backend),
                    device: c.device.clone(),
                    manifest: &m,
                    file: file.clone(),
                    cache_dir: c.cache_dir.clone(),
                    loaded: None,
                    reference: None,
                    seen: None,
                };
                let precision = br_contracts::ner_models::bench_precision(file == spec.cpu_file);
                let row = nb::measure(precision, setting, &mut target, &input);
                if setting == "cpu" && file == spec.file && row.ok {
                    cpu_reference = target.seen.take();
                }
                rows.push(row);
            }
        }
        let amd = self.amd_devices();
        if !amd.is_empty()
            && m.has_file(&spec.file)
            && let Some(b) = self.amd_backend()
        {
            let mut passed = Vec::new();
            for d in amd {
                let setting = if d.kind == DeviceKind::Npu { "npu" } else { "gpu" };
                let mut target = Target {
                    backend: Arc::clone(&b),
                    device: d.clone(),
                    manifest: &m,
                    file: spec.file.clone(),
                    cache_dir: None,
                    loaded: None,
                    reference: Some(cpu_reference.clone()),
                    seen: None,
                };
                let row = nb::measure(
                    br_contracts::ner_models::bench_precision(false),
                    setting,
                    &mut target,
                    &input,
                );
                drop(target);
                if row.ok {
                    passed.push(d.id.clone());
                }
                rows.push(row);
            }
            self.record_amd_checked("ner", &m.hash, passed);
        }
        let mut picked = br_contracts::ner_models::mark_pick_in(
            &mut rows,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let ner_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, br_contracts::ner_models::pick_candidate(r)))
            .collect();
        if let Some(i) = self.balance_measured(br_contracts::model_pick::KIND_NER, &ner_cands, 1.0) {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        for r in &rows {
            Log::info(&format!(
                "bench ner {} {}: {} ms, +{} MB{}{}",
                r.precision,
                r.device,
                r.ms,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        if let Some(i) = picked
            && let Some(key) = self.pick_key(&m.hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_NER,
                &br_contracts::ner_models::pick_candidate(&rows[i]),
                br_contracts::model_pick::NER_MS,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::ner_cache(&self.home), pick));
        }
        (!rows.is_empty()).then_some(rows)
    }

    fn bench_whisper(&mut self) -> Option<Vec<br_contracts::WhisperBenchRow>> {
        use crate::audio::whisper_bench::{self as wb, WhisperBenchInput, WhisperBenchTarget};

        struct Target<'a> {
            model_dir: PathBuf,
            device: String,
            cache_dir: PathBuf,
            loaded: Option<WhisperGenAi>,
            language: &'a str,
        }
        impl WhisperBenchTarget for Target<'_> {
            fn load(&mut self) -> Result<(), String> {
                self.loaded = None;
                let w = WhisperGenAi::new(&self.model_dir, &self.device, Some(&self.cache_dir))
                    .map_err(|e| e.wire_message())?;
                self.loaded = Some(w);
                Ok(())
            }
            fn transcribe(&mut self, pcm: &[f32]) -> Result<String, String> {
                self.loaded
                    .as_ref()
                    .ok_or_else(|| "Whisper not loaded".to_string())?
                    .transcribe(pcm, self.language, Instant::now())
                    .map(|r| r.text)
                    .map_err(|e| e.wire_message())
            }
        }

        if !WhisperGenAi::runtime_present() {
            return None;
        }
        let installed = WhisperModel::installed(&self.s.model_dir);
        if installed.is_empty() {
            return Some(Vec::new());
        }
        let main = self.main_backend().ok()?;
        let devices = self.without_failed(&whisper_ov_devices(main.as_ref()));
        if self.whisper.is_some() {
            self.unload(Slot::Whisper);
        }
        let (pcm, expected) = crate::audio::bench_clip::bench_clip();
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = WhisperBenchInput {
            pcm: &pcm,
            expected,
            private_mb: &mem,
            headroom_ok: &headroom,
        };
        let _fast = FullSpeed::begin("whisper bench");
        let mut rows = Vec::new();
        for wm in &installed {
            let comp = wm.component_id();
            let model_dir = ModelCatalog::dir(&self.s.model_dir, comp);
            let cache_dir = self.whisper_cache_dir(main.as_ref(), comp, &model_dir);
            for dev in &devices {
                let mut target = Target {
                    model_dir: model_dir.clone(),
                    device: dev.id.clone(),
                    cache_dir: cache_dir.clone(),
                    loaded: None,
                    language: "en",
                };
                let row = wb::measure(wm.setting_name(), &dev.id, &mut target, &input);
                drop(target);
                rows.push(row);
            }
        }
        let mut picked = br_contracts::whisper_models::mark_pick_in(
            &mut rows,
            self.s.whisper_cap,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let cap = br_contracts::WhisperRule::Uncapped;
        let whisper_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, br_contracts::whisper_models::pick_candidate(r, cap)))
            .collect();
        let balanced = self
            .balance_measured(br_contracts::model_pick::KIND_WHISPER, &whisper_cands, 1000.0)
            .filter(|&i| br_contracts::whisper_models::keeps_up(&rows, i));
        if let Some(i) = balanced
            && br_contracts::whisper_models::cap_allows(self.s.whisper_cap, &rows[i].model)
        {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        for r in &rows {
            Log::info(&format!(
                "bench whisper {} {}: {} ms, rtf {}, +{} MB{}{}",
                r.model,
                r.device,
                r.ms,
                r.rtf,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        let uncapped = br_contracts::whisper_models::bench_pick_in(
            &rows,
            br_contracts::WhisperRule::Uncapped,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let hash = self.whisper_models_hash(&installed);
        if let Some(i) = balanced.or(uncapped).or(picked)
            && let Some(key) = self.pick_key(&hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_WHISPER,
                &br_contracts::whisper_models::pick_candidate(&rows[i], br_contracts::WhisperRule::Uncapped),
                br_contracts::model_pick::WHISPER_RTF,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::whisper_cache(&self.home), pick));
        }
        Some(rows)
    }

    fn bench_ocr(&mut self) -> Option<Vec<br_contracts::OcrBenchRow>> {
        use crate::models::ocr::bench::{
            self as ob, OcrBenchId, OcrBenchInput, OcrBenchLoad, OcrBenchTarget, OcrCandidate,
        };

        let in_use = self.ocr_model_in_use();

        fn joined(lines: Vec<br_contracts::OcrLine>) -> String {
            lines.into_iter().map(|l| l.text).collect::<Vec<_>>().join(" ")
        }

        struct BrOcr<'a> {
            st: &'a mut RealState,
            cand: OcrCandidate,
            seen: &'a mut HashSet<(String, String, String)>,
            refs: &'a mut HashMap<&'static str, String>,
            amd_passed: &'a mut Vec<String>,
            amd_device: Option<String>,
            check: Option<Option<String>>,
        }
        impl OcrBenchTarget for BrOcr<'_> {
            fn cpu_reference(&self) -> Option<Option<String>> {
                self.check.clone()
            }
            fn first_read(&mut self, text: &str) {
                if self.cand.device == "cpu" && self.cand.precision == OcrPrecision::Fp32 {
                    self.refs.insert(self.cand.model.as_str(), text.to_string());
                }
                if let Some(id) = self.amd_device.take() {
                    self.amd_passed.push(id);
                }
            }
            fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
                if self.st.ocr.is_some() {
                    self.st.unload(Slot::Ocr);
                }
                self.st.s.ocr_device = self.cand.device.to_string();
                self.st.s.ocr_model = self.cand.model.as_str().to_string();
                self.st.s.ocr_precision = self.cand.precision.as_str().to_string();
                if let Err(e) = self.st.ensure_ocr() {
                    return Err(if self.cand.device == "cpu" {
                        OcrBenchLoad::Failed(e.wire_message())
                    } else {
                        OcrBenchLoad::Absent
                    });
                }
                let dev = self.st.ocr.as_ref().map(|o| o.device.id.clone()).unwrap_or_default();
                let fell_back_to_cpu = self.cand.device != "cpu"
                    && self.st.ocr.as_ref().is_some_and(|o| o.device.kind == DeviceKind::Cpu);
                let wrong_model = fell_back_to_cpu || self.st.ocr_loaded_model != Some(self.cand.model);
                let key = (
                    dev,
                    self.cand.model.as_str().to_string(),
                    self.cand.precision.as_str().to_string(),
                );
                if wrong_model || !self.seen.insert(key) {
                    self.st.unload(Slot::Ocr);
                    return Err(OcrBenchLoad::Absent);
                }
                self.amd_device = self
                    .st
                    .ocr
                    .as_ref()
                    .filter(|o| o.device.is_experimental())
                    .map(|o| o.device.id.clone());
                self.check = self
                    .amd_device
                    .as_ref()
                    .map(|_| self.refs.get(self.cand.model.as_str()).cloned());
                Ok(OcrBenchId {
                    model: Some(self.cand.model.as_str().to_string()),
                    precision: Some(self.cand.precision.as_str().to_string()),
                    device: self.cand.device.to_string(),
                })
            }
            fn read(&mut self, img: &RgbImage) -> Result<String, String> {
                self.st
                    .ocr_onnx(img)
                    .map(joined)
                    .map_err(|e| e.wire_message())
            }
        }

        struct WinOcr<'a>(&'a mut RealState);
        impl OcrBenchTarget for WinOcr<'_> {
            fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
                self.0.win_ocr = None;
                self.0.ensure_windows_ocr().map_err(|_| OcrBenchLoad::Absent)?;
                Ok(OcrBenchId {
                    model: self.0.win_ocr.as_ref().map(|w| w.language.clone()),
                    precision: None,
                    device: "cpu".to_string(),
                })
            }
            fn read(&mut self, img: &RgbImage) -> Result<String, String> {
                self.0
                    .win_ocr
                    .as_ref()
                    .ok_or_else(|| "Windows OCR not loaded".to_string())?
                    .read(img)
                    .map(joined)
                    .map_err(|e| e.wire_message())
            }
        }

        let rendered = ob::ocr_bench_samples();
        let expected = rendered.as_ref().map(|_| ob::expected_text());
        let samples = rendered.unwrap_or_else(|| vec![RealEngine::bench_image()]);
        let best = std::cell::Cell::new(None);
        let codes = self.ocr_language_codes();
        let covered = ob::languages_covered(&codes, WindowsOcr::supports);
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = OcrBenchInput {
            samples: &samples,
            expected: expected.as_deref(),
            private_mb: &mem,
            headroom_ok: &headroom,
            best_ms: &best,
        };
        let had_win = self.win_ocr.is_some();
        let manifest = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR);
        let used_before = manifest.as_ref().and_then(crate::models::needs::used_files);
        let cands = manifest
            .as_ref()
            .map(|m| ob::candidates(|f| m.has_file(f)))
            .unwrap_or_default();
        let saved = (
            self.s.ocr_device.clone(),
            self.s.ocr_model.clone(),
            self.s.ocr_precision.clone(),
            self.s.ocr_precision_best,
        );
        self.s.ocr_precision_best = false;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut refs: HashMap<&'static str, String> = HashMap::new();
        let mut amd_passed: Vec<String> = Vec::new();
        let any_amd = !self.amd_devices().is_empty();
        self.amd_bench_kind = Some("ocr");
        for cand in cands {
            let mut target = BrOcr {
                st: self,
                cand,
                seen: &mut seen,
                refs: &mut refs,
                amd_passed: &mut amd_passed,
                amd_device: None,
                check: None,
            };
            rows.extend(ob::measure(br_contracts::OCR_BENCH_BR, true, &mut target, &input));
        }
        self.amd_bench_kind = None;
        if any_amd && let Some(m) = manifest.as_ref() {
            self.record_amd_checked("ocr", &m.hash, amd_passed);
        }
        (
            self.s.ocr_device,
            self.s.ocr_model,
            self.s.ocr_precision,
            self.s.ocr_precision_best,
        ) = saved;
        if self.ocr.is_some() {
            self.unload(Slot::Ocr);
        }
        rows.extend(ob::measure(br_contracts::OCR_BENCH_WINDOWS, covered, &mut WinOcr(self), &input));
        if !had_win {
            self.win_ocr = None;
        }
        let target_ms = br_contracts::model_pick::duty_target_ms(
            br_contracts::model_pick::OCR_DUTY,
            br_contracts::model_pick::keyframes_per_second(self.s.capture_monitors, self.s.capture_interval_ms),
        );
        let mut picked = br_contracts::ocr_models::mark_pick_in(
            &mut rows,
            target_ms,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let ocr_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.engine == br_contracts::OCR_BENCH_BR)
            .map(|(i, r)| (i, br_contracts::ocr_models::pick_candidate(r)))
            .collect();
        if let Some(i) = self.balance_measured(br_contracts::model_pick::KIND_OCR, &ocr_cands, 1.0) {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        if self.s.ocr_model.trim() == "auto" {
            picked = br_contracts::ocr_models::ask_before_lite(
                &mut rows,
                picked,
                in_use,
                target_ms,
                br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
            );
        }
        if let Some(m) = manifest.clone() {
            let pick_files = picked.and_then(|i| {
                let p = br_contracts::model_pick::ModelPick::of(
                    br_contracts::model_pick::KIND_OCR,
                    &br_contracts::ocr_models::pick_candidate(&rows[i]),
                    target_ms,
                    br_contracts::model_pick::PickKey::default(),
                    String::new(),
                );
                br_contracts::ocr_models::pick_files(
                    &self.s.ocr_model,
                    &self.s.ocr_precision,
                    &self.s.ocr_device,
                    self.s.lite_edition,
                    &p,
                )
            });
            let mut files = used_before.unwrap_or_default();
            if let Some(pf) = pick_files {
                let choice = br_contracts::ocr_models::choice_files();
                files.retain(|f| !choice.contains(&f.as_str()));
                files.extend(pf.iter().map(|f| (*f).to_string()));
            }
            self.write_or_defer(Box::new(move || {
                let refs: Vec<&str> = files.iter().map(String::as_str).collect();
                crate::models::needs::used(&m, &refs);
            }));
        }
        for r in &rows {
            Log::info(&format!(
                "bench ocr {} {} {} {}: {} ms, +{} MB{}{}",
                r.engine,
                r.model.as_deref().unwrap_or("-"),
                r.precision.as_deref().unwrap_or("-"),
                r.device,
                r.ms,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else if r.advised { " advised, the user decides" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        if let (Some(m), Some(i)) = (manifest.as_ref(), picked)
            && let Some(key) = self.pick_key(&m.hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_OCR,
                &br_contracts::ocr_models::pick_candidate(&rows[i]),
                target_ms,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::ocr_cache(&self.home), pick));
        }
        (!rows.is_empty()).then_some(rows)
    }

    fn bench_nsfw(&mut self) -> Option<Vec<br_contracts::NsfwBenchRow>> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER)?;
        let key = self.nsfw_cache_key(&m.hash).ok()?;
        let nsfw_cands = self.nsfw_candidates(&m.hash).ok()?;
        let bal_main: Vec<DeviceInfo> = self
            .main_backend()
            .map(|b| b.devices().to_vec())
            .unwrap_or_default();
        let bal_home = self.home.clone();
        let bal_s = self.s.clone();
        let bal_kps = self.keyframes_per_second();
        let balance = move |fresh: &[br_contracts::hw_balance::BalanceOption]| {
            use crate::engine::balance as hb;
            hb::BalanceStore::record(
                &bal_home,
                &hb::store_key(&bal_main),
                br_contracts::model_pick::KIND_NSFW,
                fresh.to_vec(),
            );
            let p = hb::pick(&bal_home, &bal_main, &bal_s, bal_kps, br_contracts::model_pick::KIND_NSFW, fresh)?;
            Log::info(&p.line);
            Some(p.index)
        };
        let auto_precision = self.s.nsfw_precision.trim().is_empty() || self.s.nsfw_precision == "auto";
        let _floor = crate::memory::bench_floor();
        let (rows, chosen) = NsfwGate::bench_all(
            &nsfw_cands,
            &m,
            &RealEngine::bench_image(),
            5,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
            auto_precision.then_some(&balance as &crate::models::nsfw_gate::BalanceFn),
        );
        if let Some(c) = chosen {
            let pick = self.nsfw_pick(&c, &m.hash);
            let f = NsfwCacheFile {
                key: Some(key),
                chosen: Some(c),
                rows: rows.clone(),
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            };
            let path = DataPaths::nsfw_cache(&self.home);
            self.write_or_defer(Box::new(move || {
                if let Err(e) = NsfwCache::write(&path, &f) {
                    Log::warn(&format!("nsfw cache write failed: {e}"));
                }
            }));
        }
        Some(rows)
    }

    fn candidates(
        &mut self,
        setting: &str,
        gpu_adapter: &str,
        tag: &str,
        model_hash: &str,
        allow_npu: bool,
        auto_discrete: bool,
    ) -> Result<Vec<BackendCandidate>, WorkerError> {
        let mut available: Vec<DeviceInfo> = Vec::new();
        let mut backend_map: HashMap<String, Arc<dyn IInferenceBackend>> = HashMap::new();
        if matches!(setting, "auto" | "npu" | "igpu")
            && let Ok(main) = self.main_backend()
            && main.is_openvino_backend()
        {
            for d in main
                .devices()
                .iter()
                .filter(|d| d.kind != DeviceKind::Cpu && (allow_npu || d.kind != DeviceKind::Npu))
            {
                backend_map.insert(d.id.clone(), Arc::clone(&main));
                available.push(d.clone());
            }
        }
        let cpu_ort = self.cpu_ort_backend()?;
        if self.probe_dml
            && (setting == "gpu" || (setting == "auto" && auto_discrete))
            && let Some(dml) = dml_device(gpu_adapter, tag)
        {
            backend_map.insert(dml.id.clone(), Arc::clone(&cpu_ort));
            available.push(dml);
        }
        if tag == "nsfw" && setting != "cpu" {
            let amd = self.amd_devices();
            if let Some(b) = self.amd_backend() {
                for d in amd {
                    backend_map.insert(d.id.clone(), Arc::clone(&b));
                    available.push(d);
                }
            }
        }
        if matches!(tag, "ocr" | "ner") && setting != "cpu" {
            let amd = self.amd_devices();
            if !amd.is_empty()
                && let Some(b) = self.amd_backend()
            {
                let checked = (self.amd_bench_kind != Some(tag)).then(|| {
                    crate::inference::amd_checked::AmdChecked::load(&DataPaths::amd_checked(&self.home))
                });
                for d in amd {
                    if checked.as_ref().is_none_or(|c| c.passed(tag, model_hash, &d.id)) {
                        backend_map.insert(d.id.clone(), Arc::clone(&b));
                        available.push(d);
                    }
                }
            }
        }
        if let Some(cpu) = cpu_ort
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
        {
            backend_map.insert(cpu.id.clone(), Arc::clone(&cpu_ort));
            available.push(cpu);
        }

        let mut order = self.without_failed(&NsfwDevicePlan::order(setting, &available));
        if setting == "auto" {
            let plan = self.power.plan();
            let npu_only = match tag {
                "nsfw" => false,
                "ocr" => plan.paddle_npu_only && !self.windows_ocr_lacks_language(),
                _ => false,
            };
            order.retain(|d| {
                (!npu_only || d.kind == DeviceKind::Npu)
                    && (plan.igpu_allowed || d.kind != DeviceKind::Gpu)
            });
            if matches!(tag, "ocr" | "nsfw") {
                let main: Vec<DeviceInfo> = self
                    .main_backend()
                    .map(|b| b.devices().to_vec())
                    .unwrap_or_default();
                crate::engine::balance::order_unmeasured(&self.home, &main, &self.s, tag, &mut order);
            }
        }
        let ov_cache = if order.iter().any(|d| d.ep == "OpenVINO") {
            let main = self.main_backend()?;
            let gdrv = main.gpu_driver_version();
            let drv = if gdrv.is_empty() {
                main.npu_driver_version().to_string()
            } else {
                format!("{}|gpu={gdrv}", main.npu_driver_version())
            };
            let cache_id = DeviceCacheKey {
                runtime: main.name().to_string(),
                runtime_version: main.version().to_string(),
                npu_driver: drv,
                model_hash: model_hash.to_string(),
                setting: String::new(),
                image_tokens: 0,
                policy: 0,
            }
            .compiled_id();
            Some(DeviceCache::compiled_dir(
                &DataPaths::compiled_cache(&self.home),
                tag,
                &cache_id,
            ))
        } else {
            None
        };

        let order_log: Vec<String> = order
            .iter()
            .map(|d| format!("{} {} {}", NsfwDevicePlan::label(d), d.ep, d.id))
            .collect();
        Log::info(&format!(
            "{tag} device order ({setting}): {}",
            order_log.join(", ")
        ));

        Ok(order
            .into_iter()
            .map(|d| {
                let cache_dir = if d.ep == "OpenVINO" {
                    ov_cache.clone()
                } else {
                    None
                };
                let backend = Arc::clone(&backend_map[&d.id]);
                BackendCandidate {
                    device: d,
                    backend,
                    cache_dir,
                }
            })
            .collect())
    }

    fn ocr_language_codes(&self) -> Vec<String> {
        if !self.s.ocr_languages.eq_ignore_ascii_case("auto") && !self.s.ocr_languages.trim().is_empty() {
            return self
                .s
                .ocr_languages
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
        }
        let mut list = match user_profile_languages() {
            Ok(v) => v,
            Err(e) => {
                Log::warn(&format!("user profile languages: {e}"));
                Vec::new()
            }
        };
        if !list
            .iter()
            .any(|l| l.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("en")))
        {
            list.push("en-US".to_string());
        }
        list
    }

    fn ensure_windows_ocr(&mut self) -> Result<(), WorkerError> {
        if self.win_ocr.is_some() {
            return Ok(());
        }
        let codes = self.ocr_language_codes();
        let ocr = WindowsOcr::try_create(&codes)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::WINDOWS_OCR.to_string()))?;
        Log::info(&format!("windows ocr ready ({})", ocr.language));
        self.win_ocr = Some(ocr);
        Ok(())
    }

    fn ensure_ocr(&mut self) -> Result<(), WorkerError> {
        if self.ocr.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let saved = (
            self.s.ocr_model.clone(),
            self.s.ocr_precision.clone(),
            self.s.ocr_device.clone(),
        );
        let auto = saved.0 == "auto" || saved.1 == "auto" || saved.2 == "auto";
        let pick = if auto { self.ocr_pick() } else { None };
        let (m, p, d, used) =
            br_contracts::ocr_models::apply_pick(&saved.0, &saved.1, &saved.2, pick.as_ref());
        self.s.ocr_model = m;
        self.s.ocr_precision = p;
        self.s.ocr_device = d;
        let res = self.ensure_ocr_inner();
        if res.is_ok() {
            match pick.as_ref().filter(|_| used == br_contracts::model_pick::PickSource::Auto) {
                Some(p) => Log::info(&p.diag_line(used)),
                None => Log::info(&format!(
                    "diag pick ocr: {} {} {} - - ({})",
                    self.ocr_loaded_model.map_or("-", |m| m.as_str()),
                    self.s.ocr_precision,
                    self.s.ocr_device,
                    used.as_str()
                )),
            }
        }
        (self.s.ocr_model, self.s.ocr_precision, self.s.ocr_device) = saved;
        match &res {
            Ok(()) => {
                self.last_ocr_err = None;
                crate::memory::log_step("load_ocr");
                self.note_residency_load(Slot::Ocr, p0);
            }
            Err(e) => {
                let msg = e.to_string();
                if self.last_ocr_err.as_deref() != Some(msg.as_str()) {
                    Log::warn(&format!("ocr not loaded: {msg}"));
                    self.last_ocr_err = Some(msg);
                }
            }
        }
        res
    }

    fn ensure_ocr_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::OCR.to_string()))?;
        let spec = m
            .ocr
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ocr manifest lacks ocr".into()))?;
        let codes = self.ocr_language_codes();
        let lite = self.s.lite_edition;
        let chosen = OcrModel::resolve(&self.s.ocr_model, lite);
        let keep = chosen.manifest_model();
        let mut rec_all: Vec<OcrRecSpec> = spec
            .rec
            .iter()
            .filter(|r| !r.model.is_empty() && r.model == keep)
            .take(1)
            .cloned()
            .collect();
        let br_wanted = !rec_all.is_empty();
        let mut active_model = chosen;
        let mut active_rec_absent = false;
        let mut fallback_from: Option<OcrModel> = None;
        if let Some(r) = rec_all.iter_mut().find(|r| !r.model.is_empty()) {
            if let Some(f) = chosen
                .precisions()
                .iter()
                .map(|&p| chosen.file(p))
                .find(|f| m.has_file(f))
            {
                r.file = f.to_string();
            } else {
                let fb_rec = chosen.fallback_order().iter().copied().find_map(|fb| {
                    let spec_fb = spec.rec.iter().find(|cand| cand.model == fb.manifest_model())?;
                    let file = fb
                        .precisions()
                        .iter()
                        .map(|&p| fb.file(p))
                        .find(|f| m.has_file(f))?;
                    Some((fb, spec_fb, file))
                });
                if let Some((fb, spec_fb, file)) = fb_rec {
                    *r = spec_fb.clone();
                    r.file = file.to_string();
                    active_model = fb;
                    fallback_from = Some(fb);
                } else {
                    active_rec_absent = true;
                }
            }
        }
        let chosen_absent = fallback_from.is_some() || active_rec_absent;
        let absent: Vec<&str> = rec_all
            .iter()
            .map(|r| r.dict.as_str())
            .filter(|f| m.is_absent(f))
            .collect();
        if !absent.is_empty() {
            crate::models::needs::need(&m, &absent);
        }
        let recs: Vec<OcrRecSpec> = rec_all
            .iter()
            .filter(|r| !active_rec_absent && !m.is_absent(&r.dict))
            .cloned()
            .collect();
        if recs.is_empty() || m.is_absent(&spec.det.file) {
            if active_rec_absent {
                let setting = self.s.ocr_device.clone();
                let class = self
                    .candidates(&setting, "auto", "ocr", &m.hash, true, false)
                    .ok()
                    .and_then(|c| c.first().map(|c| ocr_device_class(&c.device)))
                    .unwrap_or(OcrDeviceClass::Cpu);
                let p = OcrPrecision::resolve(&self.s.ocr_precision, class, lite);
                crate::models::needs::need(&m, &[chosen.file(p)]);
            }
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::OCR.to_string(),
            ));
        }
        let rec_names: Vec<&str> = recs.iter().map(|r| r.name.as_str()).collect();
        Log::info(&format!(
            "ocr languages [{}] -> recognisers [{}]",
            codes.join(", "),
            rec_names.join(", ")
        ));
        let setting = self.s.ocr_device.clone();
        let cands = self.candidates(&setting, "auto", "ocr", &m.hash, true, false)?;
        if br_wanted && chosen_absent
            && let Some(c) = cands.first()
        {
            let p = OcrPrecision::resolve(&self.s.ocr_precision, ocr_device_class(&c.device), lite);
            if fallback_from.is_some() && m.is_absent(chosen.dict()) {
                crate::models::needs::need(&m, &[chosen.file(p), chosen.dict()]);
            } else {
                crate::models::needs::need(&m, &[chosen.file(p)]);
            }
        }
        self.make_room_for(Slot::Ocr);
        match self.try_build_ocr(&m, spec, &recs[0], &cands, chosen, active_model) {
            Ok((o, npu_failed, used)) => {
                let used: Vec<&str> = used.iter().map(String::as_str).collect();
                self.record_used(&m, &used);
                if let Some(fb) = fallback_from {
                    if self.ocr_fallback_logged != Some((chosen, fb)) {
                        Log::info(&format!(
                            "ocr: {} not on disk, reading with {} until it is",
                            chosen.as_str(),
                            fb.as_str()
                        ));
                        self.ocr_fallback_logged = Some((chosen, fb));
                    }
                } else {
                    self.ocr_fallback_logged = None;
                }
                self.ocr_loaded_model = Some(active_model);
                self.paddle_npu_failed |= npu_failed;
                self.ocr = Some(o);
                Ok(())
            }
            Err((err, npu_failed)) => {
                self.paddle_npu_failed |= npu_failed;
                Err(err)
            }
        }
    }

    fn try_build_ocr(
        &self,
        m: &ModelManifest,
        spec: &OcrSpec,
        rec: &OcrRecSpec,
        cands: &[BackendCandidate],
        chosen: OcrModel,
        active_model: OcrModel,
    ) -> Result<(PaddleOcr, bool, Vec<String>), (WorkerError, bool)> {
        let lite = self.s.lite_edition;
        let mut last: Option<String> = None;
        let mut npu_failed = false;
        for c in cands {
            let started = Instant::now();
            let mut rec = rec.clone();
            if !rec.model.is_empty() {
                let class = ocr_device_class(&c.device);
                let (want, pick) = if self.s.ocr_precision_best {
                    let order: &[OcrPrecision] = match class {
                        OcrDeviceClass::Cpu => &[
                            OcrPrecision::Fp32,
                            OcrPrecision::Fp16,
                            OcrPrecision::Int8,
                        ],
                        OcrDeviceClass::OpenVino | OcrDeviceClass::DirectMl => {
                            &[OcrPrecision::Fp16, OcrPrecision::Fp32]
                        }
                    };
                    (
                        order[0],
                        order
                            .iter()
                            .map(|&p| active_model.file(p))
                            .find(|f| m.has_file(f)),
                    )
                } else {
                    let want = OcrPrecision::resolve(&self.s.ocr_precision, class, lite);
                    let pick = std::iter::once(want)
                        .chain(want.fallbacks())
                        .filter(|p| class == OcrDeviceClass::Cpu || !p.cpu_only())
                        .map(|p| active_model.file(p))
                        .find(|f| m.has_file(f));
                    let wanted_ok = class == OcrDeviceClass::Cpu || !want.cpu_only();
                    if active_model == chosen && pick != Some(active_model.file(want)) && wanted_ok
                    {
                        crate::models::needs::need(m, &[active_model.file(want)]);
                    }
                    (want, pick)
                };
                match pick {
                    Some(f) => rec.file = f.to_string(),
                    None => {
                        Log::info(&format!(
                            "ocr: {} {} has no file for {}; next device",
                            active_model.as_str(),
                            want.as_str(),
                            NsfwDevicePlan::label(&c.device)
                        ));
                        if c.device.kind == DeviceKind::Npu {
                            npu_failed = true;
                        }
                        continue;
                    }
                }
            }
            let used = vec![spec.det.file.clone(), rec.file.clone(), rec.dict.clone()];
            match PaddleOcr::new(
                Arc::clone(&c.backend),
                c.device.clone(),
                m,
                &rec,
                c.cache_dir.as_deref(),
                None,
            )
            .and_then(|mut o| {
                o.warm_up()?;
                Ok(o)
            }) {
                Ok(o) => {
                    let label = NsfwDevicePlan::label(&c.device);
                    Log::info(&format!(
                        "ocr on {label} ({} {}): [{}] main {}, load {} ms",
                        c.device.ep,
                        c.device.id,
                        rec.name,
                        rec.file,
                        started.elapsed().as_millis()
                    ));
                    return Ok((o, npu_failed, used));
                }
                Err(WorkerError::DeviceFailed(detail)) => {
                    let msg = WorkerErrors::clean(&detail);
                    Log::warn(&format!(
                        "ocr on {} ({} {}) failed: {msg}",
                        NsfwDevicePlan::label(&c.device),
                        c.device.ep,
                        c.device.id
                    ));
                    if c.device.kind == DeviceKind::Npu {
                        npu_failed = true;
                    }
                    last = Some(msg);
                }
                Err(e) => {
                    return Err((e, npu_failed));
                }
            }
        }
        Err((
            WorkerError::DeviceFailed(match last {
                None => "ocr has no device".to_string(),
                Some(l) => format!("ocr failed on every device ({l})"),
            }),
            npu_failed,
        ))
    }

    fn ocr_onnx(&mut self, rgb: &RgbImage) -> Result<Vec<OcrLine>, WorkerError> {
        self.ensure_ocr()?;
        self.residency.touch(Slot::Ocr, Instant::now());
        let dev = self.ocr.as_ref().expect("ocr").device.clone();
        let dev_label = NsfwDevicePlan::label(&dev);
        let res = run_usage("ocr", ModelCatalog::OCR, &dev_label, || {
            self.ocr.as_mut().expect("ocr").read(rgb)
        });
        match res {
            Ok(lines) => {
                self.run_failures.remove("ocr");
                Ok(lines)
            }
            Err(e) => Err(self.record_failure("ocr", e, &[dev])),
        }
    }

    fn ensure_ner(&mut self) -> Result<(), WorkerError> {
        if self.ner.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.ensure_ner_inner();
        if matches!(res, Err(WorkerError::ModelNotInstalled(_))) {
            if !self.ner_missing_noted {
                self.ner_missing_noted = true;
                Log::info("ner: model not installed; pattern redaction still runs, checked again every minute");
            }
            return res;
        }
        crate::memory::log_step("load_ner");
        if res.is_ok() {
            self.note_residency_load(Slot::Ner, p0);
        }
        res
    }

    fn ensure_ner_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NER)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()))?;
        let spec = m
            .ner
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ner manifest lacks ner".into()))?;
        if !spec.tokenizer.is_empty() && m.is_absent(&spec.tokenizer) {
            crate::models::needs::need(&m, &[spec.tokenizer.as_str()]);
            return Err(WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()));
        }
        self.make_room_for(Slot::Ner);
        let ner_pick = if self.s.ner_precision.trim() == "auto" {
            self.pick_key(&m.hash).and_then(|key| {
                br_contracts::model_pick::read_pick(
                    &DataPaths::ner_cache(&self.home),
                    br_contracts::model_pick::KIND_NER,
                    &key,
                )
            })
        } else {
            None
        };
        let (setting, cpu_file_allowed, source) = br_contracts::ner_models::apply_pick(
            &self.s.ner_precision,
            &self.s.ocr_device,
            &self.s.device,
            ner_pick.as_ref(),
        );
        let gpu_adapter = self.s.gpu_adapter.clone();
        let cands = self.candidates(&setting, &gpu_adapter, "ner", &m.hash, false, false)?;
        let had_cands = !cands.is_empty();
        let mut any_file = false;
        let mut last: Option<String> = None;
        for c in cands {
            let on_cpu = c.device.kind == DeviceKind::Cpu;
            let on_cpu = on_cpu && cpu_file_allowed;
            let want = if on_cpu && !spec.cpu_file.is_empty() {
                spec.cpu_file.as_str()
            } else {
                spec.file.as_str()
            };
            let pick = if on_cpu && !spec.cpu_file.is_empty() && m.has_file(&spec.cpu_file) {
                Some(spec.cpu_file.as_str())
            } else if m.has_file(&spec.file) {
                Some(spec.file.as_str())
            } else {
                None
            };
            if pick != Some(want) && !want.is_empty() {
                crate::models::needs::need(&m, &[want]);
            }
            let Some(file) = pick else {
                Log::info(&format!(
                    "ner: {want} not on disk for {}; next device",
                    NsfwDevicePlan::label(&c.device)
                ));
                continue;
            };
            any_file = true;
            let started = Instant::now();
            match PiiNer::new_with_file(
                c.backend.as_ref(),
                &c.device,
                &m,
                file,
                c.cache_dir.as_deref(),
            ) {
                Ok(n) => {
                    let label = NsfwDevicePlan::label(&c.device);
                    Log::info(&format!(
                        "ner on {label} ({} {}): {file}, load {} ms",
                        c.device.ep,
                        c.device.id,
                        started.elapsed().as_millis()
                    ));
                    let precision = br_contracts::ner_models::bench_precision(file == spec.cpu_file);
                    match ner_pick.as_ref().filter(|p| {
                        p.device == setting
                            && (p.precision.as_deref() == Some("int8")) == (precision == "int8")
                    }) {
                        Some(p) => Log::info(&p.diag_line(source)),
                        None => Log::info(&format!(
                            "diag pick ner: ner {precision} {setting} - - ({})",
                            source.as_str()
                        )),
                    }
                    if spec.tokenizer.is_empty() {
                        self.record_used(&m, &[file]);
                    } else {
                        self.record_used(&m, &[file, spec.tokenizer.as_str()]);
                    }
                    self.ner = Some(n);
                    return Ok(());
                }
                Err(e) => {
                    let msg = match &e {
                        WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
                        other => other.wire_message(),
                    };
                    Log::warn(&format!(
                        "ner on {} ({} {}) failed: {msg}",
                        NsfwDevicePlan::label(&c.device),
                        c.device.ep,
                        c.device.id
                    ));
                    last = Some(msg);
                }
            }
        }
        if !any_file && had_cands {
            return Err(WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()));
        }
        Err(WorkerError::DeviceFailed(match last {
            None => "ner has no device".to_string(),
            Some(l) => format!("ner failed on every device ({l})"),
        }))
    }

    fn run_ner(&mut self, texts: &[String]) -> Result<Vec<Option<Vec<OcrEntity>>>, WorkerError> {
        for attempt in 0..2 {
            self.ensure_ner()?;
            self.residency.touch(Slot::Ner, Instant::now());
            let dev = self.ner.as_ref().expect("ner").device().clone();
            let dev_label = NsfwDevicePlan::label(&dev);
            let res = run_usage("ner", ModelCatalog::NER, &dev_label, || {
                self.ner.as_ref().expect("ner").find(texts)
            });
            match res {
                Ok(ents) => {
                    self.run_failures.remove("ner");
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

    fn load_whisper(&mut self) -> Result<(), WorkerError> {
        if self.whisper.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.load_whisper_inner();
        *self.whisper_loading.lock().unwrap_or_else(|e| e.into_inner()) = None;
        crate::memory::log_step("load_whisper");
        if res.is_ok() {
            self.note_residency_load(Slot::Whisper, p0);
        }
        res
    }

    fn load_whisper_inner(&mut self) -> Result<(), WorkerError> {
        let installed = WhisperModel::installed(&self.s.model_dir);
        if installed.is_empty() {
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::WHISPER.to_string(),
            ));
        }
        if !WhisperGenAi::runtime_present() {
            return Err(WorkerError::DeviceFailed(
                "OpenVINO GenAI runtime not found".to_string(),
            ));
        }
        self.make_room_for(Slot::Whisper);
        let main = self.main_backend()?;
        let ov_devs = whisper_ov_devices(main.as_ref());
        let mut devices = self.without_failed(&DevicePolicy::whisper_allowed(&self.s.device, &ov_devs));
        let pick = self.whisper_pick(&installed);
        let (model, pick_dev, source) =
            br_contracts::whisper_models::apply_pick(&self.s.whisper_model, self.s.whisper_cap, pick.as_ref());
        if self.s.device.trim() == "auto"
            && let Some(id) = pick_dev.as_deref()
            && !devices.iter().any(|d| d.id == id)
            && let Some(d) = self.without_failed(&ov_devs).into_iter().find(|d| d.id == id)
        {
            devices.insert(0, d);
        }
        let pick_dev_usable = pick_dev
            .as_deref()
            .is_some_and(|id| devices.iter().any(|d| d.id == id));
        let setting = match model {
            Some(m) if source != br_contracts::model_pick::PickSource::Auto || pick_dev_usable => m,
            _ => self.s.whisper_model.clone(),
        };
        let capped: Vec<WhisperModel> = installed
            .iter()
            .copied()
            .filter(|m| {
                source == br_contracts::model_pick::PickSource::User
                    || br_contracts::whisper_models::cap_allows(self.s.whisper_cap, m.setting_name())
            })
            .collect();
        let usable = if capped.is_empty() { installed.clone() } else { capped };
        let mut attempts: Vec<(DeviceInfo, WhisperModel)> = Vec::new();
        if let Some(id) = pick_dev.as_deref()
            && let Some(dev) = devices.iter().find(|d| d.id == id)
            && let Some(wm) = WhisperModel::from_setting(&setting).filter(|m| usable.contains(m))
        {
            attempts.push((dev.clone(), wm));
        }
        for dev in &devices {
            if let Some(wm) = WhisperModel::pick(&setting, dev.kind, &usable)
                && !attempts.iter().any(|(d, m)| d.id == dev.id && *m == wm)
            {
                attempts.push((dev.clone(), wm));
            }
        }
        let _fast = FullSpeed::begin("whisper load");
        let mut last: Option<WorkerError> = None;
        for (dev, wm) in attempts {
            let comp = wm.component_id();
            let model_dir = ModelCatalog::dir(&self.s.model_dir, comp);
            let cache_dir = self.whisper_cache_dir(main.as_ref(), comp, &model_dir);
            *self.whisper_loading.lock().unwrap_or_else(|e| e.into_inner()) = Some(comp);
            match WhisperGenAi::new(&model_dir, &dev.id, Some(&cache_dir)) {
                Ok(w) => {
                    Log::info(&format!("whisper {comp} on {} ({})", dev.label(), dev.id));
                    match pick.as_ref().filter(|p| {
                        source == br_contracts::model_pick::PickSource::Auto
                            && p.class == wm.setting_name()
                            && p.device == dev.id
                    }) {
                        Some(p) => Log::info(&p.diag_line(source)),
                        None => Log::info(&format!(
                            "diag pick whisper: {} {} {} - - ({})",
                            wm.setting_name(),
                            br_contracts::whisper_models::SHIPPED_PRECISION,
                            dev.id,
                            source.as_str()
                        )),
                    }
                    self.whisper = Some(w);
                    self.whisper_device = Some(dev.clone());
                    self.whisper_model = Some(wm);
                    return Ok(());
                }
                Err(e) => {
                    Log::warn(&format!(
                        "whisper {comp} on {} ({}) failed: {}",
                        dev.label(),
                        dev.id,
                        e.wire_message()
                    ));
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| {
            WorkerError::DeviceFailed("Whisper failed on every device".to_string())
        }))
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
            let n = self.run_failures.get(component).copied().unwrap_or(0) + 1;
            if n < RUN_FAILURES_BEFORE_REPLAN {
                self.run_failures.insert(component.to_string(), n);
                return err;
            }
            self.run_failures.remove(component);
            let mut ids = Vec::new();
            for d in devices {
                if d.kind != DeviceKind::Cpu {
                    self.failed_devices.insert(d.id.clone());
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
            if !moved.is_empty() {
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
        let res = {
            let _turn = self.devices.enter(DeviceGate::key(&dev), true);
            run_usage("ocr", ModelCatalog::OCR, &dev_label, || ocr.read(rgb))
        };
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Ocr);
        if st.ocr.is_none() {
            st.ocr = Some(ocr);
        }
        let res = match res {
            Ok(lines) => {
                st.run_failures.remove("ocr");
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
        let res = {
            let _turn = self.devices.enter(DeviceGate::key(&dev), false);
            run_usage("nsfw_filter", ModelCatalog::NSFW_FILTER, &label, || gate.filter.score(rgb))
        };
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Nsfw);
        if st.nsfw.is_none() {
            st.nsfw = Some(gate);
        }
        self.slot_back.notify_all();
        let res = match res {
            Ok(s) => {
                st.run_failures.remove("nsfw");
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
        let res = {
            let _turn = image.then(|| self.devices.enter(DeviceGate::key(&devs[0]), false));
            let label = devs[usize::from(!image)].label();
            run_usage(op, &model_id, label, || run(&mut emb))
        };
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| !matches!(s, Slot::TextTower | Slot::VisionTower));
        if st.embedder.is_none() {
            st.embedder = Some(emb);
        }
        self.slot_back.notify_all();
        let res = match res {
            Ok(v) => {
                st.run_failures.remove("embedder");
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

impl IWorkerEngine for RealEngine {
    fn fallbacks(&self) -> Option<br_contracts::WorkerFallbacks> {
        let st = self.state.lock().expect("real engine lock");
        Some(br_contracts::WorkerFallbacks {
            generation: st.fallback_gen,
            active: crate::hosting::hardening::failed_protections()
                .into_iter()
                .chain(st.fallbacks.values().cloned())
                .collect(),
        })
    }

    fn hello(&self, dim: i32) -> Result<WorkerHello, WorkerError> {
        let mut st = self.state.lock().expect("real engine lock");
        let missing = st.missing();
        let backend_ep = match st.main_backend() {
            Ok(b) if b.name() == "OpenVINO" => "OpenVINO".to_string(),
            Ok(_) => "CPU".to_string(),
            Err(_) => "CPU".to_string(),
        };
        let steps = if st.preload_started {
            Vec::new()
        } else {
            st.preload_started = true;
            let windows_reads = st.ocr_prefers_windows() && {
                match st.ensure_windows_ocr() {
                    Ok(()) => true,
                    Err(e) => {
                        st.win_ocr_missing = true;
                        Log::info(&format!(
                            "ocr: Windows OCR cannot read for power ({}): BetterRecall OCR reads",
                            e.wire_message()
                        ));
                        false
                    }
                }
            };
            st.paddle_deferred = windows_reads;
            let image_off = st.image_models_off();
            st.preload_plan(&missing, windows_reads, image_off)
        };
        for &step in &steps {
            st.preload.set(step, true);
        }
        if st.s.ocr_enabled
            && st.s.ocr_engine == "windows"
            && let Err(e) = st.ensure_windows_ocr()
        {
            Log::warn(&format!("hello: ocr not loaded: {}", e.wire_message()));
        }
        drop(st);
        if !steps.is_empty() {
            if self.background {
                let order: Vec<&str> = steps.iter().map(|s| s.name()).collect();
                Log::info(&format!("hello: loading [{}] in the background", order.join(", ")));
                self.spawn_preload(steps);
            } else {
                preload_run(&self.state, &self.loaded, &self.idle, &steps);
            }
        }

        let mut st = self.state.lock().expect("real engine lock");
        let mut device = "CPU".to_string();
        let mut ep = backend_ep;
        let mut model = br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string();
        let mut rev = String::new();
        let mut text_revision: Option<String> = None;
        let mut index_version: Option<i32> = None;
        let mut embedding_model: Option<String> = None;
        if let (Some(c), Some(e)) = (&st.choice, &st.embedder) {
            device = c.shown_device();
            ep = c.ep.clone();
            model = e.manifest.id.clone();
            rev = e.manifest.revision.clone();
            text_revision = e.manifest.text_revision.clone();
            index_version = e.manifest.index_version;
            embedding_model = if !e.has_vision() {
                Some("text".to_string())
            } else {
                br_contracts::embedding_models::family_of_component(&e.manifest.name)
                    .map(str::to_string)
            };
        } else if st.preload.embedder {
            device = "none".to_string();
            if let Some(m) = st.expected_embedder() {
                model = m.model;
                rev = m.revision;
                text_revision = m.text_revision;
                index_version = m.index_version;
                if let Some(e) = m.ep {
                    ep = e;
                }
            }
            embedding_model = st.expected_family();
        }
        let nsfw_device = st.nsfw.as_ref().map(|g| g.device_label.clone());
        let nsfw_level = if st.s.nsfw_filter {
            let head_avail = st.head_available();
            Some(br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail).to_string())
        } else {
            None
        };
        let nsfw_precision = st.nsfw.as_ref().map(|g| g.filter.precision.clone());
        let nsfw_head = Some(st.head_available());
        let vad = ModelCatalog::vad_path(&st.s.model_dir).is_some();
        let asr = ModelCatalog::whisper_present(&st.s.model_dir) && WhisperGenAi::runtime_present();
        let ocr_device = if !st.s.ocr_enabled {
            None
        } else if st.s.ocr_engine == "windows" || (st.ocr.is_none() && st.paddle_deferred) {
            st.win_ocr.as_ref().map(|w| format!("windows {}", w.language))
        } else {
            st.ocr
                .as_ref()
                .map(|o| format!("onnx {}", NsfwDevicePlan::label(&o.device)))
        };
        let image_embedding = (st.effective_text_only()
            || st.embedder.as_ref().is_some_and(|e| !e.has_vision()))
        .then_some(false);
        let ocr_model = if !st.s.ocr_enabled
            || st.s.ocr_engine == "windows"
            || (st.ocr.is_none() && st.paddle_deferred)
        {
            None
        } else {
            let model = st.ocr_model_in_use();
            ModelCatalog::load(&st.s.model_dir, ModelCatalog::OCR)
                .and_then(|m| m.ocr_model_id(model.manifest_model()))
        };
        Ok(WorkerHello {
            protocol: 1,
            device,
            ep,
            model,
            revision: rev,
            dim,
            asr,
            vad,
            missing,
            nsfw_device,
            ocr_device,
            image_embedding,
            ocr_model,
            text_revision,
            nsfw_level,
            nsfw_precision,
            embedding_model,
            nsfw_head,
            lanes: None,
            index_version,
        })
    }

    fn loading(&self) -> bool {
        self.state
            .lock()
            .expect("real engine lock")
            .preload
            .pending()
    }

    fn embed_image(
        &self,
        image: &ImageInput<'_>,
        nsfw_threshold: Option<f64>,
    ) -> Result<ImageEmbedding, WorkerError> {
        let _req = self.idle.begin_request();
        let nsfw = nsfw_threshold.is_some();
        let blocked = |scores| ImageEmbedding {
            vector: None,
            dropped: Some("nsfw".to_string()),
            nsfw_scores: Some(scores),
        };
        self.state.lock().expect("real engine lock").check_embed_image(nsfw)?;
        let rgb = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
        let mut st = self.state.lock().expect("real engine lock");
        let pre_level = st.check_embed_image(nsfw)?;
        let mut scores = NsfwScores::default();
        if nsfw {
            st.refuse_if_head_missing()?;
            if br_contracts::nsfw::runs_filter(pre_level) {
                let (guard, hit) = self.run_cnn_gate(st, &rgb, &mut scores);
                st = guard;
                if hit? {
                    log_nsfw_drop(&scores, pre_level, 0, st.nsfw_precision());
                    return Ok(blocked(scores));
                }
            }
        }
        let (guard, ready) = self.embedder_ready(st, nsfw);
        st = guard;
        ready?;
        if nsfw {
            let (guard, hit) = self.cnn_gate_after_fallback(st, pre_level, &rgb, &mut scores);
            st = guard;
            if let Some(level) = hit? {
                log_nsfw_drop(&scores, level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        let (guard, res) = self.run_image_embedder(st, &rgb);
        st = guard;
        let (mut vector, tokens) = res?;
        if let Some(t) = nsfw_threshold {
            let head_avail = st.head_available();
            let level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
            if matches!(level, "fast" | "strongest")
                && st.run_head_gate(&vector, tokens, t, &mut scores)?
            {
                log_nsfw_drop(&scores, level, tokens, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        Ok(ImageEmbedding {
            vector: Some(std::mem::take(&mut *vector)),
            dropped: None,
            nsfw_scores: nsfw_threshold.map(|_| scores),
        })
    }

    fn nsfw_check(
        &self,
        image: &ImageInput<'_>,
        threshold: f64,
    ) -> Result<NsfwVerdict, WorkerError> {
        let _req = self.idle.begin_request();
        let blocked = |scores| NsfwVerdict {
            dropped: true,
            scores: Some(scores),
        };
        let rgb = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
        let mut st = self.state.lock().expect("real engine lock");
        let can_embed = !st.s.lite_edition
            && !st.image_models_off()
            && !ModelCatalog::text_only_for(&st.s.model_dir, st.s.lite_edition);
        if can_embed && st.preload.embedder {
            return Err(WorkerError::Loading(EMBEDDER_LOADING.to_string()));
        }
        let head_avail = can_embed && st.head_available();
        if can_embed {
            st.refuse_if_head_missing()?;
        }
        let pre_level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
        let mut scores = NsfwScores::default();
        if br_contracts::nsfw::runs_filter(pre_level) {
            let (guard, hit) = self.run_cnn_gate(st, &rgb, &mut scores);
            st = guard;
            if hit? {
                log_nsfw_drop(&scores, pre_level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        if can_embed && matches!(st.s.nsfw_level.as_str(), "fast" | "strongest") {
            let (guard, ready) = self.embedder_ready(st, true);
            st = guard;
            ready?;
            let (guard, hit) = self.cnn_gate_after_fallback(st, pre_level, &rgb, &mut scores);
            st = guard;
            if let Some(level) = hit? {
                log_nsfw_drop(&scores, level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
            let head_avail = st.head_available();
            let level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
            if matches!(level, "fast" | "strongest") {
                let (guard, res) = self.run_image_embedder(st, &rgb);
                st = guard;
                let (vector, tokens) = res?;
                if st.run_head_gate(&vector, tokens, threshold, &mut scores)? {
                    log_nsfw_drop(&scores, level, tokens, st.nsfw_precision());
                    return Ok(blocked(scores));
                }
            }
        }
        Ok(NsfwVerdict {
            dropped: false,
            scores: Some(scores),
        })
    }

    fn embed_text(&self, text: &str, kind: TextKind) -> Result<Vec<f32>, WorkerError> {
        let _req = self.idle.begin_request();
        let st = self.state.lock().expect("real engine lock");
        if st.preload.embedder {
            return Err(WorkerError::Loading(EMBEDDER_LOADING.to_string()));
        }
        let (st, ready) = self.embedder_ready(st, false);
        ready?;
        self.run_embedder(st, false, |emb| emb.embed_text(text, kind)).1
    }

    fn embed_words_if_loaded(&self, text: &str) -> Result<Option<Vec<f32>>, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        if st.preload.embedder {
            return Ok(None);
        }
        let st = self.wait_slot_back(st, Slot::TextTower);
        if st.embedder.is_none() {
            return Ok(None);
        }
        if text.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let _req = self.idle.begin_request();
        self.run_embedder(st, false, |emb| emb.embed_text(text, TextKind::Query)).1.map(Some)
    }

    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        _source: &str,
        language: &str,
    ) -> Result<TranscribeResult, WorkerError> {
        let _req = self.idle.begin_request();
        let started = Instant::now();
        let mut st = self.state.lock().expect("real engine lock");
        if st.vad.is_none() {
            let (_, p0) = crate::memory::process_memory_mb();
            if ModelCatalog::vad_path(&st.s.model_dir).is_some() {
                st.make_room_for(Slot::Vad);
            }
            let vad_res = (|| -> Result<SileroVad, WorkerError> {
                let vad_path = ModelCatalog::vad_path(&st.s.model_dir)
                    .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::VAD.to_string()))?;
                let cpu = st.cpu_ort_backend()?;
                SileroVad::new(cpu.as_ref(), &vad_path)
            })();
            match vad_res {
                Ok(v) => {
                    st.vad = Some(v);
                    crate::memory::log_step("load_vad");
                    st.note_residency_load(Slot::Vad, p0);
                }
                Err(e) => {
                    crate::memory::log_step("load_vad");
                    return Err(e);
                }
            }
        }
        st.residency.touch(Slot::Vad, Instant::now());
        let segs = run_usage("vad", ModelCatalog::VAD, "CPU", || {
            st.vad.as_ref().expect("vad").segments(pcm_16k_mono)
        })?;
        let speech_ms = SileroVad::speech_ms(&segs);
        if !SileroVad::whisper_needed(speech_ms) {
            return Ok(TranscribeResult {
                speech: false,
                text: String::new(),
                language: if language == "auto" {
                    "und".to_string()
                } else {
                    language.to_string()
                },
                segments: Vec::new(),
                ms: started.elapsed().as_millis() as i64,
                speech_ms,
            });
        }
        if st.whisper.is_none() && self.background {
            if !ModelCatalog::whisper_present(&st.s.model_dir) {
                return Err(WorkerError::ModelNotInstalled(
                    ModelCatalog::WHISPER.to_string(),
                ));
            }
            if let Some((at, msg)) = &st.whisper_failed
                && at.elapsed() < WHISPER_RETRY_AFTER
            {
                return Err(WorkerError::DeviceFailed(msg.clone()));
            }
            let label = st.whisper_loading_label();
            if !st.preload.whisper {
                st.preload.set(PreloadStep::Whisper, true);
                Log::info("whisper: loading in the background");
                drop(st);
                self.spawn_preload(vec![PreloadStep::Whisper]);
            }
            return Err(WorkerError::Loading(label));
        }
        st.load_whisper()?;
        st.residency.touch(Slot::Whisper, Instant::now());
        let whisper_label = st
            .whisper_device
            .as_ref()
            .map_or("CPU", DeviceInfo::label);
        let whisper_comp = st
            .whisper_model
            .map_or(ModelCatalog::WHISPER, WhisperModel::component_id);
        let whisper_key = st.whisper_device.as_ref().map_or_else(|| "cpu".to_string(), DeviceGate::key);
        let Some(whisper) = st.whisper.take() else {
            return Err(WorkerError::Loading(st.whisper_loading_label()));
        };
        st.out.push(Slot::Whisper);
        drop(st);
        let res = {
            let _turn = self.devices.enter(whisper_key, true);
            run_usage("whisper", whisper_comp, whisper_label, || {
                whisper.transcribe(pcm_16k_mono, language, started)
            })
        };
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Whisper);
        if st.whisper.is_none() {
            st.whisper = Some(whisper);
        }
        let res = match res {
            Ok(mut r) => {
                st.run_failures.remove("whisper");
                r.speech_ms = speech_ms;
                Ok(r)
            }
            Err(e) => {
                let devs: Vec<DeviceInfo> = st.whisper_device.clone().into_iter().collect();
                Err(st.record_failure("whisper", e, &devs))
            }
        };
        st.evict_over_budget(Slot::Whisper);
        res
    }

    fn bench(&self) -> Result<BenchResult, WorkerError> {
        self.bench_with_options(false, None)
    }

    fn bench_with_options(
        &self,
        setup: bool,
        mut on_partial: Option<&mut dyn FnMut(&BenchResult)>,
    ) -> Result<BenchResult, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        let (mut st, waited) = self
            .loaded
            .wait_timeout_while(st, Duration::from_secs(300), |st| st.preload.pending())
            .expect("real engine lock");
        if waited.timed_out() {
            Log::warn("bench skipped: models still loading");
            return Err(WorkerError::Loading("bench".to_string()));
        }
        st.embedder = None;
        st.choice = None;
        for slot in [Slot::Ocr, Slot::Nsfw, Slot::Whisper, Slot::Ner] {
            st.unload(slot);
        }
        crate::memory::log_step("drop_models_for_bench");
        crate::memory::reset_other_ops();
        crate::engine::balance::BalanceStore::defer_writes(&st.home);
        let base_mb = crate::memory::process_memory_mb().1;
        if base_mb > 0 {
            let main = st.main_devices();
            crate::engine::balance::BalanceStore::record_base(&st.home, &crate::engine::balance::store_key(&main), base_mb as f64);
        }
        st.residency.unloaded(Slot::TextTower);
        st.residency.unloaded(Slot::VisionTower);
        st.replan_model = None;
        st.pending_picks.clear();
        st.deferred_writes = Some(Vec::new());
        let res = st.select_device_with_options(true, setup, &mut |r| {
            if let Some(cb) = on_partial.as_deref_mut() {
                cb(r);
            }
        });
        let mut res = match res {
            Ok(r) => r,
            Err(e) => {
                st.deferred_writes = None;
                crate::engine::balance::BalanceStore::end_deferred(&st.home, false);
                return Err(e);
            }
        };
        let embedder_dropped = st.embedder.take().is_some();
        if embedder_dropped {
            st.residency.unloaded(Slot::TextTower);
            st.residency.unloaded(Slot::VisionTower);
            crate::memory::log_step("drop_embedder_for_model_bench");
            crate::memory::trim_working_set("drop embedder for model bench");
        }
        if res.nsfw.is_none() {
            res.nsfw = st.bench_isolated(RealState::bench_nsfw);
        }
        if res.ocr.is_none() {
            res.ocr = st.bench_isolated(RealState::bench_ocr);
        }
        if res.whisper.is_none() {
            res.whisper = st.bench_isolated(RealState::bench_whisper);
        }
        if res.ner.is_none() {
            res.ner = st.bench_isolated(RealState::bench_ner);
        }
        for write in st.deferred_writes.take().unwrap_or_default() {
            write();
        }
        crate::engine::balance::BalanceStore::end_deferred(&st.home, true);
        for (path, pick) in std::mem::take(&mut st.pending_picks) {
            if let Err(e) = br_contracts::model_pick::write_pick(&path, &pick) {
                Log::warn(&format!("{} pick write failed: {e}", pick.kind));
            }
        }
        for slot in [Slot::Ocr, Slot::Nsfw, Slot::Whisper, Slot::Ner] {
            st.unload(slot);
        }
        if embedder_dropped && let Err(e) = st.ensure_embedder() {
            Log::warn(&format!("bench: embedder not reloaded ({})", e.wire_message()));
        }
        Ok(res)
    }

    fn bench_threads(&self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        let (mut st, waited) = self
            .loaded
            .wait_timeout_while(st, Duration::from_secs(300), |st| st.preload.pending())
            .expect("real engine lock");
        if waited.timed_out() {
            Log::warn("cpu threads bench skipped: models still loading");
            return Ok(None);
        }
        st.bench_threads()
    }

    fn ocr(&self, image: &ImageInput<'_>, entities: bool) -> Result<OcrResult, WorkerError> {
        let _req = self.idle.begin_request();
        let started = Instant::now();
        let mut paddle_id = None;
        let (lines, engine) = {
            let guard = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
            let rgb = &*guard;
            let mut st = self.state.lock().expect("real engine lock");
            let wait_until = Instant::now() + OCR_LOAD_WAIT;
            let res = loop {
                let prefer_windows = st.ocr_prefers_windows();
                let route = Self::ocr_route_for_power(
                    &st.s.ocr_engine,
                    prefer_windows,
                    st.ocr.is_some(),
                    st.preload.ocr,
                    st.windows_ocr_state(),
                );
                match route {
                    OcrRoute::Windows => {
                        st.ensure_windows_ocr()?;
                    }
                    OcrRoute::WindowsForPower => {
                        if let Err(e) = st.ensure_windows_ocr() {
                            st.win_ocr_missing = true;
                            Log::info(&format!(
                                "ocr: Windows OCR cannot read for power ({}): BetterRecall OCR reads",
                                e.wire_message()
                            ));
                            continue;
                        }
                    }
                    OcrRoute::Paddle
                        if st.paddle_deferred
                            && st.ocr.is_none()
                            && self.background
                            && st.windows_ocr_state() == Some(true) =>
                    {
                        st.paddle_deferred = false;
                        st.preload.set(PreloadStep::Ocr, true);
                        Log::info("ocr: BetterRecall OCR wanted again: loading it in the background");
                        // LOCK: release self.state before spawning background preload to avoid holding the engine lock across thread setup.
                        drop(st);
                        self.spawn_preload(vec![PreloadStep::Ocr]);
                        st = self.state.lock().expect("real engine lock");
                        continue;
                    }
                    OcrRoute::Paddle => {
                        let (guard, read) = self.paddle_read(st, rgb);
                        st = guard;
                        match read {
                            Ok(l) => {
                                paddle_id = st.paddle_model_id();
                                break Ok((l, "onnx"));
                            }
                            Err(e) if !prefer_windows && st.ocr_prefers_windows() => {
                                Log::info(&format!(
                                    "ocr: BetterRecall OCR unavailable on NPU ({}): falling back to Windows OCR",
                                    e.wire_message()
                                ));
                                continue;
                            }
                            Err(e) => break Err(e),
                        }
                    }
                    OcrRoute::WaitForPaddle => {
                        let left = wait_until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(WorkerError::Loading(ModelCatalog::OCR.to_string()));
                        }
                        st = self
                            .loaded
                            .wait_timeout(st, left)
                            .expect("real engine lock")
                            .0;
                        continue;
                    }
                }
                let (_guard, read) = self.windows_read(st, rgb);
                break read.map(|l| (l, "windows"));
            };
            res?
        };
        let (lines, entities_missing) = if entities && !lines.is_empty() {
            let mut gate = self.ner_gate.lock().expect("ner gate lock");
            gate.apply(lines, |texts| {
                let mut st = self.state.lock().expect("real engine lock");
                st.run_ner(texts)
            })
        } else {
            (lines, false)
        };
        Ok(OcrResult {
            lines,
            engine: engine.to_string(),
            ms: round_dp(started.elapsed().as_secs_f64() * 1000.0, 2),
            entities_missing,
            model: paddle_id,
        })
    }

    fn embedder(&self) -> Option<EmbedderIdentity> {
        let st = self.state.lock().expect("real engine lock");
        let (e, c) = (st.embedder.as_ref()?, st.choice.as_ref()?);
        Some(EmbedderIdentity {
            model: e.manifest.id.clone(),
            revision: e.manifest.revision.clone(),
            index_version: e.manifest.index_version,
            device: c.shown_device(),
        })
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

fn dml_device(adapter_setting: &str, what: &str) -> Option<DeviceInfo> {
    if !OnnxBackend::dml_available() {
        return None;
    }
    let adapters = DxgiAdapters::enumerate();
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
    if !Log::debug_enabled() {
        return f();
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
    out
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
