// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Drains `take_pending_embeddings` into the worker under governance (`EmbeddingScheduler.cs`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_contracts::{
    CaptureKind, EmbeddingInfo, IndexQueueStatus, NsfwScores, PendingJob, Settings, WorkerHello,
};
use br_core::store::encrypted_store::SetAsideRow;
use br_core::{CancelSource, CancelToken, EncryptedStore, StoreError};
use zeroize::Zeroize;

use crate::native::tick_count64;
use crate::scheduling::governance::{Governance, GovernanceInputs};
use crate::scheduling::reindex::RateTracker;
use crate::seams::{ImageDecoder, UnavailableImageDecoder, commonly_decodable};
use crate::util::AgentLog;
use crate::worker::{WorkerClient, WorkerError, WorkerLane};

pub type JobDoneFn = Arc<dyn Fn(&str) + Send + Sync>;

pub trait EmbeddingStore: Send + Sync {
    fn store_identity(&self) -> usize;
    fn ensure_embedding_space(&self, info: &EmbeddingInfo) -> Result<(), String>;
    fn ensure_own_space(&self, info: &EmbeddingInfo, _version: i32) -> Result<EmbeddingInfo, StoreError> {
        self.ensure_embedding_space(info).map(|()| info.clone()).map_err(StoreError::InvalidArgument)
    }
    fn take_pending_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, String>;
    fn take_new_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, String> {
        self.take_pending_embeddings(max)
    }
    fn set_embedding(
        &self,
        id: &str,
        vector: &[f32],
        space: &EmbeddingInfo,
    ) -> Result<(), StoreError>;
    fn fail_embedding(&self, id: &str, reason: &str) -> Result<(), String>;
    fn settle_without_vector(&self, id: &str) -> Result<(), StoreError>;
    fn drop_capture(&self, id: &str, reason: &str) -> Result<(), StoreError>;
    fn settle_given_up(&self, id: &str) -> Result<(), StoreError>;
    fn set_aside_unchecked(&self, id: &str, reason: &str) -> Result<(), StoreError>;
    fn requeue_set_aside(
        &self,
        before: Option<(i64, i64)>,
        max: usize,
    ) -> Result<Vec<SetAsideRow>, StoreError>;
    fn needs_recheck(&self, _id: &str) -> bool {
        false
    }
    fn recheck_done(&self, _id: &str) -> Result<(), StoreError> {
        Ok(())
    }
    fn recheck_flagged(&self, _id: &str) -> Result<(), StoreError> {
        Ok(())
    }
}

impl EmbeddingStore for EncryptedStore {
    fn store_identity(&self) -> usize {
        (self as *const EncryptedStore) as usize
    }

    fn ensure_embedding_space(&self, info: &EmbeddingInfo) -> Result<(), String> {
        self.ensure_embedding_space(info).map_err(|e| e.to_string())
    }

    fn ensure_own_space(&self, info: &EmbeddingInfo, version: i32) -> Result<EmbeddingInfo, StoreError> {
        self.ensure_own_space(info, version)
    }

    fn take_pending_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, String> {
        self.take_pending_embeddings(max).map_err(|e| e.to_string())
    }

    fn take_new_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, String> {
        self.take_new_embeddings(max).map_err(|e| e.to_string())
    }

    fn set_embedding(
        &self,
        id: &str,
        vector: &[f32],
        space: &EmbeddingInfo,
    ) -> Result<(), StoreError> {
        self.set_embedding(id, vector, space)
    }

    fn fail_embedding(&self, id: &str, reason: &str) -> Result<(), String> {
        self.fail_embedding(id, reason).map_err(|e| e.to_string())
    }

    fn settle_without_vector(&self, id: &str) -> Result<(), StoreError> {
        self.settle_without_vector(id)
    }

    fn drop_capture(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        self.drop_capture(id, reason)
    }

    fn settle_given_up(&self, id: &str) -> Result<(), StoreError> {
        self.settle_given_up(id)
    }

    fn set_aside_unchecked(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        self.set_aside_unchecked(id, reason)
    }

    fn requeue_set_aside(
        &self,
        before: Option<(i64, i64)>,
        max: usize,
    ) -> Result<Vec<SetAsideRow>, StoreError> {
        self.requeue_set_aside(before, max)
    }

    fn needs_recheck(&self, id: &str) -> bool {
        self.needs_recheck(id)
    }

    fn recheck_done(&self, id: &str) -> Result<(), StoreError> {
        self.redo_done(id, br_core::store::encrypted_store::redo::REDO_CHECK)
    }

    fn recheck_flagged(&self, id: &str) -> Result<(), StoreError> {
        self.recheck_flagged(id)
    }
}

struct QueueState {
    queue: VecDeque<PendingJob>,
    in_flight: Option<String>,
    in_flight_dropped: bool,
}

struct WakeState {
    signaled: bool,
    fresh: bool,
    hello_seq: i64,
    step_hello_seq: i64,
    backing_off: bool,
}

struct AsideState {
    due: i64,
    wait: Duration,
    working: bool,
    saved: bool,
    crashes: u32,
    before: Option<(i64, i64)>,
    ids: HashSet<String>,
}

struct SpaceState {
    space: Option<EmbeddingInfo>,
    space_store_id: Option<usize>,
    index_version: Option<i32>,
    label: Option<EmbeddingInfo>,
    refused: Option<String>,
    unfit: bool,
}

type StoreProvider = Arc<dyn Fn() -> Option<Arc<dyn EmbeddingStore>> + Send + Sync>;
type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
type ProbeProvider = Arc<dyn Fn() -> GovernanceInputs + Send + Sync>;
type PausedProvider = Arc<dyn Fn() -> bool + Send + Sync>;
type IndexDimProvider = Arc<dyn Fn() -> i32 + Send + Sync>;

struct SchedulerInner {
    store: StoreProvider,
    settings: SettingsProvider,
    worker: Arc<WorkerClient>,
    probe: ProbeProvider,
    paused: PausedProvider,
    index_dim: Option<IndexDimProvider>,
    decoder: Arc<dyn ImageDecoder>,
    qstate: Mutex<QueueState>,
    wake: Mutex<WakeState>,
    wake_cv: Condvar,
    space: Mutex<SpaceState>,
    attempts: Mutex<HashMap<String, i32>>,
    check_only: Mutex<HashSet<String>>,
    aside: Mutex<AsideState>,
    store_failures: AtomicU32,
    dim_restart_ticks: AtomicI64,
    space_refused_logged: AtomicBool,
    last_decision: Mutex<String>,
    processed: AtomicUsize,
    dropped: AtomicUsize,
    cts: CancelSource,
    hello_listener_id: AtomicI64,
    image_embedding: AtomicBool,
    behind: AtomicBool,
    takes: AtomicI64,
    takes_behind: AtomicI64,
    near_dup_text: AtomicI64,
    on_space_ensured: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    on_job_done: Mutex<Option<JobDoneFn>>,
    rate: Mutex<RateTracker>,
}

pub struct EmbeddingScheduler {
    inner: Arc<SchedulerInner>,
    loop_thread: Mutex<Option<JoinHandle<()>>>,
}

impl EmbeddingScheduler {
    pub const MAX_TRANSIENT_ATTEMPTS: i32 = 5;
    pub const MAX_CRASH_ATTEMPTS: i32 = 3;
    pub const MODEL_LOADING_RETRY: Duration = Duration::from_secs(15);
    pub const TAKE_BATCH: usize = 8;
    pub const MAX_QUEUED: usize = 32;
    pub const STORE_RETRY: Duration = Duration::from_secs(5);
    pub const STORE_RETRY_MAX: Duration = Duration::from_secs(60);
    pub const ASIDE_RETRY: Duration = Duration::from_secs(3600);
    pub const ASIDE_RETRY_MAX: Duration = Duration::from_secs(24 * 3600);
    pub const ASIDE_BATCH: usize = 4;
    pub const KEYFRAME_FIRST_RETRY: Duration = Duration::from_millis(300);

    pub fn new(
        store: StoreProvider,
        settings: SettingsProvider,
        worker: Arc<WorkerClient>,
        probe: ProbeProvider,
        paused: PausedProvider,
        index_dim: Option<IndexDimProvider>,
    ) -> Arc<Self> {
        Self::with_decoder(
            store,
            settings,
            worker,
            probe,
            paused,
            index_dim,
            Arc::new(UnavailableImageDecoder),
        )
    }

    pub fn with_decoder(
        store: StoreProvider,
        settings: SettingsProvider,
        worker: Arc<WorkerClient>,
        probe: ProbeProvider,
        paused: PausedProvider,
        index_dim: Option<IndexDimProvider>,
        decoder: Arc<dyn ImageDecoder>,
    ) -> Arc<Self> {
        let inner = Arc::new(SchedulerInner {
            store,
            settings,
            worker: worker.clone(),
            probe,
            paused,
            index_dim,
            decoder,
            qstate: Mutex::new(QueueState {
                queue: VecDeque::new(),
                in_flight: None,
                in_flight_dropped: false,
            }),
            wake: Mutex::new(WakeState {
                signaled: false,
                fresh: false,
                hello_seq: 0,
                step_hello_seq: 0,
                backing_off: false,
            }),
            wake_cv: Condvar::new(),
            space: Mutex::new(SpaceState {
                space: None,
                space_store_id: None,
                index_version: None,
                label: None,
                refused: None,
                unfit: false,
            }),
            attempts: Mutex::new(HashMap::new()),
            check_only: Mutex::new(HashSet::new()),
            aside: Mutex::new(AsideState {
                due: i64::MIN,
                wait: Self::ASIDE_RETRY,
                working: false,
                saved: false,
                crashes: 0,
                before: None,
                ids: HashSet::new(),
            }),
            store_failures: AtomicU32::new(0),
            dim_restart_ticks: AtomicI64::new(i64::MIN / 2),
            space_refused_logged: AtomicBool::new(false),
            last_decision: Mutex::new("idle".to_string()),
            processed: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
            cts: CancelSource::new(),
            hello_listener_id: AtomicI64::new(0),
            image_embedding: AtomicBool::new(true),
            behind: AtomicBool::new(false),
            takes: AtomicI64::new(0),
            takes_behind: AtomicI64::new(0),
            near_dup_text: AtomicI64::new(0),
            on_space_ensured: Mutex::new(None),
            on_job_done: Mutex::new(None),
            rate: Mutex::new(RateTracker::default()),
        });

        let sched = Arc::new(Self {
            inner: inner.clone(),
            loop_thread: Mutex::new(None),
        });

        let weak = Arc::downgrade(&sched);
        let lid = worker.supervisor().on_hello_received(Arc::new(move |h| {
            if let Some(s) = weak.upgrade() {
                s.on_hello(h);
            }
        }));
        inner.hello_listener_id.store(lid as i64, Ordering::Release);
        if let Some(h) = worker.supervisor().hello() {
            sched.on_hello(&h);
        }
        sched
    }

    pub fn last_decision(&self) -> String {
        self.inner
            .last_decision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn processed(&self) -> usize {
        self.inner.processed.load(Ordering::Acquire)
    }

    pub fn jobs_per_min(&self) -> Option<f64> {
        self.inner
            .rate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rate()
            .map(|r| r * 60.0)
    }

    #[doc(hidden)]
    pub fn record_jobs_done_at(&self, now_ms: i64, n: i64) {
        self.inner
            .rate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_running_tick(now_ms, n);
    }

    pub fn dropped(&self) -> usize {
        self.inner.dropped.load(Ordering::Acquire)
    }

    pub fn queued(&self) -> usize {
        self.inner
            .qstate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .len()
    }

    pub fn queued_bytes(&self) -> usize {
        self.inner
            .qstate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .iter()
            .map(|j| {
                j.image.as_ref().map_or(0, Vec::len) + j.text.as_ref().map_or(0, String::len)
            })
            .sum()
    }

    pub fn attempts(&self, id: &str) -> i32 {
        *self
            .inner
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .unwrap_or(&0)
    }

    pub fn is_transient(err: &WorkerError) -> bool {
        matches!(err, WorkerError::Reply(m) if m.starts_with("Device failed:") || m.starts_with("Internal error."))
    }

    pub fn is_crash(err: &WorkerError) -> bool {
        matches!(err, WorkerError::Transport(m) if m.starts_with("Worker pipe closed"))
    }

    pub fn start(self: &Arc<Self>) {
        let mut slot = self.loop_thread.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let me = self.clone();
        *slot = thread::Builder::new()
            .name("BetterRecall.EmbeddingScheduler".to_string())
            .spawn(move || me.run_loop())
            .ok();
    }

    pub fn signal(&self) {
        let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        if !w.backing_off {
            w.signaled = true;
            self.inner.wake_cv.notify_one();
        }
    }

    pub fn signal_fresh(&self) {
        let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
        w.fresh = true;
        if !w.backing_off {
            w.signaled = true;
            self.inner.wake_cv.notify_one();
        }
    }

    // PRIVACY: Zeroizes every queued image buffer and flags in_flight_dropped so purged or locked captures leave RAM and cannot be requeued.
    pub fn clear(&self) {
        {
            let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
            for j in q.queue.iter_mut() {
                if let Some(ref mut img) = j.image {
                    img.zeroize();
                }
            }
            q.queue.clear();
            if q.in_flight.is_some() {
                q.in_flight_dropped = true;
            }
        }
        self.inner
            .check_only
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.inner
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn remove(&self, ids: &HashSet<String>) -> usize {
        self.remove_inner(ids, None)
    }

    pub fn remove_for_test(&self, ids: &HashSet<String>) -> (usize, Vec<PendingJob>) {
        let mut removed = Vec::new();
        let count = self.remove_inner(ids, Some(&mut removed));
        (count, removed)
    }

    pub fn queued_jobs_for_test(&self) -> Vec<PendingJob> {
        let q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
        q.queue.iter().cloned().collect()
    }

    // PRIVACY: Zeroizes purged queued images and marks in_flight_dropped if a purged ID is currently being embedded.
    fn remove_inner(
        &self,
        ids: &HashSet<String>,
        mut out_removed: Option<&mut Vec<PendingJob>>,
    ) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
        let before = q.queue.len();
        let mut keep = VecDeque::with_capacity(before);
        while let Some(mut j) = q.queue.pop_front() {
            if ids.contains(&j.id) {
                if let Some(ref mut img) = j.image {
                    img.zeroize();
                }
                if let Some(ref mut out) = out_removed {
                    out.push(j);
                }
            } else {
                keep.push_back(j);
            }
        }
        q.queue = keep;
        if let Some(ref f) = q.in_flight
            && ids.contains(f)
        {
            q.in_flight_dropped = true;
        }
        before - q.queue.len()
    }

    pub fn enqueue_for_test(&self, jobs: impl IntoIterator<Item = PendingJob>) {
        let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
        q.queue.extend(jobs);
    }

    pub fn set_on_space_ensured(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self
            .inner
            .on_space_ensured
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn set_on_job_done(&self, cb: JobDoneFn) {
        *self.inner.on_job_done.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    fn embeds_image(&self, job: &PendingJob, s: &Settings) -> bool {
        job.kind != CaptureKind::Audio
            && br_contracts::edition::is_on(
                br_contracts::Feature::ImageSearch,
                br_contracts::Edition::parse(&s.inference.edition),
                0,
            )
            && self.inner.image_embedding.load(Ordering::Acquire)
            && !(job.near_dup && self.inner.behind.load(Ordering::Acquire))
    }

    fn set_decision(&self, d: &str) {
        if !matches!(d, "ok" | "idle-drain" | "keyframe-first") {
            self.inner.rate.lock().unwrap_or_else(|e| e.into_inner()).pause();
        }
        *self
            .inner
            .last_decision
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = d.to_string();
    }

    fn on_hello(&self, h: &WorkerHello) {
        let images = h.image_embedding != Some(false);
        if self.inner.image_embedding.swap(images, Ordering::AcqRel) != images {
            AgentLog::info(if images {
                "embedding: screens by their image"
            } else {
                "embedding: screens by their OCR text (laptop mode keeps image models off this PC)"
            });
        }
        if h.model.is_empty() || h.revision.is_empty() {
            let missing = h.missing.join(",");
            AgentLog::warn(&format!(
                "worker has no embedder (device {}, missing [{missing}]); embedding space kept",
                h.device
            ));
            return;
        }
        if let Some(ref dim_fn) = self.inner.index_dim {
            let want = dim_fn();
            if h.dim != want {
                AgentLog::warn(&format!(
                    "worker embeds at dim {}, not index.dim {want}; embedding space kept",
                    h.dim
                ));
                let now = tick_count64();
                let prev = self.inner.dim_restart_ticks.load(Ordering::Acquire);
                if now.saturating_sub(prev) > 600_000 {
                    self.inner.dim_restart_ticks.store(now, Ordering::Release);
                    self.inner.worker.supervisor().request_restart("index.dim");
                }
                return;
            }
        }
        {
            let s = (self.inner.settings)();
            let text_only = !images
                || !br_contracts::edition::is_on(
                    br_contracts::Feature::ImageSearch,
                    br_contracts::Edition::parse(&s.inference.edition),
                    0,
                );
            let mut sp = self.inner.space.lock().unwrap_or_else(|e| e.into_inner());
            let info = EmbeddingInfo {
                model_id: h.model.clone(),
                revision: h.revision.clone(),
                dim: h.dim,
                text_revision: h.text_revision.clone(),
                text_only,
            };
            let index_version = br_contracts::embedding_models::index_version_of(&h.model, h.index_version);
            if sp.space.as_ref() != Some(&info) || sp.index_version != index_version {
                sp.space = Some(info);
                sp.index_version = index_version;
                sp.space_store_id = None;
                sp.label = None;
                sp.refused = None;
                sp.unfit = false;
                self.aside_due_now();
            }
        }
        self.inner
            .space_refused_logged
            .store(false, Ordering::Release);
        {
            let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
            w.hello_seq += 1;
            w.backing_off = false;
            w.signaled = true;
            self.inner.wake_cv.notify_one();
        }
    }

    fn ensure_space(&self, store: &Arc<dyn EmbeddingStore>) {
        let mut sp = self.inner.space.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref info) = sp.space else { return };
        let id = store.store_identity();
        if sp.space_store_id == Some(id) {
            return;
        }
        let mut unfit = false;
        let entered = match sp.index_version {
            Some(v) => store.ensure_own_space(info, v).map_err(|e| {
                unfit = matches!(e, StoreError::IndexModel { .. });
                e.to_string()
            }),
            None => store.ensure_embedding_space(info).map(|()| info.clone()),
        };
        sp.unfit = unfit;
        match entered {
            Ok(label) => {
                sp.space_store_id = Some(id);
                sp.label = Some(label);
                sp.refused = None;
                // LOCK: Drop space before invoking on_space_ensured so callbacks cannot deadlock on scheduler locks.
                drop(sp);
                if let Some(cb) = self
                    .inner
                    .on_space_ensured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    cb();
                }
            }
            Err(e) => {
                sp.label = None;
                if sp.refused.as_ref() != Some(&e) {
                    AgentLog::warn_err("EnsureEmbeddingSpace", &e);
                    sp.refused = Some(e);
                }
            }
        }
    }

    pub fn search_model_unfit(&self) -> bool {
        self.inner.space.lock().unwrap_or_else(|e| e.into_inner()).unfit
    }

    fn own_model_refused(&self) -> bool {
        let sp = self.inner.space.lock().unwrap_or_else(|e| e.into_inner());
        sp.index_version.is_some() && sp.label.is_none()
    }

    fn has_accepted_space(&self) -> bool {
        self.inner
            .space
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .space
            .is_some()
    }

    fn note_attempt(&self, id: &str) -> i32 {
        let mut a = self.inner.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let n = a.get(id).copied().unwrap_or(0) + 1;
        a.insert(id.to_string(), n);
        n
    }

    fn settled(&self, id: &str) {
        self.record_jobs_done_at(tick_count64(), 1);
        self.inner
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        self.inner
            .check_only
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        self.aside().ids.remove(id);
    }

    fn aside(&self) -> std::sync::MutexGuard<'_, AsideState> {
        self.inner.aside.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[doc(hidden)]
    pub fn aside_due_now(&self) {
        let mut a = self.aside();
        a.due = i64::MIN;
        a.wait = Self::ASIDE_RETRY;
        a.saved = false;
        a.crashes = 0;
    }

    fn vector_saved(&self) {
        let mut a = self.aside();
        a.saved = true;
        a.crashes = 0;
    }

    fn aside_crashed(&self, id: &str) {
        let mut a = self.aside();
        if a.ids.contains(id) {
            a.crashes += 1;
        }
    }

    fn aside_worked(&self, id: &str) {
        let mut a = self.aside();
        if a.ids.contains(id) {
            a.due = i64::MIN;
            a.wait = Self::ASIDE_RETRY;
            a.working = true;
        }
    }

    fn aside_failed(&self, id: &str) {
        let now = tick_count64();
        let mut a = self.aside();
        if a.ids.contains(id) {
            a.working = false;
            a.due = now + a.wait.as_millis() as i64;
            a.wait = (a.wait * 2).min(Self::ASIDE_RETRY_MAX);
        } else {
            a.due = a.due.min(now + Self::ASIDE_RETRY.as_millis() as i64);
        }
    }

    fn retry_set_aside(&self, store: &Arc<dyn EmbeddingStore>) -> bool {
        let now = tick_count64();
        let (before, max) = {
            let a = self.aside();
            if now < a.due {
                return false;
            }
            (a.before, if a.working { Self::ASIDE_BATCH } else { 1 })
        };
        let rows = match store.requeue_set_aside(before, max) {
            Ok(rows) => rows,
            Err(e) => {
                AgentLog::warn_err("captures set aside", &e.to_string());
                Vec::new()
            }
        };
        let mut a = self.aside();
        a.before = rows.last().map(|r| r.at);
        a.due = now + a.wait.as_millis() as i64;
        if rows.is_empty() {
            a.working = false;
            return false;
        }
        AgentLog::info(&format!("{} capture(s) set aside earlier are tried again", rows.len()));
        a.ids.extend(rows.into_iter().map(|r| r.id));
        true
    }

    fn mark_retried(&self, jobs: &mut [PendingJob]) -> usize {
        let a = self.aside();
        if a.ids.is_empty() {
            return 0;
        }
        let mut attempts = self.inner.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let check_only = a.crashes >= if a.saved { 2 } else { 1 };
        let mut n = 0;
        for j in jobs.iter_mut().filter(|j| a.ids.contains(&j.id)) {
            j.fresh = false;
            attempts
                .entry(j.id.clone())
                .or_insert(Self::MAX_CRASH_ATTEMPTS - 1);
            if check_only {
                self.inner
                    .check_only
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(j.id.clone());
            }
            n += 1;
        }
        n
    }

    fn is_check_only(&self, id: &str) -> bool {
        self.inner
            .check_only
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    // PRIVACY: only a hidden screen is checked. One the user can already see gets a new vector without the filter, so another edition, model or start never deletes history; a hidden one never gets visible without its check. A visible one is checked again only when the device that checked it answered wrong, and then it stays where it is.
    fn needs_check(&self, job: &PendingJob, s: &Settings) -> bool {
        s.privacy.nsfw_filter && job.kind != CaptureKind::Audio && (self.is_hidden(job) || self.rechecks(job))
    }

    fn rechecks(&self, job: &PendingJob) -> bool {
        (self.inner.store)().is_some_and(|st| st.needs_recheck(&job.id))
    }

    // PRIVACY: a screen is checked only before it gets visible, so a filter turned on or made stricter while the worker had it counts for it too.
    fn stricter_now(&self, job: &PendingJob, s: &Settings) -> Option<Settings> {
        let now = (self.inner.settings)();
        let (a, b) = (&s.privacy, &now.privacy);
        (self.needs_check(job, &now) && (!a.nsfw_filter || b.nsfw_threshold < a.nsfw_threshold || b.nsfw_level != a.nsfw_level)).then_some(now)
    }

    fn is_hidden(&self, job: &PendingJob) -> bool {
        job.fresh || self.aside().ids.contains(&job.id)
    }

    // PRIVACY: a capture whose AI step failed becomes visible only after the sensitive-image check alone passed it, or with the filter off; without a check it stays hidden and is tried again later.
    fn give_up(
        &self,
        store: &Arc<dyn EmbeddingStore>,
        mut job: PendingJob,
        why: &str,
    ) -> Option<Duration> {
        if !self.is_hidden(&job) {
            self.settled(&job.id);
            let _ = store.fail_embedding(&job.id, why);
            self.finish_in_flight(&mut job, false);
            return None;
        }
        let unchecked = self.needs_check(&job, &(self.inner.settings)());
        if unchecked && !self.is_check_only(&job.id) {
            self.inner
                .check_only
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(job.id.clone());
            let _ = self.requeue(job);
            return None;
        }
        if !unchecked {
            match store.settle_given_up(&job.id) {
                Ok(()) => {
                    self.aside_worked(&job.id);
                    self.settled(&job.id);
                    self.finish_in_flight(&mut job, false);
                    return None;
                }
                Err(e) if e.is_temporary() => return Some(self.store_error(job, &e.to_string())),
                Err(e) => AgentLog::warn_err(&format!("embedding job {}", job.id), &e.to_string()),
            }
        }
        if let Err(e) = store.set_aside_unchecked(&job.id, why) {
            AgentLog::warn_err(&format!("embedding job {}", job.id), &e.to_string());
        }
        self.aside_failed(&job.id);
        self.settled(&job.id);
        self.finish_in_flight(&mut job, false);
        None
    }

    fn store_error(&self, mut job: PendingJob, msg: &str) -> Duration {
        let n = self.inner.store_failures.fetch_add(1, Ordering::AcqRel);
        AgentLog::warn(&format!(
            "embedding {}: {msg} (kept in the store, will retry)",
            job.id
        ));
        self.finish_in_flight(&mut job, false);
        self.set_decision("store-error");
        (Self::STORE_RETRY * (1u32 << n.min(4))).min(Self::STORE_RETRY_MAX)
    }

    fn is_backoff_decision(d: &str) -> bool {
        matches!(
            d,
            "battery"
                | "fullscreen"
                | "cpu"
                | "gpu"
                | "gpu-wait"
                | "model-missing"
                | br_contracts::FILTER_MODEL_MISSING
                | "space-refused"
                | "worker-error"
                | "poison-job"
                | "worker-unavailable"
                | "store-error"
        )
    }

    fn run_loop(&self) {
        let ct = self.inner.cts.token();
        while !ct.is_cancelled() {
            {
                let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
                w.step_hello_seq = w.hello_seq;
                w.backing_off = false;
                w.signaled = false;
            }
            let wait = self.step(&ct);
            if ct.is_cancelled() {
                break;
            }
            if !wait.is_zero() {
                let mut wake_now = false;
                {
                    let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
                    let dec = self.last_decision();
                    if Self::is_backoff_decision(&dec) {
                        if w.hello_seq != w.step_hello_seq {
                            wake_now = true;
                        } else {
                            w.backing_off = true;
                            w.signaled = false;
                        }
                    }
                }
                if !wake_now {
                    let w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
                    if !w.signaled && !ct.is_cancelled() {
                        let _ = self
                            .inner
                            .wake_cv
                            .wait_timeout_while(w, wait, |w| !w.signaled && !ct.is_cancelled());
                    }
                }
            }
        }
    }

    pub fn step(&self, ct: &CancelToken) -> Duration {
        let store = (self.inner.store)();
        let Some(store) = store else {
            self.set_decision("no-store");
            return Duration::from_secs(5);
        };
        if (self.inner.paused)() {
            if self.own_model_refused() {
                self.ensure_space(&store);
            }
            self.set_decision("paused");
            return Duration::from_secs(5);
        }
        self.ensure_space(&store);
        let s = (self.inner.settings)();
        let have_work = !self
            .inner
            .qstate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .is_empty();
        let fresh_signal = std::mem::take(
            &mut self
                .inner
                .wake
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fresh,
        );
        let fake = br_contracts::developer::effective_fake_inference(
            &s,
            br_integrity::is_release_build(),
        );
        let take = |n: usize| {
            if fake {
                store.take_new_embeddings(n)
            } else {
                store.take_pending_embeddings(n)
            }
        };
        if !have_work {
            let batch = Self::TAKE_BATCH.min(Self::MAX_QUEUED);
            let mut taken = take(batch);
            let mut tried = false;
            if !fake
                && taken.as_ref().is_ok_and(Vec::is_empty)
                && self.retry_set_aside(&store)
            {
                tried = true;
                taken = take(batch);
            }
            let mut jobs = match taken {
                Ok(j) => j,
                Err(e) => {
                    AgentLog::warn_err("TakePendingEmbeddings", &e);
                    return Duration::from_secs(10);
                }
            };
            if self.mark_retried(&mut jobs) == 0 && tried {
                self.aside().due = i64::MIN;
            }
            if jobs.is_empty() {
                self.set_behind(false);
                self.set_decision("empty");
                return Duration::from_secs(30);
            }
            self.set_behind(jobs.len() >= batch);
            let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
            q.queue.extend(jobs);
        } else if fresh_signal && !self.queue_has_fresh() {
            let room = Self::MAX_QUEUED.saturating_sub(self.queued());
            let n = Self::TAKE_BATCH.min(room);
            if n > 0 {
                match store.take_new_embeddings(n) {
                    Ok(mut jobs) => {
                        self.mark_retried(&mut jobs);
                        self.set_behind(jobs.iter().filter(|j| j.fresh).count() >= n);
                        self.enqueue_fresh_first(jobs);
                    }
                    Err(e) => AgentLog::warn_err("TakePendingEmbeddings", &e),
                }
            } else {
                self.set_behind(true);
            }
        }

        let inputs = (self.inner.probe)();
        let decision = Governance::decide(inputs, &s.governance, &s.capture, &s.budget);
        self.set_decision(decision.reason);
        if !decision.run {
            return decision.next_check;
        }

        if !self.has_accepted_space() {
            if let Err(e) = self.inner.worker.prewarm(ct) {
                if ct.is_cancelled() {
                    return Duration::ZERO;
                }
                AgentLog::debug(&format!("scheduler deferred: {}", e.message()));
                self.set_decision("worker-unavailable");
                return Duration::from_secs(15);
            }
            self.ensure_space(&store);
            let has_space = self.has_accepted_space();
            {
                let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
                w.step_hello_seq = w.hello_seq;
            }
            if !has_space {
                if !self
                    .inner
                    .space_refused_logged
                    .swap(true, Ordering::AcqRel)
                {
                    AgentLog::warn("indexing waits: no embedding space accepted yet");
                }
                self.set_decision("space-refused");
                return Duration::from_secs(60);
            }
        } else {
            let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
            w.step_hello_seq = w.hello_seq;
        }
        if self.own_model_refused() {
            self.set_decision("space-refused");
            return Duration::from_secs(60);
        }

        for _ in 0..decision.batch_size {
            let mut job = {
                let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
                if q.queue.front().is_some_and(|j| !j.fresh)
                    && self.inner.worker.keyframe_waiting()
                    && !self.inner.worker.parallel_lanes()
                {
                        drop(q);
                        self.set_decision("keyframe-first");
                        return Self::KEYFRAME_FIRST_RETRY;
                    }
                let Some(j) = q.queue.pop_front() else {
                    break;
                };
                q.in_flight = Some(j.id.clone());
                q.in_flight_dropped = false;
                j
            };

            // LOCK: qstate is released before worker and store calls; in_flight_dropped fences against concurrent purge or clear.
            if self.dropped_in_flight(&job.id) {
                self.finish_in_flight(&mut job, false);
                continue;
            }

            let s = (self.inner.settings)();
            let recheck = self.rechecks(&job);
            let mut outcome = self.process_job(&store, &job, &s, ct);
            if recheck && outcome.is_ok() {
                outcome = store.recheck_done(&job.id).map_err(JobErr::store);
            }
            match outcome {
                Ok(()) => {
                    self.aside_worked(&job.id);
                    self.settled(&job.id);
                    self.finish_in_flight(&mut job, false);
                }
                Err(JobErr::SpaceRefused(msg)) => {
                    let requeued = self.requeue(job);
                    if !self
                        .inner
                        .space_refused_logged
                        .swap(true, Ordering::AcqRel)
                    {
                        AgentLog::warn(&format!("indexing waits: {msg}"));
                    }
                    let _ = requeued;
                    self.set_decision("space-refused");
                    return Duration::from_secs(60);
                }
                Err(JobErr::Worker(ref e)) if e.model_missing() => {
                    let msg = e.message().to_string();
                    let _ = self.requeue(job);
                    AgentLog::warn(&format!("indexing waits: {msg} (retry in 10 min)"));
                    self.set_decision(if msg.contains(br_contracts::nsfw::FILTER_COMPONENT) {
                        br_contracts::FILTER_MODEL_MISSING
                    } else {
                        "model-missing"
                    });
                    return Duration::from_secs(600);
                }
                Err(JobErr::Worker(ref e)) if e.model_loading() => {
                    let msg = e.message().to_string();
                    let _ = self.requeue(job);
                    AgentLog::debug(&format!("indexing waits: {msg}"));
                    self.set_decision("model-loading");
                    return Self::MODEL_LOADING_RETRY;
                }
                Err(JobErr::Worker(ref e)) if Self::is_transient(e) => {
                    let n = self.note_attempt(&job.id);
                    if n < Self::MAX_TRANSIENT_ATTEMPTS {
                        let id = job.id.clone();
                        let msg = e.message().to_string();
                        let _ = self.requeue(job);
                        AgentLog::warn(&format!(
                            "embedding {id}: {msg} (attempt {n} of {}, will retry)",
                            Self::MAX_TRANSIENT_ATTEMPTS
                        ));
                        self.set_decision("worker-error");
                        let secs = 300u64.min(15u64 << (n - 1).min(4) as u32);
                        return Duration::from_secs(secs);
                    } else {
                        AgentLog::debug(&format!(
                            "embedding failed for {}: {}",
                            job.id,
                            e.message()
                        ));
                        self.aside_crashed(&job.id);
                        if let Some(wait) = self.give_up(&store, job, e.message()) {
                            return wait;
                        }
                    }
                }
                Err(JobErr::Worker(WorkerError::Reply(msg))) => {
                    AgentLog::debug(&format!("embedding failed for {}: {msg}", job.id));
                    if let Some(wait) = self.give_up(&store, job, &msg) {
                        return wait;
                    }
                }
                Err(JobErr::Worker(ref e)) if Self::is_crash(e) => {
                    let n = self.note_attempt(&job.id);
                    if n >= Self::MAX_CRASH_ATTEMPTS {
                        AgentLog::warn(&format!(
                            "embedding {}: the worker keeps crashing on it; set aside",
                            job.id
                        ));
                        self.aside_crashed(&job.id);
                        if let Some(wait) = self.give_up(&store, job, "worker crashed") {
                            return wait;
                        }
                        self.set_decision("poison-job");
                        return Duration::from_secs(15);
                    } else {
                        let _ = self.requeue(job);
                        AgentLog::debug(&format!("scheduler deferred: {}", e.message()));
                        self.set_decision("worker-unavailable");
                        return Duration::from_secs(15);
                    }
                }
                Err(JobErr::Worker(WorkerError::Cancelled)) if ct.is_cancelled() => {
                    self.finish_in_flight(&mut job, false);
                    return Duration::ZERO;
                }
                Err(JobErr::Worker(e)) => {
                    let msg = e.message().to_string();
                    let _ = self.requeue(job);
                    AgentLog::debug(&format!("scheduler deferred: {msg}"));
                    self.set_decision("worker-unavailable");
                    return Duration::from_secs(15);
                }
                Err(JobErr::Store(msg)) => return self.store_error(job, &msg),
                Err(JobErr::Local(msg)) => {
                    AgentLog::warn_err(&format!("embedding job {}", job.id), &msg);
                    if let Some(wait) = self.give_up(&store, job, &msg) {
                        return wait;
                    }
                }
            }
        }
        decision.next_check
    }

    fn set_behind(&self, behind: bool) {
        self.inner.takes.fetch_add(1, Ordering::AcqRel);
        if behind {
            self.inner.takes_behind.fetch_add(1, Ordering::AcqRel);
        }
        self.inner.behind.store(behind, Ordering::Release);
        INDEX_BEHIND.store(behind, Ordering::Release);
    }

    pub fn backlog_counts(&self) -> IndexBacklogCounts {
        IndexBacklogCounts {
            takes: self.inner.takes.load(Ordering::Acquire),
            takes_behind: self.inner.takes_behind.load(Ordering::Acquire),
            near_dup_text: self.inner.near_dup_text.load(Ordering::Acquire),
        }
    }

    pub fn is_behind(&self) -> bool {
        self.inner.behind.load(Ordering::Acquire)
    }

    fn queue_has_fresh(&self) -> bool {
        self.inner
            .qstate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .iter()
            .any(|j| j.fresh)
    }

    fn enqueue_fresh_first(&self, jobs: Vec<PendingJob>) {
        let (fresh, rest): (Vec<PendingJob>, Vec<PendingJob>) =
            jobs.into_iter().partition(|j| j.fresh);
        let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
        for j in fresh.into_iter().rev() {
            q.queue.push_front(j);
        }
        q.queue.extend(rest);
    }

    fn dropped_in_flight(&self, id: &str) -> bool {
        let dropped = {
            let q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
            q.in_flight.as_deref() == Some(id) && q.in_flight_dropped
        };
        if dropped {
            self.settled(id);
            AgentLog::debug(&format!("embedding {id}: purged while in flight, dropped"));
        }
        dropped
    }

    fn finish_in_flight(&self, job: &mut PendingJob, requeued: bool) {
        {
            let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
            if q.in_flight.as_deref() == Some(job.id.as_str()) {
                q.in_flight = None;
            }
        }
        // PRIVACY: Zeroize completed or dropped job image bytes as soon as the job leaves in-flight.
        if !requeued && let Some(ref mut img) = job.image {
            img.zeroize();
        }
        // LOCK: no scheduler lock is held while the callback runs.
        let done = self.inner.on_job_done.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !requeued && let Some(cb) = done {
            cb(&job.id);
        }
    }

    fn requeue(&self, mut job: PendingJob) -> bool {
        if self.dropped_in_flight(&job.id) {
            self.finish_in_flight(&mut job, false);
            return false;
        }
        let mut q = self.inner.qstate.lock().unwrap_or_else(|e| e.into_inner());
        if q.in_flight.as_deref() == Some(job.id.as_str()) {
            q.in_flight = None;
        }
        q.queue.push_front(job);
        debug_assert!(q.queue.len() <= Self::MAX_QUEUED + 1);
        true
    }

    pub fn lane_for(job: &PendingJob) -> WorkerLane {
        if job.fresh {
            WorkerLane::Keyframe
        } else {
            WorkerLane::Backlog
        }
    }

    fn check_nsfw_only(
        &self,
        img: &[u8],
        mime: &str,
        threshold: f64,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<crate::worker::NsfwVerdict, JobErr> {
        if commonly_decodable(mime) {
            self.inner
                .worker
                .nsfw_check_in(img, mime, threshold, lane, ct)
                .map_err(JobErr::Worker)
        } else {
            let (mut px, w, h) = self
                .inner
                .decoder
                .decode_bgra(img, mime)
                .map_err(JobErr::Local)?;
            let res = self
                .inner
                .worker
                .nsfw_check_bgra_in(&px, (w, h), threshold, lane, ct);
            px.zeroize();
            res.map_err(JobErr::Worker)
        }
    }

    // PRIVACY: Drop the capture from the store immediately when the NSFW filter rejects it; if the store refuses, the job stays queued there and the filter sees it again.
    fn drop_nsfw(&self, store: &Arc<dyn EmbeddingStore>, job: &PendingJob) -> Result<bool, JobErr> {
        if !self.is_hidden(job) {
            store.recheck_flagged(&job.id).map_err(JobErr::store)?;
            AgentLog::info("the new sensitive-image check would have dropped a visible screen; it stays, and connected apps do not get it");
            return Ok(false);
        }
        store
            .drop_capture(&job.id, "nsfw")
            .map_err(|e| JobErr::Store(e.to_string()))?;
        if job.fresh {
            crate::host::gate_signals::nsfw_flagged();
        }
        self.inner.store_failures.store(0, Ordering::Release);
        Ok(true)
    }

    fn filter_drops(
        &self,
        store: &Arc<dyn EmbeddingStore>,
        job: &PendingJob,
        s: &Settings,
        ct: &CancelToken,
    ) -> Result<bool, JobErr> {
        if !self.needs_check(job, s) {
            return Ok(false);
        }
        let (Some(img), Some(mime)) = (job.image.as_deref(), job.image_mime.as_deref()) else {
            return if self.is_check_only(&job.id) {
                Err(JobErr::Local("no image to check".to_string()))
            } else {
                Ok(false)
            };
        };
        let v = self.check_nsfw_only(img, mime, s.privacy.nsfw_threshold, Self::lane_for(job), ct)?;
        if v.dropped && self.drop_nsfw(store, job)? {
            AgentLog::info(&nsfw_drop_line(v.scores.as_ref(), self.applied_nsfw_level().as_deref(), s));
            self.inner.dropped.fetch_add(1, Ordering::AcqRel);
        }
        Ok(v.dropped)
    }

    fn applied_nsfw_level(&self) -> Option<String> {
        self.inner.worker.supervisor().hello().and_then(|h| h.nsfw_level)
    }

    fn process_job(
        &self,
        store: &Arc<dyn EmbeddingStore>,
        job: &PendingJob,
        s: &Settings,
        ct: &CancelToken,
    ) -> Result<(), JobErr> {
        let lane = Self::lane_for(job);
        if self.is_check_only(&job.id) {
            if !self.filter_drops(store, job, s, ct)? {
                if let Some(now) = self.stricter_now(job, s) {
                    return self.process_job(store, job, &now, ct);
                }
                store.settle_given_up(&job.id).map_err(JobErr::store)?;
                self.inner.store_failures.store(0, Ordering::Release);
            }
            return Ok(());
        }
        if self.embeds_image(job, s) {
            let (Some(img), Some(mime)) = (job.image.as_deref(), job.image_mime.as_deref()) else {
                let _ = store.fail_embedding(&job.id, "no image");
                return Ok(());
            };
            let nsfw = self.needs_check(job, s).then_some(s.privacy.nsfw_threshold);
            let r = if commonly_decodable(mime) {
                self.inner
                    .worker
                    .embed_image_in(img, mime, nsfw, lane, ct)
                    .map_err(JobErr::Worker)?
            } else {
                let (mut px, w, h) = self
                    .inner
                    .decoder
                    .decode_bgra(img, mime)
                    .map_err(JobErr::Local)?;
                let res = self.inner.worker.embed_bgra_in(&px, (w, h), nsfw, lane, ct);
                px.zeroize();
                res.map_err(JobErr::Worker)?
            };
            if r.dropped_nsfw {
                if self.drop_nsfw(store, job)? {
                    AgentLog::info(&nsfw_drop_line(r.nsfw_scores.as_ref(), self.applied_nsfw_level().as_deref(), s));
                    self.inner.dropped.fetch_add(1, Ordering::AcqRel);
                }
                return Ok(());
            }
            let vec = r
                .vector
                .ok_or_else(|| JobErr::Local("missing vector".to_string()))?;
            if let Some(now) = self.stricter_now(job, s) {
                return self.process_job(store, job, &now, ct);
            }
            let space = self.space_for(vec.len() as i32, r.model.as_deref(), r.revision.as_deref())?;
            let space = self.entered_space(store, space)?;
            store
                .set_embedding(&job.id, &vec, &space)
                .map_err(JobErr::store)?;
            self.vector_saved();
            self.inner.store_failures.store(0, Ordering::Release);
            self.inner.processed.fetch_add(1, Ordering::AcqRel);
        } else {
            if job.near_dup && job.kind != CaptureKind::Audio && self.is_behind() {
                self.inner.near_dup_text.fetch_add(1, Ordering::AcqRel);
            }
            if self.filter_drops(store, job, s, ct)? {
                return Ok(());
            }
            let text = job.text.as_deref().unwrap_or("");
            if text.is_empty() {
                if let Some(now) = self.stricter_now(job, s) {
                    return self.process_job(store, job, &now, ct);
                }
                store
                    .settle_without_vector(&job.id)
                    .map_err(JobErr::store)?;
                self.inner.store_failures.store(0, Ordering::Release);
                return Ok(());
            }
            let t = self
                .inner
                .worker
                .embed_text_in(text, "document", lane, ct)
                .map_err(JobErr::Worker)?;
            if let Some(now) = self.stricter_now(job, s) {
                return self.process_job(store, job, &now, ct);
            }
            let space =
                self.space_for(t.vector.len() as i32, t.model.as_deref(), t.revision.as_deref())?;
            let space = self.entered_space(store, space)?;
            store
                .set_embedding(&job.id, &t.vector, &space)
                .map_err(JobErr::store)?;
            self.vector_saved();
            self.inner.store_failures.store(0, Ordering::Release);
            self.inner.processed.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }

    fn entered_space(&self, store: &Arc<dyn EmbeddingStore>, model: EmbeddingInfo) -> Result<EmbeddingInfo, JobErr> {
        self.ensure_space(store);
        let sp = self.inner.space.lock().unwrap_or_else(|e| e.into_inner());
        if sp.space.as_ref() != Some(&model) {
            return Err(JobErr::SpaceRefused("the search model changed".to_string()));
        }
        match (&sp.label, sp.index_version) {
            (Some(label), _) => Ok(label.clone()),
            (None, None) => Ok(model),
            (None, Some(v)) => Err(JobErr::SpaceRefused(format!("the search model has index version {v}"))),
        }
    }

    fn space_for(
        &self,
        dim: i32,
        model: Option<&str>,
        revision: Option<&str>,
    ) -> Result<EmbeddingInfo, JobErr> {
        let space = self
            .inner
            .space
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .space
            .clone()
            .ok_or_else(|| JobErr::SpaceRefused("no embedding space accepted yet".to_string()))?;
        if space.dim != dim {
            return Err(JobErr::SpaceRefused(format!(
                "vector dim {dim} is not the index dim {}",
                space.dim
            )));
        }
        if let Some(m) = model {
            let rev = revision.unwrap_or("");
            if m != space.model_id || rev != space.revision {
                return Err(JobErr::SpaceRefused(format!(
                    "vector from {m} rev {rev}, index is {} rev {}",
                    space.model_id, space.revision
                )));
            }
        }
        Ok(space)
    }

    pub fn stop(&self) {
        self.inner.cts.cancel();
        {
            let mut w = self.inner.wake.lock().unwrap_or_else(|e| e.into_inner());
            w.signaled = true;
            self.inner.wake_cv.notify_all();
        }
        if let Some(h) = self
            .loop_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        self.clear();
        let lid = self.inner.hello_listener_id.swap(0, Ordering::AcqRel);
        if lid != 0 {
            self.inner
                .worker
                .supervisor()
                .remove_hello_listener(lid as u64);
        }
    }
}

impl Drop for EmbeddingScheduler {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexBacklogCounts {
    pub takes: i64,
    pub takes_behind: i64,
    pub near_dup_text: i64,
}

static INDEX_BEHIND: AtomicBool = AtomicBool::new(false);

pub fn index_behind() -> bool {
    INDEX_BEHIND.load(Ordering::Acquire)
}

pub fn index_queue_status(
    pending_embeddings: i64,
    waiting_new: i64,
    jobs_per_min: Option<f64>,
    was_long: bool,
) -> (Option<IndexQueueStatus>, bool) {
    let waiting_new = waiting_new.max(0);
    if waiting_new == 0 {
        return (None, false);
    }
    let jobs_per_min = jobs_per_min.filter(|r| r.is_finite() && *r > 0.0);
    let wait_secs = jobs_per_min.map(|r| (waiting_new as f64 * 60.0 / r).ceil() as i64);
    let long = br_contracts::index_queue_long(waiting_new, wait_secs, was_long);
    let status = IndexQueueStatus {
        waiting_new,
        backlog: (pending_embeddings - waiting_new).max(0),
        jobs_per_min,
        wait_secs,
        long,
    };
    (Some(status), long)
}

pub fn nsfw_drop_line(scores: Option<&NsfwScores>, applied_level: Option<&str>, s: &Settings) -> String {
    fn score(v: Option<f64>) -> String {
        v.map_or_else(|| "not run".to_string(), |x| format!("{x:.3}"))
    }
    let p = &s.privacy;
    format!(
        "nsfw drop (level {}, precision {}, threshold {:.2}): head yes {}, head border {}, filter nsfw {}, filter border {}",
        applied_level.unwrap_or(&p.nsfw_level),
        p.nsfw_precision,
        p.nsfw_threshold,
        score(scores.and_then(|x| x.head_yes)),
        score(scores.and_then(|x| x.head_border)),
        score(scores.and_then(|x| x.filter_nsfw)),
        score(scores.and_then(|x| x.filter_border)),
    )
}

enum JobErr {
    Worker(WorkerError),
    SpaceRefused(String),
    Store(String),
    Local(String),
}

impl JobErr {
    fn store(e: StoreError) -> Self {
        if e.is_temporary() {
            Self::Store(e.to_string())
        } else {
            Self::Local(e.to_string())
        }
    }
}
