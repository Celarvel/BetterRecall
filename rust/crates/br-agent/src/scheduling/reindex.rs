// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: background re-OCR and re-embedding of older captures after a model update.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_contracts::ocr_models::unread_failed_rev;
use br_contracts::{Edition, Feature, ReindexStatus, Settings, ThumbData, WorkerHello};
use br_core::{CancelSource, CancelToken, EncryptedStore, RedactedPicture, StaleOcrRow};
use zeroize::{Zeroize, Zeroizing};

use crate::capture::keyframe_pipeline::KeyframeReader;
use crate::capture::{EncodeLevel, ImageCodec, KeyframeEncoder};
use crate::native::tick_count64;
use crate::privacy::{PixelBox, RedactionMasks, RedactionOptions, Redactor};
use crate::scheduling::embedding_scheduler::EmbeddingScheduler;
use crate::scheduling::governance::{Governance, GovernanceDecision, GovernanceInputs};
use crate::seams::ImageDecoder;
use crate::util::AgentLog;
use crate::worker::{WorkerError, WorkerLane};

mod redo;

use br_core::store::encrypted_store::redo::RedoRow;
pub use br_core::store::index_version::META_REINDEX_ACTIVE;
use br_core::store::index_version::REINDEX_EMBED_ONLY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureWrite {
    Stored,
    Gone,
    Damaged,
}

pub trait ReindexStore: Send + Sync {
    fn store_identity(&self) -> usize;
    fn count_stale_ocr(&self, cur: &str) -> Result<i64, String>;
    fn stale_ocr_batch(&self, cur: &str, limit: usize) -> Result<Vec<StaleOcrRow>, String>;
    fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, String>;
    fn picture_damaged(&self, id: &str) -> bool;
    fn redact_unread_capture(
        &self,
        rid: i64,
        id: &str,
        title: &str,
        picture: Option<&RedactedPicture<'_>>,
    ) -> Result<PictureWrite, String>;
    fn replace_capture_text(
        &self,
        rid: i64,
        id: &str,
        text: &str,
        ocr_rev: &str,
        requeue_embedding: bool,
    ) -> Result<(), String>;
    fn set_text_places(&self, _rid: i64, _id: &str, _text: &str, _places: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn mark_ocr_rev(&self, rid: i64, id: &str, ocr_rev: &str) -> Result<(), String>;
    fn count_stale_vectors(&self) -> Result<i64, String>;
    fn queue_stale_vectors(&self) -> Result<usize, String>;
    fn pending_embedding_count(&self) -> Result<i64, String>;
    fn waiting_embedding_count(&self) -> Result<i64, String> {
        self.pending_embedding_count()
    }
    fn get_meta(&self, key: &str) -> Result<Option<String>, String>;
    fn set_meta(&self, key: &str, val: Option<&str>) -> Result<(), String>;
    fn redo_waiting(&self) -> i64 {
        0
    }
    fn redo_read_batch(&self, _limit: usize) -> Result<Vec<RedoRow>, String> {
        Ok(Vec::new())
    }
    fn redo_failed(&self, _rid: i64) -> Result<(), String> {
        Ok(())
    }
    fn redo_done(&self, _id: &str, _what: i32) -> Result<(), String> {
        Ok(())
    }
    fn queue_rechecks(&self) -> Result<usize, String> {
        Ok(0)
    }
}

impl ReindexStore for EncryptedStore {
    fn store_identity(&self) -> usize {
        (self as *const EncryptedStore) as usize
    }

    fn count_stale_ocr(&self, cur: &str) -> Result<i64, String> {
        self.count_stale_ocr(cur).map_err(|e| e.to_string())
    }

    fn stale_ocr_batch(&self, cur: &str, limit: usize) -> Result<Vec<StaleOcrRow>, String> {
        self.stale_ocr_batch(cur, limit).map_err(|e| e.to_string())
    }

    fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, String> {
        self.get_keyframe_to_read(id).map_err(|e| e.to_string())
    }

    fn picture_damaged(&self, id: &str) -> bool {
        match self.get_keyframe_to_read(id) {
            Ok(t) => {
                // PRIVACY: only the error matters here, so the decrypted picture is wiped at once.
                if let Some(mut t) = t {
                    t.bytes.zeroize();
                }
                false
            }
            Err(e) => !e.is_temporary(),
        }
    }

    fn redact_unread_capture(
        &self,
        rid: i64,
        id: &str,
        title: &str,
        picture: Option<&RedactedPicture<'_>>,
    ) -> Result<PictureWrite, String> {
        match self.redact_unread_capture(rid, id, title, picture) {
            Ok(true) => Ok(PictureWrite::Stored),
            Ok(false) => Ok(PictureWrite::Gone),
            Err(e) if e.is_temporary() => Err(e.to_string()),
            Err(e) => {
                AgentLog::warn_err("reindex redact_unread_capture", &e.to_string());
                Ok(PictureWrite::Damaged)
            }
        }
    }

    fn replace_capture_text(
        &self,
        rid: i64,
        id: &str,
        text: &str,
        ocr_rev: &str,
        requeue_embedding: bool,
    ) -> Result<(), String> {
        self.replace_capture_text(rid, id, text, ocr_rev, requeue_embedding)
            .map_err(|e| e.to_string())
    }

    fn set_text_places(&self, rid: i64, id: &str, text: &str, places: &[u8]) -> Result<(), String> {
        self.set_text_places(rid, id, text, places).map_err(|e| e.to_string())
    }

    fn mark_ocr_rev(&self, rid: i64, id: &str, ocr_rev: &str) -> Result<(), String> {
        self.mark_ocr_rev(rid, id, ocr_rev).map_err(|e| e.to_string())
    }

    fn count_stale_vectors(&self) -> Result<i64, String> {
        self.count_stale_vectors().map_err(|e| e.to_string())
    }

    fn queue_stale_vectors(&self) -> Result<usize, String> {
        self.queue_stale_vectors().map_err(|e| e.to_string())
    }

    fn pending_embedding_count(&self) -> Result<i64, String> {
        self.readable_embedding_count().map_err(|e| e.to_string())
    }

    fn waiting_embedding_count(&self) -> Result<i64, String> {
        self.pending_embedding_count().map_err(|e| e.to_string())
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        self.get_meta(key).map_err(|e| e.to_string())
    }

    fn set_meta(&self, key: &str, val: Option<&str>) -> Result<(), String> {
        self.set_meta(key, val).map_err(|e| e.to_string())
    }

    fn redo_waiting(&self) -> i64 {
        self.redo_waiting()
    }

    fn redo_read_batch(&self, limit: usize) -> Result<Vec<RedoRow>, String> {
        self.redo_read_batch(limit).map_err(|e| e.to_string())
    }

    fn redo_failed(&self, rid: i64) -> Result<(), String> {
        self.redo_failed(rid).map_err(|e| e.to_string())
    }

    fn redo_done(&self, id: &str, what: i32) -> Result<(), String> {
        self.redo_done(id, what).map_err(|e| e.to_string())
    }

    fn queue_rechecks(&self) -> Result<usize, String> {
        self.queue_rechecks().map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct RateTracker {
    alpha: f64,
    window_ms: i64,
    rate: Option<f64>,
    window_start_ms: Option<i64>,
    window_items: i64,
}

impl Default for RateTracker {
    fn default() -> Self {
        Self::new(0.3, 30_000)
    }
}

impl RateTracker {
    pub fn new(alpha: f64, window_ms: i64) -> Self {
        Self {
            alpha,
            window_ms,
            rate: None,
            window_start_ms: None,
            window_items: 0,
        }
    }

    pub fn on_running_tick(&mut self, now_ms: i64, delta_items: i64) {
        let delta = delta_items.max(0);
        let Some(start) = self.window_start_ms else {
            self.window_start_ms = Some(now_ms);
            self.window_items = delta;
            return;
        };
        self.window_items += delta;
        let elapsed_ms = now_ms.saturating_sub(start);
        if elapsed_ms >= self.window_ms {
            if self.window_items > 0 {
                let sample = self.window_items as f64 / (elapsed_ms as f64 / 1000.0);
                self.rate = Some(match self.rate {
                    Some(prev) => self.alpha * sample + (1.0 - self.alpha) * prev,
                    None => sample,
                });
            }
            self.window_start_ms = Some(now_ms);
            self.window_items = 0;
        }
    }

    pub fn pause(&mut self) {
        self.window_start_ms = None;
        self.window_items = 0;
    }

    pub fn reset(&mut self) {
        self.rate = None;
        self.window_start_ms = None;
        self.window_items = 0;
    }

    pub fn rate(&self) -> Option<f64> {
        self.rate
    }

    pub fn eta_secs(&self, remaining: i64, running: bool) -> Option<i64> {
        if !running || remaining <= 0 {
            return None;
        }
        self.rate
            .filter(|&r| r > 0.0)
            .map(|r| (remaining as f64 / r).ceil().max(1.0) as i64)
    }
}

pub fn reindex_allowed(s: &Settings, release_build: bool) -> bool {
    !br_contracts::developer::effective_fake_inference(s, release_build)
}

pub fn map_gate_state(
    paused: bool,
    decision: &GovernanceDecision,
) -> Option<&'static str> {
    if paused {
        return Some("paused");
    }
    if !decision.run {
        return Some(match decision.reason {
            "battery" => "battery",
            "fullscreen" | "cpu" | "gpu" => "busy",
            _ => "busy",
        });
    }
    None
}

pub fn is_transient_ocr_error(err: &WorkerError) -> bool {
    err.model_loading()
        || matches!(err, WorkerError::Transport(_))
        || matches!(
            err,
            WorkerError::Reply(m)
                if m.starts_with("Device failed:") || m.starts_with("Internal error.")
        )
}

type EncodedPicture = (Zeroizing<Vec<u8>>, &'static str, i32, i32);

fn redact_picture(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    boxes: &[PixelBox],
    s: &Settings,
) -> Result<EncodedPicture, String> {
    if w <= 0 || h <= 0 || (bgra.len() as i64) < i64::from(w) * i64::from(h) * 4 {
        return Err("the picture has no pixels".to_string());
    }
    // PRIVACY: paint every redacted region black before the picture is encoded again.
    // SAFETY: the length check above proves `h * w * 4` writable BGRA bytes with stride `w * 4`.
    unsafe { RedactionMasks::fill(bgra.as_mut_ptr(), w, h, w * 4, boxes) };
    // SAFETY: the length check above proves `h * w * 4` readable BGRA bytes with stride `w * 4`.
    let encode = |level| unsafe { KeyframeEncoder::encode(bgra.as_ptr(), w, h, w * 4, s, level) };
    let (bytes, format, w, h) = encode(EncodeLevel::Normal).or_else(|_| encode(EncodeLevel::WebP))?;
    Ok((Zeroizing::new(bytes), ImageCodec::mime(format), w, h))
}

fn embeds_screen_images(s: &Settings, worker_image_embedding: bool) -> bool {
    br_contracts::edition::is_on(
        Feature::ImageSearch,
        Edition::parse(&s.inference.edition),
        0,
    ) && worker_image_embedding
}

type StoreProvider = Arc<dyn Fn() -> Option<Arc<dyn ReindexStore>> + Send + Sync>;
type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
type ProbeProvider = Arc<dyn Fn() -> GovernanceInputs + Send + Sync>;
type PausedProvider = Arc<dyn Fn() -> bool + Send + Sync>;
type PictureFn = Arc<dyn Fn(&str) + Send + Sync>;
type Callback = Arc<dyn Fn() + Send + Sync>;
type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

struct RunnerState {
    offer_ocr: i64,
    offer_embed: i64,
    active: bool,
    phase: Option<&'static str>,
    state: Option<&'static str>,
    total: i64,
    done: i64,
    ocr_done: i64,
    ocr_phase_done: bool,
    embed_queued: bool,
    rate: RateTracker,
    ocr_model: Option<String>,
    hello_seen: bool,
    image_embedding: bool,
    offers_dirty: bool,
    last_offer_refresh_ms: i64,
    checked_persisted: bool,
    last_store_id: Option<usize>,
    fake_skip_logged: bool,
    start_pending_until: i64,
    ocr_attempts: HashMap<String, i32>,
    ocr_suspect: Option<String>,
    ocr_check_fails: i32,
    ocr_skip: HashSet<String>,
}

impl RunnerState {
    fn new() -> Self {
        Self {
            offer_ocr: 0,
            offer_embed: 0,
            active: false,
            phase: None,
            state: None,
            total: 0,
            done: 0,
            ocr_done: 0,
            ocr_phase_done: false,
            embed_queued: false,
            rate: RateTracker::default(),
            ocr_model: None,
            hello_seen: false,
            image_embedding: true,
            offers_dirty: true,
            last_offer_refresh_ms: i64::MIN / 2,
            checked_persisted: false,
            last_store_id: None,
            fake_skip_logged: false,
            start_pending_until: 0,
            ocr_attempts: HashMap::new(),
            ocr_suspect: None,
            ocr_check_fails: 0,
            ocr_skip: HashSet::new(),
        }
    }

    fn snapshot(&self) -> ReindexStatus {
        let running = self.active && self.state == Some("running");
        let remaining = (self.total - self.done).max(0);
        ReindexStatus {
            offer_ocr: if self.active { 0 } else { self.offer_ocr },
            offer_embed: if self.active { 0 } else { self.offer_embed },
            active: self.active,
            phase: self.phase.map(String::from),
            total: self.total,
            done: self.done,
            eta_secs: self.rate.eta_secs(remaining, running),
            state: self.state.map(String::from),
        }
    }

    fn public_status(&self) -> Option<ReindexStatus> {
        if !self.active && self.offer_ocr == 0 && self.offer_embed == 0 {
            return None;
        }
        Some(self.snapshot())
    }
}

struct WakeState {
    signaled: bool,
}

struct RunnerInner {
    store: StoreProvider,
    settings: SettingsProvider,
    reader: Option<Arc<dyn KeyframeReader>>,
    decoder: Arc<dyn ImageDecoder>,
    probe: ProbeProvider,
    paused: PausedProvider,
    on_queue_embeddings: Callback,
    on_progress: Callback,
    clock: ClockFn,
    // LOCK: Never hold state across store I/O, worker OCR calls, or on_progress / on_queue_embeddings callbacks.
    state: Mutex<RunnerState>,
    wake: Mutex<WakeState>,
    wake_cv: Condvar,
    cts: CancelSource,
    hello_listener_id: AtomicI64,
    on_picture: Mutex<Option<(PictureFn, Callback)>>,
    redo_held: AtomicBool,
    recheck_due: AtomicI64,
}

pub struct ReindexRunner {
    inner: Arc<RunnerInner>,
    loop_thread: Mutex<Option<JoinHandle<()>>>,
}

impl ReindexRunner {
    pub const OCR_BATCH_SIZE: usize = 8;
    pub const OFFER_REFRESH_MS: i64 = 5 * 60 * 1000;
    pub const START_PENDING_MS: i64 = 10 * 60 * 1000;
    pub const TRANSIENT_BACKOFF: Duration = Duration::from_secs(15);
    pub const KEYFRAME_FIRST_RETRY: Duration = Duration::from_millis(300);
    pub const EMBED_POLL_DELAY: Duration = Duration::from_secs(2);

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: StoreProvider,
        settings: SettingsProvider,
        reader: Option<Arc<dyn KeyframeReader>>,
        decoder: Arc<dyn ImageDecoder>,
        probe: ProbeProvider,
        paused: PausedProvider,
        on_queue_embeddings: Callback,
        on_progress: Callback,
    ) -> Arc<Self> {
        Self::with_clock(
            store,
            settings,
            reader,
            decoder,
            probe,
            paused,
            on_queue_embeddings,
            on_progress,
            Arc::new(tick_count64),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_clock(
        store: StoreProvider,
        settings: SettingsProvider,
        reader: Option<Arc<dyn KeyframeReader>>,
        decoder: Arc<dyn ImageDecoder>,
        probe: ProbeProvider,
        paused: PausedProvider,
        on_queue_embeddings: Callback,
        on_progress: Callback,
        clock: ClockFn,
    ) -> Arc<Self> {
        let inner = Arc::new(RunnerInner {
            store,
            settings,
            reader,
            decoder,
            probe,
            paused,
            on_queue_embeddings,
            on_progress,
            clock,
            state: Mutex::new(RunnerState::new()),
            wake: Mutex::new(WakeState { signaled: false }),
            wake_cv: Condvar::new(),
            cts: CancelSource::new(),
            hello_listener_id: AtomicI64::new(0),
            on_picture: Mutex::new(None),
            redo_held: AtomicBool::new(false),
            recheck_due: AtomicI64::new(i64::MIN),
        });
        Arc::new(Self {
            inner,
            loop_thread: Mutex::new(None),
        })
    }

    pub fn set_hello_listener_id(&self, id: u64) {
        self.inner
            .hello_listener_id
            .store(id as i64, Ordering::Release);
    }

    pub fn set_on_picture(&self, before: PictureFn, after: Callback) {
        *self.inner.on_picture.lock().unwrap_or_else(|e| e.into_inner()) = Some((before, after));
    }

    pub fn take_hello_listener_id(&self) -> u64 {
        self.inner.hello_listener_id.swap(0, Ordering::AcqRel) as u64
    }

    pub fn start_thread(self: &Arc<Self>) {
        let mut slot = self.loop_thread.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let me = self.clone();
        *slot = thread::Builder::new()
            .name("BetterRecall.Reindex".to_string())
            .spawn(move || me.run_loop())
            .ok();
    }

    pub fn signal(&self) {
        let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        w.signaled = true;
        self.inner.wake_cv.notify_all();
    }

    pub fn on_hello(&self, h: &WorkerHello) {
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.ocr_model = h.ocr_model.clone();
            st.hello_seen = true;
            st.image_embedding = h.image_embedding != Some(false);
            st.offers_dirty = true;
        }
        self.signal();
    }

    pub fn on_space_changed(&self) {
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.offers_dirty = true;
            st.embed_queued = false;
            st.checked_persisted = false;
        }
        self.signal();
    }

    pub fn status(&self) -> Option<ReindexStatus> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .public_status()
    }

    pub fn diagnostics_status(&self) -> ReindexStatus {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    pub fn start_reindex(&self) -> Result<ReindexStatus, String> {
        let store = (self.inner.store)().ok_or_else(|| "Store is not open.".to_string())?;
        let s = (self.inner.settings)();
        if !reindex_allowed(&s, br_integrity::is_release_build()) {
            AgentLog::info("reindex skipped: fake inference is active");
            return Err("Cannot update older captures while fake inference is on.".to_string());
        }
        let ocr_model = {
            self.inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ocr_model
                .clone()
        };
        let stale_ocr = if s.ocr.enabled
            && let Some(ref cur) = ocr_model
        {
            self.stale_ocr(&store, cur)
        } else {
            0
        };
        let stale_embed = store.count_stale_vectors().unwrap_or(0);
        let total = stale_ocr + stale_embed;
        if total == 0 {
            let _ = store.set_meta(META_REINDEX_ACTIVE, None);
            let snap = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.offer_ocr = 0;
                st.offer_embed = 0;
                st.active = false;
                st.phase = None;
                st.state = None;
                st.total = 0;
                st.done = 0;
                st.ocr_done = 0;
                st.rate.reset();
                st.offers_dirty = false;
                st.last_offer_refresh_ms = (self.inner.clock)();
                st.start_pending_until = st.last_offer_refresh_ms + Self::START_PENDING_MS;
                st.snapshot()
            };
            (self.inner.on_progress)();
            return Ok(snap);
        }
        store.set_meta(META_REINDEX_ACTIVE, Some("1"))?;
        let snap = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active = true;
            st.start_pending_until = 0;
            st.phase = Some(if stale_ocr > 0 { "ocr" } else { "embed" });
            st.state = Some("waiting");
            st.total = total;
            st.done = 0;
            st.ocr_done = 0;
            st.ocr_phase_done = stale_ocr == 0;
            st.embed_queued = false;
            st.ocr_attempts.clear();
            st.ocr_suspect = None;
            st.rate.reset();
            st.checked_persisted = true;
            st.snapshot()
        };
        AgentLog::info(&format!(
            "reindex started: {stale_ocr} ocr, {stale_embed} embed"
        ));
        self.signal();
        (self.inner.on_progress)();
        Ok(snap)
    }

    pub fn stop_reindex(&self) -> Result<ReindexStatus, String> {
        let store = (self.inner.store)();
        if let Some(ref store) = store {
            store.set_meta(META_REINDEX_ACTIVE, None)?;
        }
        let s = (self.inner.settings)();
        let ocr_model = {
            self.inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ocr_model
                .clone()
        };
        let (offer_ocr, offer_embed) = if let Some(ref store) = store {
            let o = if s.ocr.enabled
                && let Some(ref cur) = ocr_model
            {
                self.stale_ocr(store, cur)
            } else {
                0
            };
            let e = store.count_stale_vectors().unwrap_or(0);
            (o, e)
        } else {
            (0, 0)
        };
        let snap = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active = false;
            st.phase = None;
            st.state = None;
            st.total = 0;
            st.done = 0;
            st.ocr_done = 0;
            st.ocr_phase_done = false;
            st.embed_queued = false;
            st.rate.reset();
            st.offer_ocr = offer_ocr;
            st.offer_embed = offer_embed;
            st.offers_dirty = false;
            st.last_offer_refresh_ms = (self.inner.clock)();
            st.snapshot()
        };
        AgentLog::info(&format!(
            "reindex stopped: {offer_ocr} ocr, {offer_embed} embed remaining"
        ));
        self.signal();
        (self.inner.on_progress)();
        Ok(snap)
    }

    pub fn shutdown(&self) {
        self.inner.cts.cancel();
        self.signal();
        if let Some(h) = self
            .loop_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
    }

    fn wait_interruptible(&self, dur: Duration, ct: &CancelToken) {
        if dur.is_zero() || ct.is_cancelled() {
            return;
        }
        let w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        if !w.signaled && !ct.is_cancelled() {
            let _ = self.inner.wake_cv.wait_timeout(w, dur);
        }
    }

    fn run_loop(&self) {
        let ct = self.inner.cts.token();
        while !ct.is_cancelled() {
            {
                let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
                w.signaled = false;
            }
            let wait = self.step(&ct);
            if ct.is_cancelled() {
                break;
            }
            self.wait_interruptible(wait, &ct);
        }
    }

    pub fn step(&self, ct: &CancelToken) -> Duration {
        let Some(store) = (self.inner.store)() else {
            return Duration::from_secs(5);
        };
        let store_id = store.store_identity();
        let now_ms = (self.inner.clock)();
        let s = (self.inner.settings)();
        let fake_blocked = !reindex_allowed(&s, br_integrity::is_release_build());

        let (should_check_persisted, active, ocr_model, hello_seen) = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.last_store_id != Some(store_id) {
                st.last_store_id = Some(store_id);
                st.checked_persisted = false;
                st.offers_dirty = true;
                st.ocr_skip.clear();
            }
            if !fake_blocked {
                st.fake_skip_logged = false;
            }
            (
                !st.checked_persisted,
                st.active,
                st.ocr_model.clone(),
                st.hello_seen,
            )
        };

        if fake_blocked {
            if active {
                let changed = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.fake_skip_logged {
                        st.fake_skip_logged = true;
                        AgentLog::info("reindex paused: fake inference is active");
                    }
                    let c = st.state != Some("paused");
                    st.state = Some("paused");
                    st.rate.pause();
                    c
                };
                if changed {
                    (self.inner.on_progress)();
                }
            } else {
                let persisted = should_check_persisted
                    && store
                        .get_meta(META_REINDEX_ACTIVE)
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some("1");
                let changed = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if persisted && !st.fake_skip_logged {
                        st.fake_skip_logged = true;
                        AgentLog::info("reindex skipped: fake inference is active");
                    }
                    let c = st.offer_ocr != 0 || st.offer_embed != 0;
                    st.offer_ocr = 0;
                    st.offer_embed = 0;
                    st.offers_dirty = true;
                    c
                };
                if changed {
                    (self.inner.on_progress)();
                }
            }
            return Duration::from_secs(5);
        }

        if let Some(wait) = self.step_redo(&store, &s, ct) {
            return wait;
        }

        if should_check_persisted {
            let asked = store.get_meta(META_REINDEX_ACTIVE).ok().flatten();
            let embed_only = asked.as_deref() == Some(REINDEX_EMBED_ONLY);
            let persisted = embed_only || asked.as_deref() == Some("1");
            if persisted && !active {
                if !embed_only && s.ocr.enabled && !hello_seen && ocr_model.is_none() {
                    return Duration::from_secs(5);
                }
                let stale_ocr = if !embed_only
                    && s.ocr.enabled
                    && let Some(ref cur) = ocr_model
                {
                    self.stale_ocr(&store, cur)
                } else {
                    0
                };
                let stale_embed = match store.count_stale_vectors() {
                    Ok(n) => n,
                    Err(e) => {
                        AgentLog::warn_err("reindex count_stale_vectors", &e);
                        return Self::TRANSIENT_BACKOFF;
                    }
                };
                let pending = store.pending_embedding_count().unwrap_or(0);
                let total = stale_ocr + stale_embed.max(pending);
                if total > 0 {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.checked_persisted = true;
                    st.active = true;
                    st.phase = Some(if stale_ocr > 0 { "ocr" } else { "embed" });
                    st.state = Some("waiting");
                    st.total = total;
                    st.done = 0;
                    st.ocr_done = 0;
                    st.ocr_phase_done = stale_ocr == 0;
                    st.embed_queued = false;
                    st.rate.reset();
                    AgentLog::info(&format!(
                        "reindex resumed from previous session: {stale_ocr} ocr, {stale_embed} embed"
                    ));
                } else {
                    let _ = store.set_meta(META_REINDEX_ACTIVE, None);
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.checked_persisted = true;
                }
                (self.inner.on_progress)();
            } else {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.checked_persisted = true;
            }
        }

        let (is_active, offers_dirty, last_refresh, ocr_phase_done, ocr_model, image_embedding) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.active,
                st.offers_dirty,
                st.last_offer_refresh_ms,
                st.ocr_phase_done,
                st.ocr_model.clone(),
                st.image_embedding,
            )
        };

        if !is_active {
            if offers_dirty || now_ms.saturating_sub(last_refresh) >= Self::OFFER_REFRESH_MS {
                let offer_ocr = if s.ocr.enabled
                    && let Some(ref cur) = ocr_model
                {
                    self.stale_ocr(&store, cur)
                } else {
                    0
                };
                let offer_embed = store.count_stale_vectors().unwrap_or(0);
                let changed = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    let c = st.offer_ocr != offer_ocr || st.offer_embed != offer_embed;
                    st.offer_ocr = offer_ocr;
                    st.offer_embed = offer_embed;
                    st.offers_dirty = false;
                    st.last_offer_refresh_ms = now_ms;
                    c
                };
                if changed {
                    (self.inner.on_progress)();
                }
            }
            let start_now = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let due = st.start_pending_until > now_ms && st.offer_ocr + st.offer_embed > 0;
                if due || st.start_pending_until <= now_ms {
                    st.start_pending_until = 0;
                }
                due
            };
            if start_now {
                AgentLog::info("reindex: starting the update asked for before the model switch finished");
                if let Err(e) = self.start_reindex() {
                    AgentLog::warn(&format!("reindex: start failed: {e}"));
                }
                return Duration::from_secs(1);
            }
            return Duration::from_secs(30);
        }

        let paused = (self.inner.paused)();
        let inputs = (self.inner.probe)();
        let decision = Governance::decide(inputs, &s.governance, &s.capture, &s.budget);
        if !paused && decision.reason == "gpu-wait" {
            return decision.next_check;
        }
        if let Some(gate) = map_gate_state(paused, &decision) {
            let changed = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let c = st.state != Some(gate);
                st.state = Some(gate);
                st.rate.pause();
                c
            };
            if changed {
                (self.inner.on_progress)();
            }
            return if paused {
                Duration::from_secs(5)
            } else {
                decision.next_check.max(Duration::from_secs(5))
            };
        }

        if s.budget.reindex_idle_only && inputs.user_idle_ms < Governance::IDLE_DRAIN_MS {
            let changed = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let c = st.state != Some("waiting");
                st.state = Some("waiting");
                st.rate.pause();
                c
            };
            if changed {
                (self.inner.on_progress)();
            }
            return Duration::from_secs(30);
        }

        if !ocr_phase_done {
            return self.step_ocr(&store, &s, ocr_model.as_deref(), image_embedding, inputs, ct);
        }

        self.step_embed(&store, ct)
    }

    fn step_ocr(
        &self,
        store: &Arc<dyn ReindexStore>,
        s: &Settings,
        ocr_model: Option<&str>,
        image_embedding: bool,
        inputs: GovernanceInputs,
        ct: &CancelToken,
    ) -> Duration {
        let (Some(cur), Some(reader)) = (ocr_model.filter(|_| s.ocr.enabled), &self.inner.reader)
        else {
            {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.ocr_phase_done = true;
                st.phase = Some("embed");
            }
            (self.inner.on_progress)();
            return Duration::ZERO;
        };

        let batch = match self.stale_batch(store, cur, Self::OCR_BATCH_SIZE) {
            Ok(b) => b,
            Err(e) => {
                AgentLog::warn_err("reindex stale_ocr_batch", &e);
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.state = Some("waiting");
                st.rate.pause();
                return Self::TRANSIENT_BACKOFF;
            }
        };

        if batch.is_empty() {
            {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.ocr_phase_done = true;
                st.phase = Some("embed");
            }
            (self.inner.on_progress)();
            return Duration::ZERO;
        }

        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.phase = Some("ocr");
            st.state = Some("running");
        }

        let requeue_embedding = !embeds_screen_images(s, image_embedding);
        let red = RedactionOptions::from_privacy(&s.privacy);
        let idle = inputs.user_idle_ms >= Governance::IDLE_DRAIN_MS;

        for (idx, row) in batch.iter().enumerate() {
            if ct.is_cancelled() {
                return Duration::ZERO;
            }
            {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.active {
                    return Duration::ZERO;
                }
            }
            if reader.keyframe_waiting() {
                return Self::KEYFRAME_FIRST_RETRY;
            }
            if !reindex_allowed(&(self.inner.settings)(), br_integrity::is_release_build()) {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.fake_skip_logged {
                    st.fake_skip_logged = true;
                    AgentLog::info("reindex paused: fake inference is active");
                }
                st.state = Some("paused");
                st.rate.pause();
                drop(st);
                (self.inner.on_progress)();
                return Duration::from_secs(5);
            }

            let failed_rev = if row.unread { unread_failed_rev(cur) } else { cur.to_string() };
            if row.unread && self.is_suspect(&row.id) {
                match self.read_test_picture(reader, ct) {
                    Ok(true) => {
                        AgentLog::warn(&format!("reindex: {} cannot be read; it stays without text", row.id));
                        self.clear_suspect();
                        let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                        self.record_ocr_item();
                        continue;
                    }
                    Err(WorkerError::Cancelled) => return Duration::ZERO,
                    Err(ref e) if !e.model_loading() && (e.model_missing() || self.check_failed_too_often()) => {
                        AgentLog::info("reindex: text recognition does not work now, skipping OCR phase");
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.ocr_suspect = None;
                        st.ocr_phase_done = true;
                        st.phase = Some("embed");
                        drop(st);
                        (self.inner.on_progress)();
                        return Duration::ZERO;
                    }
                    _ => return self.wait_and_retry(),
                }
            }

            let thumb = match store.get_keyframe(&row.id) {
                Ok(Some(t)) => t,
                Ok(None) => {
                    let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                    self.record_ocr_item();
                    continue;
                }
                Err(e) if row.unread && store.picture_damaged(&row.id) => {
                    AgentLog::warn_err("reindex: the picture is damaged and stays as it is", &e);
                    self.skip_row(&row.id);
                    continue;
                }
                Err(e) => {
                    AgentLog::warn_err("reindex get_keyframe", &e);
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.state = Some("waiting");
                    st.rate.pause();
                    drop(st);
                    (self.inner.on_progress)();
                    return Self::TRANSIENT_BACKOFF;
                }
            };

            let mut thumb_bytes = thumb.bytes;
            let decoded = self.inner.decoder.decode_bgra(&thumb_bytes, &thumb.mime);
            // PRIVACY: Zeroize decrypted keyframe bytes immediately after decoding to BGRA.
            thumb_bytes.zeroize();
            let (mut bgra, w, h) = match decoded {
                Ok((b, w, h)) => (Zeroizing::new(b), w, h),
                Err(e) => {
                    AgentLog::debug(&format!(
                        "reindex decode failed for {} ({e}); marking ocr_rev",
                        row.id
                    ));
                    let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                    self.record_ocr_item();
                    continue;
                }
            };

            let ocr_res = reader.read_in(
                &bgra,
                w,
                h,
                w * 4,
                red.ner_wanted(),
                WorkerLane::Backlog,
                ct,
            );
            // PRIVACY: Zeroize decoded BGRA pixels as soon as worker OCR returns; a screen that was never read keeps them until its picture is redacted.
            if !row.unread || ocr_res.is_err() {
                bgra.zeroize();
            }
            match ocr_res {
                Ok(res) => {
                    if res.engine != "onnx" {
                        AgentLog::debug(&format!(
                            "reindex ocr got non-onnx engine ({}); backing off",
                            res.engine
                        ));
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.state = Some("waiting");
                        st.rate.pause();
                        drop(st);
                        (self.inner.on_progress)();
                        return Self::TRANSIENT_BACKOFF;
                    }
                    // PRIVACY: Fail closed when NER entity redaction is enabled but unavailable; never save unredacted OCR text.
                    if red.entities() && res.entities_missing {
                        AgentLog::debug("reindex ocr read without the NER detector; backing off");
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.state = Some("waiting");
                        st.rate.pause();
                        drop(st);
                        (self.inner.on_progress)();
                        return Self::TRANSIENT_BACKOFF;
                    }
                    // PRIVACY: Apply redaction to re-OCR text before writing it back into the encrypted store.
                    let redacted = Redactor::apply(&res.lines, &[], red, &row.title);
                    let mut picture_redacted = false;
                    // PRIVACY: a screen that was never read has its secrets in the picture too. Picture first, then text and mark, so a stop in between leaves it unread.
                    if row.unread {
                        if !self.redaction_is_still(red) {
                            return Duration::ZERO;
                        }
                        let picture = if red.any_text() && !redacted.boxes.is_empty() {
                            match redact_picture(&mut bgra, w, h, &redacted.boxes, s) {
                                Ok(p) => Some(p),
                                Err(e) => {
                                    AgentLog::warn_err("reindex: the redacted picture could not be encoded", &e);
                                    let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                                    self.record_ocr_item();
                                    continue;
                                }
                            }
                        } else {
                            None
                        };
                        bgra.zeroize();
                        if picture.is_some() || (red.any_text() && redacted.title != row.title) {
                            let p = picture.as_ref().map(|(bytes, mime, width, height)| RedactedPicture {
                                bytes,
                                mime,
                                width: *width,
                                height: *height,
                            });
                            // PRIVACY: a queued embedding job still holds the old picture.
                            if p.is_some() && let Some((before, _)) = self.picture_hooks() {
                                before(&row.id);
                            }
                            match store.redact_unread_capture(row.rid, &row.id, &redacted.title, p.as_ref()) {
                                Ok(PictureWrite::Stored) => {}
                                Ok(PictureWrite::Gone) => continue,
                                Ok(PictureWrite::Damaged) => {
                                    self.skip_row(&row.id);
                                    continue;
                                }
                                Err(e) => {
                                    AgentLog::warn_err("reindex redact_unread_capture", &e);
                                    return self.wait_and_retry();
                                }
                            }
                        }
                        if picture.is_some() && let Some((_, after)) = self.picture_hooks() {
                            after();
                        }
                        picture_redacted = picture.is_some();
                        if !self.redaction_is_still(red) {
                            return Duration::ZERO;
                        }
                    }
                    if let Err(e) = store.replace_capture_text(
                        row.rid,
                        &row.id,
                        &redacted.text,
                        cur,
                        requeue_embedding,
                    ).and_then(|()| {
                        store.set_text_places(row.rid, &row.id, &redacted.text, &redacted.places_on(w, h))
                    }) {
                        AgentLog::warn_err("reindex replace_capture_text", &e);
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.state = Some("waiting");
                        st.rate.pause();
                        drop(st);
                        (self.inner.on_progress)();
                        return Self::TRANSIENT_BACKOFF;
                    }
                    if requeue_embedding || picture_redacted {
                        (self.inner.on_queue_embeddings)();
                    }
                    self.record_ocr_item();
                }
                Err(WorkerError::Cancelled) => return Duration::ZERO,
                Err(ref e) if e.model_missing() => {
                    AgentLog::info("reindex: OCR model missing, skipping OCR phase");
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.ocr_phase_done = true;
                    st.phase = Some("embed");
                    drop(st);
                    (self.inner.on_progress)();
                    return Duration::ZERO;
                }
                Err(ref e) if is_transient_ocr_error(e) => {
                    AgentLog::debug(&format!("reindex ocr transient error: {}", e.message()));
                    let too_often = self.failed_too_often(&row.id, e);
                    if too_often && row.unread {
                        self.set_suspect(&row.id);
                    } else if too_often {
                        AgentLog::warn(&format!(
                            "reindex: {} could not be read again ({}); it keeps its old text",
                            row.id,
                            e.message()
                        ));
                        let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                        self.record_ocr_item();
                        continue;
                    }
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.state = Some("waiting");
                    st.rate.pause();
                    drop(st);
                    (self.inner.on_progress)();
                    return Self::TRANSIENT_BACKOFF;
                }
                Err(e) => {
                    AgentLog::debug(&format!(
                        "reindex ocr permanent error for {}: {}",
                        row.id,
                        e.message()
                    ));
                    let _ = store.mark_ocr_rev(row.rid, &row.id, &failed_rev);
                    self.record_ocr_item();
                }
            }

            let pace_ms = (self.inner.settings)().budget.reindex_pace_ms;
            if !idle && pace_ms > 0 && idx + 1 < batch.len() {
                self.wait_interruptible(Duration::from_millis(pace_ms), ct);
            }
        }

        Duration::ZERO
    }

    fn stale_ocr(&self, store: &Arc<dyn ReindexStore>, cur: &str) -> i64 {
        let skips = !self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).ocr_skip.is_empty();
        if skips {
            return self.stale_batch(store, cur, i32::MAX as usize).map_or(0, |b| b.len() as i64);
        }
        store.count_stale_ocr(cur).unwrap_or(0)
    }

    fn stale_batch(
        &self,
        store: &Arc<dyn ReindexStore>,
        cur: &str,
        limit: usize,
    ) -> Result<Vec<StaleOcrRow>, String> {
        let skip = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).ocr_skip.clone();
        let mut rows = store.stale_ocr_batch(cur, limit + skip.len())?;
        rows.retain(|r| !skip.contains(&r.id));
        rows.truncate(limit);
        Ok(rows)
    }

    fn skip_row(&self, id: &str) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ocr_skip
            .insert(id.to_string());
        self.record_ocr_item();
    }

    fn wait_and_retry(&self) -> Duration {
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.state = Some("waiting");
            st.rate.pause();
        }
        (self.inner.on_progress)();
        Self::TRANSIENT_BACKOFF
    }

    fn redaction_is_still(&self, red: RedactionOptions) -> bool {
        let now = (self.inner.settings)();
        now.ocr.enabled && RedactionOptions::from_privacy(&now.privacy) == red
    }

    fn picture_hooks(&self) -> Option<(PictureFn, Callback)> {
        self.inner.on_picture.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn is_suspect(&self, id: &str) -> bool {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).ocr_suspect.as_deref() == Some(id)
    }

    fn set_suspect(&self, id: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ocr_suspect = Some(id.to_string());
        st.ocr_check_fails = 0;
    }

    fn clear_suspect(&self) {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).ocr_suspect = None;
    }

    fn check_failed_too_often(&self) -> bool {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ocr_check_fails += 1;
        st.ocr_check_fails >= EmbeddingScheduler::MAX_TRANSIENT_ATTEMPTS
    }

    // PRIVACY: the test picture holds one word; an empty one would pass although reading itself is broken, and every unread screen would be written off.
    fn read_test_picture(
        &self,
        reader: &Arc<dyn KeyframeReader>,
        ct: &CancelToken,
    ) -> Result<bool, WorkerError> {
        let (picture, w, h) = ImageCodec::decode_bgra(include_bytes!("ocr_check.png"), "image/png")
            .map_err(WorkerError::Reply)?;
        let r = reader
            .read_in(
                &picture,
                w,
                h,
                w * 4,
                false,
                WorkerLane::Backlog,
                ct,
            )?;
        if r.lines.is_empty() {
            return Err(WorkerError::Reply("the test picture was read without its text".to_string()));
        }
        Ok(r.engine == "onnx")
    }

    fn failed_too_often(&self, id: &str, err: &WorkerError) -> bool {
        let limit = if EmbeddingScheduler::is_crash(err) {
            EmbeddingScheduler::MAX_CRASH_ATTEMPTS
        } else if matches!(err, WorkerError::Reply(_)) && !err.model_loading() {
            EmbeddingScheduler::MAX_TRANSIENT_ATTEMPTS
        } else {
            return false;
        };
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = st.ocr_attempts.entry(id.to_string()).or_insert(0);
        *n += 1;
        if *n < limit {
            return false;
        }
        st.ocr_attempts.remove(id);
        true
    }

    fn record_ocr_item(&self) {
        let now_ms = (self.inner.clock)();
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.ocr_done += 1;
            st.done += 1;
            if st.done > st.total {
                st.total = st.done;
            }
            st.rate.on_running_tick(now_ms, 1);
        }
        (self.inner.on_progress)();
    }

    fn step_embed(&self, store: &Arc<dyn ReindexStore>, _ct: &CancelToken) -> Duration {
        let already_queued = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.phase = Some("embed");
            st.state = Some("running");
            st.embed_queued
        };
        if !already_queued {
            match store.queue_stale_vectors() {
                Ok(n) => {
                    AgentLog::info(&format!("reindex queued {n} stale vectors for embedding"));
                    {
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.embed_queued = true;
                    }
                    (self.inner.on_queue_embeddings)();
                }
                Err(e) => {
                    AgentLog::warn_err("reindex queue_stale_vectors", &e);
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.state = Some("waiting");
                    st.rate.pause();
                    drop(st);
                    (self.inner.on_progress)();
                    return Self::TRANSIENT_BACKOFF;
                }
            }
        }

        let remaining = match store.pending_embedding_count() {
            Ok(n) => n,
            Err(e) => {
                AgentLog::warn_err("reindex pending_embedding_count", &e);
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.state = Some("waiting");
                st.rate.pause();
                drop(st);
                (self.inner.on_progress)();
                return Self::TRANSIENT_BACKOFF;
            }
        };
        if remaining == 0 {
            let left = store.waiting_embedding_count().unwrap_or(0);
            if left > 0 {
                AgentLog::warn(&format!(
                    "reindex done, {left} captures still wait because their images cannot be read"
                ));
            }
            let _ = store.set_meta(META_REINDEX_ACTIVE, None);
            {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active = false;
                st.phase = None;
                st.state = None;
                st.total = 0;
                st.done = 0;
                st.ocr_done = 0;
                st.ocr_phase_done = false;
                st.embed_queued = false;
                st.offer_ocr = 0;
                st.offer_embed = 0;
                st.offers_dirty = true;
                st.rate.reset();
            }
            AgentLog::info("reindex complete");
            (self.inner.on_progress)();
            return Duration::from_secs(30);
        }

        let now_ms = (self.inner.clock)();
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let target_total = st.ocr_done + remaining;
            if target_total > st.total {
                st.total = target_total;
            }
            let new_done = (st.total - remaining).max(st.done);
            let delta = new_done - st.done;
            st.done = new_done;
            st.rate.on_running_tick(now_ms, delta);
        }
        (self.inner.on_progress)();
        Self::EMBED_POLL_DELAY
    }
}

impl Drop for ReindexRunner {
    fn drop(&mut self) {
        self.shutdown();
    }
}
