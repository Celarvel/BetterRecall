// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use br_contracts::worker_lanes::ExecLane;
use br_contracts::{BinaryFrame, FrameError, WorkerResponse};
use serde::Deserialize;

use crate::ZeroOnDrop;
use crate::hosting::Log;
use crate::protocol::errors::WorkerErrors;
use crate::protocol::handler::{RequestHandler, WorkerReply};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopExit {
    PipeClosed,
    Shutdown,
    Idle,
    ProtocolError,
    Cancelled,
}

pub enum FrameRead {
    Frame(ZeroOnDrop<Vec<u8>>, ZeroOnDrop<Vec<u8>>),
    TimedOut,
    Eof,
}

pub trait PipeIo: Sync {
    fn read_frame_idle(&self, idle_exit: Duration) -> Result<FrameRead, FrameError>;

    fn has_pending_input(&self) -> bool;

    fn write_frame(&self, header: &[u8], payload: &[u8]) -> Result<(), FrameError>;
}

struct KeepaliveState {
    active: bool,
    req_gen: u64,
    started: Instant,
    stop_all: bool,
    running: BTreeMap<u64, Instant>,
    next_token: u64,
}

impl KeepaliveState {
    fn begin(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        self.running.insert(token, Instant::now());
        self.refresh();
        token
    }

    fn end(&mut self, token: u64) {
        self.running.remove(&token);
        self.refresh();
    }

    fn refresh(&mut self) {
        match self.running.values().next().copied() {
            Some(oldest) => {
                if !self.active || oldest != self.started {
                    self.req_gen = self.req_gen.wrapping_add(1);
                }
                self.active = true;
                self.started = oldest;
            }
            None => self.active = false,
        }
    }
}

struct ActiveRequestGuard<'a> {
    state: &'a Mutex<KeepaliveState>,
    cv: &'a Condvar,
    token: u64,
}

impl Drop for ActiveRequestGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.end(self.token);
        self.cv.notify_all();
    }
}

struct StopAllGuard<'a> {
    state: &'a Mutex<KeepaliveState>,
    cv: &'a Condvar,
}

impl Drop for StopAllGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active = false;
        st.stop_all = true;
        self.cv.notify_all();
    }
}

type Job = (ZeroOnDrop<Vec<u8>>, ZeroOnDrop<Vec<u8>>);

const LANE_COUNT: usize = 3;

struct LaneState {
    queues: [VecDeque<Job>; LANE_COUNT],
    busy: [bool; LANE_COUNT],
    closing: bool,
    failed: Option<LoopExit>,
}

impl LaneState {
    fn idle(&self) -> bool {
        self.queues.iter().all(VecDeque::is_empty) && !self.busy.iter().any(|b| *b)
    }
}

struct Shared<'a, 'h> {
    pipe: &'a dyn PipeIo,
    handler: &'a RequestHandler<'h>,
    reply_lock: Mutex<()>,
    write_lock: Mutex<()>,
    ka_state: Mutex<KeepaliveState>,
    ka_cv: Condvar,
    lanes: Mutex<LaneState>,
    lanes_cv: Condvar,
}

impl Shared<'_, '_> {
    fn lanes(&self) -> std::sync::MutexGuard<'_, LaneState> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run_request(&self, header: &[u8], payload: &[u8]) -> WorkerReply {
        let token = {
            let mut st = self.ka_state.lock().expect("keepalive lock");
            let t = st.begin();
            self.ka_cv.notify_all();
            t
        };
        let _active_guard = ActiveRequestGuard {
            state: &self.ka_state,
            cv: &self.ka_cv,
            token,
        };
        self.handler.handle_raw(header, payload)
    }

    fn send_reply(&self, mut reply: WorkerReply) -> bool {
        // LOCK: take reply_lock before write_lock. It keeps attached reports in the order they are written; attaching can wait for the engine, so keepalives must not need it.
        let _r = self.reply_lock.lock().expect("reply lock");
        let attached_gen = self.handler.attach_fallbacks(&mut reply.header);
        let attached_seq = self.handler.attach_placement(&mut reply.header, reply.shutdown);
        // PRIVACY: wrap serialized replies in ZeroOnDrop so OCR and transcript text is wiped after writing to the pipe.
        let mut resp_header = ZeroOnDrop::new(
            serde_json::to_vec(&reply.header).expect("serialize worker response"),
        );
        let mut resp_payload = ZeroOnDrop::new(reply.payload);
        let oversized = resp_header.len() > BinaryFrame::MAX_HEADER_BYTES
            || resp_payload.len() > BinaryFrame::MAX_PAYLOAD_BYTES;
        if oversized {
            Log::warn(&format!(
                "reply too large for a frame (header {} B, payload {} B): internal error sent",
                resp_header.len(),
                resp_payload.len()
            ));
            resp_header = ZeroOnDrop::new(
                serde_json::to_vec(&WorkerResponse::err(
                    reply.header.id,
                    WorkerErrors::INTERNAL,
                ))
                .expect("serialize internal error response"),
            );
            resp_payload = ZeroOnDrop::new(Vec::new());
        }
        let ok = {
            let _w = self.write_lock.lock().expect("write lock");
            self.pipe.write_frame(&resp_header, &resp_payload).is_ok()
        };
        if ok && !oversized && let Some(fb_gen) = attached_gen {
            self.handler.mark_fallbacks_sent(fb_gen);
        }
        if ok && !oversized && let Some(seq) = attached_seq {
            self.handler.mark_placement_sent(seq);
        }
        ok
    }
}

struct CloseLanesGuard<'s, 'a, 'h> {
    shared: &'s Shared<'a, 'h>,
}

impl Drop for CloseLanesGuard<'_, '_, '_> {
    fn drop(&mut self) {
        self.shared.lanes().closing = true;
        self.shared.lanes_cv.notify_all();
    }
}

struct BusyGuard<'s, 'a, 'h> {
    shared: &'s Shared<'a, 'h>,
    index: usize,
    ok: bool,
}

impl Drop for BusyGuard<'_, '_, '_> {
    fn drop(&mut self) {
        let mut st = self.shared.lanes();
        st.busy[self.index] = false;
        if st.failed.is_none() {
            if std::thread::panicking() {
                st.failed = Some(LoopExit::ProtocolError);
            } else if !self.ok {
                st.failed = Some(LoopExit::PipeClosed);
            }
        }
        self.shared.lanes_cv.notify_all();
    }
}

#[derive(Deserialize)]
struct OpOnly {
    #[serde(default)]
    op: String,
}

fn exec_lane(header: &[u8]) -> ExecLane {
    serde_json::from_slice::<OpOnly>(header).map_or(ExecLane::Exclusive, |h| ExecLane::of(&h.op))
}

// PRIVACY: looks at the raw header instead of reading the text into a string that nobody wipes.
fn only_asks_if_loaded(header: &[u8]) -> bool {
    let has = |part: String| header.windows(part.len()).any(|w| w == part.as_bytes());
    has("\"text\":\"\"".to_string()) && has(format!("\"kind\":\"{}\"", br_contracts::KIND_QUERY_IF_LOADED))
}

fn lane_index(lane: ExecLane) -> Option<usize> {
    match lane {
        ExecLane::Ocr => Some(0),
        ExecLane::Main => Some(1),
        ExecLane::Audio => Some(2),
        ExecLane::Exclusive => None,
    }
}

fn lane_thread(shared: &Shared<'_, '_>, index: usize) {
    loop {
        let job = {
            let mut st = shared.lanes();
            loop {
                if st.closing {
                    return;
                }
                if let Some(j) = st.queues[index].pop_front() {
                    st.busy[index] = true;
                    break j;
                }
                st = shared.lanes_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let mut busy = BusyGuard {
            shared,
            index,
            ok: true,
        };
        let reply = shared.run_request(&job.0, &job.1);
        drop(job);
        busy.ok = shared.send_reply(reply);
    }
}

pub struct WorkerLoop;

impl WorkerLoop {
    pub const KEEPALIVE_EVERY: Duration = Duration::from_secs(20);
    pub const KEEPALIVE_MAX: Duration = Duration::from_secs(15 * 60);

    pub fn run(
        pipe: &dyn PipeIo,
        handler: &RequestHandler<'_>,
        idle_exit: Duration,
        keepalive_every: Duration,
        keepalive_max: Duration,
    ) -> LoopExit {
        let shared = Shared {
            pipe,
            handler,
            reply_lock: Mutex::new(()),
            write_lock: Mutex::new(()),
            ka_state: Mutex::new(KeepaliveState {
                active: false,
                req_gen: 0,
                started: Instant::now(),
                stop_all: false,
                running: BTreeMap::new(),
                next_token: 0,
            }),
            ka_cv: Condvar::new(),
            lanes: Mutex::new(LaneState {
                queues: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
                busy: [false; LANE_COUNT],
                closing: false,
                failed: None,
            }),
            lanes_cv: Condvar::new(),
        };
        let keepalive_header =
            serde_json::to_vec(&WorkerResponse::ok(0)).expect("serialize keepalive");

        std::thread::scope(|scope| {
            let shared = &shared;
            let keepalive_header = &keepalive_header;
            let _stop_guard = StopAllGuard {
                state: &shared.ka_state,
                cv: &shared.ka_cv,
            };
            scope.spawn(move || {
                keepalive_thread(
                    shared.pipe,
                    &shared.write_lock,
                    &shared.ka_state,
                    &shared.ka_cv,
                    keepalive_header,
                    keepalive_every,
                    keepalive_max,
                );
            });
            let _close_guard = CloseLanesGuard { shared };
            for (index, name) in [
                "BetterRecall.WorkerOcrLane",
                "BetterRecall.WorkerMainLane",
                "BetterRecall.WorkerAudioLane",
            ]
                .into_iter()
                .enumerate()
            {
                std::thread::Builder::new()
                    .name(name.to_string())
                    .spawn_scoped(scope, move || lane_thread(shared, index))
                    .expect("spawn worker lane");
            }

            let mut last_use = Instant::now();
            loop {
                if let Some(exit) = shared.lanes().failed {
                    return exit;
                }
                let left = idle_exit.saturating_sub(last_use.elapsed()).max(Duration::from_millis(1));
                let (req_header, req_payload) = match pipe.read_frame_idle(left) {
                    Ok(FrameRead::Frame(h, p)) => (h, p),
                    Ok(FrameRead::Eof) => return LoopExit::PipeClosed,
                    Ok(FrameRead::TimedOut) => {
                        last_use = Instant::now();
                        if pipe.has_pending_input() {
                            Log::info("idle exit skipped: a request arrived");
                            continue;
                        }
                        if !shared.lanes().idle() {
                            continue;
                        }
                        if handler.engine_loading() {
                            let write_ok = {
                                let _w = shared.write_lock.lock().expect("write lock");
                                pipe.write_frame(keepalive_header, &[]).is_ok()
                            };
                            if !write_ok {
                                return LoopExit::PipeClosed;
                            }
                            continue;
                        }
                        Log::info(&format!(
                            "idle for {:.0} s, exiting",
                            idle_exit.as_secs_f64()
                        ));
                        return LoopExit::Idle;
                    }
                    Err(FrameError::UnexpectedEof) => return LoopExit::PipeClosed,
                    Err(FrameError::Io(ref e)) if is_closed_io(e) => return LoopExit::PipeClosed,
                    Err(e) => {
                        Log::warn(&format!("framing error: {e}"));
                        return LoopExit::ProtocolError;
                    }
                };

                if !only_asks_if_loaded(&req_header) {
                    last_use = Instant::now();
                }
                if let Some(index) = lane_index(exec_lane(&req_header)) {
                    let mut st = shared.lanes();
                    if let Some(exit) = st.failed {
                        return exit;
                    }
                    st.queues[index].push_back((req_header, req_payload));
                    drop(st);
                    shared.lanes_cv.notify_all();
                    continue;
                }

                {
                    let st = shared
                        .lanes_cv
                        .wait_while(shared.lanes(), |st| !st.idle() && st.failed.is_none())
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(exit) = st.failed {
                        return exit;
                    }
                }
                let reply = shared.run_request(&req_header, &req_payload);
                drop((req_header, req_payload));
                let shutdown = reply.shutdown;
                if !shared.send_reply(reply) {
                    return LoopExit::PipeClosed;
                }
                if shutdown {
                    return LoopExit::Shutdown;
                }
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn keepalive_thread(
    pipe: &dyn PipeIo,
    write_lock: &Mutex<()>,
    ka_state: &Mutex<KeepaliveState>,
    ka_cv: &Condvar,
    keepalive_header: &[u8],
    every: Duration,
    max: Duration,
) {
    loop {
        let (my_gen, started) = {
            let mut st = ka_state.lock().expect("keepalive lock");
            while !st.active && !st.stop_all {
                st = ka_cv.wait(st).expect("keepalive wait");
            }
            if st.stop_all {
                return;
            }
            (st.req_gen, st.started)
        };

        let mut next_beat = (started + every).max(Instant::now());
        let max_until = started + max;

        loop {
            {
                let mut st = ka_state.lock().expect("keepalive lock");
                while st.active && !st.stop_all && st.req_gen == my_gen {
                    let rem = next_beat.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let (guard, timeout_res) = ka_cv.wait_timeout(st, rem).expect("keepalive wait");
                    st = guard;
                    if timeout_res.timed_out() {
                        break;
                    }
                }
                if st.stop_all {
                    return;
                }
                if !st.active || st.req_gen != my_gen {
                    break;
                }
            }

            if Instant::now() >= max_until {
                Log::warn(&format!(
                    "request still running after {:.0} min: keepalive stopped",
                    max.as_secs_f64() / 60.0
                ));
                let mut st = ka_state.lock().expect("keepalive lock");
                while st.active && !st.stop_all && st.req_gen == my_gen {
                    st = ka_cv.wait(st).expect("keepalive wait");
                }
                if st.stop_all {
                    return;
                }
                break;
            }

            // LOCK: take write_lock before ka_state, re-check active/req_gen under both, and drop ka_state before blocking pipe.write_frame.
            let write_ok = {
                let _w = write_lock.lock().expect("write lock");
                let still_active = {
                    let st = ka_state.lock().expect("keepalive lock");
                    st.active && !st.stop_all && st.req_gen == my_gen
                };
                if !still_active {
                    break;
                }
                pipe.write_frame(keepalive_header, &[]).is_ok()
            };
            if !write_ok {
                let mut st = ka_state.lock().expect("keepalive lock");
                while st.active && !st.stop_all && st.req_gen == my_gen {
                    st = ka_cv.wait(st).expect("keepalive wait");
                }
                if st.stop_all {
                    return;
                }
                break;
            }
            next_beat += every;
        }
    }
}

fn is_closed_io(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
    ) || matches!(e.raw_os_error(), Some(109 | 233 | 38))
}
