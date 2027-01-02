// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keyframe processing pipeline: dedup, OCR, redaction, replay sample hook, CPU-governed encode,
//! and encrypted store persistence.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::explicit_text::{ExplicitItem, ExplicitScore};
use br_contracts::{
    CaptureKind, CaptureMeta, NewScreenCapture, OcrResult, Settings,
};
use br_core::{CancelSource, CancelToken, EncryptedStore, StoreError};
use chrono::{DateTime, Utc};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use zeroize::Zeroize;

use crate::capture::change_map::{CapturePolicy, ChangeMap, ChangeResult, KeepReason, KeepReasonCounts};
use crate::capture::desktop::DesktopCells;
use crate::capture::dhash::{DHash, DedupFilter};
use crate::capture::encode_governor::{EncodeGovernor, EncodeLevel};
use crate::capture::image_codec::ImageCodec;
use crate::capture::keyframe_encoder::KeyframeEncoder;
use crate::capture::output_capture::KeyframeGrab;
use crate::guardrails::GuardrailPolicy;
use crate::native::{Rect, current_thread_cpu_ms, liveness_now_ms, tick_count64};
use crate::privacy::window_text::{self, Cover};
use crate::privacy::{PixelBox, RedactionMasks, RedactionOptions, Redactor};
use crate::seams::{KeyframeDropCounts, KeyframeSubsystem};
use crate::security::MemoryIsolation;
use crate::util::AgentLog;
use crate::worker::worker_supervisor::MODELS_REMOVED_PAUSE;
use crate::worker::{STOPPED_MESSAGE, WorkerClient, WorkerError, WorkerLane};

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

    fn explicit_text(&self, _items: &[ExplicitItem]) -> Result<Option<Vec<ExplicitScore>>, WorkerError> {
        Ok(None)
    }

    fn keyframe_waiting(&self) -> bool {
        false
    }

    fn is_ready(&self) -> bool {
        true
    }

    fn ready(&self, _ct: &CancelToken) -> Result<i32, WorkerError> {
        Ok(0)
    }

    fn worker_run(&self) -> u64 {
        0
    }

    fn restart_if_outdated(&self) -> bool {
        false
    }

    fn ocr_model(&self) -> Option<String> {
        None
    }

    fn worker_free(&self) -> bool {
        true
    }

    fn late_read(&self) -> bool {
        false
    }

    fn waiting_lanes_summary(&self) -> Option<String> {
        None
    }
}

pub const UNCHECKED_PROMOTE_MS: i64 = 30_000;

pub fn sample_lane(unchecked_since: Option<i64>, now: i64) -> WorkerLane {
    match unchecked_since {
        Some(t) if now.saturating_sub(t) > UNCHECKED_PROMOTE_MS => WorkerLane::Keyframe,
        _ => WorkerLane::Sample,
    }
}

pub struct WorkerKeyframeReader {
    worker: Arc<WorkerClient>,
}

impl WorkerKeyframeReader {
    pub fn new(worker: Arc<WorkerClient>) -> Self {
        Self { worker }
    }
}

impl KeyframeReader for WorkerKeyframeReader {
    fn explicit_text(&self, items: &[ExplicitItem]) -> Result<Option<Vec<ExplicitScore>>, WorkerError> {
        self.worker.explicit_text(items, &CancelToken::none())
    }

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

    fn worker_run(&self) -> u64 {
        u64::from(self.worker.supervisor().pid())
    }

    fn restart_if_outdated(&self) -> bool {
        self.worker.supervisor().drain_if_pending()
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

    fn late_read(&self) -> bool {
        self.worker.supervisor().connection().is_some_and(|c| c.late_ocr())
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
    pub masks_age_ms: Option<i64>,
}

pub trait ReplaySampleSink: Send + Sync {
    fn add(&self, sample: ReplaySample, keep_seconds: i32);

    fn screen_changed(&self, _monitor: i32, _grabbed: Option<DateTime<Utc>>) {}
}

pub struct OcrHealth {
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    streak: AtomicI64,
    entities_missing: AtomicBool,
    entities_worked: AtomicBool,
    log_gate: Mutex<(i64, i64)>,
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
            entities_worked: AtomicBool::new(false),
            log_gate: Mutex::new((i64::MIN, i64::MIN)),
        }
    }

    pub fn failing(&self) -> bool {
        self.streak.load(Ordering::Acquire) >= Self::FAILING_AFTER
    }

    pub fn entities_missing(&self) -> bool {
        self.entities_missing.load(Ordering::Acquire)
    }

    // PRIVACY: the detector does not run on a screen without text, so such a screen says nothing about it and does not end the warning.
    pub fn read_result(&self, entities_asked: bool, res: &OcrResult) -> bool {
        if entities_asked && res.lines.is_empty() {
            self.streak.store(0, Ordering::Release);
            return false;
        }
        if entities_asked && !res.entities_missing {
            self.entities_worked.store(true, Ordering::Release);
        }
        self.read(entities_asked, res.entities_missing)
    }

    pub fn take_entities_worked(&self) -> bool {
        self.entities_worked.swap(false, Ordering::AcqRel)
    }

    pub fn read(&self, entities_asked: bool, entities_missing: bool) -> bool {
        self.streak.store(0, Ordering::Release);
        let missing = entities_asked && entities_missing;
        self.entities_missing.store(missing, Ordering::Release);
        missing && self.due_ner()
    }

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
    ocr_loading: bool,
    answered_run: Option<u64>,
    loading_since: Option<(u64, i64)>,
    all_unchecked_since: i64,
    no_text_masks: bool,
    ocr_missing: bool,
    tracked: bool,
    unchecked_at: HashMap<i32, i64>,
    read_ok_at: HashMap<i32, i64>,
    checked_stamp: HashMap<i32, i64>,
    hidden: HashSet<i32>,
    covered: HashMap<i32, Vec<isize>>,
    first_read: bool,
    slow_read: bool,
}

#[derive(Default)]
pub struct UncheckedMonitors {
    checked: Option<Vec<i32>>,
    pub hidden: Vec<i32>,
}

impl UncheckedMonitors {
    pub fn any(&self) -> bool {
        self.checked.is_some()
    }

    pub fn contains(&self, monitor: i32) -> bool {
        self.checked.as_ref().is_some_and(|checked| !checked.contains(&monitor))
    }
}

impl MaskState {
    const UNTRACKED_KEY: i32 = i32::MIN;

    fn hide_keys<'a>(monitors: impl Iterator<Item = &'a i32>) -> HashSet<i32> {
        let keys: HashSet<i32> = monitors.copied().collect();
        if keys.is_empty() { HashSet::from([Self::UNTRACKED_KEY]) } else { keys }
    }

    fn unchecked_monitors(&self) -> UncheckedMonitors {
        let checked: Vec<i32> = self
            .by_monitor
            .iter()
            .filter_map(|(&m, &v)| (v == MASK_CHECKED).then_some(m))
            .collect();
        let any = !self.no_text_masks
            && (self.by_monitor.is_empty() || checked.len() < self.by_monitor.len());
        UncheckedMonitors { checked: any.then_some(checked), hidden: self.hidden_now() }
    }

    fn hidden_now(&self) -> Vec<i32> {
        if self.no_text_masks { Vec::new() } else { self.hidden.iter().copied().collect() }
    }

    fn untracked(&self, monitor: i32) -> bool {
        self.tracked && !self.by_monitor.contains_key(&monitor)
    }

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
    slots: Vec<KeyframeGrab>,
    closed: bool,
}

struct PendingEncode {
    grab: KeyframeGrab,
    flush_gen: u64,
    hash: u64,
    change: ChangeResult,
    reason: KeepReason,
    title: String,
    text: Option<String>,
    places: Option<Vec<u8>>,
    ocr_rev: Option<String>,
}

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
    ocr_time: Mutex<Option<OcrTimeCallback>>,
    channel: Mutex<ChannelState>,
    channel_cv: Condvar,
    dedup: Mutex<HashMap<i32, DedupFilter>>,
    mask_state: Mutex<MaskState>,
    keyframes_paused: AtomicBool,
    any_unchecked: AtomicBool,
    any_unchecked_at_ms: AtomicI64,
    last_read_ok_ms: AtomicI64,
    ocr_health: Arc<OcrHealth>,
    ocr_timeout: Duration,
    ocr_wait_ms: AtomicU64,
    late_since: Mutex<Option<(u64, Instant)>>,
    encoder_name: Mutex<String>,
    flush_flag: AtomicBool,
    flush_gen: AtomicU64,
    cts: CancelSource,
    kept: AtomicI64,
    skipped_similar: AtomicI64,
    skipped_behind: AtomicI64,
    keep_reasons: [AtomicI64; KeepReasonCounts::SLOTS],
    dropped: AtomicI64,
    superseded: AtomicI64,
    failed: AtomicI64,
    ocr_read: AtomicI64,
    ocr_failed: AtomicI64,
    ocr_unavailable: AtomicI64,
    ocr_timeouts: AtomicI64,
    redact_dropped: AtomicI64,
    sample_ocr_reads: AtomicI64,
    sample_ocr_skipped: AtomicI64,
    hold: Mutex<HashMap<i32, VecDeque<HeldFrame>>>,
    hold_gen: AtomicU64,
    hold_retry_after_ms: AtomicI64,
    keep_retry: Mutex<HashMap<i32, i64>>,
    hold_per_monitor: AtomicUsize,
    hold_max_age_ms: AtomicI64,
    now_ms: Mutex<ClockFn>,
    awake_ms: Mutex<ClockFn>,
    held_total: AtomicI64,
    hold_recovered: AtomicI64,
    hold_dropped_full: AtomicI64,
    hold_dropped_age: AtomicI64,
    hold_cleared: AtomicI64,
    ocr_installed: Arc<AtomicBool>,
    windows_ocr_unusable: AtomicBool,
    agent_eco_qos: AtomicBool,
    governor: Mutex<Option<EncodeGovernor<PendingEncode>>>,
    budget_deferred: AtomicU64,
    budget_dropped: AtomicU64,
    budget_webp: AtomicU64,
    budget_overdrafts: AtomicU64,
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
    places: Option<Vec<u8>>,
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

    fn retry_keep_later(&self, monitor: i32) {
        let due = self.now() + KeyframePipeline::KEEP_RETRY_MS;
        self.keep_retry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(monitor)
            .or_insert(due);
    }

    fn run_keep_retries(&self) -> bool {
        let now = self.now();
        let (due, waiting) = {
            let mut m = self.keep_retry.lock().unwrap_or_else(|e| e.into_inner());
            let due: Vec<i32> = m.iter().filter(|&(_, &at)| now >= at).map(|(&k, _)| k).collect();
            m.retain(|_, at| now < *at);
            (due, !m.is_empty())
        };
        for monitor in due {
            if let Some(d) = self
                .dedup
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&monitor)
            {
                d.reset();
            }
            self.notify_ocr_dropped(monitor);
        }
        waiting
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
        // PRIVACY: pin held unredacted frames in RAM when memory isolation is on so Windows cannot page them to disk while waiting for OCR.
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
            MemoryIsolation::reserve_held_frames(total as i64);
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
            crate::host::gate_signals::blocked(&old.p.grab.request.app, "unscanned_hold");
            drop(old);
            self.hold_dropped_full.fetch_add(1, Ordering::AcqRel);
            self.redact_dropped.fetch_add(1, Ordering::AcqRel);
            self.notify_ocr_dropped(monitor);
        }
        AgentLog::debug(&format!(
            "keyframe held: no text check yet, {count} held on monitor {monitor}"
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
            crate::host::gate_signals::blocked(&f.p.grab.request.app, "no_ocr");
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
            crate::host::gate_signals::blocked(&old.p.grab.request.app, "unscanned_hold");
            drop(old);
            self.hold_dropped_full.fetch_add(1, Ordering::AcqRel);
            self.redact_dropped.fetch_add(1, Ordering::AcqRel);
            self.notify_ocr_dropped(monitor);
        }
    }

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

    fn restart_unchecked_clock_locked(&self, ms: &mut MaskState) {
        let now = tick_count64();
        for v in ms.unchecked_at.values_mut() {
            *v = now;
        }
        if self.any_unchecked.load(Ordering::Acquire) {
            self.any_unchecked_at_ms.store(now, Ordering::Release);
        }
    }

    fn mark_unchecked_locked(&self, ms: &mut MaskState, monitor: i32, grab_stamp: i64) -> bool {
        if ms.untracked(monitor) {
            return false;
        }
        let next = match ms.by_monitor.get(&monitor).copied() {
            Some(v) if v != MASK_CHECKED => v.max(grab_stamp),
            Some(_) if ms.checked_stamp.get(&monitor).is_some_and(|&c| c > grab_stamp) => return false,
            _ => grab_stamp,
        };
        ms.by_monitor.insert(monitor, next);
        self.recompute_masks_locked(ms);
        true
    }

    // PRIVACY: the first read of a new worker loads the model and can take long, so the screens that wait for it count as unread again.
    fn mark_starting_locked(&self, ms: &mut MaskState, monitor: i32, grab_stamp: i64) {
        self.mark_unchecked_locked(ms, monitor, grab_stamp);
        let queued: Vec<(i32, i64)> = ms
            .queued
            .iter()
            .filter(|(_, (count, _))| *count > 0)
            .map(|(&m, &(_, newest))| (m, newest))
            .collect();
        for (m, newest) in queued {
            self.mark_unchecked_locked(ms, m, newest);
        }
    }

    // PRIVACY: a screen that could not be read is hidden as a whole, because text beside the window in front was not looked for either.
    fn mark_unread_locked(&self, ms: &mut MaskState, monitor: i32, grab_stamp: i64) {
        if self.mark_unchecked_locked(ms, monitor, grab_stamp) {
            ms.hidden.insert(monitor);
        }
    }

    fn mark_unread(&self, monitor: i32, grab_stamp: i64, loading: bool) {
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if loading {
            self.mark_unchecked_locked(&mut ms, monitor, grab_stamp);
        } else {
            self.mark_unread_locked(&mut ms, monitor, grab_stamp);
        }
    }

    // PRIVACY: the boxes of a read are in place before its monitor counts as checked; a read older than the last change does neither. `boxes` is None when they cannot be placed.
    // LOCK: mask_state, then the lock inside RedactionMasks; never the other way round.
    fn accept_read(&self, monitor: i32, grab_stamp: i64, read: bool, boxes: Option<(Vec<Rect>, Vec<isize>)>, held: bool) -> bool {
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.untracked(monitor) {
            return false;
        }
        let since = ms
            .by_monitor
            .get(&monitor)
            .copied()
            .unwrap_or(ms.all_unchecked_since);
        let newest = ms.checked_stamp.get(&monitor).copied().unwrap_or(i64::MIN);
        let accepted = if since == MASK_CHECKED {
            grab_stamp >= newest
        } else {
            grab_stamp >= since
        };
        if !accepted {
            return false;
        }
        // PRIVACY: a picture held for a second try can show an old page, so the screen stays unread while a newer picture of it waits; that one is read next.
        if held && ms.queued.get(&monitor).is_some_and(|&(_, newest)| newest > grab_stamp) {
            return true;
        }
        match boxes {
            Some((b, covered)) => {
                if let Some(ref masks) = self.masks {
                    masks.set(monitor, b);
                }
                ms.covered.insert(monitor, covered);
                if read {
                    ms.by_monitor.insert(monitor, MASK_CHECKED);
                    ms.read_ok_at.insert(monitor, tick_count64());
                    ms.checked_stamp.insert(monitor, grab_stamp.max(newest));
                    ms.hidden.remove(&monitor);
                    self.recompute_masks_locked(&mut ms);
                }
            }
            None if read => self.mark_unread_locked(&mut ms, monitor, grab_stamp),
            None => {}
        }
        true
    }

    fn set_ocr_missing(&self, missing: bool, drops: bool) {
        let on = missing && !drops;
        let mut ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        ms.ocr_missing = missing;
        if ms.no_text_masks == on {
            return;
        }
        ms.no_text_masks = on;
        if on {
            ms.hidden.clear();
        }
        self.recompute_masks_locked(&mut ms);
    }

    fn keep_ocr_missing(&self, drops: bool) {
        let missing = drops
            && (!self.ocr_installed.load(Ordering::Acquire)
                || self.windows_ocr_unusable.load(Ordering::Acquire))
            && self
                .mask_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ocr_missing;
        self.set_ocr_missing(missing, drops);
    }

    fn monitor_tracked(&self, monitor: i32) -> bool {
        !self
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .untracked(monitor)
    }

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

    fn fresh_masks(&self, masks: &RedactionMasks, monitor: i32, max_age_ms: i64) -> Option<(Vec<Rect>, Vec<isize>, i64)> {
        let ms = self.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        if ms.no_text_masks
            || ms.untracked(monitor)
            || ms.by_monitor.get(&monitor).is_none_or(|&v| v != MASK_CHECKED)
        {
            return None;
        }
        let at = *ms.read_ok_at.get(&monitor)?;
        let age = (tick_count64() - at).max(0);
        (age < max_age_ms).then(|| (masks.get(monitor), ms.covered.get(&monitor).cloned().unwrap_or_default(), age))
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
            places,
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
            places,
            ocr_rev,
        };
        let mut cap = cap;
        let res = store.add_screen_capture(&cap);
        // PRIVACY: zeroize encoded screenshot bytes after writing to the encrypted store.
        cap.image.zeroize();
        let id = res?;
        self.keep_retry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&g.monitor);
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

pub struct KeyframePipeline {
    inner: Arc<PipelineInner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl KeyframePipeline {
    pub const OCR_TIMEOUT: Duration = Duration::from_secs(30);
    pub const READS_WORKING_MS: i64 = 60_000;
    pub const LOADING_FAILS_AFTER_MS: i64 = 300_000;
    pub const MAX_OCR_TIMEOUT_FACTOR: u32 = 8;
    pub const LATE_READ_POLL: Duration = Duration::from_millis(50);
    pub const REPLAY_OCR_TIMEOUT_FACTOR: u32 = 4;
    pub const CHANNEL_CAPACITY: usize = 6;
    pub const HOLD_PER_MONITOR: usize = 3;
    pub const HOLD_MAX_AGE_MS: i64 = 180_000;
    pub const HOLD_RETRY_WAIT_MS: i64 = 5_000;
    pub const KEEP_RETRY_MS: i64 = 30_000;

    pub fn next_stamp() -> i64 {
        STAMP_SEQ.fetch_add(1, Ordering::AcqRel) + 1
    }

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

    fn carries_keyframe(g: &KeyframeGrab) -> bool {
        let r = &g.request;
        !r.mask_only && (r.keyframe || r.trigger || r.force)
    }

    fn wants_screenshot(g: &KeyframeGrab) -> bool {
        g.request.keyframe || g.request.trigger
    }

    fn merge_superseded(next: &mut KeyframeGrab, old: &KeyframeGrab) {
        let (n, o) = (&mut next.request, &old.request);
        if n.mask_only {
            n.replay_sample |= o.replay_sample;
            return;
        }
        n.keyframe |= o.keyframe;
        n.replay_sample |= o.replay_sample;
        n.trigger |= o.trigger;
        n.force |= o.force;
        n.mask_only &= o.mask_only;
    }

    pub fn next_ocr_wait(
        baseline: Duration,
        current: Duration,
        took: Duration,
        timed_out: bool,
    ) -> Duration {
        let usual = baseline * Self::REPLAY_OCR_TIMEOUT_FACTOR;
        let max = if timed_out || took * 5 > usual * 4 { baseline * Self::MAX_OCR_TIMEOUT_FACTOR } else { usual };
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
                answered_run: None,
                loading_since: None,
                all_unchecked_since: 0,
                no_text_masks: false,
                ocr_missing: false,
                tracked: false,
                unchecked_at: HashMap::new(),
                read_ok_at: HashMap::new(),
                checked_stamp: HashMap::new(),
                hidden: HashSet::new(),
                covered: HashMap::new(),
                first_read: false,
                slow_read: false,
            }),
            keyframes_paused: AtomicBool::new(false),
            any_unchecked: AtomicBool::new(true),
            any_unchecked_at_ms: AtomicI64::new(tick_count64()),
            last_read_ok_ms: AtomicI64::new(-1),
            ocr_health: Arc::new(OcrHealth::default()),
            ocr_timeout: timeout,
            ocr_wait_ms: AtomicU64::new(timeout.as_millis() as u64),
            late_since: Mutex::new(None),
            encoder_name: Mutex::new(String::new()),
            flush_flag: AtomicBool::new(false),
            flush_gen: AtomicU64::new(0),
            cts: CancelSource::new(),
            kept: AtomicI64::new(0),
            skipped_similar: AtomicI64::new(0),
            skipped_behind: AtomicI64::new(0),
            keep_reasons: std::array::from_fn(|_| AtomicI64::new(0)),
            dropped: AtomicI64::new(0),
            superseded: AtomicI64::new(0),
            failed: AtomicI64::new(0),
            ocr_read: AtomicI64::new(0),
            ocr_failed: AtomicI64::new(0),
            ocr_unavailable: AtomicI64::new(0),
            ocr_timeouts: AtomicI64::new(0),
            redact_dropped: AtomicI64::new(0),
            sample_ocr_reads: AtomicI64::new(0),
            sample_ocr_skipped: AtomicI64::new(0),
            hold: Mutex::new(HashMap::new()),
            hold_gen: AtomicU64::new(0),
            hold_retry_after_ms: AtomicI64::new(0),
            keep_retry: Mutex::new(HashMap::new()),
            hold_per_monitor: AtomicUsize::new(Self::HOLD_PER_MONITOR),
            hold_max_age_ms: AtomicI64::new(Self::HOLD_MAX_AGE_MS),
            now_ms: Mutex::new(Arc::new(tick_count64)),
            awake_ms: Mutex::new(Arc::new(liveness_now_ms)),
            held_total: AtomicI64::new(0),
            hold_recovered: AtomicI64::new(0),
            hold_dropped_full: AtomicI64::new(0),
            hold_dropped_age: AtomicI64::new(0),
            hold_cleared: AtomicI64::new(0),
            ocr_installed: Arc::new(AtomicBool::new(false)),
            windows_ocr_unusable: AtomicBool::new(false),
            agent_eco_qos: AtomicBool::new(true),
            governor: Mutex::new(None),
            budget_deferred: AtomicU64::new(0),
            budget_dropped: AtomicU64::new(0),
            budget_webp: AtomicU64::new(0),
            budget_overdrafts: AtomicU64::new(0),
            last_encode_ms: AtomicU64::new(0),
            last_ocr_ms: AtomicU64::new(0),
            encode_ms_total: AtomicU64::new(0),
            encode_cpu_ms_total: AtomicU64::new(0),
            ocr_ms_total: AtomicU64::new(0),
            ocr_cpu_ms_total: AtomicU64::new(0),
            hash_ms_total: AtomicU64::new(0),
        });

        let procs = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4);
        let gov = EncodeGovernor::new(
            tick_count64,
            procs,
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

    pub fn note_screen_change(&self, monitor: i32, grabbed: Option<DateTime<Utc>>) {
        let sampler = self.inner.sampler.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(s) = sampler {
            s.screen_changed(monitor, grabbed);
        }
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
        let monitor = grab.monitor;
        let grab_ticks = grab.grab_ticks;
        let queued = {
            // LOCK: acquire `channel` before `mask_state`; never take `channel` while holding `mask_state`.
            let mut ch = self.inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            let mut ms = self
                .inner
                .mask_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if ch.closed {
                self.inner.mark_unread_locked(&mut ms, monitor, grab_ticks);
                drop(grab);
                Some(monitor)
            } else {
                let mut lost = None;
                // PRIVACY: in a pause of the screenshots, a replay sample must not turn into the screenshot that waited in front of it.
                let leaves_keyframes = grab.request.mask_only
                    || (self.inner.keyframes_paused.load(Ordering::Acquire) && !Self::wants_screenshot(&grab));
                let mask_only = grab.request.mask_only;
                let stays = |g: &KeyframeGrab| if mask_only { Self::carries_keyframe(g) } else { Self::wants_screenshot(g) };
                let mut replaced = false;
                while let Some(pos) = ch
                    .slots
                    .iter()
                    .position(|g| g.monitor == monitor && (!leaves_keyframes || !stays(g)))
                {
                    let old = ch.slots.remove(pos);
                    Self::merge_superseded(&mut grab, &old);
                    self.inner.superseded.fetch_add(1, Ordering::AcqRel);
                    replaced = true;
                    drop(old);
                }
                if !replaced && ch.slots.len() >= Self::CHANNEL_CAPACITY {
                    let old = ch.slots.remove(0);
                    ms.queued.remove(&old.monitor);
                    self.inner
                        .mark_unread_locked(&mut ms, old.monitor, old.grab_ticks);
                    lost = Some(old.monitor);
                    drop(old);
                }
                ch.slots.push(grab);
                let count = ch.slots.iter().filter(|g| g.monitor == monitor).count();
                ms.queued.insert(monitor, (count, grab_ticks));
                if ms.worker_starting || ms.first_read || ms.slow_read {
                    self.inner.mark_unchecked_locked(&mut ms, monitor, grab_ticks);
                }
                self.inner.channel_cv.notify_one();
                lost
            }
        };
        if let Some(lost_monitor) = queued {
            self.inner.dropped.fetch_add(1, Ordering::AcqRel);
            crate::host::gate_signals::dropped("behind_queue");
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
        if !ms.hidden.is_empty() {
            ms.hidden = MaskState::hide_keys(monitors.iter());
        }
        self.inner.recompute_masks_locked(&mut ms);
    }

    pub fn mark_all_unchecked(&self) {
        self.uncheck_all(false);
    }

    fn uncheck_all(&self, hide: bool) {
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
        if hide {
            ms.no_text_masks = false;
            ms.hidden = MaskState::hide_keys(ms.by_monitor.keys());
        }
        self.inner.recompute_masks_locked(&mut ms);
    }

    // PRIVACY: a new redaction has not been looked for anywhere yet, so whole monitors stay black in the replay until a read that began after this call.
    pub fn hide_until_read(&self) {
        self.uncheck_all(true);
    }

    pub fn hidden_monitors(&self) -> Vec<i32> {
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ms.hidden_now()
    }

    pub fn set_keyframes_paused(&self, paused: bool) -> bool {
        !self.inner.keyframes_paused.swap(paused, Ordering::AcqRel) && paused
    }

    pub fn masks_unchecked(&self) -> bool {
        self.inner.any_unchecked.load(Ordering::Acquire)
    }

    pub fn reads_working(&self) -> bool {
        let at = self.inner.last_read_ok_ms.load(Ordering::Acquire);
        at >= 0 && tick_count64() - at < Self::READS_WORKING_MS
    }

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

    // PRIVACY: the boxes are read under the lock that a finished read takes, so old boxes never meet a monitor that already counts as checked.
    pub fn boxes_with_state(&self, masks: &RedactionMasks) -> (Vec<Rect>, UncheckedMonitors) {
        let ms = self
            .inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (masks.all(), ms.unchecked_monitors())
    }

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
            "masks: [{}], no_text_masks {}, ocr_missing {}, worker_starting {}, ocr_loading {}, reader {}",
            monitors.join(", "),
            ms.no_text_masks,
            ms.ocr_missing,
            ms.worker_starting,
            ms.ocr_loading,
            self.inner.reader.is_some()
        )
    }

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
        // LOCK: take `channel` before `mask_state` and bump `flush_gen` while clearing queued grabs so in-flight OCR/encode jobs drop stale frames.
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

    pub fn ocr_wait(&self) -> Duration {
        Duration::from_millis(self.inner.ocr_wait_ms.load(Ordering::Acquire))
    }

    pub fn ocr_health(&self) -> &Arc<OcrHealth> {
        &self.inner.ocr_health
    }

    pub fn kept(&self) -> i64 {
        self.inner.kept.load(Ordering::Acquire)
    }

    pub fn skipped_behind(&self) -> i64 {
        self.inner.skipped_behind.load(Ordering::Acquire)
    }

    pub fn keep_reasons(&self) -> KeepReasonCounts {
        KeepReasonCounts::from_slots(std::array::from_fn(|i| {
            self.inner.keep_reasons[i].load(Ordering::Acquire)
        }))
    }

    pub fn skipped_similar(&self) -> i64 {
        self.inner.skipped_similar.load(Ordering::Acquire)
    }

    pub fn dropped(&self) -> i64 {
        self.inner.dropped.load(Ordering::Acquire)
    }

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

    pub fn sample_ocr_reads(&self) -> i64 {
        self.inner.sample_ocr_reads.load(Ordering::Acquire)
    }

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

    pub fn clear_hold(&self, why: &str) {
        self.inner.clear_hold_inner(why);
    }

    pub fn ocr_not_installed(&self) -> bool {
        self.inner
            .mask_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ocr_missing
    }

    pub fn no_text_reader(&self, windows_ocr: bool) -> bool {
        self.ocr_not_installed()
            || ((windows_ocr || !self.inner.ocr_installed.load(Ordering::Acquire))
                && self.inner.last_read_ok_ms.load(Ordering::Acquire) < 0)
    }

    pub fn windows_ocr_unusable(&self) -> bool {
        self.inner.windows_ocr_unusable.load(Ordering::Acquire)
    }

    pub fn waiting_lanes_summary(&self) -> String {
        self.inner
            .reader
            .as_ref()
            .and_then(|r| r.waiting_lanes_summary())
            .unwrap_or_else(|| "none".to_string())
    }

    pub fn set_hold_limits_for_test(&self, per_monitor: usize, max_age_ms: i64) {
        self.inner
            .hold_per_monitor
            .store(per_monitor.max(1), Ordering::Release);
        self.inner
            .hold_max_age_ms
            .store(max_age_ms.max(1), Ordering::Release);
    }

    pub fn set_awake_clock_for_test(&self, awake_ms: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.inner.awake_ms.lock().unwrap_or_else(|e| e.into_inner()) = awake_ms;
    }

    pub fn set_clock_for_test(&self, now_ms: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.inner.now_ms.lock().unwrap_or_else(|e| e.into_inner()) = now_ms;
    }

    #[cfg(test)]
    pub fn mark_checked_for_test(&self, monitor: i32) -> bool {
        let boxes = self.inner.masks.as_ref().map(|m| m.get(monitor)).unwrap_or_default();
        self.inner.accept_read(monitor, Self::next_stamp(), true, Some((boxes, Vec::new())), false)
    }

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

    fn windows_ocr_unusable(&self) -> bool {
        KeyframePipeline::windows_ocr_unusable(self)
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

    fn take_entities_worked(&self) -> bool {
        self.inner.ocr_health.take_entities_worked()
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
            "keyframes: kept {kept}, skipped {} (near-duplicates while indexing is behind {}), queue-evicted {}, superseded {}, failed {}, ocr read {}/failed {}/unavail {}/timeouts {}, redact dropped {}, held {}/recovered {}/dropped full {}/dropped age {}/cleared {}, sample ocr skipped {}, encoder '{}', encode avg {avg_enc:.1} ms (cpu {enc_cpu:.0} ms), ocr {ocr_total:.0} ms, budget 10s {p10:.2}% 60s {p60:.2}% waiting {waiting} level {level:?}\n",
            self.skipped_similar(),
            self.skipped_behind(),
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
    // SAFETY: GetCurrentThread() returns the valid pseudo-handle for this pipeline thread.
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
        let keep_waiting = inner.run_keep_retries();

        let maybe_grab = {
            // LOCK: acquire `channel` before `mask_state`, matching `post()` and `flush()`.
            let mut ch = inner.channel.lock().unwrap_or_else(|e| e.into_inner());
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            let gen_now = inner.flush_gen.load(Ordering::Acquire);
            if inner.flush_flag.load(Ordering::Acquire) {
                None
            } else if let Some(i) = KeyframePipeline::pick_next(&ch.slots) {
                let g = ch.slots.remove(i);
                match ch.slots.iter().filter(|s| s.monitor == g.monitor).map(|s| s.grab_ticks).max() {
                    Some(ticks) => {
                        let left = ch.slots.iter().filter(|s| s.monitor == g.monitor).count();
                        ms.queued.insert(g.monitor, (left, ticks));
                    }
                    None => {
                        ms.queued.remove(&g.monitor);
                    }
                }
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

        let waiting = drain_governor(&inner, None);

        let has_hold = inner.hold_non_empty();
        if !has_hold {
            MemoryIsolation::release_held_frames();
        }
        let mut ch = inner.channel.lock().unwrap_or_else(|e| e.into_inner());
        if !ch.slots.is_empty() || inner.flush_flag.load(Ordering::Acquire) {
            continue;
        }
        if ch.closed || ct.is_cancelled() {
            break;
        }
        if waiting > 0 || has_hold || keep_waiting {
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

fn flush_queued(inner: &PipelineInner) {
    if let Some(ref mut gov) = *inner.governor.lock().unwrap_or_else(|e| e.into_inner()) {
        gov.clear();
    }
}

struct ReusedMasks {
    boxes: Vec<PixelBox>,
    covered: Vec<isize>,
    age: i64,
}

struct FinishGrabArgs<'a> {
    p: Prepared,
    ocr: Option<OcrResult>,
    s: &'a Settings,
    store: &'a dyn KeyframeStore,
    sampler: Option<Arc<dyn ReplaySampleSink>>,
    reused_masks: Option<ReusedMasks>,
    text_masks: bool,
    secrets: &'a [PixelBox],
    red: RedactionOptions,
    held: bool,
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
        let desktop = req
            .windows
            .as_deref()
            .and_then(|w| DesktopCells::new(g.width, g.height, req.bounds, w))
            .filter(DesktopCells::any);
        let h = match DHash::compute_without(g.pixels(), g.width, g.height, g.stride, desktop.as_ref()) {
            Ok(h) => h,
            Err(e) => {
                inner.failed.fetch_add(1, Ordering::AcqRel);
                AgentLog::warn_err("keyframe dhash", &e);
                return None;
            }
        };
        let mut cm = match ChangeMap::compute(g.pixels(), g.width, g.height, g.stride) {
            Ok(m) => m.with_desktop(desktop),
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
        let behind = CapturePolicy::drop_while_behind(r, c, crate::scheduling::embedding_scheduler::index_behind());
        reason = if behind {
            inner.skipped_behind.fetch_add(1, Ordering::AcqRel);
            crate::host::gate_signals::dropped("behind_queue");
            KeepReason::Skip
        } else {
            r
        };
        change = c;
        add_f64_atomic(&inner.hash_ms_total, sw.elapsed().as_secs_f64() * 1000.0);
        if reason == KeepReason::Skip {
            cm.clear();
            inner.skipped_similar.fetch_add(1, Ordering::AcqRel);
            if !behind {
                crate::host::gate_signals::dropped("duplicate");
            }
            keep = false;
        } else {
            if let Some(i) = KeepReasonCounts::slot(reason) {
                inner.keep_reasons[i].fetch_add(1, Ordering::AcqRel);
            }
            if KeepReasonCounts::is_low_change(reason, change) {
                inner.keep_reasons[KeepReasonCounts::LOW_CHANGE].fetch_add(1, Ordering::AcqRel);
            }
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

fn log_ocr_unavailable(last_missing_log: &mut i64, now: i64, why: &str, any_text: bool) {
    if *last_missing_log < 0 || now - *last_missing_log > 600_000 {
        *last_missing_log = now;
        AgentLog::warn(&format!(
            "ocr unavailable ({why}): {}",
            if any_text {
                "keyframes are dropped and replays stay black until it is installed"
            } else {
                "keyframes stored without text until it is installed"
            }
        ));
    }
}

fn log_ocr_failing_if_due(inner: &PipelineInner, outcome: &OcrReadOutcome, any_text: bool) {
    let why = &outcome.why;
    let held = why.contains(MODELS_REMOVED_PAUSE)
        || outcome.loading;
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
    let awake_ms = inner.awake_ms.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let started = awake_ms();
    let outcome = read_ocr(inner, reader, g, ner_wanted, ct);
    let ocr_ms = (awake_ms() - started).max(0) as f64;
    inner.last_ocr_ms.store(ocr_ms.to_bits(), Ordering::Relaxed);
    if warm && outcome.result.is_some() && !outcome.first && !ct.is_cancelled() {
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
    let s = (inner.settings)();
    let Some(store) = (inner.store)() else {
        inner.clear_hold_inner("store closed");
        inner.mark_unread(g.monitor, g.grab_ticks, false);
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
    let drops = red.any_text() && s.privacy.require_text_recognition;
    let has_bounds = p.grab.request.bounds.width() > 0 && p.grab.request.bounds.height() > 0;
    let secrets = secret_boxes(&p.grab.request, &p.grab, red);

    let text_masks = s.ocr.enabled && inner.reader.is_some() && (red.any_text() || window_text::wanted(&s.privacy));
    let mut reused_masks: Option<ReusedMasks> = None;
    let mut skip_ocr = false;
    if !p.keep && p.sample && s.ocr.enabled && inner.reader.is_some() {
        if !text_masks {
            skip_ocr = true;
        } else if has_bounds
            && let Some(ref masks) = inner.masks
            && let Some((desktop, covered, age)) = inner.fresh_masks(
                masks,
                p.grab.monitor,
                i64::from(s.replay.sample_seconds.clamp(2, 60)) * 1000,
            )
        {
            let boxes = RedactionMasks::to_keyframe(
                &desktop,
                p.grab.request.bounds,
                p.grab.width,
                p.grab.height,
            );
            reused_masks = Some(ReusedMasks { boxes, covered, age });
            skip_ocr = true;
        }
        if skip_ocr {
            inner.sample_ocr_skipped.fetch_add(1, Ordering::AcqRel);
        }
    }

    let mut ocr: Option<OcrResult> = None;
    if !skip_ocr
        && s.ocr.enabled
        && let Some(ref reader) = inner.reader
    {
        let hold_gen = inner.hold_gen.load(Ordering::Acquire);
        let outcome = run_ocr_for_grab(inner, &**reader, &p.grab, red.ner_wanted(), ct);
        if ct.is_cancelled() {
            if let Some(ref mut m) = p.map {
                m.clear();
            }
            return;
        }
        if let Some(res) = outcome.result {
            if !p.grab.request.keyframe {
                inner.sample_ocr_reads.fetch_add(1, Ordering::AcqRel);
            }
            if inner.ocr_health.read_result(red.entities(), &res) {
                AgentLog::warn(
                    "name and address detector unavailable (model not installed or failed to load): names and addresses are not redacted (pattern redaction still runs)",
                );
            }
            ocr = Some(res);
        } else if outcome.permanent {
            inner.ocr_health.reset();
            inner.set_ocr_missing(true, drops);
            inner.ocr_unavailable.fetch_add(1, Ordering::AcqRel);
            log_ocr_unavailable(last_missing_log, tick_count64(), &outcome.why, drops);
            // PRIVACY: without the text recognition model nothing can be redacted, so fail closed: drop the frame while a text redaction is on (user decision 2026-12-23, `privacy.requireTextRecognition`).
            if drops {
                inner.mark_unread(p.grab.monitor, p.grab.grab_ticks, false);
                if let Some(ref mut m) = p.map {
                    m.clear();
                }
                crate::host::gate_signals::blocked(&p.grab.request.app, "no_ocr");
                inner.notify_ocr_dropped(p.grab.monitor);
                return;
            }
        } else {
            inner.keep_ocr_missing(drops);
            if red.any_text() {
                inner.mark_unread(p.grab.monitor, p.grab.grab_ticks, outcome.loading);
            }
            log_ocr_failing_if_due(inner, &outcome, red.any_text());
            // PRIVACY: OCR failed while text redaction is enabled, so fail closed: hold only timeouts and reads cut off by a worker restart for retry and drop everything else so nothing unredacted is stored. While the model loads, the frame is dropped with redaction off too and grabbed again, so it is not saved without text.
            if red.any_text() || outcome.loading {
                if (outcome.timed_out || outcome.worker_away)
                    && p.keep
                    && !inner.flushed_since(p.flush_gen)
                    && inner.hold_gen.load(Ordering::Acquire) == hold_gen
                    && inner.monitor_tracked(p.grab.monitor)
                {
                    inner.push_hold(p, &s);
                    return;
                }
                if let Some(ref mut m) = p.map {
                    m.clear();
                }
                inner.redact_dropped.fetch_add(1, Ordering::AcqRel);
                crate::host::gate_signals::blocked(&p.grab.request.app, "no_ocr");
                AgentLog::debug(&format!(
                    "{}: ocr failed ({})",
                    if p.keep { "keyframe dropped" } else { "replay text check without a result" },
                    outcome.why
                ));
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
            s: &s,
            store: &*store,
            sampler,
            reused_masks,
            text_masks,
            secrets: &secrets,
            red,
            held: false,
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
    let drops = red.any_text() && s.privacy.require_text_recognition;
    let secrets = secret_boxes(&held.p.grab.request, &held.p.grab, red);
    let text_masks = s.ocr.enabled && inner.reader.is_some() && (red.any_text() || window_text::wanted(&s.privacy));

    let mut ocr: Option<OcrResult> = None;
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
            if inner.ocr_health.read_result(red.entities(), &res) {
                AgentLog::warn(
                    "name and address detector unavailable (model not installed or failed to load): names and addresses are not redacted (pattern redaction still runs)",
                );
            }
            inner.hold_recovered.fetch_add(1, Ordering::AcqRel);
            ocr = Some(res);
        } else if outcome.permanent {
            inner.ocr_health.reset();
            inner.set_ocr_missing(true, drops);
            inner.ocr_unavailable.fetch_add(1, Ordering::AcqRel);
            log_ocr_unavailable(last_missing_log, tick_count64(), &outcome.why, drops);
            // PRIVACY: a held frame cannot be redacted once the text recognition model is gone, so it is dropped while a text redaction is on (user decision 2026-12-23, `privacy.requireTextRecognition`).
            if drops {
                let monitor = held.p.grab.monitor;
                inner.mark_unread(monitor, held.p.grab.grab_ticks, false);
                crate::host::gate_signals::blocked(&held.p.grab.request.app, "no_ocr");
                if let Some(ref mut m) = held.p.map {
                    m.clear();
                }
                inner.notify_ocr_dropped(monitor);
                return;
            }
        } else {
            inner.keep_ocr_missing(drops);
            if red.any_text() {
                inner.mark_unread(held.p.grab.monitor, held.p.grab.grab_ticks, outcome.loading);
            }
            log_ocr_failing_if_due(inner, &outcome, red.any_text());
            // PRIVACY: if retry OCR fails while text redaction is required, re-hold only within `max_age` and otherwise drop the frame rather than storing it unredacted. A model that still loads is no reason to store it without text either.
            if red.any_text() || outcome.loading {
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
                    crate::host::gate_signals::blocked(&held.p.grab.request.app, "no_ocr");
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
            s: &s,
            store: &*store,
            sampler,
            reused_masks: None,
            text_masks,
            secrets: &secrets,
            red,
            held: true,
        },
    );
}

// PRIVACY: if the check cannot run, the screen is saved as it is; after three failures in a row the user is told.
fn cover_explicit(reader: &dyn KeyframeReader, ocr: &OcrResult, grab: &KeyframeGrab, p: &br_contracts::PrivacySettings) -> Cover {
    let windows = &grab.request.titled;
    if windows.is_empty() || ocr.lines.is_empty() || !window_text::wanted(p) {
        return Cover::default();
    }
    explicit_cover(reader, &ocr.lines, (grab.width, grab.height), grab.request.bounds, windows, grab.monitor).unwrap_or_default()
}

pub(crate) fn explicit_cover(
    reader: &dyn KeyframeReader,
    lines: &[br_contracts::OcrLine],
    size: (i32, i32),
    bounds: crate::native::Rect,
    windows: &[window_text::TitledWindow],
    monitor: i32,
) -> Result<Cover, WorkerError> {
    let started = std::time::Instant::now();
    let parts = window_text::split(lines, size, bounds, windows);
    match reader.explicit_text(&window_text::items(&parts, windows)) {
        Ok(Some(scores)) => {
            window_text::checked(true);
            for line in window_text::note(monitor, &parts, &scores, started.elapsed().as_micros() as u64) {
                AgentLog::info(&line);
            }
            let explicit = parts.iter().zip(&scores).filter(|(_, s)| s.is_explicit()).filter_map(|(p, _)| p.window).collect();
            Ok(Cover::of(explicit, windows, bounds))
        }
        Ok(None) => {
            window_text::stop();
            Ok(Cover::default())
        }
        Err(e) => {
            window_text::checked(false);
            AgentLog::info(&format!("explicit text: not checked ({e})"));
            Err(e)
        }
    }
}

fn finish_grab(inner: &PipelineInner, args: FinishGrabArgs<'_>) {
    let FinishGrabArgs {
        p,
        ocr,
        s,
        store,
        sampler,
        reused_masks,
        text_masks,
        secrets,
        red,
        held,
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

    let cover = match (ocr.as_ref(), inner.reader.as_ref()) {
        (Some(o), Some(reader)) => cover_explicit(&**reader, o, &grab, &s.privacy),
        _ => Cover::default(),
    };
    for app in cover.apps(&req.titled) {
        crate::host::gate_signals::blocked(app, "explicit_text");
    }
    let nothing_left = cover.leaves_nothing(req.bounds);
    // PRIVACY: a sample that takes over the masks of the last read is not read itself, so the windows covered by that read still hide their title.
    let covered = reused_masks.as_ref().map(|m| m.covered.as_slice()).unwrap_or_default();
    let hides_title = cover.has_window(req.hwnd, &req.title, &req.titled)
        || (!covered.is_empty() && (req.hwnd == 0 || covered.contains(&req.hwnd)));
    let req = if hides_title {
        grab.request.site.clear();
        grab.request.clone()
    } else {
        req
    };
    let title = if hides_title { String::new() } else { GuardrailPolicy::filter_title(&req.title, &s.privacy) };
    let eff_red = if ocr.is_none() {
        RedactionOptions {
            names: false,
            addresses: false,
            ..red
        }
    } else {
        red
    };
    let mut ocr = ocr;
    if let Some(o) = ocr.as_mut()
        && !cover.is_empty()
    {
        o.lines = cover.without_its_lines(&o.lines, (grab.width, grab.height), req.bounds, &req.titled);
    }
    let lines = ocr.as_ref().map(|o| o.lines.as_slice()).unwrap_or(&[]);
    let mut r = Redactor::apply(lines, secrets, eff_red, &title);
    r.boxes.extend(RedactionMasks::to_keyframe(&cover.areas, req.bounds, grab.width, grab.height));
    // PRIVACY: Recall Gate gets only the entity kind labels found on screen, never the text.
    if let Some(o) = ocr.as_ref()
        && crate::host::gate_signals::wants(crate::host::gate_signals::WANT_ENTITY)
    {
        crate::host::gate_signals::note_entities(
            req.ts.timestamp_millis(),
            grab.monitor,
            o.lines
                .iter()
                .filter_map(|l| l.entities.as_ref())
                .flatten()
                .map(|e| e.label.clone())
                .chain(Redactor::regex_entity_kinds(&o.lines).into_iter().map(str::to_string)),
        );
    }
    // PRIVACY: paint all redacted text and password regions black in the pixel buffer before any replay sample or keyframe is encoded.
    if !r.boxes.is_empty() {
        let w = grab.width;
        let h = grab.height;
        let st = grab.stride;
        // SAFETY: `grab.pixels_mut()` owns `h * st` writable BGRA bytes matching `w`, `h`, and `st`.
        unsafe {
            RedactionMasks::fill(grab.pixels_mut().as_mut_ptr(), w, h, st, &r.boxes);
        }
    }
    if let Some(ReusedMasks { ref boxes, .. }) = reused_masks
        && !boxes.is_empty()
    {
        let w = grab.width;
        let h = grab.height;
        let st = grab.stride;
        // SAFETY: `grab.pixels_mut()` owns `h * st` writable BGRA bytes matching `w`, `h`, and `st`.
        unsafe {
            RedactionMasks::fill(grab.pixels_mut().as_mut_ptr(), w, h, st, boxes);
        }
    }
    let mask_fresh = reused_masks.is_some() || {
        let boxes = if has_bounds {
            Some(RedactionMasks::to_desktop(&r.boxes, grab.width, grab.height, req.bounds))
        } else {
            (ocr.is_some() && r.boxes.is_empty()).then(Vec::new)
        }
        .map(|b| (b, cover.handles(&req.titled)));
        inner.accept_read(grab.monitor, grab.grab_ticks, ocr.is_some(), boxes, held) || ocr.is_none()
    };
    if ocr.is_some() {
        inner.set_ocr_missing(false, false);
        inner.ocr_read.fetch_add(1, Ordering::AcqRel);
        inner.last_read_ok_ms.store(tick_count64(), Ordering::Release);
    }
    let places = ocr.is_some().then(|| r.places_on(grab.width, grab.height));
    let text = if ocr.is_some() { Some(r.text) } else { None };
    let ocr_rev = if let Some(o) = ocr.as_ref().filter(|o| o.engine == "onnx") {
        o.model
            .clone()
            .or_else(|| inner.reader.as_ref().and_then(|rd| rd.ocr_model()))
    } else if ocr
        .as_ref()
        .is_some_and(|o| o.engine == br_contracts::ocr_models::FAKE_OCR_ENGINE)
    {
        Some(br_contracts::ocr_models::FAKE_OCR_REV.to_string())
    } else if ocr
        .as_ref()
        .is_some_and(|o| o.engine == br_contracts::ocr_models::WINDOWS_OCR_ENGINE)
    {
        Some(br_contracts::ocr_models::WINDOWS_OCR_REV.to_string())
    } else if ocr.is_none() && s.ocr.enabled {
        Some(br_contracts::ocr_models::UNREAD_OCR_REV.to_string())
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
    if sample && !sample_fits {
        crate::host::gate_signals::dropped("encode_budget");
    }
    if sample
        && sample_fits
        && let Some(ref sink) = sampler
    {
        let c0 = current_thread_cpu_ms();
        let quality = s.keyframes.quality.clamp(30, 95);
        // SAFETY: `grab.pixels()` owns `grab.height * grab.stride` readable BGRA bytes matching the passed dimensions.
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
            // PRIVACY: if a flush/panic raced with sample encoding, zeroize and drop the encoded image.
            Ok(mut bytes) if inner.flushed_since(flush_gen) => {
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
                            Some(reused_masks.as_ref().map_or(0, |m| m.age))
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

    if let Some(mut cm) = map {
        if mask_fresh {
            let mut dmap = inner.dedup.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(d) = dmap.get_mut(&grab.monitor) {
                d.accept(hash, req.context.clone(), cm);
            }
        } else {
            cm.clear();
        }
    }

    // PRIVACY: a screen that is almost only the covered window would be a black picture without text, so it is not saved.
    if nothing_left {
        if let Some(ref mut sb) = sample_bytes {
            sb.zeroize();
        }
        return;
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
                places,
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
                    inner.retry_keep_later(grab.monitor);
                }
            }
            return;
        }
        sb.zeroize();
    }

    let pending = PendingEncode {
        grab,
        flush_gen,
        hash,
        change,
        reason,
        title: r.title,
        text,
        places,
        ocr_rev,
    };
    let ticket = {
        let mut gov_g = inner.governor.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut gov) = *gov_g else {
            return;
        };
        gov.enqueue(pending)
    };
    drain_governor(inner, Some(ticket));
}

fn drain_governor(inner: &PipelineInner, ticket: Option<u64>) -> usize {
    // LOCK: pop one job under `governor`, release the lock across blocking encode/store I/O, then re-lock to record cost.
    loop {
        let (mut item, level) = {
            let mut g = inner.governor.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref mut gov) = *g else {
                return 0;
            };
            gov.discard_where(|p| inner.flushed_since(p.flush_gen));
            let job = gov.next_job();
            if job.is_none()
                && let Some(t) = ticket
            {
                gov.note_if_deferred(t);
            }
            inner
                .budget_deferred
                .store(gov.deferred, Ordering::Relaxed);
            inner.budget_dropped.store(gov.dropped, Ordering::Relaxed);
            inner
                .budget_webp
                .store(gov.webp_fallbacks, Ordering::Relaxed);
            let before = inner
                .budget_overdrafts
                .swap(gov.overdrafts, Ordering::Relaxed);
            if gov.overdrafts > before {
                AgentLog::info(&format!(
                    "keyframe encoded over the CPU budget instead of dropped (waited too long; {} so far)",
                    gov.overdrafts
                ));
            }
            match job {
                Some(j) => j,
                None => return gov.waiting(),
            }
        };
        let ms = encode_and_store(inner, &mut item, level);
        drop(item);
        if let Some(ms) = ms
            && let Some(ref mut gov) = *inner.governor.lock().unwrap_or_else(|e| e.into_inner())
        {
            gov.finish(level, ms);
        }
    }
}

struct OcrReadOutcome {
    result: Option<OcrResult>,
    permanent: bool,
    timed_out: bool,
    worker_away: bool,
    loading: bool,
    first: bool,
    why: String,
}

fn wait_for_late_read(
    inner: &PipelineInner,
    reader: &dyn KeyframeReader,
    g: &KeyframeGrab,
    run: u64,
    ct: &CancelToken,
) {
    let since = inner.late_since.lock().unwrap_or_else(|e| e.into_inner()).take();
    if !reader.late_read() {
        return;
    }
    // PRIVACY: the worker still reads an older screen, so nothing new is checked until it is done. The replay stays black for that time.
    {
        let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
        ms.slow_read = true;
        inner.mark_starting_locked(&mut ms, g.monitor, g.grab_ticks);
    }
    let longest = inner.ocr_timeout * KeyframePipeline::MAX_OCR_TIMEOUT_FACTOR;
    let waiting = Instant::now();
    let mut done = true;
    while reader.late_read() {
        if waiting.elapsed() >= longest || ct.wait_timeout(KeyframePipeline::LATE_READ_POLL) {
            done = false;
            break;
        }
    }
    inner.mask_state.lock().unwrap_or_else(|e| e.into_inner()).slow_read = false;
    let Some((_, began)) = since.filter(|&(r, _)| done && r == run && reader.worker_run() == run) else {
        return;
    };
    let took = began.elapsed();
    let current = Duration::from_millis(inner.ocr_wait_ms.load(Ordering::Acquire));
    let next = KeyframePipeline::next_ocr_wait(inner.ocr_timeout, current, took, false).max(current);
    inner.ocr_wait_ms.store(next.as_millis() as u64, Ordering::Release);
    AgentLog::info(&format!(
        "late ocr read ended after {:.0} s: next keyframes wait up to {:.0} s",
        took.as_secs_f64(),
        next.as_secs_f64()
    ));
}

fn read_ocr(
    inner: &PipelineInner,
    reader: &dyn KeyframeReader,
    g: &KeyframeGrab,
    entities: bool,
    ct: &CancelToken,
) -> OcrReadOutcome {
    let mut first_read = false;
    let mut outcome = (|| -> OcrReadOutcome {
        let needs_start = !reader.is_ready();
        if needs_start {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            ms.worker_starting = true;
            inner.mark_starting_locked(&mut ms, g.monitor, g.grab_ticks);
        }
        let ready_res = reader.ready(ct);
        if needs_start {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            ms.worker_starting = false;
            inner.restart_unchecked_clock_locked(&mut ms);
        }
        if let Err(e) = ready_res {
            return map_worker_err(e, inner.ocr_installed.load(Ordering::Acquire));
        }

        let run = reader.worker_run();
        let first = {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            let first = ms.answered_run != Some(run);
            if first && ms.loading_since.is_none_or(|(r, _)| r != run) {
                ms.loading_since = Some((run, inner.now()));
            }
            if first && !inner.ocr_health.failing() {
                ms.ocr_loading = true;
            }
            ms.first_read = first;
            if first {
                inner.mark_starting_locked(&mut ms, g.monitor, g.grab_ticks);
            }
            first
        };
        first_read = first;
        wait_for_late_read(inner, reader, g, run, ct);
        let wait = Duration::from_millis(inner.ocr_wait_ms.load(Ordering::Acquire));
        // PRIVACY: a read this slow lasts longer than the replay does, so new private text would stay readable in all of it. The replay stays black until the read is done.
        if wait > inner.ocr_timeout * KeyframePipeline::REPLAY_OCR_TIMEOUT_FACTOR {
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            ms.slow_read = true;
            inner.mark_starting_locked(&mut ms, g.monitor, g.grab_ticks);
        }
        let cs = CancelSource::with_timeout(ct, wait);
        let tok = cs.token();
        let sw = Instant::now();
        let lane = inner.ocr_lane(g.request.keyframe, g.monitor);
        let read_res = reader.read_in(
            g.pixels(),
            g.width,
            g.height,
            g.stride,
            entities,
            lane,
            &tok,
        );
        cs.cancel();
        inner.mask_state.lock().unwrap_or_else(|e| e.into_inner()).slow_read = false;
        let mut stuck = false;
        if first || !matches!(read_res, Err(WorkerError::Cancelled)) {
            let loading = matches!(read_res, Err(ref e) if e.model_loading());
            let mut ms = inner.mask_state.lock().unwrap_or_else(|e| e.into_inner());
            if loading {
                let now = inner.now();
                let (_, since) = *ms.loading_since.get_or_insert((run, now));
                stuck = now - since >= KeyframePipeline::LOADING_FAILS_AFTER_MS;
            } else if !matches!(read_res, Err(WorkerError::Cancelled)) {
                ms.loading_since = None;
            }
            ms.ocr_loading = loading && !stuck;
            ms.answered_run = (!loading).then_some(run);
            ms.first_read = false;
        }
        // PRIVACY: this worker may have started with the settings from before a change, so another engine can have read. The screen is grabbed again; that grab waits for the new worker, which starts with no restart pending.
        if read_res.is_ok() && reader.restart_if_outdated() {
            return OcrReadOutcome {
                result: None,
                permanent: false,
                timed_out: false,
                worker_away: false,
                loading: true,
                first: false,
                why: "the settings changed during the read".to_string(),
            };
        }
        // PRIVACY: a load that never ends would drop every screen in silence, so after a while it counts as a failed read, which has a banner and a notification.
        if stuck {
            return OcrReadOutcome {
                result: None,
                permanent: false,
                timed_out: false,
                worker_away: false,
                loading: false,
                first: false,
                why: format!(
                    "the model is still loading after {} minutes",
                    KeyframePipeline::LOADING_FAILS_AFTER_MS / 60_000
                ),
            };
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
                    worker_away: false,
                    loading: false,
                    first: false,
                    why: String::new(),
                }
            }
            Err(WorkerError::Cancelled) if !ct.is_cancelled() => {
                inner.ocr_timeouts.fetch_add(1, Ordering::AcqRel);
                *inner.late_since.lock().unwrap_or_else(|e| e.into_inner()) = Some((run, sw));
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
                    worker_away: false,
                    loading: false,
                    first: false,
                    why: format!("timeout after {:.0} s", wait.as_secs_f64()),
                }
            }
            Err(e) => map_worker_err(e, inner.ocr_installed.load(Ordering::Acquire)),
        }
    })();
    outcome.first = first_read;
    if outcome.result.is_some() || outcome.why.starts_with("Model not installed") {
        inner
            .windows_ocr_unusable
            .store(outcome.result.is_none() && outcome.why.contains("windows-ocr"), Ordering::Release);
    }
    outcome
}

fn map_worker_err(e: WorkerError, ocr_installed: bool) -> OcrReadOutcome {
    let msg = e.message().to_string();
    let permanent =
        msg.starts_with("Model not installed") && (!ocr_installed || msg.contains("windows-ocr"));
    OcrReadOutcome {
        result: None,
        permanent,
        timed_out: false,
        worker_away: msg == STOPPED_MESSAGE || msg == MODELS_REMOVED_PAUSE,
        loading: e.model_loading(),
        first: false,
        why: msg,
    }
}

fn encode_and_store(
    inner: &PipelineInner,
    p: &mut PendingEncode,
    level: EncodeLevel,
) -> Option<f64> {
    // PRIVACY: drop pending encodes invalidated by a panic or purge flush before touching disk or CPU.
    if inner.flushed_since(p.flush_gen) {
        return None;
    }
    let s = (inner.settings)();
    let store = (inner.store)()?;
    let g = &p.grab;
    let cpu0 = current_thread_cpu_ms();
    let sw = Instant::now();
    // SAFETY: `g.pixels()` owns `g.height * g.stride` readable BGRA bytes matching `g.width`, `g.height`, and `g.stride`.
    let enc = unsafe { KeyframeEncoder::encode(g.pixels().as_ptr(), g.width, g.height, g.stride, &s, level) };
    let (mut bytes, format, w, h) = match enc {
        Ok(v) => v,
        Err(e) => {
            inner.failed.fetch_add(1, Ordering::AcqRel);
            AgentLog::warn_err("keyframe encode", &e);
            inner.retry_keep_later(g.monitor);
            return Some((current_thread_cpu_ms() - cpu0).max(0.0));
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
    // PRIVACY: re-check `flush_gen` after encoding so frames raced by a panic or purge are zeroized and never written to the store.
    if inner.flushed_since(p.flush_gen) {
        bytes.zeroize();
        return Some(gov_charge);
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
        places: p.places.clone(),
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
            inner.retry_keep_later(g.monitor);
        }
    }
    Some(gov_charge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::capture_service::CaptureService;
    use crate::guardrails::{BadgeResult, GuardDecision, GuardSnapshot, GuardrailService, WindowInspector};

    #[test]
    fn the_replay_never_pairs_old_boxes_with_a_checked_monitor() {
        let _why = br_testwhy::why!("D-15 C5: the replay read the boxes first and the checked state after them, so a read that finished in between showed its monitor without a box; both are read in one step, and so are the monitors that stay black until a read");
        let allowed = || GuardSnapshot {
            taken_at_ms: tick_count64(),
            foreground: WindowInspector::describe(WindowInspector::foreground_root()),
            decision: GuardDecision::ALLOWED,
            badge: BadgeResult::NotBrowser,
            any_affinity: false,
            mask_rects: Vec::new(),
            per_monitor: HashMap::new(),
            site: String::new(),
            secrets: None,
            fg_epoch: 0,
            is_closed_sentinel: false,
            probes_off: false,
        };
        let guard = GuardrailService::new(Settings::default, || false, Vec::new, std::path::Path::new(r"C:\nowhere\"));
        guard.set_snapshot_for_test(allowed());
        let boxes = Arc::new(RedactionMasks::new());
        let pipe = KeyframePipeline::new(
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|_| {}),
            None,
            Some(boxes.clone()),
            None,
        );
        pipe.track_monitors(&[0]);
        pipe.inner.last_read_ok_ms.store(0, Ordering::Release);
        let cs = CaptureService::new(
            Arc::new(Settings::default),
            Arc::new(|| false),
            Arc::new(|| false),
            guard.clone(),
            Some(pipe.clone()),
            Some(boxes.clone()),
            false,
        );
        pipe.hide_until_read();
        let end = tick_count64() + 1500;
        thread::scope(|sc| {
            sc.spawn(|| {
                while tick_count64() < end {
                    pipe.hide_until_read();
                    boxes.clear();
                    let stamp = KeyframePipeline::next_stamp();
                    assert!(pipe.inner.accept_read(0, stamp, true, Some((vec![Rect::new(1, 2, 3, 4)], Vec::new())), false));
                }
            });
            while tick_count64() < end {
                guard.set_snapshot_for_test(allowed());
                let m = cs.masks();
                assert!(m.contains(&CaptureService::MASK_EVERYTHING) || m.contains(&Rect::new(1, 2, 3, 4)), "no cover and no box at the same time");
            }
        });
        pipe.stop();
    }
}
