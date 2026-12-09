// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Keyframe processing pipeline: dedup, OCR, redaction, replay sample hook, CPU-governed encode,
//! and encrypted store persistence (`Capture\KeyframePipeline.cs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::{
    CaptureKind, CaptureMeta, NewScreenCapture, OcrResult, Settings,
};
use br_core::{CancelSource, CancelToken, EncryptedStore, StoreError};
use chrono::{DateTime, Utc};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use zeroize::Zeroize;

use crate::capture::change_map::{ChangeMap, ChangeResult, KeepReason};
use crate::capture::dhash::{DHash, DedupFilter};
use crate::capture::encode_governor::{EncodeGovernor, EncodeLevel};
use crate::capture::image_codec::ImageCodec;
use crate::capture::keyframe_encoder::KeyframeEncoder;
use crate::capture::output_capture::KeyframeGrab;
use crate::guardrails::GuardrailPolicy;
use crate::native::{current_thread_cpu_ms, tick_count64};
use crate::privacy::{PixelBox, RedactionMasks, RedactionOptions, Redactor};
use crate::seams::{KeyframeDropCounts, KeyframeSubsystem};
use crate::security::MemoryIsolation;
use crate::util::AgentLog;
use crate::worker::{WorkerClient, WorkerError, WorkerLane};

/// Reads text of a BGRA keyframe (worker's `ocr` op). Abstracted for tests (`IKeyframeReader`).
pub trait KeyframeReader: Send + Sync {
    fn read(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError>;

    #[allow(clippy::too_many_arguments)]
    fn read_in(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        _lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.read(bgra, width, height, stride, entities, ct)
    }

    #[allow(clippy::too_many_arguments)]
    fn read_in_with_limits(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        lane: WorkerLane,
        _retry_boxes: Option<u32>,
        _max_explore: Option<u32>,
        _recogniser_unload_s: Option<u64>,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.read_in(bgra, width, height, stride, entities, lane, ct)
    }

    /// 0.4.6 P2: a keyframe request is waiting for the worker; backlog work holds off.
    fn keyframe_waiting(&self) -> bool {
        false
    }

    /// True when the reader is already warm and `ready()` will return without blocking.
    fn is_ready(&self) -> bool {
        true
    }

    /// Starts the reader if not running and returns how many requests are queued ahead of it.
    fn ready(&self, _ct: &CancelToken) -> Result<i32, WorkerError> {
        Ok(0)
    }

    /// 0.4.5: stable id of the primary OCR text recogniser reported in `WorkerHello.ocr_model`.
    fn ocr_model(&self) -> Option<String> {
        None
    }

    /// 0.4.6 P1: true when the worker is up with no queued, in-flight, or abandoned op.
    fn worker_free(&self) -> bool {
        true
    }

    /// 0.4.6 P9: summary of worker write-gate / call lanes waiting, for log lines.
    fn waiting_lanes_summary(&self) -> Option<String> {
        None
    }
}

/// 0.4.6 P2 (V-Q12): a sample or mask read of a screen unchecked this long goes in the
/// Keyframe lane.
pub const UNCHECKED_PROMOTE_MS: i64 = 30_000;

/// 0.4.6 P2: lane of a sample / mask-only read whose screen became unchecked at `unchecked_since`
/// (tick ms, `None` when checked).
pub fn sample_lane(unchecked_since: Option<i64>, now: i64) -> WorkerLane {
    match unchecked_since {
        Some(t) if now.saturating_sub(t) > UNCHECKED_PROMOTE_MS => WorkerLane::Keyframe,
        _ => WorkerLane::Sample,
    }
}

/// Real [`KeyframeReader`] backed by [`WorkerClient`].
pub struct WorkerKeyframeReader {
    worker: Arc<WorkerClient>,
}

impl WorkerKeyframeReader {
    pub fn new(worker: Arc<WorkerClient>) -> Self {
        Self { worker }
    }
}

impl KeyframeReader for WorkerKeyframeReader {
    fn read(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.worker.ocr(bgra, width, height, stride, entities, ct)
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
        self.worker
            .ocr_in(bgra, width, height, stride, entities, lane, ct)
    }

    fn read_in_with_limits(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        lane: WorkerLane,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
        recogniser_unload_s: Option<u64>,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.worker.ocr_in_with_limits(
            bgra,
            width,
            height,
            stride,
            entities,
            lane,
            retry_boxes,
            max_explore,
            recogniser_unload_s,
            ct,
        )
    }

    fn keyframe_waiting(&self) -> bool {
        self.worker.keyframe_waiting()
    }

    fn is_ready(&self) -> bool {
        self.worker.supervisor().is_running()
    }

    fn ready(&self, ct: &CancelToken) -> Result<i32, WorkerError> {
        let conn = self.worker.supervisor().ensure(ct)?;
        Ok(conn.pending() as i32)
    }

    fn ocr_model(&self) -> Option<String> {
        self.worker
            .supervisor()
            .hello()
            .and_then(|h| h.ocr_model)
    }

    fn worker_free(&self) -> bool {
        let Some(conn) = self.worker.supervisor().connection() else {
            return false;
        };
        conn.pending() == 0 && !conn.write_gate_state().held && conn.oldest().is_none()
    }

    fn waiting_lanes_summary(&self) -> Option<String> {
        let parts: Vec<String> = WorkerLane::ALL
            .iter()
            .filter_map(|&l| {
                let n = self.worker.lane_waiting(l);
                (n > 0).then(|| format!("{l:?}={n}"))
            })
            .collect();
        if parts.is_empty() {
            Some("none".to_string())
        } else {
            Some(parts.join(", "))
        }
    }
}

/// Minimal store surface for [`KeyframePipeline`] (implemented for [`EncryptedStore`] and fakes).
pub trait KeyframeStore: Send + Sync {
    fn add_screen_capture(&self, cap: &NewScreenCapture) -> Result<String, KeyframeStoreError>;
}

#[derive(Debug, Clone)]
pub enum KeyframeStoreError {
    PurgedWindow,
    Other(String),
}

impl std::fmt::Display for KeyframeStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PurgedWindow => write!(f, "purged window"),
            Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl KeyframeStore for EncryptedStore {
    fn add_screen_capture(&self, cap: &NewScreenCapture) -> Result<String, KeyframeStoreError> {
        self.add_screen_capture(cap).map_err(|e| match e {
            StoreError::PurgedWindow(_) => KeyframeStoreError::PurgedWindow,
            other => KeyframeStoreError::Other(other.to_string()),
        })
    }
}

/// Redacted replay sample handed from [`KeyframePipeline`] to A6's `ReplaySampler` seam.
#[derive(Debug, Clone)]
pub struct ReplaySample {
    pub ts: DateTime<Utc>,
    pub monitor: i32,
    pub app: String,
    pub title: String,
    pub site: String,
    pub width: i32,
    pub height: i32,
    pub bytes: Vec<u8>,
    pub mime: String,
    /// 0.4.6 P3: age of the text masks applied at grab time (ms): 0 when this sample was read,
    /// `None` when no text redaction was needed.
    pub masks_age_ms: Option<i64>,
}

/// Sink for redacted replay samples (real implementation lands in stage A6).
pub trait ReplaySampleSink: Send + Sync {
    fn add(&self, sample: ReplaySample, keep_seconds: i32);
}

/// Health of keyframe OCR (A21, C9): consecutive passing failures and NER availability.
pub struct OcrHealth {
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    streak: AtomicI64,
    entities_missing: AtomicBool,
    log_gate: Mutex<(i64, i64)>, // (last_fail_log, last_ner_log)
}

impl Default for OcrHealth {
    fn default() -> Self {
        Self::new(Arc::new(tick_count64))
    }
}

impl OcrHealth {
    pub const FAILING_AFTER: i64 = 5;
    const LOG_EVERY_MS: i64 = 600_000;

    pub fn new(now_ms: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            now_ms,
            streak: AtomicI64::new(0),
            entities_missing: AtomicBool::new(false),
            log_gate: Mutex::new((i64::MIN, i64::MIN)),
        }
    }

    pub fn failing(&self) -> bool {
        self.streak.load(Ordering::Acquire) >= Self::FAILING_AFTER
    }

    pub fn entities_missing(&self) -> bool {
        self.entities_missing.load(Ordering::Acquire)
    }

    /// Records a successful read. Returns `true` when the NER-unavailable warning is due.
    pub fn read(&self, entities_asked: bool, entities_missing: bool) -> bool {
        self.streak.store(0, Ordering::Release);
        let missing = entities_asked && entities_missing;
        self.entities_missing.store(missing, Ordering::Release);
        missing && self.due_ner()
    }

    /// Records a transient failure. Returns `true` when the failing warning is due.
    pub fn failed(&self) -> bool {
        let s = self.streak.fetch_add(1, Ordering::AcqRel) + 1;
        s >= Self::FAILING_AFTER && self.due_fail()
    }

    pub fn reset(&self) {
        self.streak.store(0, Ordering::Release);
        self.entities_missing.store(false, Ordering::Release);
    }

    fn due_fail(&self) -> bool {
        let now = (self.now_ms)();
        let mut g = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != i64::MIN && now - g.0 < Self::LOG_EVERY_MS {
            return false;
        }
        g.0 = now;
        true
    }

    fn due_ner(&self) -> bool {
        let now = (self.now_ms)();
        let mut g = self.log_gate.lock().unwrap_or_else(|e| e.into_inner());
        if g.1 != i64::MIN && now - g.1 < Self::LOG_EVERY_MS {
            return false;
        }
        g.1 = now;
        true
    }
}

static STAMP_SEQ: AtomicI64 = AtomicI64::new(0);
const MASK_CHECKED: i64 = i64::MIN;

struct MaskState {
    by_monitor: HashMap<i32, i64>,
    queued: HashMap<i32, (usize, i64)>,
    worker_starting: bool,
    /// 0.4.4: the worker is up but answered that its OCR model is still loading (no Windows OCR
    /// to stand in). Counts as starting for the replay-text warning.
    ocr_loading: bool,
    all_unchecked_since: i64,
    no_text_masks: bool,
    /// Sweep 13 N20: `track_monitors` ran, so `by_monitor` holds exactly the live monitors and a
    /// grab of any other index is left over from before a display change.
    tracked: bool,
    /// 0.4.4 hotfix2: when each unchecked monitor became unchecked (tick ms). The replay-text
    /// warning times the longest one, not "some monitor unchecked": with three screens read in
    /// turn one of them was nearly always waiting, so the warning came on while every screen was
    /// read every few seconds. Key [`Self::UNTRACKED_KEY`]: no monitor tracked yet.
    unchecked_at: HashMap<i32, i64>,
    /// 0.4.6 P3: tick ms of the last successful text read per monitor (set in `mark_checked`).
    read_ok_at: HashMap<i32, i64>,
}

impl MaskState {
    const UNTRACKED_KEY: i32 = i32::MIN;

    fn untracked(&self, monitor: i32) -> bool {
        self.tracked && !self.by_monitor.contains_key(&monitor)
    }

    /// Brings `unchecked_at` in line with `by_monitor`: new unchecked monitors start their clock
    /// at `now`, checked or removed ones drop out. Returns the earliest start, if any.
    fn sync_unchecked_at(&mut self, now: i64) -> Option<i64> {
        if self.no_text_masks {
            self.unchecked_at.clear();
            return None;
        }
        if self.by_monitor.is_empty() {
            self.unchecked_at.retain(|&k, _| k == Self::UNTRACKED_KEY);
            self.unchecked_at.entry(Self::UNTRACKED_KEY).or_insert(now);
        } else {
            let by = &self.by_monitor;
            self.unchecked_at
                .retain(|k, _| by.get(k).is_some_and(|&v| v != MASK_CHECKED));
            for (&m, &v) in &self.by_monitor {
                if v != MASK_CHECKED {
                    self.unchecked_at.entry(m).or_insert(now);
                }
            }
        }
        self.unchecked_at.values().copied().min()
    }
}

struct ChannelState {
    /// 0.4.6 P4: at most one waiting grab per monitor (latest wins), taken in
    /// [`KeyframePipeline::pick_next`] order. More than `CHANNEL_CAPACITY` monitors evict the
    /// oldest posted grab.
    slots: Vec<KeyframeGrab>,
    closed: bool,
}

struct PendingEncode {
    grab: KeyframeGrab,
    hash: u64,
    change: ChangeResult,
    reason: KeepReason,
    title: String,
    text: Option<String>,
    ocr_rev: Option<String>,
}

/// 0.4.6 P1: grab after dedup/mask_only preparation, before OCR + redaction + encode.
struct Prepared {
    grab: KeyframeGrab,
    map: Option<ChangeMap>,
    hash: u64,
    change: ChangeResult,
    reason: KeepReason,
    keep: bool,
    sample: bool,
    flush_gen: u64,
}

/// 0.4.6 P1: keyframe whose OCR timed out, kept in RAM until a retry read succeeds or expires.
struct HeldFrame {
    p: Prepared,
    held_at_ms: i64,
    tries: u8,
}

type StoreProvider = Arc<dyn Fn() -> Option<Arc<dyn KeyframeStore>> + Send + Sync>;
type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
type StoredCallback = Arc<dyn Fn(CaptureMeta) + Send + Sync>;
type OcrDroppedCallback = Arc<dyn Fn(i32) + Send + Sync>;
type OcrTimeCallback = Arc<dyn Fn(f64) + Send + Sync>;
type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

struct PipelineInner {
    store: StoreProvider,
    settings: SettingsProvider,
    stored: StoredCallback,
    reader: Option<Arc<dyn KeyframeReader>>,
    masks: Option<Arc<RedactionMasks>>,
    sampler: Mutex<Option<Arc<dyn ReplaySampleSink>>>,
    ocr_dropped: Mutex<Option<OcrDroppedCallback>>,
    /// 0.4.6 P3: wall time of each OCR attempt (ms, incl. the gate wait) for sample pacing.
    ocr_time: Mutex<Option<OcrTimeCallback>>,
    channel: Mutex<ChannelState>,
    channel_cv: Condvar,
    dedup: Mutex<HashMap<i32, DedupFilter>>,
    mask_state: Mutex<MaskState>,
    any_unchecked: AtomicBool,
    any_unchecked_at_ms: AtomicI64,
    /// 0.4.4 hotfix2: tick ms of the last successful text read (-1: none yet).
    last_read_ok_ms: AtomicI64,
    ocr_health: Arc<OcrHealth>,
    ocr_timeout: Duration,
    ocr_wait_ms: AtomicU64,
    encoder_name: Mutex<String>,
    flush_flag: AtomicBool,
    /// S1-3: bumped by `flush` under the channel lock; a grab started before a flush is dropped.
    flush_gen: AtomicU64,
    cts: CancelSource,
    // Counters
    kept: AtomicI64,
    skipped_similar: AtomicI64,
    dropped: AtomicI64,
    /// 0.4.6 P4: waiting grabs replaced by a newer grab of the same monitor.
    superseded: AtomicI64,
    failed: AtomicI64,
    ocr_read: AtomicI64,
    ocr_failed: AtomicI64,
    ocr_unavailable: AtomicI64,
    /// 0.4.6 P6: every timed-out OCR read (keyframe, sample, or retry).
    ocr_timeouts: AtomicI64,
    redact_dropped: AtomicI64,
    redacted_spans: AtomicI64,
    sample_ocr_reads: AtomicI64,
    /// 0.4.6 P3: sample-only grabs stored without their own text read.
    sample_ocr_skipped: AtomicI64,
    /// 0.4.6 P1: keyframes held in RAM per monitor after an OCR timeout.
    hold: Mutex<HashMap<i32, VecDeque<HeldFrame>>>,
    hold_gen: AtomicU64,
    hold_retry_after_ms: AtomicI64,
    hold_per_monitor: AtomicUsize,
    hold_max_age_ms: AtomicI64,
    now_ms: Mutex<ClockFn>,
    held_total: AtomicI64,
    hold_recovered: AtomicI64,
    hold_dropped_full: AtomicI64,
    hold_dropped_age: AtomicI64,
    hold_cleared: AtomicI64,
    ocr_installed: Arc<AtomicBool>,
    agent_eco_qos: AtomicBool,
    governor: Mutex<Option<EncodeGovernor<PendingEncode>>>,
    budget_deferred: AtomicU64,
    budget_dropped: AtomicU64,
    budget_webp: AtomicU64,
    last_encode_ms: AtomicU64,
    last_ocr_ms: AtomicU64,
    encode_ms_total: AtomicU64,
    encode_cpu_ms_total: AtomicU64,
    ocr_ms_total: AtomicU64,
    ocr_cpu_ms_total: AtomicU64,
    hash_ms_total: AtomicU64,
}

struct StoreKeyframeArgs<'a> {
    store: &'a dyn KeyframeStore,
    s: &'a Settings,
    g: &'a KeyframeGrab,
    hash: u64,
    change: ChangeResult,
    reason: KeepReason,
    title: String,
    text: Option<String>,
    ocr_rev: Option<String>,
    bytes: Vec<u8>,
    format: &'a str,
    w: i32,
    h: i32,
}

impl PipelineInner {
    fn now(&self) -> i64 {
        let f = self.now_ms.lock().unwrap_or_else(|e| e.into_inner()).clone();
        f()
    }

    fn notify_ocr_dropped(&self, monitor: i32) {
        if let Some(cb) = self
            .ocr_dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(monitor);
        }
    }

    fn hold_non_empty(&self) -> bool {
        self.hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|q| !q.is_empty())
    }

    fn clear_hold_inner(&self, why: &str) {
        self.hold_gen.fetch_add(1, Ordering::AcqRel);
        self.hold_retry_after_ms.store(0, Ordering::Release);
        let drained: Vec<HeldFrame> = {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for (_, mut q) in h.drain() {
                out.extend(q.drain(..));
            }
            out
        };
        let n = drained.len();
        for mut f in drained {
            if let Some(ref mut m) = f.p.map {
                m.clear();
            }
        }
        if n > 0 {
            self.hold_cleared.fetch_add(n as i64, Ordering::AcqRel);
            AgentLog::debug(&format!("keyframe hold cleared ({n} frames: {why})"));
        }
    }

    fn push_hold(&self, mut p: Prepared, s: &Settings) {
        if s.security.memory_isolation && !p.grab.lock_pixels() {
            let existing: usize = self
                .hold
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .flat_map(|q| q.iter())
                .map(|f| f.p.grab.pixels().len())
                .sum();
            let total = existing + p.grab.pixels().len();
            MemoryIsolation::reserve_working_set(total as i64);
            let _ = p.grab.lock_pixels();
        }
        let monitor = p.grab.monitor;
        let now = self.now();
        let limit = self.hold_per_monitor.load(Ordering::Acquire).max(1);
        let (evicted, count) = {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            let q = h.entry(monitor).or_default();
            let evicted = if q.len() >= limit {
                q.pop_front()
            } else {
                None
            };
            q.push_back(HeldFrame {
                p,
                held_at_ms: now,
                tries: 0,
            });
            (evicted, q.len())
        };
        self.held_total.fetch_add(1, Ordering::AcqRel);
        if let Some(mut old) = evicted {
            if let Some(ref mut m) = old.p.map {
                m.clear();
            }
            drop(old);
            self.hold_dropped_full.fetch_add(1, Ordering::AcqRel);
            self.redact_dropped.fetch_add(1, Ordering::AcqRel);
            self.notify_ocr_dropped(monitor);
        }
        AgentLog::debug(&format!(
            "keyframe held: text check timed out, {count} held on monitor {monitor}"
        ));
    }

    fn expire_held(&self) {
        let now = self.now();
        let max_age = self.hold_max_age_ms.load(Ordering::Acquire);
        let mut dropped_monitors = Vec::new();
        let mut expired = Vec::new();
        {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            for (&monitor, q) in h.iter_mut() {
                let mut any = false;
                while q.front().is_some_and(|f| now - f.held_at_ms >= max_age) {
                    if let Some(f) = q.pop_front() {
                        expired.push(f);
                        any = true;
                    }
                }
                if any {
                    dropped_monitors.push(monitor);
                }
            }
            h.retain(|_, q| !q.is_empty());
        }
        let n = expired.len();
        for mut f in expired {
            if let Some(ref mut m) = f.p.map {
                m.clear();
            }
        }
        if n > 0 {
            self.hold_dropped_age.fetch_add(n as i64, Ordering::AcqRel);
            self.redact_dropped.fetch_add(n as i64, Ordering::AcqRel);
            for m in dropped_monitors {
                self.notify_ocr_dropped(m);
            }
        }
    }

    fn pop_oldest_held(&self) -> Option<HeldFrame> {
        let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
        let oldest_mon = h
            .iter()
            .filter_map(|(&m, q)| q.front().map(|f| (m, f.held_at_ms)))
            .min_by_key(|&(_, t)| t)
            .map(|(m, _)| m)?;
        let frame = h.get_mut(&oldest_mon).and_then(|q| q.pop_front());
        h.retain(|_, q| !q.is_empty());
        frame
    }

    fn push_hold_front(&self, frame: HeldFrame) {
        let monitor = frame.p.grab.monitor;
        let limit = self.hold_per_monitor.load(Ordering::Acquire).max(1);
        let evicted = {
            let mut h = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            let q = h.entry(monitor).or_default();
            let ev = if q.len() >= limit { q.pop_back() } else { None };
            q.push_front(frame);
            ev
        };
        if let Some(mut old) = evicted {
            if let Some(ref mut m) = old.p.map {
                m.clear();
            }
            drop(old);
            self.hold_dropped_full.fetch_add(1, Ordering::AcqRel);
            self.redact_dropped.fetch_add(1, Ordering::AcqRel);
            self.notify_ocr_dropped(monitor);
        }
    }

    /// True when `flush` ran after the grab with this generation was taken off the queue (S1-3).
    fn flushed_since(&self, flush_gen: u64) -> bool {
        self.flush_gen.load(Ordering::Acquire) != flush_gen
    }

    fn recompute_masks_locked(&self, ms: &mut MaskState) {
        let any = !ms.no_text_masks
            && (ms.by_monitor.is_empty() || ms.by_monitor.values().any(|&v| v != MASK_CHECKED));
        if let Some(earliest) = ms.sync_unchecked_at(tick_count64()) {
            self.any_unchecked_at_ms.store(earliest, Ordering::Release);
        }
        self.any_unchecked.store(any, Ordering::Release);
    }

    /// Starts the replay-text warning's delay again for every unchecked monitor.
    fn restart_unchecked_clock_locked(&self, ms: &mut MaskState) {
        let now = tick_count64();
        for v in ms.unchecked_at.values_mut() {
            *v = now;
        }
        if self.any_unchecked.load(Ordering::Acquire) {
            self.any_unchecked_at_ms.store(now, Ordering::Release);
        }
    }

    fn mark_unchecked_locked(&self, ms: &mut MaskState, monitor: i32, grab_stamp: i64) {
        if ms.untracked(monitor) {
            return;
        }
        let next = match ms.by_monitor.get(&monitor).copied() {
            Some(v) if v != MASK_CHECKED => v.max(grab_stamp),
            _ => grab_stamp,
        };
        ms.by_monitor.insert(monitor, next);
        self.recompute_masks_locked(ms);
    }

    fn mark_unchecked(&self, monitor: i32, grab_stamp: i64) {
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        self.mark_unchecked_locked(&mut ms, monitor, grab_stamp);
    }

    fn mark_checked(&self, monitor: i32, grab_stamp: i64) -> bool {
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.untracked(monitor) {
            return false;
        }
        let since = ms
            .by_monitor
            .get(&monitor)
            .copied()
            .unwrap_or(ms.all_unchecked_since);
        let accepted = since == MASK_CHECKED || grab_stamp >= since;
        if accepted {
            ms.by_monitor.insert(monitor, MASK_CHECKED);
            ms.read_ok_at.insert(monitor, tick_count64());
        }
        self.recompute_masks_locked(&mut ms);
        accepted
    }

    fn set_no_text_masks(&self, on: bool) {
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.no_text_masks == on {
            return;
        }
        ms.no_text_masks = on;
        self.recompute_masks_locked(&mut ms);
    }

    fn monitor_tracked(&self, monitor: i32) -> bool {
        !self
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .untracked(monitor)
    }

    /// 0.4.6 P2: worker lane of a pipeline OCR. Keyframes use the Keyframe lane, samples and
    /// mask-only reads the Sample lane, except the read of a screen unchecked for longer than
    /// [`UNCHECKED_PROMOTE_MS`] (V-Q12), so replay masks cannot lag without bound.
    fn ocr_lane(&self, keyframe: bool, monitor: i32) -> WorkerLane {
        if keyframe {
            return WorkerLane::Keyframe;
        }
        let ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        let since = ms.unchecked_at.get(&monitor).copied();
        drop(ms);
        sample_lane(since, tick_count64())
    }

    fn monitor_unchecked(&self, monitor: i32) -> bool {
        let ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.no_text_masks {
            return false;
        }
        ms.by_monitor
            .get(&monitor)
            .is_none_or(|&v| v != MASK_CHECKED)
    }

    /// 0.4.6 P3: age (ms) of `monitor`'s masks when it is checked and was read successfully
    /// less than `max_age_ms` ago; `None` otherwise (the sample needs its own read).
    fn fresh_masks_age(&self, monitor: i32, max_age_ms: i64) -> Option<i64> {
        let ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.no_text_masks
            || ms.untracked(monitor)
            || ms.by_monitor.get(&monitor).is_none_or(|&v| v != MASK_CHECKED)
        {
            return None;
        }
        let at = *ms.read_ok_at.get(&monitor)?;
        let age = (tick_count64() - at).max(0);
        (age < max_age_ms).then_some(age)
    }

    fn note_ocr_time(&self, ms: f64) {
        if let Some(cb) = self
            .ocr_time
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(ms);
        }
    }

    fn store_keyframe(&self, args: StoreKeyframeArgs<'_>) -> Result<(), KeyframeStoreError> {
        let StoreKeyframeArgs {
            store,
            s,
            g,
            hash,
            change,
            reason,
            title,
            text,
            ocr_rev,
            mut bytes,
            format,
            w,
            h,
        } = args;
        let req = &g.request;
        let cap = NewScreenCapture {
            ts: req.ts,
            app: req.app.clone(),
            exe_path: req.exe_path.clone(),
            title: title.clone(),
            monitor: g.monitor,
            width: w,
            height: h,
            d_hash: hash,
            image: std::mem::take(&mut bytes),
            image_mime: ImageCodec::mime(format).to_string(),
            keep_keyframe: s.keyframes.enabled,
            site: req.site.clone(),
            change: if change.comparable {
                Some((change.score * 100.0).round() / 100.0)
            } else {
                None
            },
            switch: matches!(reason, KeepReason::First | KeepReason::Switch),
            text,
            ocr_rev,
        };
        let mut cap = cap;
        let res = store.add_screen_capture(&cap);
        cap.image.zeroize();
        let id = res?;
        self.kept.fetch_add(1, Ordering::AcqRel);
        (self.stored)(CaptureMeta {
            id,
            ts: req.ts,
            kind: CaptureKind::Screen,
            app: req.app.clone(),
            title,
            monitor: g.monitor,
            duration_ms: 0,
            has_thumb: s.keyframes.enabled,
            embedded: false,
            site: req.site.clone(),
            replay_id: None,
            replay_offset_ms: None,
        });
        Ok(())
    }
}

/// Keyframe processing pipeline (`KeyframePipeline.cs`).
pub struct KeyframePipeline {
    inner: Arc<PipelineInner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl KeyframePipeline {
    pub const OCR_TIMEOUT: Duration = Duration::from_secs(30);
    /// 0.4.4 hotfix2: how recent a successful text read must be for reads to count as working.
    pub const READS_WORKING_MS: i64 = 60_000;
    pub const MAX_OCR_TIMEOUT_FACTOR: u32 = 4;
    pub const CHANNEL_CAPACITY: usize = 6;
    /// 0.4.6 P1 (P-Q1): max held keyframes per monitor while OCR times out.
    pub const HOLD_PER_MONITOR: usize = 3;
    /// 0.4.6 P1: max time a timed-out keyframe stays held in RAM before fail-closed drop.
    pub const HOLD_MAX_AGE_MS: i64 = 180_000;
    /// 0.4.6 P1: backoff before retrying a held frame after a failed retry read.
    pub const HOLD_RETRY_WAIT_MS: i64 = 5_000;

    pub fn next_stamp() -> i64 {
        STAMP_SEQ.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// 0.4.6 P4: index of the waiting grab to read next. Order: keyframes of the monitor with the
    /// foreground window, other keyframes, then sample-only and mask-only grabs; ties go to the
    /// oldest `grab_ticks`, then the earliest posted. Pure.
    pub fn pick_next(slots: &[KeyframeGrab]) -> Option<usize> {
        let rank = |g: &KeyframeGrab| -> u8 {
            let r = &g.request;
            if r.keyframe && !r.mask_only {
                if r.foreground { 0 } else { 1 }
            } else {
                2
            }
        };
        slots
            .iter()
            .enumerate()
            .min_by_key(|&(i, g)| (rank(g), g.grab_ticks, i))
            .map(|(i, _)| i)
    }

    /// 0.4.6 P4: merges the request flags of a waiting grab into the newer grab of the same
    /// monitor that replaces it. The newer grab keeps its own `foreground`.
    fn merge_superseded(next: &mut KeyframeGrab, old: &KeyframeGrab) {
        let (n, o) = (&mut next.request, &old.request);
        n.keyframe |= o.keyframe;
        n.replay_sample |= o.replay_sample;
        n.trigger |= o.trigger;
        n.force |= o.force;
        n.mask_only &= o.mask_only;
    }

    /// Adaptive OCR timeout rule. Pure.
    pub fn next_ocr_wait(
        baseline: Duration,
        current: Duration,
        took: Duration,
        timed_out: bool,
    ) -> Duration {
        let max = baseline * Self::MAX_OCR_TIMEOUT_FACTOR;
        let next = if timed_out { current * 2 } else { took * 2 };
        next.clamp(baseline, max)
    }

    pub fn new(
        store: StoreProvider,
        settings: SettingsProvider,
        stored: StoredCallback,
        reader: Option<Arc<dyn KeyframeReader>>,
        masks: Option<Arc<RedactionMasks>>,
        ocr_timeout: Option<Duration>,
    ) -> Arc<Self> {
        let timeout = ocr_timeout.unwrap_or(Self::OCR_TIMEOUT);
        let inner = Arc::new(PipelineInner {
            store,
            settings,
            stored,
            reader,
            masks,
            sampler: Mutex::new(None),
            ocr_dropped: Mutex::new(None),
            ocr_time: Mutex::new(None),
            channel: Mutex::new(ChannelState {
                slots: Vec::with_capacity(Self::CHANNEL_CAPACITY),
                closed: false,
            }),
            channel_cv: Condvar::new(),
            dedup: Mutex::new(HashMap::new()),
            mask_state: Mutex::new(MaskState {
                by_monitor: HashMap::new(),
                queued: HashMap::new(),
                worker_starting: false,
                ocr_loading: false,
                all_unchecked_since: 0,
                no_text_masks: false,
                tracked: false,
                unchecked_at: HashMap::new(),
                read_ok_at: HashMap::new(),
            }),
            any_unchecked: AtomicBool::new(true),
            any_unchecked_at_ms: AtomicI64::new(tick_count64()),
            last_read_ok_ms: AtomicI64::new(-1),
            ocr_health: Arc::new(OcrHealth::default()),
            ocr_timeout: timeout,
            ocr_wait_ms: AtomicU64::new(timeout.as_millis() as u64),
            encoder_name: Mutex::new(String::new()),
            flush_flag: AtomicBool::new(false),
            flush_gen: AtomicU64::new(0),
            cts: CancelSource::new(),
            kept: AtomicI64::new(0),
            skipped_similar: AtomicI64::new(0),
            dropped: AtomicI64::new(0),
            superseded: AtomicI64::new(0),
            failed: AtomicI64::new(0),
            ocr_read: AtomicI64::new(0),
            ocr_failed: AtomicI64::new(0),
            ocr_unavailable: AtomicI64::new(0),
            ocr_timeouts: AtomicI64::new(0),
            redact_dropped: AtomicI64::new(0),
            redacted_spans: AtomicI64::new(0),
            sample_ocr_reads: AtomicI64::new(0),
            sample_ocr_skipped: AtomicI64::new(0),
            hold: Mutex::new(HashMap::new()),
            hold_gen: AtomicU64::new(0),
            hold_retry_after_ms: AtomicI64::new(0),
            hold_per_monitor: AtomicUsize::new(Self::HOLD_PER_MONITOR),
            hold_max_age_ms: AtomicI64::new(Self::HOLD_MAX_AGE_MS),
            now_ms: Mutex::new(Arc::new(tick_count64)),
            held_total: AtomicI64::new(0),
            hold_recovered: AtomicI64::new(0),
            hold_dropped_full: AtomicI64::new(0),
            hold_dropped_age: AtomicI64::new(0),
            hold_cleared: AtomicI64::new(0),
            ocr_installed: Arc::new(AtomicBool::new(false)),
            agent_eco_qos: AtomicBool::new(true),
            governor: Mutex::new(None),
            budget_deferred: AtomicU64::new(0),
            budget_dropped: AtomicU64::new(0),
            budget_webp: AtomicU64::new(0),
            last_encode_ms: AtomicU64::new(0),
            last_ocr_ms: AtomicU64::new(0),
            encode_ms_total: AtomicU64::new(0),
            encode_cpu_ms_total: AtomicU64::new(0),
            ocr_ms_total: AtomicU64::new(0),
            ocr_cpu_ms_total: AtomicU64::new(0),
            hash_ms_total: AtomicU64::new(0),
        });

        let inner_for_enc = inner.clone();
        let procs = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4);
        let gov = EncodeGovernor::new(
            tick_count64,
            procs,
            move |pending: &mut PendingEncode, level: EncodeLevel| {
                encode_and_store(&inner_for_enc, pending, level)
            },
            |_pending, why| {
                AgentLog::warn(&format!("keyframe dropped by the CPU budget ({why})"));
            },
            KeyframeEncoder::INITIAL_ESTIMATE_MS,
        );
        *inner.governor.lock().unwrap_or_else(|e| e.into_inner()) = Some(gov);

        let inner_bg = inner.clone();
        let handle = thread::Builder::new()
            .name("keyframes".to_string())
            .spawn(move || run_pipeline(inner_bg))
            .ok();

        Arc::new(Self {
            inner,
            thread: Mutex::new(handle),
        })
    }

    pub fn set_sampler(&self, sampler: Option<Arc<dyn ReplaySampleSink>>) {
        *self
            .inner
            .sampler
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = sampler;
    }

    pub fn set_ocr_dropped(&self, cb: Option<OcrDroppedCallback>) {
        *self
            .inner
            .ocr_dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = cb;
    }

    pub fn set_ocr_time(&self, cb: Option<OcrTimeCallback>) {
        *self
            .inner
            .ocr_time
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = cb;
    }

    pub fn set_ocr_installed(&self, installed: bool) {
        self.inner.ocr_installed.store(installed, Ordering::Release);
    }

    pub fn ocr_installed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.ocr_installed)
    }

    pub fn set_budget(&self, budget: &br_contracts::PerfBudget) {
        let procs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        if let Some(ref mut gov) = *self.inner.governor.lock().unwrap_or_else(|e| e.into_inner()) {
            gov.set_limits(budget.encode_avg_pct, budget.encode_peak_pct, procs);
        }
        ImageCodec::set_avif_speed(budget.avif_speed);
        ImageCodec::set_avif_threads(budget.avif_threads);
        self.inner
            .agent_eco_qos
            .store(budget.agent_eco_qos, Ordering::Release);
    }

    pub fn post(&self, mut grab: KeyframeGrab) {
        // D4: bench requests skip guardrails and password masks; refuse them at the pipeline entry.
        if grab.request.bench {
            AgentLog::warn("keyframe pipeline: refused bench keyframe grab");
            return;
        }
        let monitor = grab.monitor;
        let grab_ticks = grab.grab_ticks;
        let queued = {
            let mut ch = self.inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            let mut ms = self
                .inner
                .mask_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if ch.closed {
                self.inner.mark_unchecked_locked(&mut ms, monitor, grab_ticks);
                drop(grab);
                Some(monitor)
            } else {
                let mut lost = None;
                if let Some(pos) = ch.slots.iter().position(|g| g.monitor == monitor) {
                    // 0.4.6 P4: latest wins. The newer grab of the same monitor reads it, so the
                    // replaced one is neither a loss nor a reason to mark the monitor unchecked.
                    let old = ch.slots.remove(pos);
                    Self::merge_superseded(&mut grab, &old);
                    self.inner.superseded.fetch_add(1, Ordering::AcqRel);
                    drop(old);
                } else if ch.slots.len() >= Self::CHANNEL_CAPACITY {
                    // More monitors than slots: drop the oldest posted grab, not the new one
                    // (0.4.4 hotfix2: refusing the newest kept only old grabs while each refusal
                    // raised the monitor's "unchecked since" stamp past them).
                    let old = ch.slots.remove(0);
                    ms.queued.remove(&old.monitor);
                    self.inner
                        .mark_unchecked_locked(&mut ms, old.monitor, old.grab_ticks);
                    lost = Some(old.monitor);
                    drop(old);
                }
                ch.slots.push(grab);
                ms.queued.insert(monitor, (1, grab_ticks));
                if ms.worker_starting {
                    self.inner.mark_unchecked_locked(&mut ms, monitor, grab_ticks);
                }
                self.inner.channel_cv.notify_one();
                lost
            }
        };
        if let Some(lost_monitor) = queued {
            self.inner.dropped.fetch_add(1, Ordering::AcqRel);
            if let Some(cb) = self
                .inner
                .ocr_dropped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                cb(lost_monitor);
            }
        }
    }

    pub fn track_monitors(&self, monitors: &[i32]) {
        let stamp = Self::next_stamp();
        let mut ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ms.by_monitor.clear();
        ms.tracked = true;
        let since = ms.all_unchecked_since.max(stamp);
        for &m in monitors {
            ms.by_monitor.insert(m, since);
        }
        self.inner.recompute_masks_locked(&mut ms);
    }

    pub fn mark_all_unchecked(&self) {
        let stamp = Self::next_stamp();
        let mut ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ms.all_unchecked_since = stamp;
        for v in ms.by_monitor.values_mut() {
            *v = stamp;
        }
        self.inner.recompute_masks_locked(&mut ms);
    }

    pub fn masks_unchecked(&self) -> bool {
        self.inner.any_unchecked.load(Ordering::Acquire)
    }

    /// 0.4.4 hotfix2: a text read succeeded within [`Self::READS_WORKING_MS`].
    pub fn reads_working(&self) -> bool {
        let at = self.inner.last_read_ok_ms.load(Ordering::Acquire);
        at >= 0 && tick_count64() - at < Self::READS_WORKING_MS
    }

    /// The OCR worker is starting (after its idle stop, or at first use) or, once up, still
    /// loading its OCR model.
    pub fn worker_starting(&self) -> bool {
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ms.worker_starting || ms.ocr_loading
    }

    pub fn unchecked_for_ms(&self) -> i64 {
        if self.inner.any_unchecked.load(Ordering::Acquire) {
            tick_count64() - self.inner.any_unchecked_at_ms.load(Ordering::Acquire)
        } else {
            0
        }
    }

    /// 0.4.4 hotfix3: [`Self::unchecked_for_ms`] without the monitors in `held` (screens the
    /// guardrails keep out of capture, which get no text read until they are let back in).
    pub fn unchecked_for_ms_except(&self, held: &[i32]) -> i64 {
        if held.is_empty() {
            return self.unchecked_for_ms();
        }
        if !self.inner.any_unchecked.load(Ordering::Acquire) {
            return 0;
        }
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ms.unchecked_at
            .iter()
            .filter(|(m, _)| !held.contains(m))
            .map(|(_, &at)| at)
            .min()
            .map_or(0, |at| tick_count64() - at)
    }

    /// 0.4.4 hotfix3: starts the replay-text warning's delay again for `monitor`, when the
    /// guardrails let it back into capture: its first text read is still to come.
    pub fn restart_unchecked_clock_for(&self, monitor: i32) {
        let mut ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = tick_count64();
        if let Some(at) = ms.unchecked_at.get_mut(&monitor) {
            *at = now;
        }
        self.inner.recompute_masks_locked(&mut ms);
    }

    /// Test helper: backdate the unchecked start timestamp to verify `WarnAfterMs`.
    pub fn set_any_unchecked_at_ms_for_test(&self, ms: i64) {
        let mut st = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for v in st.unchecked_at.values_mut() {
            *v = ms;
        }
        drop(st);
        self.inner.any_unchecked_at_ms.store(ms, Ordering::Release);
    }

    pub fn monitor_unchecked(&self, monitor: i32) -> bool {
        self.inner.monitor_unchecked(monitor)
    }

    /// Sweep 13 N10: tracked monitors whose text masks are unchecked (empty with no text masks).
    pub fn unchecked_monitors(&self) -> Vec<i32> {
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if ms.no_text_masks {
            return Vec::new();
        }
        let mut ids: Vec<i32> = ms
            .by_monitor
            .iter()
            .filter(|(_, v)| **v != MASK_CHECKED)
            .map(|(m, _)| *m)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// 0.4.4 diagnostics: the text-mask state of each tracked monitor, for the log line written
    /// when the replay-text warning turns on.
    pub fn mask_state_text(&self) -> String {
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<_> = ms.by_monitor.keys().copied().collect();
        ids.sort_unstable();
        let monitors: Vec<String> = ids
            .iter()
            .map(|m| {
                let v = ms.by_monitor[m];
                if v == MASK_CHECKED {
                    format!("{m} checked")
                } else {
                    format!("{m} unchecked since stamp {v}")
                }
            })
            .collect();
        format!(
            "masks: [{}], no_text_masks {}, worker_starting {}, ocr_loading {}, reader {}",
            monitors.join(", "),
            ms.no_text_masks,
            ms.worker_starting,
            ms.ocr_loading,
            self.inner.reader.is_some()
        )
    }

    /// The user asked to try text recognition again (0.4.3 OCR Retry): forget the failure streak,
    /// the missing-NER flag and the grown OCR timeout so the next keyframe tests OCR afresh, and
    /// restart the replay warning's delay. Masks stay unchecked until a read really succeeds.
    pub fn retry_ocr(&self) {
        self.inner.ocr_health.reset();
        self.inner
            .ocr_wait_ms
            .store(self.inner.ocr_timeout.as_millis() as u64, Ordering::Release);
        let mut ms = self.inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.restart_unchecked_clock_locked(&mut ms);
        drop(ms);
    }

    pub fn reset_dedup(&self) {
        let mut map = self.inner.dedup.lock().unwrap_or_else(|e| e.into_inner());
        for d in map.values_mut() {
            d.reset();
        }
    }

    pub fn flush(&self) {
        // S1-3: clear the queue here, under the channel lock, so grabs posted after the flush
        // survive; the pipeline thread clears the encode governor when it sees the flag.
        let n = {
            let mut ch = self.inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            let mut ms = self.inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            let n = ch.slots.len();
            ch.slots.clear();
            ms.queued.clear();
            self.inner.flush_gen.fetch_add(1, Ordering::AcqRel);
            self.inner.flush_flag.store(true, Ordering::Release);
            n
        };
        self.inner.clear_hold_inner("flush");
        AgentLog::info(&format!("keyframes flushed ({n} queued grabs)"));
        self.inner.channel_cv.notify_one();
    }

    pub fn context_changed(&self, monitor: i32, context: &str) -> bool {
        self.inner
            .dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&monitor)
            .is_some_and(|d| d.context_differs(context))
    }

    pub fn ocr_wait(&self) -> Duration {
        Duration::from_millis(self.inner.ocr_wait_ms.load(Ordering::Acquire))
    }

    pub fn ocr_health(&self) -> &Arc<OcrHealth> {
        &self.inner.ocr_health
    }

    pub fn kept(&self) -> i64 {
        self.inner.kept.load(Ordering::Acquire)
    }

    pub fn skipped_similar(&self) -> i64 {
        self.inner.skipped_similar.load(Ordering::Acquire)
    }

    pub fn dropped(&self) -> i64 {
        self.inner.dropped.load(Ordering::Acquire)
    }

    /// 0.4.6 P4: waiting grabs replaced by a newer grab of the same monitor (not a loss).
    pub fn superseded(&self) -> i64 {
        self.inner.superseded.load(Ordering::Acquire)
    }

    pub fn failed(&self) -> i64 {
        self.inner.failed.load(Ordering::Acquire)
    }

    pub fn ocr_read(&self) -> i64 {
        self.inner.ocr_read.load(Ordering::Acquire)
    }

    pub fn ocr_failed(&self) -> i64 {
        self.inner.ocr_failed.load(Ordering::Acquire)
    }

    pub fn ocr_unavailable(&self) -> i64 {
        self.inner.ocr_unavailable.load(Ordering::Acquire)
    }

    /// 0.4.6 P6: every timed-out OCR read (keyframe, sample, or retry).
    pub fn ocr_timeouts(&self) -> i64 {
        self.inner.ocr_timeouts.load(Ordering::Acquire)
    }

    pub fn drop_counts(&self) -> KeyframeDropCounts {
        KeyframeDropCounts {
            unchecked: self.redact_dropped(),
            ocr_timeouts: self.ocr_timeouts(),
            worker_busy: self.dropped(),
            superseded: self.superseded(),
            held_total: self.held_total(),
            hold_recovered: self.hold_recovered(),
        }
    }

    pub fn redact_dropped(&self) -> i64 {
        self.inner.redact_dropped.load(Ordering::Acquire)
    }

    pub fn redacted_spans(&self) -> i64 {
        self.inner.redacted_spans.load(Ordering::Acquire)
    }

    pub fn sample_ocr_reads(&self) -> i64 {
        self.inner.sample_ocr_reads.load(Ordering::Acquire)
    }

    /// 0.4.6 P3: sample-only grabs stored without their own text read.
    pub fn sample_ocr_skipped(&self) -> i64 {
        self.inner.sample_ocr_skipped.load(Ordering::Acquire)
    }

    pub fn held_total(&self) -> i64 {
        self.inner.held_total.load(Ordering::Acquire)
    }

    pub fn hold_recovered(&self) -> i64 {
        self.inner.hold_recovered.load(Ordering::Acquire)
    }

    pub fn hold_dropped_full(&self) -> i64 {
        self.inner.hold_dropped_full.load(Ordering::Acquire)
    }

    pub fn hold_dropped_age(&self) -> i64 {
        self.inner.hold_dropped_age.load(Ordering::Acquire)
    }

    pub fn hold_cleared(&self) -> i64 {
        self.inner.hold_cleared.load(Ordering::Acquire)
    }

    pub fn held_count(&self) -> usize {
        self.inner
            .hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|q| q.len())
            .sum()
    }

    /// 0.4.6 P1: drops any held timed-out keyframes (pause, lock, store closed, stop).
    pub fn clear_hold(&self, why: &str) {
        self.inner.clear_hold_inner(why);
    }

    /// 0.4.6 P1: true while the worker reported OCR is not installed (`no_text_masks`).
    pub fn ocr_not_installed(&self) -> bool {
        self.inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .no_text_masks
    }

    /// 0.4.6 P9: summary of worker lanes currently waiting, for `replay text behind` logs.
    pub fn waiting_lanes_summary(&self) -> String {
        self.inner
            .reader
            .as_ref()
            .and_then(|r| r.waiting_lanes_summary())
            .unwrap_or_else(|| "none".to_string())
    }

    /// Test helper (0.4.6 P1): overrides hold limits for bounded/expiry tests.
    pub fn set_hold_limits_for_test(&self, per_monitor: usize, max_age_ms: i64) {
        self.inner
            .hold_per_monitor
            .store(per_monitor.max(1), Ordering::Release);
        self.inner
            .hold_max_age_ms
            .store(max_age_ms.max(1), Ordering::Release);
    }

    /// Test helper (0.4.6 P1): injects a monotonic ms clock for hold expiry tests.
    pub fn set_clock_for_test(&self, now_ms: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.inner.now_ms.lock().unwrap_or_else(|e| e.into_inner()) = now_ms;
    }

    /// Test helper (0.4.6 P3): backdate `monitor`'s last successful text read to tick `ms`.
    pub fn set_read_ok_at_for_test(&self, monitor: i32, ms: i64) {
        self.inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_ok_at
            .insert(monitor, ms);
    }

    pub fn encoder(&self) -> String {
        self.inner
            .encoder_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn budget(&self) -> (f64, f64, usize, EncodeLevel) {
        let mut g = self
            .inner
            .governor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(ref mut gov) = *g else {
            return (0.0, 0.0, 0, EncodeLevel::Normal);
        };
        let (u10, u60) = gov.used();
        let procs = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4) as f64;
        (
            u10 / (procs * 10_000.0) * 100.0,
            u60 / (procs * 60_000.0) * 100.0,
            gov.waiting(),
            gov.level(),
        )
    }

    pub fn stop(&self) {
        {
            let mut ch = self.inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            ch.closed = true;
            self.inner.channel_cv.notify_all();
        }
        self.inner.cts.cancel();
        if let Some(h) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        {
            let mut ch = self.inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            ch.slots.clear();
        }
        {
            let mut ms = self
                .inner
                .mask_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ms.queued.clear();
        }
        self.clear_hold("stop");
        if let Some(ref mut gov) = *self
            .inner
            .governor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            gov.clear();
        }
    }
}

impl KeyframeSubsystem for KeyframePipeline {
    fn mark_all_unchecked(&self) {
        KeyframePipeline::mark_all_unchecked(self);
    }

    fn clear_hold(&self, why: &str) {
        KeyframePipeline::clear_hold(self, why);
    }

    fn ocr_not_installed(&self) -> bool {
        KeyframePipeline::ocr_not_installed(self)
    }

    fn drop_counts(&self) -> KeyframeDropCounts {
        KeyframePipeline::drop_counts(self)
    }

    fn ocr_failing(&self) -> bool {
        self.inner.ocr_health.failing()
    }

    fn entities_missing(&self) -> bool {
        self.inner.ocr_health.entities_missing()
    }

    fn budget_status(&self) -> Option<String> {
        let (_, _, waiting, level) = self.budget();
        if level != EncodeLevel::Normal || waiting > 0 {
            Some(format!(
                "Capturing (keyframe budget: {:?}, waiting {waiting})",
                level
            ))
        } else {
            None
        }
    }

    fn diagnostics(&self) -> Option<String> {
        let (p10, p60, waiting, level) = self.budget();
        let kept = self.kept();
        let enc_total = f64::from_bits(self.inner.encode_ms_total.load(Ordering::Relaxed));
        let enc_cpu = f64::from_bits(self.inner.encode_cpu_ms_total.load(Ordering::Relaxed));
        let ocr_total = f64::from_bits(self.inner.ocr_ms_total.load(Ordering::Relaxed));
        let avg_enc = if kept > 0 { enc_total / kept as f64 } else { 0.0 };
        Some(format!(
            "keyframes: kept {kept}, skipped {}, queue-evicted {}, superseded {}, failed {}, ocr read {}/failed {}/unavail {}/timeouts {}, redact dropped {}, held {}/recovered {}/dropped full {}/dropped age {}/cleared {}, sample ocr skipped {}, encoder '{}', encode avg {avg_enc:.1} ms (cpu {enc_cpu:.0} ms), ocr {ocr_total:.0} ms, budget 10s {p10:.2}% 60s {p60:.2}% waiting {waiting} level {level:?}\n",
            self.skipped_similar(),
            self.dropped(),
            self.superseded(),
            self.failed(),
            self.ocr_read(),
            self.ocr_failed(),
            self.ocr_unavailable(),
            self.ocr_timeouts(),
            self.redact_dropped(),
            self.held_total(),
            self.hold_recovered(),
            self.hold_dropped_full(),
            self.hold_dropped_age(),
            self.hold_cleared(),
            self.sample_ocr_skipped(),
            self.encoder()
        ))
    }

    fn stop(&self) {
        KeyframePipeline::stop(self);
    }
}

impl Drop for KeyframePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

fn apply_thread_eco_qos(on: bool) {
    crate::scheduling::Governance::set_thread_eco_qos(on);
}

fn add_f64_atomic(atom: &AtomicU64, delta: f64) {
    let _ = atom.try_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
        Some((f64::from_bits(bits) + delta).to_bits())
    });
}

fn run_pipeline(inner: Arc<PipelineInner>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut applied_eco: Option<bool> = None;
    let ct = inner.cts.token();
    let mut last_missing_log = -1i64;

    while !ct.is_cancelled() {
        let want_eco = inner.agent_eco_qos.load(Ordering::Acquire);
        if applied_eco != Some(want_eco) {
            apply_thread_eco_qos(want_eco);
            applied_eco = Some(want_eco);
        }
        if inner.flush_flag.swap(false, Ordering::AcqRel) {
            flush_queued(&inner);
        }
        inner.expire_held();

        let maybe_grab = {
            let mut ch = inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            let gen_now = inner.flush_gen.load(Ordering::Acquire);
            if inner.flush_flag.load(Ordering::Acquire) {
                // A flush is pending: clear the governor at the top of the loop first.
                None
            } else if let Some(i) = KeyframePipeline::pick_next(&ch.slots) {
                let g = ch.slots.remove(i);
                ms.queued.remove(&g.monitor);
                Some((g, gen_now))
            } else {
                None
            }
        };

        if let Some((grab, flush_gen)) = maybe_grab {
            process_grab(&inner, grab, flush_gen, &ct, &mut last_missing_log);
            continue;
        }

        let retry_due = inner.hold_non_empty()
            && inner.now() >= inner.hold_retry_after_ms.load(Ordering::Acquire)
            && inner.reader.as_ref().is_some_and(|r| r.worker_free());
        if retry_due {
            if (inner.store)().is_none() {
                inner.clear_hold_inner("store closed");
                continue;
            }
            let retry_hold_gen = inner.hold_gen.load(Ordering::Acquire);
            if let Some(held) = inner.pop_oldest_held() {
                retry_held_frame(&inner, held, retry_hold_gen, &ct, &mut last_missing_log);
                continue;
            }
        }

        let waiting = {
            let mut g = inner.governor.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut gov) = *g {
                gov.pump();
                inner
                    .budget_deferred
                    .store(gov.deferred, Ordering::Relaxed);
                inner.budget_dropped.store(gov.dropped, Ordering::Relaxed);
                inner
                    .budget_webp
                    .store(gov.webp_fallbacks, Ordering::Relaxed);
                gov.waiting()
            } else {
                0
            }
        };

        let has_hold = inner.hold_non_empty();
        let mut ch = inner.channel.lock().unwrap_or_else(|e| e.into_inner());
        if !ch.slots.is_empty() || inner.flush_flag.load(Ordering::Acquire) {
            continue;
        }
        if ch.closed || ct.is_cancelled() {
            break;
        }
        if waiting > 0 || has_hold {
            let (next, _) = inner
                .channel_cv
                .wait_timeout(ch, Duration::from_millis(500))
                .unwrap_or_else(|e| e.into_inner());
            ch = next;
        } else {
            ch = inner
                .channel_cv
                .wait(ch)
                .unwrap_or_else(|e| e.into_inner());
        }
        if ch.closed && ch.slots.is_empty() {
            break;
        }
    }
}

/// The queue was already cleared by `flush`; drop deferred encodes from before it.
fn flush_queued(inner: &PipelineInner) {
    if let Some(ref mut gov) = *inner.governor.lock().unwrap_or_else(|e| e.into_inner()) {
        gov.clear();
    }
}

struct FinishGrabArgs<'a> {
    p: Prepared,
    ocr: Option<OcrResult>,
    mask_fresh: bool,
    s: &'a Settings,
    store: &'a dyn KeyframeStore,
    sampler: Option<Arc<dyn ReplaySampleSink>>,
    reused_masks: Option<(Vec<PixelBox>, i64)>,
    text_masks: bool,
    secrets: &'a [PixelBox],
    red: RedactionOptions,
}

fn prepare_grab(
    inner: &PipelineInner,
    g: KeyframeGrab,
    flush_gen: u64,
    s: &Settings,
    sampler: &Option<Arc<dyn ReplaySampleSink>>,
) -> Option<Prepared> {
    let req = &g.request;
    let sample = req.replay_sample && !req.mask_only && sampler.is_some() && s.replay.searchable;
    let mut keep = req.keyframe && !req.mask_only;

    let mut map: Option<ChangeMap> = None;
    let mut hash = 0u64;
    let mut change = ChangeResult::default();
    let mut reason = KeepReason::Skip;

    let sw = Instant::now();
    if keep {
        let h = match DHash::compute(g.pixels(), g.width, g.height, g.stride) {
            Ok(h) => h,
            Err(e) => {
                inner.failed.fetch_add(1, Ordering::AcqRel);
                AgentLog::warn_err("keyframe dhash", &e);
                return None;
            }
        };
        let mut cm = match ChangeMap::compute(g.pixels(), g.width, g.height, g.stride) {
            Ok(m) => m,
            Err(e) => {
                inner.failed.fetch_add(1, Ordering::AcqRel);
                AgentLog::warn_err("keyframe changemap", &e);
                return None;
            }
        };
        hash = h;
        let (r, c) = {
            let mut dmap = inner.dedup.lock().unwrap_or_else(|e| e.into_inner());
            let d = dmap.entry(g.monitor).or_default();
            d.decide(
                &cm,
                hash,
                req,
                s.capture.dhash_threshold,
                s.capture.dirty_min_percent.clamp(0.0, 100.0),
            )
        };
        reason = r;
        change = c;
        add_f64_atomic(&inner.hash_ms_total, sw.elapsed().as_secs_f64() * 1000.0);
        if reason == KeepReason::Skip {
            cm.clear();
            inner.skipped_similar.fetch_add(1, Ordering::AcqRel);
            keep = false;
        } else {
            map = Some(cm);
        }
    }

    let mask_only = !keep
        && !sample
        && (req.replay_sample
            || req.mask_only
            || (inner.monitor_unchecked(g.monitor) && s.ocr.enabled && inner.reader.is_some()));
    if !keep && !sample && !mask_only {
        return None;
    }

    Some(Prepared {
        grab: g,
        map,
        hash,
        change,
        reason,
        keep,
        sample,
        flush_gen,
    })
}

fn secret_boxes(req: &crate::capture::output_capture::KeyframeRequest, g: &KeyframeGrab, red: RedactionOptions) -> Vec<PixelBox> {
    let has_bounds = req.bounds.width() > 0 && req.bounds.height() > 0;
    if red.passwords && has_bounds {
        req.secrets
            .as_deref()
            .filter(|sr| !sr.is_empty())
            .map(|sr| RedactionMasks::to_keyframe(sr, req.bounds, g.width, g.height))
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn log_ocr_unavailable(last_missing_log: &mut i64, now: i64, why: &str) {
    if *last_missing_log < 0 || now - *last_missing_log > 600_000 {
        *last_missing_log = now;
        AgentLog::warn(&format!(
            "ocr unavailable ({why}): keyframes stored without text; text redaction off until it is installed"
        ));
    }
}

fn log_ocr_failing_if_due(inner: &PipelineInner, why: &str, any_text: bool) {
    // Sweep 11 U10: the worker held for a model prune is not text recognition failing.
    // 0.4.4: nor is an OCR model the worker still loads after hello.
    let held = why.contains(crate::worker::worker_supervisor::MODELS_REMOVED_PAUSE)
        || why.starts_with(crate::worker::worker_connection::MODEL_LOADING);
    if !held && inner.ocr_health.failed() {
        AgentLog::warn(&format!(
            "text recognition failing ({}+ reads in a row, last: {why}): {}",
            OcrHealth::FAILING_AFTER,
            if any_text {
                "keyframes are dropped while it fails"
            } else {
                "keyframes are stored without text"
            }
        ));
    }
}

fn run_ocr_for_grab(
    inner: &PipelineInner,
    reader: &dyn KeyframeReader,
    g: &KeyframeGrab,
    ner_wanted: bool,
    ct: &CancelToken,
) -> OcrReadOutcome {
    let cpu0 = current_thread_cpu_ms();
    let warm = reader.is_ready();
    let ocr_sw = Instant::now();
    let outcome = read_ocr(inner, reader, g, ner_wanted, ct);
    let ocr_ms = ocr_sw.elapsed().as_secs_f64() * 1000.0;
    inner.last_ocr_ms.store(ocr_ms.to_bits(), Ordering::Relaxed);
    // 0.4.6 P3: a worker start or a missing OCR model is not the read speed.
    if warm && !outcome.permanent && !ct.is_cancelled() {
        inner.note_ocr_time(ocr_ms);
    }
    add_f64_atomic(&inner.ocr_ms_total, ocr_ms);
    add_f64_atomic(
        &inner.ocr_cpu_ms_total,
        (current_thread_cpu_ms() - cpu0).max(0.0),
    );
    outcome
}

fn process_grab(
    inner: &PipelineInner,
    g: KeyframeGrab,
    flush_gen: u64,
    ct: &CancelToken,
    last_missing_log: &mut i64,
) {
    // D4: defense in depth — never store a bench request.
    if g.request.bench {
        return;
    }
    let s = (inner.settings)();
    let Some(store) = (inner.store)() else {
        // Sweep 13 N21: the store is closed (purge all, key change). A still screen sends no
        // other grab, so its text read is asked for again with the next request.
        inner.clear_hold_inner("store closed");
        inner.mark_unchecked(g.monitor, g.grab_ticks);
        inner.notify_ocr_dropped(g.monitor);
        return;
    };
    let sampler = inner
        .sampler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(mut p) = prepare_grab(inner, g, flush_gen, &s, &sampler) else {
        return;
    };

    let red = RedactionOptions::from_privacy(&s.privacy);
    let has_bounds = p.grab.request.bounds.width() > 0 && p.grab.request.bounds.height() > 0;
    let secrets = secret_boxes(&p.grab.request, &p.grab, red);

    // 0.4.6 P3: a sample-only grab skips its own text read when no text redaction is on (the
    // sample keeps no text), or when the monitor was read less than `sampleSeconds` ago: then
    // the monitor's current masks are applied instead.
    let text_masks = s.ocr.enabled && inner.reader.is_some() && red.any_text();
    let mut reused_masks: Option<(Vec<PixelBox>, i64)> = None;
    let mut skip_ocr = false;
    if !p.keep && p.sample && s.ocr.enabled && inner.reader.is_some() {
        if !red.any_text() {
            skip_ocr = true;
        } else if has_bounds
            && let Some(ref masks) = inner.masks
            && let Some(age) = inner.fresh_masks_age(
                p.grab.monitor,
                i64::from(s.replay.sample_seconds.clamp(2, 60)) * 1000,
            )
        {
            let boxes = RedactionMasks::to_keyframe(
                &masks.get(p.grab.monitor),
                p.grab.request.bounds,
                p.grab.width,
                p.grab.height,
            );
            reused_masks = Some((boxes, age));
            skip_ocr = true;
        }
        if skip_ocr {
            inner.sample_ocr_skipped.fetch_add(1, Ordering::AcqRel);
        }
    }

    let mut ocr: Option<OcrResult> = None;
    let mut mask_fresh = true;
    if !skip_ocr
        && s.ocr.enabled
        && let Some(ref reader) = inner.reader
    {
        let outcome = run_ocr_for_grab(inner, &**reader, &p.grab, red.ner_wanted(), ct);
        if ct.is_cancelled() {
            if let Some(ref mut m) = p.map {
                m.clear();
            }
            return;
        }
        if let Some(res) = outcome.result {
            inner.set_no_text_masks(false);
            mask_fresh = inner.mark_checked(p.grab.monitor, p.grab.grab_ticks);
            inner.ocr_read.fetch_add(1, Ordering::AcqRel);
            inner.last_read_ok_ms.store(tick_count64(), Ordering::Release);
            if !p.grab.request.keyframe {
                inner.sample_ocr_reads.fetch_add(1, Ordering::AcqRel);
            }
            if inner.ocr_health.read(red.entities(), res.entities_missing) {
                AgentLog::warn(
                    "name and address detector unavailable (model not installed or failed to load): names and addresses are not redacted (pattern redaction still runs)",
                );
            }
            ocr = Some(res);
        } else if outcome.permanent {
            inner.ocr_health.reset();
            inner.set_no_text_masks(true);
            inner.ocr_unavailable.fetch_add(1, Ordering::AcqRel);
            log_ocr_unavailable(last_missing_log, tick_count64(), &outcome.why);
        } else {
            inner.set_no_text_masks(false);
            if red.any_text() {
                inner.mark_unchecked(p.grab.monitor, p.grab.grab_ticks);
            }
            log_ocr_failing_if_due(inner, &outcome.why, red.any_text());
            if red.any_text() {
                if outcome.timed_out
                    && p.keep
                    && !inner.flushed_since(p.flush_gen)
                    && inner.monitor_tracked(p.grab.monitor)
                {
                    inner.push_hold(p, &s);
                    return;
                }
                if let Some(ref mut m) = p.map {
                    m.clear();
                }
                inner.redact_dropped.fetch_add(1, Ordering::AcqRel);
                AgentLog::debug(&format!("keyframe dropped: ocr failed ({})", outcome.why));
                inner.notify_ocr_dropped(p.grab.monitor);
                return;
            }
            inner.ocr_failed.fetch_add(1, Ordering::AcqRel);
        }
    }

    finish_grab(
        inner,
        FinishGrabArgs {
            p,
            ocr,
            mask_fresh,
            s: &s,
            store: &*store,
            sampler,
            reused_masks,
            text_masks,
            secrets: &secrets,
            red,
        },
    );
}

fn retry_held_frame(
    inner: &PipelineInner,
    mut held: HeldFrame,
    retry_hold_gen: u64,
    ct: &CancelToken,
    last_missing_log: &mut i64,
) {
    if ct.is_cancelled() || inner.flushed_since(held.p.flush_gen) {
        if let Some(ref mut m) = held.p.map {
            m.clear();
        }
        return;
    }
    if inner.hold_gen.load(Ordering::Acquire) != retry_hold_gen {
        if let Some(ref mut m) = held.p.map {
            m.clear();
        }
        inner.hold_cleared.fetch_add(1, Ordering::AcqRel);
        return;
    }
    let s = (inner.settings)();
    let Some(store) = (inner.store)() else {
        if let Some(ref mut m) = held.p.map {
            m.clear();
        }
        inner.clear_hold_inner("store closed");
        return;
    };
    let sampler = inner
        .sampler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let red = RedactionOptions::from_privacy(&s.privacy);
    let secrets = secret_boxes(&held.p.grab.request, &held.p.grab, red);
    let text_masks = s.ocr.enabled && inner.reader.is_some() && red.any_text();

    let mut ocr: Option<OcrResult> = None;
    let mut mask_fresh = true;
    if s.ocr.enabled
        && let Some(ref reader) = inner.reader
    {
        let outcome = run_ocr_for_grab(inner, &**reader, &held.p.grab, red.ner_wanted(), ct);
        if ct.is_cancelled() || inner.flushed_since(held.p.flush_gen) {
            if let Some(ref mut m) = held.p.map {
                m.clear();
            }
            return;
        }
        if inner.hold_gen.load(Ordering::Acquire) != retry_hold_gen {
            if let Some(ref mut m) = held.p.map {
                m.clear();
            }
            inner.hold_cleared.fetch_add(1, Ordering::AcqRel);
            return;
        }
        if let Some(res) = outcome.result {
            inner.set_no_text_masks(false);
            mask_fresh = inner.mark_checked(held.p.grab.monitor, held.p.grab.grab_ticks);
            inner.ocr_read.fetch_add(1, Ordering::AcqRel);
            inner.last_read_ok_ms.store(tick_count64(), Ordering::Release);
            if inner.ocr_health.read(red.entities(), res.entities_missing) {
                AgentLog::warn(
                    "name and address detector unavailable (model not installed or failed to load): names and addresses are not redacted (pattern redaction still runs)",
                );
            }
            inner.hold_recovered.fetch_add(1, Ordering::AcqRel);
            ocr = Some(res);
        } else if outcome.permanent {
            inner.ocr_health.reset();
            inner.set_no_text_masks(true);
            inner.ocr_unavailable.fetch_add(1, Ordering::AcqRel);
            log_ocr_unavailable(last_missing_log, tick_count64(), &outcome.why);
        } else {
            inner.set_no_text_masks(false);
            if red.any_text() {
                inner.mark_unchecked(held.p.grab.monitor, held.p.grab.grab_ticks);
            }
            log_ocr_failing_if_due(inner, &outcome.why, red.any_text());
            if red.any_text() {
                let now = inner.now();
                let max_age = inner.hold_max_age_ms.load(Ordering::Acquire);
                if now - held.held_at_ms < max_age {
                    held.tries = held.tries.saturating_add(1);
                    inner.push_hold_front(held);
                    inner
                        .hold_retry_after_ms
                        .store(now + KeyframePipeline::HOLD_RETRY_WAIT_MS, Ordering::Release);
                } else {
                    let monitor = held.p.grab.monitor;
                    if let Some(ref mut m) = held.p.map {
                        m.clear();
                    }
                    drop(held);
                    inner.hold_dropped_age.fetch_add(1, Ordering::AcqRel);
                    inner.redact_dropped.fetch_add(1, Ordering::AcqRel);
                    inner.notify_ocr_dropped(monitor);
                }
                return;
            }
            inner.ocr_failed.fetch_add(1, Ordering::AcqRel);
        }
    }

    finish_grab(
        inner,
        FinishGrabArgs {
            p: held.p,
            ocr,
            mask_fresh,
            s: &s,
            store: &*store,
            sampler,
            reused_masks: None,
            text_masks,
            secrets: &secrets,
            red,
        },
    );
}

fn finish_grab(inner: &PipelineInner, args: FinishGrabArgs<'_>) {
    let FinishGrabArgs {
        p,
        ocr,
        mask_fresh,
        s,
        store,
        sampler,
        reused_masks,
        text_masks,
        secrets,
        red,
    } = args;
    let Prepared {
        mut grab,
        map,
        hash,
        change,
        reason,
        keep,
        sample,
        flush_gen,
    } = p;
    let req = grab.request.clone();
    let has_bounds = req.bounds.width() > 0 && req.bounds.height() > 0;

    let title = GuardrailPolicy::filter_title(&req.title, &s.privacy);
    let eff_red = if ocr.is_none() {
        RedactionOptions {
            names: false,
            addresses: false,
            ..red
        }
    } else {
        red
    };
    let lines = ocr.as_ref().map(|o| o.lines.as_slice()).unwrap_or(&[]);
    let r = Redactor::apply(lines, secrets, eff_red, &title);
    if !r.boxes.is_empty() {
        let w = grab.width;
        let h = grab.height;
        let st = grab.stride;
        unsafe {
            RedactionMasks::fill(grab.pixels_mut().as_mut_ptr(), w, h, st, &r.boxes);
        }
    }
    if let Some((ref boxes, _)) = reused_masks
        && !boxes.is_empty()
    {
        let w = grab.width;
        let h = grab.height;
        let st = grab.stride;
        unsafe {
            RedactionMasks::fill(grab.pixels_mut().as_mut_ptr(), w, h, st, boxes);
        }
    }
    // Sweep 13 N20: boxes of a monitor removed since the grab would land on another one.
    // 0.4.6 P3: a sample built from reused masks leaves the monitor's masks as they are.
    if has_bounds && mask_fresh && reused_masks.is_none() && inner.monitor_tracked(grab.monitor) && let Some(ref masks) = inner.masks {
        masks.set(
            grab.monitor,
            RedactionMasks::to_desktop(&r.boxes, grab.width, grab.height, req.bounds),
        );
    }
    inner
        .redacted_spans
        .fetch_add(r.spans as i64, Ordering::AcqRel);
    let text = if ocr.is_some() { Some(r.text) } else { None };
    let ocr_rev = if ocr.as_ref().is_some_and(|o| o.engine == "onnx") {
        inner.reader.as_ref().and_then(|rd| rd.ocr_model())
    } else if ocr
        .as_ref()
        .is_some_and(|o| o.engine == br_contracts::ocr_models::FAKE_OCR_ENGINE)
    {
        // 0.4.6 S2: fake OCR text is tagged, so a re-OCR with a real model redoes it.
        Some(br_contracts::ocr_models::FAKE_OCR_REV.to_string())
    } else {
        None
    };

    let sample_format = if s.keyframes.format == "jpeg" {
        "jpeg"
    } else {
        "webp"
    };
    let mut sample_bytes: Option<Vec<u8>> = None;
    let sample_fits = if sample {
        let mut gov_g = inner.governor.lock().unwrap_or_else(|e| e.into_inner());
        gov_g
            .as_mut()
            .is_none_or(EncodeGovernor::try_admit_sample)
    } else {
        true
    };
    if sample
        && sample_fits
        && let Some(ref sink) = sampler
    {
        let c0 = current_thread_cpu_ms();
        let quality = s.keyframes.quality.clamp(30, 95);
        match unsafe {
            ImageCodec::encode_bgra(
                grab.pixels().as_ptr(),
                grab.width,
                grab.height,
                grab.stride,
                sample_format,
                quality,
            )
        } {
            Ok(mut bytes) if inner.flushed_since(flush_gen) => {
                // S1-3: Panic or purge ran while OCR read this grab: keep nothing from it.
                bytes.zeroize();
                return;
            }
            Ok(bytes) => {
                let cpu = current_thread_cpu_ms() - c0;
                if let Some(ref mut gov) =
                    *inner.governor.lock().unwrap_or_else(|e| e.into_inner())
                {
                    gov.charge_sample(cpu);
                }
                sink.add(
                    ReplaySample {
                        ts: req.ts,
                        monitor: grab.monitor,
                        app: req.app.clone(),
                        title: r.title.clone(),
                        site: req.site.clone(),
                        width: grab.width,
                        height: grab.height,
                        bytes: bytes.clone(),
                        mime: ImageCodec::mime(sample_format).to_string(),
                        masks_age_ms: if text_masks {
                            Some(reused_masks.as_ref().map_or(0, |(_, age)| *age))
                        } else {
                            None
                        },
                    },
                    s.replay.seconds.clamp(15, 600) + 10,
                );
                sample_bytes = Some(bytes);
            }
            Err(e) => {
                inner.failed.fetch_add(1, Ordering::AcqRel);
                AgentLog::warn_err("replay sample encode", &e);
            }
        }
    }

    if !keep || inner.flushed_since(flush_gen) {
        if let Some(ref mut sb) = sample_bytes {
            sb.zeroize();
        }
        return;
    }

    if let Some(cm) = map {
        let mut dmap = inner.dedup.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = dmap.get_mut(&grab.monitor) {
            d.accept(hash, req.context.clone(), cm);
        }
    }

    if let Some(mut sb) = sample_bytes {
        if ImageCodec::resolve(&s.keyframes.format) == sample_format {
            let copy = sb.clone();
            sb.zeroize();
            match inner.store_keyframe(StoreKeyframeArgs {
                store,
                s,
                g: &grab,
                hash,
                change,
                reason,
                title: r.title,
                text,
                ocr_rev,
                bytes: copy,
                format: sample_format,
                w: grab.width,
                h: grab.height,
            }) {
                Ok(()) => {}
                Err(KeyframeStoreError::PurgedWindow) => {
                    AgentLog::debug("keyframe inside a purged window dropped");
                }
                Err(e) => {
                    inner.failed.fetch_add(1, Ordering::AcqRel);
                    AgentLog::warn_err("keyframe store", &e.to_string());
                }
            }
            return;
        }
        sb.zeroize();
    }

    let pending = PendingEncode {
        grab,
        hash,
        change,
        reason,
        title: r.title,
        text,
        ocr_rev,
    };
    let mut gov_g = inner.governor.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut gov) = *gov_g {
        gov.offer(pending);
        inner
            .budget_deferred
            .store(gov.deferred, Ordering::Relaxed);
        inner.budget_dropped.store(gov.dropped, Ordering::Relaxed);
        inner
            .budget_webp
            .store(gov.webp_fallbacks, Ordering::Relaxed);
    }
}

struct OcrReadOutcome {
    result: Option<OcrResult>,
    permanent: bool,
    timed_out: bool,
    why: String,
}

fn read_ocr(
    inner: &PipelineInner,
    reader: &dyn KeyframeReader,
    g: &KeyframeGrab,
    entities: bool,
    ct: &CancelToken,
) -> OcrReadOutcome {
    let mut copy = g.pixels().to_vec();
    let res = (|| -> OcrReadOutcome {
        let needs_start = !reader.is_ready();
        if needs_start {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            ms.worker_starting = true;
            inner.mark_unchecked_locked(&mut ms, g.monitor, g.grab_ticks);
            let queued_pairs: Vec<(i32, i64)> = ms
                .queued
                .iter()
                .filter(|(_, (count, _))| *count > 0)
                .map(|(&m, &(_, max_s))| (m, max_s))
                .collect();
            for (m, max_s) in queued_pairs {
                inner.mark_unchecked_locked(&mut ms, m, max_s);
            }
        }
        let ready_res = reader.ready(ct);
        if needs_start {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            ms.worker_starting = false;
            // Real user report (one screen, 0.4.3-beta): the start itself must not count toward
            // the replay-text warning, so its clock starts again once the worker is ready.
            inner.restart_unchecked_clock_locked(&mut ms);
        }
        if let Err(e) = ready_res {
            return map_worker_err(e, inner.ocr_installed.load(Ordering::Acquire));
        }

        let wait = Duration::from_millis(inner.ocr_wait_ms.load(Ordering::Acquire));
        let cs = Arc::new(CancelSource::new());
        let cs_parent = cs.clone();
        let _parent_guard = ct.on_cancel(move || cs_parent.cancel());
        let cs_timer = cs.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.KfOcrTimeout".to_string())
            .spawn(move || {
                let tok = cs_timer.token();
                if !tok.wait_timeout(wait) {
                    cs_timer.cancel();
                }
            });
        let tok = cs.token();
        let sw = Instant::now();
        let budget = (inner.settings)().budget;
        let lane = inner.ocr_lane(g.request.keyframe, g.monitor);
        let read_res = reader.read_in_with_limits(
            &copy,
            g.width,
            g.height,
            g.stride,
            entities,
            lane,
            Some(budget.ocr_retry_boxes),
            Some(budget.ocr_max_explore),
            Some(budget.recogniser_unload_s.unwrap_or(0)),
            &tok,
        );
        cs.cancel();
        if !matches!(read_res, Err(WorkerError::Cancelled)) {
            let loading = matches!(read_res, Err(ref e) if e.model_loading());
            inner
                .mask_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ocr_loading = loading;
        }
        match read_res {
            Ok(r) => {
                let next = KeyframePipeline::next_ocr_wait(
                    inner.ocr_timeout,
                    wait,
                    sw.elapsed(),
                    false,
                );
                inner
                    .ocr_wait_ms
                    .store(next.as_millis() as u64, Ordering::Release);
                OcrReadOutcome {
                    result: Some(r),
                    permanent: false,
                    timed_out: false,
                    why: String::new(),
                }
            }
            Err(WorkerError::Cancelled) if !ct.is_cancelled() => {
                inner.ocr_timeouts.fetch_add(1, Ordering::AcqRel);
                let next = KeyframePipeline::next_ocr_wait(inner.ocr_timeout, wait, wait, true);
                inner
                    .ocr_wait_ms
                    .store(next.as_millis() as u64, Ordering::Release);
                if next > wait {
                    AgentLog::info(&format!(
                        "ocr took over {:.0} s: next keyframes wait up to {:.0} s",
                        wait.as_secs_f64(),
                        next.as_secs_f64()
                    ));
                }
                OcrReadOutcome {
                    result: None,
                    permanent: false,
                    timed_out: true,
                    why: format!("timeout after {:.0} s", wait.as_secs_f64()),
                }
            }
            Err(e) => map_worker_err(e, inner.ocr_installed.load(Ordering::Acquire)),
        }
    })();
    copy.zeroize();
    res
}

fn map_worker_err(e: WorkerError, ocr_installed: bool) -> OcrReadOutcome {
    let msg = e.message().to_string();
    let permanent = msg.starts_with("Model not installed") && !ocr_installed;
    OcrReadOutcome {
        result: None,
        permanent,
        timed_out: false,
        why: msg,
    }
}

fn encode_and_store(inner: &PipelineInner, p: &mut PendingEncode, level: EncodeLevel) -> f64 {
    let s = (inner.settings)();
    let Some(store) = (inner.store)() else {
        return 0.0;
    };
    let g = &p.grab;
    let cpu0 = current_thread_cpu_ms();
    let sw = Instant::now();
    let enc = unsafe { KeyframeEncoder::encode(g.pixels().as_ptr(), g.width, g.height, g.stride, &s, level) };
    let (bytes, format, w, h) = match enc {
        Ok(v) => v,
        Err(e) => {
            inner.failed.fetch_add(1, Ordering::AcqRel);
            AgentLog::warn_err("keyframe encode", &e);
            return (current_thread_cpu_ms() - cpu0).max(0.0);
        }
    };
    let cpu = (current_thread_cpu_ms() - cpu0).max(0.0);
    let wall_ms = sw.elapsed().as_secs_f64() * 1000.0;
    let threads = ImageCodec::avif_threads().max(1);
    let gov_charge = if format == "avif" && threads > 1 {
        cpu + wall_ms * f64::from(threads - 1)
    } else {
        cpu
    };
    inner
        .last_encode_ms
        .store(wall_ms.to_bits(), Ordering::Relaxed);
    add_f64_atomic(&inner.encode_ms_total, wall_ms);
    add_f64_atomic(&inner.encode_cpu_ms_total, cpu);
    {
        let mut last = inner
            .encoder_name
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        KeyframeEncoder::log_change(&mut last, &KeyframeEncoder::describe(format, level));
    }
    match inner.store_keyframe(StoreKeyframeArgs {
        store: &*store,
        s: &s,
        g,
        hash: p.hash,
        change: p.change,
        reason: p.reason,
        title: p.title.clone(),
        text: p.text.clone(),
        ocr_rev: p.ocr_rev.clone(),
        bytes,
        format,
        w,
        h,
    }) {
        Ok(()) => {}
        Err(KeyframeStoreError::PurgedWindow) => {
            AgentLog::debug("keyframe inside a purged window dropped");
        }
        Err(e) => {
            inner.failed.fetch_add(1, Ordering::AcqRel);
            AgentLog::warn_err("keyframe store", &e.to_string());
        }
    }
    gov_charge
}
