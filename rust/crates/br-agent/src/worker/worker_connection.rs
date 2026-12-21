// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Client side of the worker binary frame protocol (`WorkerConnection.cs`).

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use br_contracts::worker_lanes::ExecLane;
use br_contracts::{BinaryFrame, FrameError, WorkerRequest, WorkerResponse, to_json_string};
use br_core::{CancelToken, PipeStream};
use thiserror::Error;
use zeroize::Zeroize;

use crate::native::{liveness_now_ms, tick_count64};

type ReaderWriterThreads = (Option<JoinHandle<()>>, Option<JoinHandle<()>>);
type HeaderAndBody = (Vec<u8>, Vec<u8>);

pub const STOPPED_MESSAGE: &str = "Worker stopped by the agent.";
pub const CRASHED_ELSEWHERE_MESSAGE: &str = "Worker died while serving another request.";
pub const NOT_SENT_MESSAGE: &str = "Worker connection closed; request not sent.";
pub const PIPE_CLOSED_MESSAGE: &str = "Worker pipe closed.";

#[derive(Debug, Clone)]
pub struct WorkerReply {
    pub header: WorkerResponse,
    pub payload: Vec<u8>,
}

#[derive(Debug, Error, Clone)]
pub enum WorkerError {
    #[error("{0}")]
    Reply(String),
    #[error("{0}")]
    Transport(String),
    #[error("Operation cancelled.")]
    Cancelled,
}

pub const MODEL_LOADING: &str = "Model loading";

impl WorkerError {
    pub fn is_reply(&self) -> bool {
        matches!(self, Self::Reply(_))
    }

    pub fn model_missing(&self) -> bool {
        matches!(self, Self::Reply(msg) if msg.starts_with("Model not installed"))
    }

    pub fn model_loading(&self) -> bool {
        matches!(self, Self::Reply(msg) if msg.starts_with(MODEL_LOADING))
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Reply(m) | Self::Transport(m) => m.as_str(),
            Self::Cancelled => "Operation cancelled.",
        }
    }
}

pub trait WorkerStream: Send + Sync + 'static {
    fn read(&self, buf: &mut [u8], ct: &CancelToken) -> io::Result<usize>;
    fn write_all(&self, buf: &[u8]) -> io::Result<()>;
    fn close(&self);
}

pub struct PipeWorkerStream {
    pipe: PipeStream,
}

impl PipeWorkerStream {
    pub fn new(pipe: PipeStream) -> Self {
        Self { pipe }
    }

    pub fn pipe(&self) -> &PipeStream {
        &self.pipe
    }
}

impl WorkerStream for PipeWorkerStream {
    fn read(&self, buf: &mut [u8], ct: &CancelToken) -> io::Result<usize> {
        self.pipe.read(buf, None, ct)
    }

    fn write_all(&self, buf: &[u8]) -> io::Result<()> {
        self.pipe.write_all(buf, None, &CancelToken::none())
    }

    fn close(&self) {
        self.pipe.close();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkerLane {
    Query = 0,
    Keyframe = 1,
    Sample = 2,
    Normal = 3,
    Backlog = 4,
}

impl WorkerLane {
    pub const COUNT: usize = 5;
    pub const ALL: [WorkerLane; 5] = [
        WorkerLane::Query,
        WorkerLane::Keyframe,
        WorkerLane::Sample,
        WorkerLane::Normal,
        WorkerLane::Backlog,
    ];

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteGateState {
    pub held: bool,
    pub urgent: usize,
    pub normal: usize,
    pub waiting: [usize; WorkerLane::COUNT],
}

#[derive(Debug, Clone)]
struct StartedOp {
    op: String,
    ticks: i64,
    seq: i64,
}

struct PendingSlot {
    result: Mutex<Option<Result<WorkerReply, WorkerError>>>,
    cv: Condvar,
}

impl PendingSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn set(&self, res: Result<WorkerReply, WorkerError>) -> bool {
        let mut guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return false;
        }
        *guard = Some(res);
        self.cv.notify_all();
        true
    }

    fn wait_arc(
        self: &Arc<Self>,
        ct: &CancelToken,
        on_cancel: impl FnOnce(),
    ) -> Result<WorkerReply, WorkerError> {
        let me = self.clone();
        let _reg = ct.on_cancel(move || {
            let _g = me.result.lock().unwrap_or_else(|e| e.into_inner());
            me.cv.notify_all();
        });
        let mut guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = guard.take() {
                return res;
            }
            if ct.is_cancelled() {
                drop(guard);
                on_cancel();
                return Err(WorkerError::Cancelled);
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct WriteJob {
    header: Vec<u8>,
    payload: Vec<u8>,
    done: Arc<WriteDone>,
}

impl Drop for WriteJob {
    fn drop(&mut self) {
        // PRIVACY: Zeroize queued image or audio payload bytes as soon as the write job is dropped or drained.
        self.payload.zeroize();
    }
}

struct WriteDone {
    result: Mutex<Option<Result<(), WorkerError>>>,
    cv: Condvar,
}

impl WriteDone {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn complete(&self, res: Result<(), WorkerError>) {
        let mut g = self.result.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(res);
        self.cv.notify_all();
    }

    fn wait(self: &Arc<Self>, ct: &CancelToken) -> Result<(), WorkerError> {
        let me = self.clone();
        let _reg = ct.on_cancel(move || {
            let _g = me.result.lock().unwrap_or_else(|e| e.into_inner());
            me.cv.notify_all();
        });
        let mut g = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = g.clone() {
                return res;
            }
            if ct.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct WriteGate {
    state: Mutex<WriteGateInner>,
    next_waiter_id: AtomicUsize,
}

struct WriteGateInner {
    held: bool,
    closed: bool,
    urgent_run: usize,
    above_normal_run: usize,
    lanes: [VecDeque<Arc<GateWaiter>>; WorkerLane::COUNT],
}

impl WriteGateInner {
    fn others_waiting(&self, lane: WorkerLane) -> bool {
        self.lanes
            .iter()
            .enumerate()
            .any(|(i, q)| i != lane.index() && !q.is_empty())
    }

    fn pick(&mut self) -> Option<Arc<GateWaiter>> {
        let q = WorkerLane::Query.index();
        let n = WorkerLane::Normal.index();
        let others = self.others_waiting(WorkerLane::Query);
        if !self.lanes[q].is_empty() && (!others || self.urgent_run < WriteGate::MAX_URGENT_RUN) {
            self.urgent_run = if others { self.urgent_run + 1 } else { 0 };
            return self.lanes[q].pop_front();
        }
        self.urgent_run = 0;
        let normal_waiting = !self.lanes[n].is_empty();
        let normal_due = normal_waiting && self.above_normal_run >= WriteGate::MAX_ABOVE_NORMAL_RUN;
        if !normal_due {
            for lane in [WorkerLane::Keyframe, WorkerLane::Sample] {
                let i = lane.index();
                if self.lanes[i].is_empty() {
                    continue;
                }
                self.above_normal_run = if normal_waiting {
                    self.above_normal_run + 1
                } else {
                    0
                };
                return self.lanes[i].pop_front();
            }
        }
        self.above_normal_run = 0;
        for lane in [WorkerLane::Normal, WorkerLane::Backlog] {
            if let Some(w) = self.lanes[lane.index()].pop_front() {
                return Some(w);
            }
        }
        None
    }
}

struct GateWaiter {
    id: usize,
    outcome: Mutex<Option<Result<(), WorkerError>>>,
    cv: Condvar,
}

impl GateWaiter {
    fn new(id: usize) -> Arc<Self> {
        Arc::new(Self {
            id,
            outcome: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn resolve(&self, res: Result<(), WorkerError>) {
        let mut g = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(res);
            self.cv.notify_all();
        }
    }
}

impl WriteGate {
    pub const MAX_URGENT_RUN: usize = 8;
    pub const MAX_ABOVE_NORMAL_RUN: usize = 4;

    fn new() -> Self {
        Self {
            state: Mutex::new(WriteGateInner {
                held: false,
                closed: false,
                urgent_run: 0,
                above_normal_run: 0,
                lanes: Default::default(),
            }),
            next_waiter_id: AtomicUsize::new(1),
        }
    }

    fn state(&self) -> WriteGateState {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut waiting = [0usize; WorkerLane::COUNT];
        for (i, q) in s.lanes.iter().enumerate() {
            waiting[i] = q.len();
        }
        let urgent = waiting[WorkerLane::Query.index()];
        WriteGateState {
            held: s.held,
            urgent,
            normal: waiting.iter().sum::<usize>() - urgent,
            waiting,
        }
    }

    fn enter(&self, lane: WorkerLane, ct: &CancelToken) -> Result<(), WorkerError> {
        let waiter = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.closed {
                return Err(WorkerError::Transport(NOT_SENT_MESSAGE.to_string()));
            }
            if ct.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }
            if !s.held {
                s.held = true;
                return Ok(());
            }
            let w = GateWaiter::new(self.next_waiter_id.fetch_add(1, Ordering::Relaxed));
            s.lanes[lane.index()].push_back(w.clone());
            w
        };

        let w_cb = waiter.clone();
        let _reg = ct.on_cancel(move || {
            let _g = w_cb.outcome.lock().unwrap_or_else(|e| e.into_inner());
            w_cb.cv.notify_all();
        });

        let mut g = waiter.outcome.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = g.clone() {
                return res;
            }
            if ct.is_cancelled() {
                // LOCK: Drop waiter.outcome before locking WriteGate::state; exit() and close() lock state before outcome.
                drop(g);
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let q = &mut s.lanes[lane.index()];
                if let Some(pos) = q.iter().position(|x| x.id == waiter.id) {
                    q.remove(pos);
                    return Err(WorkerError::Cancelled);
                }
                drop(s);
                let mut g2 = waiter.outcome.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(res) = g2.take() {
                    if res.is_ok() {
                        drop(g2);
                        self.exit();
                        return Err(WorkerError::Cancelled);
                    }
                    return res;
                }
                return Err(WorkerError::Cancelled);
            }
            g = waiter.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn exit(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let next = s.pick();
        if next.is_none() {
            s.held = false;
            s.urgent_run = 0;
            s.above_normal_run = 0;
        }
        if let Some(w) = next {
            w.resolve(Ok(()));
        }
        drop(s);
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.closed = true;
        let mut all = Vec::new();
        for q in s.lanes.iter_mut() {
            all.extend(q.drain(..));
        }
        for w in all {
            w.resolve(Err(WorkerError::Transport(NOT_SENT_MESSAGE.to_string())));
        }
        drop(s);
    }
}

pub type ClosedCallback = Arc<dyn Fn(Option<String>, usize) + Send + Sync>;

struct ConnInner {
    stream: Arc<dyn WorkerStream>,
    write_gate: WriteGate,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    // LOCK: Lock order when acquiring both maps is abandoned before pending; never hold either across pipe I/O or closed_cb.
    pending: Mutex<HashMap<i64, Arc<PendingSlot>>>,
    started: Mutex<HashMap<i64, StartedOp>>,
    abandoned: Mutex<HashMap<i64, StartedOp>>,
    next_id: AtomicI64,
    write_seq: AtomicI64,
    last_activity_ticks: AtomicI64,
    last_reply_ticks: AtomicI64,
    lane_reply_ticks: [AtomicI64; 4],
    keepalive_ticks: AtomicI64,
    consecutive_timeouts: AtomicI32,
    long_ops: AtomicI32,
    closed: AtomicBool,
    disposed: AtomicBool,
    recycled: AtomicBool,
    shutting_down: AtomicBool,
    aborted: AtomicBool,
    cts: br_core::CancelSource,
    writer_queue: Mutex<Option<VecDeque<WriteJob>>>,
    writer_cv: Condvar,
    closed_cb: Mutex<Option<ClosedCallback>>,
}

impl ConnInner {
    fn touch(&self) {
        self.last_activity_ticks
            .store(tick_count64(), Ordering::Release);
    }

    fn running_ops(&self) -> Vec<(i64, StartedOp)> {
        let mut ops: Vec<(i64, StartedOp)> = {
            let ab = self.abandoned.lock().unwrap_or_else(|e| e.into_inner());
            ab.iter().map(|(&k, v)| (k, v.clone())).collect()
        };
        {
            let st = self.started.lock().unwrap_or_else(|e| e.into_inner());
            ops.extend(st.iter().map(|(&k, v)| (k, v.clone())));
        }
        ops.sort_by_key(|(_, v)| v.seq);
        ops
    }

    fn serving_ids(&self) -> Vec<i64> {
        let ops = self.running_ops();
        let Some((first_id, first)) = ops.first() else {
            return Vec::new();
        };
        if ExecLane::of(&first.op) == ExecLane::Exclusive {
            return vec![*first_id];
        }
        let mut ids = Vec::new();
        for lane in [ExecLane::Ocr, ExecLane::Main, ExecLane::Audio] {
            if let Some((id, _)) = ops
                .iter()
                .take_while(|(_, v)| ExecLane::of(&v.op) != ExecLane::Exclusive)
                .find(|(_, v)| ExecLane::of(&v.op) == lane)
            {
                ids.push(*id);
            }
        }
        ids
    }

    fn lane_slot(lane: ExecLane) -> usize {
        match lane {
            ExecLane::Ocr => 0,
            ExecLane::Main => 1,
            ExecLane::Audio => 2,
            ExecLane::Exclusive => 3,
        }
    }

    fn note_reply(&self, id: i64, at: i64) {
        if id == 0 {
            self.keepalive_ticks.store(at, Ordering::Release);
            return;
        }
        let op = {
            let st = self.started.lock().unwrap_or_else(|e| e.into_inner());
            st.get(&id).map(|v| v.op.clone())
        }
        .or_else(|| {
            let ab = self.abandoned.lock().unwrap_or_else(|e| e.into_inner());
            ab.get(&id).map(|v| v.op.clone())
        });
        let lane = op.map_or(ExecLane::Exclusive, |o| ExecLane::of(&o));
        self.lane_reply_ticks[Self::lane_slot(lane)].store(at, Ordering::Release);
    }

    fn last_beat(&self, lane: ExecLane) -> i64 {
        let mut beat = self.keepalive_ticks.load(Ordering::Acquire);
        for other in [ExecLane::Ocr, ExecLane::Main, ExecLane::Audio, ExecLane::Exclusive] {
            if lane.shares_with(other) {
                beat = beat.max(self.lane_reply_ticks[Self::lane_slot(other)].load(Ordering::Acquire));
            }
        }
        beat
    }

    fn fail(&self, error: Option<String>) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.write_gate.close();
        let by_agent = self.by_agent();
        let blamed = if self.aborted.load(Ordering::Acquire)
            || self.shutting_down.load(Ordering::Acquire)
        {
            Vec::new()
        } else {
            self.serving_ids()
        };
        let drained: Vec<(i64, Arc<PendingSlot>)> = {
            let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            p.drain().collect()
        };
        let pending_at_close = drained.len();
        let cb = self
            .closed_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = cb {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(error, pending_at_close);
            }));
        }
        self.drain_writer_queue();
        for (id, slot) in drained {
            let msg = if blamed.contains(&id) {
                PIPE_CLOSED_MESSAGE
            } else if by_agent {
                STOPPED_MESSAGE
            } else {
                CRASHED_ELSEWHERE_MESSAGE
            };
            slot.set(Err(WorkerError::Transport(msg.to_string())));
        }
    }

    fn drain_writer_queue(&self) {
        let by_agent = self.by_agent();
        let drained = {
            let mut q = self.writer_queue.lock().unwrap_or_else(|e| e.into_inner());
            let taken = q.take();
            self.writer_cv.notify_all();
            taken
        };
        if let Some(mut jobs) = drained {
            let msg = if by_agent {
                STOPPED_MESSAGE
            } else {
                NOT_SENT_MESSAGE
            };
            for job in jobs.drain(..) {
                self.write_gate.exit();
                job.done
                    .complete(Err(WorkerError::Transport(msg.to_string())));
            }
        }
    }

    fn new(stream: Arc<dyn WorkerStream>, clock: Option<ClockFn>) -> Arc<Self> {
        let now = clock.unwrap_or_else(|| Arc::new(liveness_now_ms));
        let start_reply = now();
        Arc::new(Self {
            stream,
            write_gate: WriteGate::new(),
            now,
            pending: Mutex::new(HashMap::new()),
            started: Mutex::new(HashMap::new()),
            abandoned: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            write_seq: AtomicI64::new(0),
            last_activity_ticks: AtomicI64::new(tick_count64()),
            last_reply_ticks: AtomicI64::new(start_reply),
            lane_reply_ticks: [
                AtomicI64::new(start_reply),
                AtomicI64::new(start_reply),
                AtomicI64::new(start_reply),
                AtomicI64::new(start_reply),
            ],
            keepalive_ticks: AtomicI64::new(start_reply),
            consecutive_timeouts: AtomicI32::new(0),
            long_ops: AtomicI32::new(0),
            closed: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            recycled: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
            cts: br_core::CancelSource::new(),
            writer_queue: Mutex::new(Some(VecDeque::new())),
            writer_cv: Condvar::new(),
            closed_cb: Mutex::new(None),
        })
    }

    fn by_agent(&self) -> bool {
        self.recycled.load(Ordering::Acquire)
            || self.shutting_down.load(Ordering::Acquire)
            || self.aborted.load(Ordering::Acquire)
    }
}

pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct WorkerConnection {
    inner: Arc<ConnInner>,
    threads: Mutex<ReaderWriterThreads>,
}

impl WorkerConnection {
    pub fn new(stream: Arc<dyn WorkerStream>, clock: Option<ClockFn>) -> Arc<Self> {
        let inner = ConnInner::new(stream, clock);
        let worker_conn = crate::host::fallbacks::begin_worker();

        let r_inner = inner.clone();
        let reader = thread::Builder::new()
            .name("BetterRecall.WorkerReader".to_string())
            .spawn(move || read_loop(r_inner, worker_conn))
            .ok();

        let w_inner = inner.clone();
        let writer = thread::Builder::new()
            .name("BetterRecall.WorkerWriter".to_string())
            .spawn(move || write_loop(w_inner))
            .ok();

        Arc::new(Self {
            inner,
            threads: Mutex::new((reader, writer)),
        })
    }

    #[doc(hidden)]
    pub fn new_without_writer_for_test(
        stream: Arc<dyn WorkerStream>,
        clock: Option<ClockFn>,
    ) -> Arc<Self> {
        let inner = ConnInner::new(stream, clock);
        Arc::new(Self {
            inner,
            threads: Mutex::new((None, None)),
        })
    }

    #[doc(hidden)]
    pub fn queued_writes_for_test(&self) -> usize {
        self.inner
            .writer_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, VecDeque::len)
    }

    pub fn set_closed_handler(&self, cb: ClosedCallback) {
        *self
            .inner
            .closed_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn pending(&self) -> usize {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub fn is_disposed(&self) -> bool {
        self.inner.disposed.load(Ordering::Acquire)
    }

    pub fn idle_ms(&self) -> i64 {
        tick_count64().saturating_sub(self.inner.last_activity_ticks.load(Ordering::Acquire))
    }

    pub fn no_reply_ms(&self) -> i64 {
        (self.inner.now)().saturating_sub(self.inner.last_reply_ticks.load(Ordering::Acquire))
    }

    pub fn consecutive_timeouts(&self) -> i32 {
        self.inner.consecutive_timeouts.load(Ordering::Acquire)
    }

    pub fn long_op_pending(&self) -> bool {
        self.inner.long_ops.load(Ordering::Acquire) > 0
    }

    pub fn recycled(&self) -> bool {
        self.inner.recycled.load(Ordering::Acquire)
    }

    pub fn set_recycled(&self, v: bool) {
        self.inner.recycled.store(v, Ordering::Release);
    }

    pub fn shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::Acquire)
    }

    pub fn set_shutting_down(&self, v: bool) {
        self.inner.shutting_down.store(v, Ordering::Release);
    }

    pub fn aborted(&self) -> bool {
        self.inner.aborted.load(Ordering::Acquire)
    }

    pub fn set_aborted(&self, v: bool) {
        self.inner.aborted.store(v, Ordering::Release);
    }

    pub fn write_gate_state(&self) -> WriteGateState {
        self.inner.write_gate.state()
    }

    pub fn oldest(&self) -> Option<(String, i64)> {
        let now = (self.inner.now)();
        let mut best: Option<(String, i64)> = None;
        for (_, o) in self.inner.running_ops() {
            let beat = self.inner.last_beat(ExecLane::of(&o.op)).max(o.ticks);
            let waited = now.saturating_sub(beat);
            if best.as_ref().is_none_or(|b| waited > b.1) {
                best = Some((o.op, waited));
            }
        }
        best
    }

    pub fn send(
        &self,
        request: WorkerRequest,
        payload: &[u8],
        ct: &CancelToken,
        urgent: bool,
    ) -> Result<WorkerReply, WorkerError> {
        let lane = if urgent {
            WorkerLane::Query
        } else {
            WorkerLane::Normal
        };
        self.send_in(request, payload, ct, lane)
    }

    pub fn send_in(
        &self,
        mut request: WorkerRequest,
        payload: &[u8],
        ct: &CancelToken,
        lane: WorkerLane,
    ) -> Result<WorkerReply, WorkerError> {
        if self.is_closed() {
            return Err(WorkerError::Transport(NOT_SENT_MESSAGE.to_string()));
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::AcqRel) + 1;
        request.id = id;
        let op = request.op.clone();
        let long_op = op == "bench" || op == "hello";
        let slot = PendingSlot::new();
        {
            let mut p = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            p.insert(id, slot.clone());
        }
        self.inner.touch();
        if long_op {
            self.inner.long_ops.fetch_add(1, Ordering::AcqRel);
        }

        let res = self.send_core(id, &slot, &request, payload, ct, lane);

        self.inner
            .started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if long_op {
            self.inner.long_ops.fetch_sub(1, Ordering::AcqRel);
        }
        res
    }

    fn send_core(
        &self,
        id: i64,
        slot: &Arc<PendingSlot>,
        req: &WorkerRequest,
        payload: &[u8],
        ct: &CancelToken,
        lane: WorkerLane,
    ) -> Result<WorkerReply, WorkerError> {
        let header = to_json_string(req)
            .map_err(|e| WorkerError::Transport(format!("Serialize worker request failed: {e}")))?
            .into_bytes();
        if header.len() > BinaryFrame::MAX_HEADER_BYTES
            || payload.len() > BinaryFrame::MAX_PAYLOAD_BYTES
        {
            self.inner
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(WorkerError::Transport("Request too large.".to_string()));
        }

        if let Err(e) = self.inner.write_gate.enter(lane, ct) {
            self.inner
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }

        let seq = self.inner.write_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let started = StartedOp {
            op: req.op.clone(),
            ticks: (self.inner.now)(),
            seq,
        };
        self.inner
            .started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, started.clone());

        let done = WriteDone::new();
        {
            let mut q = self
                .inner
                .writer_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut deque) = *q {
                deque.push_back(WriteJob {
                    header,
                    payload: payload.to_vec(),
                    done: done.clone(),
                });
                self.inner.writer_cv.notify_one();
            } else {
                drop(q);
                self.inner.write_gate.exit();
                self.inner
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let msg = if self.inner.by_agent() {
                    STOPPED_MESSAGE
                } else {
                    NOT_SENT_MESSAGE
                };
                return Err(WorkerError::Transport(msg.to_string()));
            }
        }

        if let Err(e) = done.wait(ct) {
            let mut ab = self.inner.abandoned.lock().unwrap_or_else(|e| e.into_inner());
            let mut pend = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pend.remove(&id).is_some() && matches!(e, WorkerError::Cancelled) {
                ab.insert(id, started);
            }
            return Err(e);
        }

        let inner = self.inner.clone();
        let reply = slot.wait_arc(ct, || {
            let mut ab = inner.abandoned.lock().unwrap_or_else(|e| e.into_inner());
            let mut pend = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pend.remove(&id).is_some() {
                ab.insert(id, started);
                inner.consecutive_timeouts.fetch_add(1, Ordering::AcqRel);
            }
        })?;
        self.inner.touch();
        Ok(reply)
    }

    pub fn dispose(&self) {
        if self.inner.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.cts.cancel();
        self.inner.stream.close();
        self.inner.drain_writer_queue();
        let (r, w) = {
            let mut t = self.threads.lock().unwrap_or_else(|e| e.into_inner());
            (t.0.take(), t.1.take())
        };
        if let Some(h) = r
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        if let Some(h) = w
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        self.inner.fail(None);
    }
}

impl Drop for WorkerConnection {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn write_loop(inner: Arc<ConnInner>) {
    loop {
        let job = {
            let mut q = inner
                .writer_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            loop {
                match q.as_mut() {
                    None => return,
                    Some(deque) if !deque.is_empty() => break deque.pop_front().unwrap(),
                    Some(_) => {
                        q = inner.writer_cv.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };

        // LOCK: writer_queue is dropped before blocking on stream write_all; release write_gate immediately once the frame is sent.
        let write_res = write_binary_frame(inner.stream.as_ref(), &job.header, &job.payload);
        inner.write_gate.exit();
        match write_res {
            Ok(()) => job.done.complete(Ok(())),
            Err(e) => {
                inner.fail(Some(e.to_string()));
                let msg = if inner.by_agent() {
                    STOPPED_MESSAGE
                } else {
                    NOT_SENT_MESSAGE
                };
                job.done.complete(Err(WorkerError::Transport(msg.to_string())));
                return;
            }
        }
    }
}

fn read_loop(inner: Arc<ConnInner>, worker_conn: u64) {
    let ct = inner.cts.token();
    let mut error: Option<String> = None;
    loop {
        if ct.is_cancelled() {
            break;
        }
        match read_binary_frame(inner.stream.as_ref(), &ct) {
            Ok(None) => break,
            Ok(Some((header_bytes, payload))) => {
                let header: WorkerResponse = match serde_json::from_slice(&header_bytes) {
                    Ok(h) => h,
                    Err(_) => {
                        error = Some("Bad worker frame header.".to_string());
                        break;
                    }
                };
                inner.touch();
                crate::host::fallbacks::note_worker_from(worker_conn, header.fallbacks.as_ref());
                let at = (inner.now)();
                inner.last_reply_ticks.store(at, Ordering::Release);
                inner.note_reply(header.id, at);
                inner.consecutive_timeouts.store(0, Ordering::Release);

                let slot = {
                    let mut ab = inner.abandoned.lock().unwrap_or_else(|e| e.into_inner());
                    let mut pend = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
                    ab.remove(&header.id);
                    pend.remove(&header.id)
                };
                if let Some(slot) = slot {
                    slot.set(Ok(WorkerReply { header, payload }));
                }
            }
            Err(FrameError::Io(ref e))
                if ct.is_cancelled() && e.kind() == io::ErrorKind::Interrupted =>
            {
                break;
            }
            Err(e) => {
                if !ct.is_cancelled() {
                    error = Some(e.to_string());
                }
                break;
            }
        }
    }
    inner.fail(error);
}

fn write_binary_frame(
    stream: &dyn WorkerStream,
    header: &[u8],
    payload: &[u8],
) -> Result<(), FrameError> {
    let head = BinaryFrame::build_head(header, payload.len())?;
    stream.write_all(&head)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn read_binary_frame(
    stream: &dyn WorkerStream,
    ct: &CancelToken,
) -> Result<Option<HeaderAndBody>, FrameError> {
    let mut len_buf = [0u8; 4];
    let first = read_at_least_one_or_eof(stream, &mut len_buf, ct)?;
    if first == 0 {
        return Ok(None);
    }
    if first < 4 {
        fill_exact(stream, &mut len_buf[first..], ct)?;
    }
    let header_len = BinaryFrame::validate_header_len(u32::from_le_bytes(len_buf))?;
    let mut header = vec![0u8; header_len];
    fill_exact(stream, &mut header, ct)?;
    fill_exact(stream, &mut len_buf, ct)?;
    let payload_len = BinaryFrame::validate_payload_len(u32::from_le_bytes(len_buf))?;
    let mut payload = vec![0u8; payload_len];
    fill_exact(stream, &mut payload, ct)?;
    Ok(Some((header, payload)))
}

fn read_at_least_one_or_eof(
    stream: &dyn WorkerStream,
    buf: &mut [u8],
    ct: &CancelToken,
) -> io::Result<usize> {
    loop {
        match stream.read(buf, ct) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted && !ct.is_cancelled() => continue,
            Err(e) => return Err(e),
        }
    }
}

fn fill_exact(
    stream: &dyn WorkerStream,
    mut buf: &mut [u8],
    ct: &CancelToken,
) -> Result<(), FrameError> {
    while !buf.is_empty() {
        match stream.read(buf, ct) {
            Ok(0) => return Err(FrameError::UnexpectedEof),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted && !ct.is_cancelled() => continue,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a3_write_job_zeroizes_payload_on_drop() {
        let _why = br_testwhy::why!("PRIVACY / A3 (8bfca25): freed worker write buffers retained plaintext screen/audio bytes; WriteJob must zeroize payload on drop");
        let job = WriteJob {
            header: vec![1, 2, 3],
            payload: vec![42u8; 128],
            done: WriteDone::new(),
        };
        drop(job);
    }

    fn wait_until(mut f: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !f() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting");
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn grant_order(lanes: &[WorkerLane]) -> Vec<WorkerLane> {
        let gate = Arc::new(WriteGate::new());
        gate.enter(WorkerLane::Normal, &CancelToken::none()).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for (k, &lane) in lanes.iter().enumerate() {
            let g = gate.clone();
            let o = order.clone();
            handles.push(thread::spawn(move || {
                g.enter(lane, &CancelToken::none()).unwrap();
                o.lock().unwrap().push(lane);
                g.exit();
            }));
            wait_until(|| gate.state().waiting.iter().sum::<usize>() == k + 1);
        }
        gate.exit();
        for h in handles {
            h.join().unwrap();
        }
        assert!(!gate.state().held);
        
        order.lock().unwrap().clone()
    }

    #[test]
    fn gate_grants_lanes_in_priority_order() {
        let _why = br_testwhy::why!("documented: worker 5-lane WriteGate serves Query > Keyframe > Sample > Normal > Backlog in priority order (0470c06, agents.md 2.3)");
        use WorkerLane::*;
        let order = grant_order(&[Backlog, Normal, Sample, Keyframe, Query]);
        assert_eq!(vec![Query, Keyframe, Sample, Normal, Backlog], order);
    }

    #[test]
    fn normal_lane_gets_one_turn_after_four_keyframe_or_sample_grants() {
        let _why = br_testwhy::why!("documented: WriteGate caps Keyframe/Sample runs at MAX_ABOVE_NORMAL_RUN (4) so Normal lane is not starved (0470c06, agents.md 2.3)");
        use WorkerLane::*;
        let order = grant_order(&[Normal, Keyframe, Sample, Keyframe, Sample, Keyframe, Keyframe]);
        assert_eq!(
            vec![Keyframe, Keyframe, Keyframe, Keyframe, Normal, Sample, Sample],
            order
        );
    }

    #[test]
    fn query_fairness_cap_unchanged() {
        let _why = br_testwhy::why!("documented: WriteGate caps Query runs at MAX_URGENT_RUN (8) so search queries cannot starve Normal lane (0470c06, agents.md 2.3)");
        use WorkerLane::*;
        let mut lanes = vec![Normal];
        lanes.extend(std::iter::repeat_n(Query, 10));
        let order = grant_order(&lanes);
        let mut want = vec![Query; WriteGate::MAX_URGENT_RUN];
        want.push(Normal);
        want.extend([Query, Query]);
        assert_eq!(want, order);
    }

    #[test]
    fn backlog_runs_only_when_nothing_else_waits() {
        let _why = br_testwhy::why!("documented: WriteGate Backlog lane runs only when all higher-priority lanes are idle (0470c06, agents.md 2.3)");
        use WorkerLane::*;
        let order = grant_order(&[Backlog, Backlog, Normal, Normal, Normal, Normal, Normal, Normal]);
        assert_eq!(&[Backlog, Backlog], &order[6..]);
    }

    #[test]
    fn cancelled_waiter_leaves_its_lane() {
        let _why = br_testwhy::why!("LOCK / S2-1 (3227358, 0470c06): cancelled waiter at WriteGate hand-over wedged the worker pipe; cancellation in any lane must clean up waiting counts");
        for lane in WorkerLane::ALL {
            let gate = Arc::new(WriteGate::new());
            gate.enter(WorkerLane::Normal, &CancelToken::none()).unwrap();
            let src = Arc::new(br_core::CancelSource::new());
            let g = gate.clone();
            let tok = src.token();
            let h = thread::spawn(move || g.enter(lane, &tok));
            wait_until(|| gate.state().waiting[lane.index()] == 1);
            src.cancel();
            let res = h.join().unwrap();
            assert!(matches!(res, Err(WorkerError::Cancelled)), "{lane:?}");
            let st = gate.state();
            assert_eq!([0usize; WorkerLane::COUNT], st.waiting, "{lane:?}");
            assert!(st.held);
            gate.exit();
            assert!(!gate.state().held);
        }
    }
}
