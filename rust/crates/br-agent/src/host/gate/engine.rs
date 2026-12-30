// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate scheduler thread, timer heap, action pool and run state machine.

mod action_jobs;
mod event_data;
mod runs;
mod steps;
use action_jobs::*;
pub(crate) use action_jobs::on_network_drive;
use runs::*;
use event_data::*;

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::Serialize;
use serde_json::{Map, Value, json};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::WindowsProgramming::DRIVE_REMOTE;
use windows::core::PCWSTR;

use crate::native::to_wide_z;
use crate::scheduling::Governance;

use super::actions::{
    GateConfig, ProgramIo, RateLimiter, run_http, run_powershell, run_program_outbound, run_write_file,
};
use super::expr::{EvalContext, Expr, ExprRoot, Template, glob_match};
use super::integrations::IntegrationSwitches;
use super::protect::ProtectScan;
use super::shots::{ReplyBox, ReplyOutcome, ShotDest, ShotImage, ShotRequest};
use super::model::{CHANGELOG_IMAGE, 
    ActionDef, DEFAULT_ACTION_TIMEOUT_MS, GateLimits, HttpMethod, JoinMode, MAX_ACTION_TIMEOUT_MS,
    MAX_PROGRAM_STDIN,
    MessageFrom, OnBusy, PayloadTemplate, RuleDef, RuleSet, StepDef, TriggerKind, ValueExpr,
    check_json_payload_size, clamp_json_payload, extract_http_host, is_local_host,
    steps_have_reply,
};

const SAVE_VARS_DEBOUNCE_MS: i64 = 5_000;
const MAX_RULE_QUEUE: usize = 16;
const ACTION_POOL_THREADS: usize = 2;
const QUICK_POOL_THREADS: usize = 1;
const MAX_MESSAGE_HOPS: u8 = 8;
const MAX_DRAIN_PER_PASS: usize = 64;
const MAX_BUSY_PASSES: u32 = 64;
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const CLOCK_JUMP_MS: i64 = 2_000;
const SMALL_CLOCK_CHANGE_MS: i64 = 10 * 60_000;
const MAX_STEPS_PER_RUN: u32 = 10_000;
const MAX_STEP_RECORDS: usize = 200;
const MAX_ERROR_CHARS: usize = 300;
const OWN_LOCK_GRACE: Duration = Duration::from_secs(1);
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(2);

type OldRuleMeta = (Option<Stamp>, Option<Stamp>, Option<String>, bool);
type OldTimer = (String, u64, Option<i64>, Option<i64>);
type FinishAction = (Result<Vec<BranchMergeData>, String>, Vec<u64>);
type BranchMergeData = (HashMap<String, Value>, HashMap<String, Value>);
type TaintMap = HashMap<String, Taint>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
enum Taint {
    #[default]
    Clean,
    AppName,
    Full,
}

#[derive(Debug, Clone, Default)]
struct RunTaint {
    payload: TaintMap,
    locals: TaintMap,
    steps: TaintMap,
    last: Taint,
}

#[derive(Debug, Clone)]
struct Firing {
    payload: Value,
    desc: String,
    hop: u8,
    outside: bool,
    taint: TaintMap,
    vars: VarsMark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateLogLevel {
    Info,
    Warn,
    Error,
}

pub trait GateHost: Send + Sync + 'static {
    fn ipc(&self, rule: &str, line: &str, relock_ok: bool, outside: bool, started_by: Option<(String, i64)>) -> Result<String, String>;
    fn notify(&self, title: &str, text: &str);
    fn log(&self, level: GateLogLevel, line: &str);
    fn save_vars(&self, vars_json: &str) -> bool;
    fn missed_while_paused(&self, _rule: &str) {}
    fn audit(&self, _verb: &str, _ok: bool) {}
    fn screenshot(&self, _rule: &str, _req: &ShotRequest, _cancel: &AtomicBool) -> Result<ShotImage, String> {
        Err("Screenshots are not available.".to_string())
    }
    fn confirm_shot(&self, _rule: &str, _dest: &ShotDest, _img: &ShotImage, _cancel: &AtomicBool) -> Result<bool, String> {
        Err(super::shots::ERR_SHOT_BLOCKED.to_string())
    }
    fn shot_audit(&self, _rule: &str, _dest: &ShotDest, _bytes: usize, _outcome: &str) {}
    fn changelog_banner(&self) -> Option<ShotImage> {
        None
    }
    fn public_event(&self, _line: &str) {}
    fn program_starts(&self) {}
    fn wall_ms(&self) -> i64 {
        now_ms()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateNews {
    pub ts: i64,
    pub successful: bool,
    pub version: String,
    pub running: String,
    pub recording: bool,
    pub reason: String,
    pub changelog: String,
    pub changelog_url: String,
    pub banner: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageOrigin {
    Rule,
    Outside,
    Mcp,
}

impl MessageOrigin {
    pub fn parse(source: &str) -> Option<Self> {
        match source {
            "outside" => Some(Self::Outside),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }

    fn heard_by(self, from: MessageFrom) -> bool {
        match self {
            MessageOrigin::Rule => matches!(from, MessageFrom::Rules | MessageFrom::Any),
            MessageOrigin::Outside => matches!(from, MessageFrom::Outside | MessageFrom::Any),
            MessageOrigin::Mcp => matches!(from, MessageFrom::Outside | MessageFrom::Mcp | MessageFrom::Any),
        }
    }
}

#[derive(Debug, Clone)]
pub enum GateEvent {
    Capture {
        id: String,
        ts: i64,
        kind: String,
        app: String,
        title: Option<String>,
        text: Option<String>,
        entities: Vec<String>,
    },
    Transcript {
        ts: i64,
        delay_ms: i64,
        source: String,
        text: String,
    },
    Blocked {
        ts: i64,
        delay_ms: i64,
        app: String,
        reason: String,
    },
    Dropped {
        ts: i64,
        reason: String,
    },
    AppSwitch {
        app: String,
        title: String,
    },
    Idle,
    Active,
    Locked,
    Unlocked,
    Paused,
    Resumed,
    Power {
        on_battery: bool,
        percent: Option<u8>,
        before: Option<u8>,
        switched: bool,
    },
    Started,
    AppProcess {
        exit: bool,
        path: String,
        pid: u32,
    },
    Model {
        kind: String,
        result: &'static str,
        component: String,
        fallback: String,
        ts: i64,
        delay_ms: i64,
    },
    HomeAssistant {
        ts: i64,
        entity: String,
        from: Option<String>,
        to: Option<String>,
    },
    Update(UpdateNews),
    Message {
        name: String,
        payload: Value,
        origin: MessageOrigin,
        tainted: bool,
    },
    File {
        folder: String,
        path: String,
        name: String,
        event: &'static str,
    },
}

#[derive(Debug, Clone)]
pub enum HeldDrop {
    Panic,
    Purge {
        ids: HashSet<String>,
        from: Option<i64>,
        to: Option<i64>,
        by_user: bool,
    },
}

#[derive(Debug, Clone, Copy, Default)]
struct VarsMark {
    epoch: u64,
    holds: bool,
}

impl VarsMark {
    fn join(self, other: Self) -> Self {
        Self { epoch: self.epoch.min(other.epoch), holds: self.holds || other.holds }
    }
}

impl HeldDrop {
    // PRIVACY: None = the source of the data cannot be told; a purge by the user drops that too.
    fn is_deleted(&self, desc: &str, payload: &Value) -> Option<bool> {
        let HeldDrop::Purge { ids, from, to, .. } = self else {
            return Some(true);
        };
        let ts = payload.get("ts").and_then(Value::as_i64);
        let in_window = matches!((from, to, ts), (Some(f), Some(t), Some(ts)) if ts >= *f && ts <= *t);
        if desc.starts_with("capture:") {
            let id = payload.get("id").and_then(Value::as_str);
            return id.map(|id| in_window || ids.contains(id));
        }
        if desc.starts_with("transcript:") {
            return (in_window || from.is_some()).then_some(in_window);
        }
        let never_captured = desc.starts_with("home_assistant:")
            || matches!(desc, "app_open" | "app_exit" | "file")
            || (desc.starts_with("manual:") && payload.get("payload").is_none());
        never_captured.then_some(false)
    }

    fn unknown(&self) -> bool {
        matches!(self, HeldDrop::Panic | HeldDrop::Purge { by_user: true, .. })
    }

    fn clears_vars(&self) -> bool {
        matches!(self, HeldDrop::Purge { by_user: true, .. })
    }

    fn hits_firing(&self, fire: &Firing) -> bool {
        if self.clears_vars() && fire.vars.holds {
            return true;
        }
        let outside = desc_tainted(&fire.desc) || max_taint(&fire.taint) > Taint::Clean;
        outside && self.is_deleted(&fire.desc, &fire.payload).unwrap_or(self.unknown())
    }

    fn hits_run(&self, run: &RunState) -> bool {
        if self.clears_vars() && run.vars.holds {
            return true;
        }
        let read_more = (run.tainted && !desc_tainted(&run.trigger_desc))
            || !run.images.is_empty()
            || run.taint.last > Taint::Clean
            || max_taint(&run.taint.steps) > Taint::Clean
            || max_taint(&run.taint.locals) > Taint::Clean
            || run.stack.iter().any(|f| f.for_each.as_ref().is_some_and(|e| e.taint > Taint::Clean));
        let outside = read_more
            || run.tainted
            || max_taint(&run.taint.payload) > Taint::Clean;
        if !outside {
            return false;
        }
        match self.is_deleted(&run.trigger_desc, &run.payload) {
            Some(true) => true,
            Some(false) => read_more && self.unknown(),
            None => self.unknown(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleStatus {
    pub name: String,
    pub enabled: bool,
    pub trigger: String,
    pub last_run: Option<i64>,
    pub last_result: Option<String>,
    pub running: u32,
    pub locked_run: bool,
    pub while_locked: bool,
    pub while_locked_default: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub run_id: u64,
    pub rule: String,
    pub start: i64,
    pub end: Option<i64>,
    pub result: String,
    pub dry: bool,
    pub trigger: String,
    pub steps: Vec<StepRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub step: String,
    pub result: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateStatus {
    pub rules: u32,
    pub enabled: u32,
    pub running: u32,
    pub paused: bool,
}

type RunHistory = Arc<VecDeque<Arc<RunRecord>>>;

#[derive(Default)]
struct SharedSnapshot {
    rules: Vec<RuleStatus>,
    history: HashMap<String, RunHistory>,
    status: GateStatus,
}

struct LiveThreads {
    count: Mutex<usize>,
    cvar: Condvar,
}

impl LiveThreads {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            count: Mutex::new(0),
            cvar: Condvar::new(),
        })
    }

    fn inc(&self) {
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        *c += 1;
    }

    fn dec(&self) {
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        *c = c.saturating_sub(1);
        self.cvar.notify_all();
    }

    fn wait_zero(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        while *c > 0 {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (guard, _) = self
                .cvar
                .wait_timeout(c, rem)
                .unwrap_or_else(|e| e.into_inner());
            c = guard;
        }
        true
    }
}

struct ThreadGuard(Arc<LiveThreads>);

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        self.0.dec();
    }
}

struct EngineInner {
    host: Arc<dyn GateHost>,
    tx: Mutex<Option<mpsc::Sender<SchedMsg>>>,
    snapshot: Arc<Mutex<SharedSnapshot>>,
    shutdown: Arc<AtomicBool>,
    live: Arc<LiveThreads>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
    switches: Arc<IntegrationSwitches>,
    replies: Arc<ReplyBox>,
    hold: Arc<HoldFlags>,
}

#[derive(Default)]
struct HoldFlags {
    paused: AtomicBool,
    locked: AtomicBool,
    default_while_locked: AtomicBool,
}

impl HoldFlags {
    fn held(&self, while_locked: Option<bool>) -> bool {
        self.paused.load(Ordering::Acquire)
            || (self.locked.load(Ordering::Acquire)
                && !while_locked.unwrap_or(self.default_while_locked.load(Ordering::Acquire)))
    }
}

#[derive(Clone)]
pub struct GateEngine {
    inner: Arc<EngineInner>,
}

impl GateEngine {
    pub fn start(
        host: Arc<dyn GateHost>,
        cfg: GateConfig,
        vars_json: Option<&str>,
    ) -> GateEngine {
        let (sched_tx, sched_rx) = mpsc::channel::<SchedMsg>();
        let (act_tx, act_rx) = mpsc::channel::<ActionJob>();
        let (quick_tx, quick_rx) = mpsc::channel::<ActionJob>();
        let act_rx = Arc::new(Mutex::new(act_rx));
        let quick_rx = Arc::new(Mutex::new(quick_rx));
        let snapshot = Arc::new(Mutex::new(SharedSnapshot::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let live = LiveThreads::new();
        let switches = Arc::new(IntegrationSwitches::from_cfg(&cfg));
        let replies = Arc::new(ReplyBox::default());
        let hold = Arc::new(HoldFlags::default());
        let mut threads = Vec::with_capacity(1 + ACTION_POOL_THREADS + QUICK_POOL_THREADS);

        let lanes = [(&act_rx, ACTION_POOL_THREADS), (&quick_rx, QUICK_POOL_THREADS)];
        for lane in lanes.iter().flat_map(|(rx, n)| std::iter::repeat_n(*rx, *n)) {
            let rx = lane.clone();
            let tx_back = sched_tx.clone();
            let host_c = host.clone();
            let shutdown_c = shutdown.clone();
            let switches_c = switches.clone();
            let hold_c = hold.clone();
            let live_c = live.clone();
            live_c.inc();
            match thread::Builder::new()
                .name("BetterRecall.GateAction".to_string())
                .spawn(move || {
                    let _guard = ThreadGuard(live_c);
                    action_worker(rx, tx_back, host_c, shutdown_c, switches_c, hold_c);
                }) {
                Ok(h) => threads.push(h),
                Err(_) => live.dec(),
            }
        }

        let (initial_vars, initial_tainted) = parse_persisted_vars(vars_json);

        let snap_c = snapshot.clone();
        let shutdown_c = shutdown.clone();
        let sched_tx_c = sched_tx.clone();
        let host_c = host.clone();
        let live_c = live.clone();
        let replies_c = replies.clone();
        live_c.inc();
        match thread::Builder::new()
            .name("BetterRecall.RecallGate".to_string())
            .spawn(move || {
                let _guard = ThreadGuard(live_c);
                Governance::apply_eco_qos_to_current_thread();
                let mut sched = Scheduler::new(
                    host_c,
                    cfg,
                    initial_vars,
                    initial_tainted,
                    act_tx,
                    quick_tx,
                    sched_tx_c,
                    snap_c,
                    shutdown_c,
                );
                sched.replies = replies_c;
                sched.run_loop(sched_rx);
            }) {
            Ok(h) => threads.push(h),
            Err(_) => live.dec(),
        }

        GateEngine {
            inner: Arc::new(EngineInner {
                host,
                tx: Mutex::new(Some(sched_tx)),
                snapshot,
                shutdown,
                live,
                threads: Mutex::new(threads),
                switches,
                replies,
                hold,
            }),
        }
    }

    pub fn load(&self, set: RuleSet) {
        self.send(SchedMsg::Load(set));
    }

    pub fn set_config(&self, cfg: GateConfig) {
        self.inner.switches.store(&cfg);
        self.send(SchedMsg::SetConfig(cfg));
    }

    pub fn event(&self, e: GateEvent) {
        self.send(SchedMsg::Event(e));
    }

    pub fn event_for(&self, e: GateEvent, rules: Vec<String>) {
        self.send(SchedMsg::EventFor(e, rules));
    }

    pub fn run_from(
        &self,
        rule: &str,
        dry: bool,
        source: &str,
        payload: Option<Value>,
        caller: Option<String>,
    ) -> Result<u64, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let msg = SchedMsg::ManualRun {
            rule: rule.to_string(),
            dry,
            source: source.to_string(),
            payload,
            caller,
            reply: reply_tx,
        };
        if !self.send(msg) {
            return Err("gate engine is shut down".to_string());
        }
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "gate engine did not respond".to_string())?
    }

    pub fn emit_outside(&self, name: &str, origin: MessageOrigin, payload: Option<Value>) -> Result<usize, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let msg = SchedMsg::OutsideEmit {
            name: name.to_string(),
            origin,
            payload,
            reply: reply_tx,
        };
        if !self.send(msg) {
            return Err("gate engine is shut down".to_string());
        }
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "gate engine did not respond".to_string())?
    }

    pub fn drop_held(&self, what: HeldDrop) {
        self.send(SchedMsg::DropHeld { what, again: false });
    }

    pub fn set_paused(&self, paused: bool, locked: bool, default_while_locked: bool) {
        let hold = &self.inner.hold;
        let flags = [(&hold.default_while_locked, default_while_locked, true), (&hold.locked, locked, false), (&hold.paused, paused, false)];
        // LOCK: a flag that holds steps follows the message and one that frees them goes before it; a worker that hands a step back always meets a scheduler that knows why, else the two pass the step to and fro and use up the action limit.
        let store = |frees: bool| {
            for (flag, value, free_value) in flags {
                if (value == free_value) == frees {
                    flag.store(value, Ordering::Release);
                }
            }
        };
        store(true);
        self.send(SchedMsg::SetPaused {
            paused,
            locked,
            default_while_locked,
        });
        store(false);
    }

    pub fn wait_reply(&self, run_id: u64, timeout: Duration) -> ReplyOutcome {
        self.inner.replies.wait(run_id, timeout)
    }

    pub fn cancel_shots(&self) {
        super::shots::cancel_all();
        self.inner.replies.clear();
        self.send(SchedMsg::CancelShots);
    }

    pub fn list(&self) -> Vec<RuleStatus> {
        self.inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rules
            .clone()
    }

    pub fn history(&self, rule: &str) -> Vec<RunRecord> {
        let history = self
            .inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .history
            .get(rule)
            .cloned()
            .unwrap_or_default();
        history.iter().map(|r| RunRecord::clone(r)).collect()
    }

    pub fn status(&self) -> GateStatus {
        self.inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }

    pub fn shutdown(&self) {
        super::shots::cancel_all();
        self.inner.replies.clear();
        self.inner.shutdown.store(true, Ordering::Release);
        if let Some(tx) = self
            .inner
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.send(SchedMsg::Shutdown);
        }
        let handles: Vec<thread::JoinHandle<()>> = self
            .inner
            .threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        if self.inner.live.wait_zero(SHUTDOWN_DEADLINE) {
            for h in handles {
                let _ = h.join();
            }
        } else {
            self.inner.host.log(
                GateLogLevel::Warn,
                "gate shutdown timed out after 2s; detaching remaining threads",
            );
            drop(handles);
        }
    }

    fn send(&self, msg: SchedMsg) -> bool {
        let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref tx) = *guard {
            tx.send(msg).is_ok()
        } else {
            false
        }
    }
}

enum SchedMsg {
    Load(RuleSet),
    SetConfig(GateConfig),
    Event(GateEvent),
    EventFor(GateEvent, Vec<String>),
    EmittedMessage {
        name: String,
        payload: Value,
        hop: u8,
        tainted: bool,
        outside: bool,
        taint: TaintMap,
        vars: VarsMark,
    },
    OutsideEmit {
        name: String,
        origin: MessageOrigin,
        payload: Option<Value>,
        reply: mpsc::SyncSender<Result<usize, String>>,
    },
    DropHeld {
        what: HeldDrop,
        again: bool,
    },
    ManualRun {
        rule: String,
        dry: bool,
        source: String,
        payload: Option<Value>,
        caller: Option<String>,
        reply: mpsc::SyncSender<Result<u64, String>>,
    },
    CancelShots,
    SetPaused {
        paused: bool,
        locked: bool,
        default_while_locked: bool,
    },
    ActionStarted {
        run_id: u64,
        token: u64,
        timeout: Duration,
    },
    ActionHeld {
        run_id: u64,
        token: u64,
    },
    ActionDone {
        run_id: u64,
        token: u64,
        res: Result<Value, String>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
struct TimerEntry {
    due_ms: i64,
    seq: u64,
    kind: TimerKind,
}

#[derive(Debug, Clone)]
enum TimerKind {
    Schedule { rule: String, token: u64 },
    Debounce { rule: String, token: u64 },
    RunResume { run_id: u64, token: u64 },
    RunRetry { run_id: u64, token: u64 },
    WaitTimeout { run_id: u64, token: u64 },
    ActionTimeout { run_id: u64, token: u64 },
    CallTimeout { run_id: u64, token: u64 },
    ParallelTimeout { run_id: u64, token: u64 },
    SaveVars,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.due_ms == other.due_ms && self.seq == other.seq
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        other
            .due_ms
            .cmp(&self.due_ms)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct QueuedTrigger {
    fire: Firing,
    parent_call: Option<(u64, u64)>,
    call_chain: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy)]
struct Stamp {
    wall: i64,
    steady: i64,
}

impl Stamp {
    fn now() -> Self {
        Self { wall: now_ms(), steady: steady_ms() }
    }
}

struct RuleRuntime {
    def: RuleDef,
    last_run: Option<Stamp>,
    last_finished: Option<Stamp>,
    last_result: Option<String>,
    locked_run: bool,
    sched_token: u64,
    clock_due: Option<i64>,
    clock_fired: Option<i64>,
    debounce_token: u64,
    debounce_pending: Option<Firing>,
    missed_while_paused: Option<Firing>,
    queue: VecDeque<QueuedTrigger>,
    history: RunHistory,
}

impl RuleRuntime {
    fn new(def: RuleDef, sched_token: u64, debounce_token: u64) -> Self {
        Self {
            def,
            last_run: None,
            last_finished: None,
            last_result: None,
            locked_run: false,
            sched_token,
            clock_due: None,
            clock_fired: None,
            debounce_token,
            debounce_pending: None,
            missed_while_paused: None,
            queue: VecDeque::new(),
            history: RunHistory::default(),
        }
    }

    fn push_history(&mut self, record: RunRecord) {
        let history = Arc::make_mut(&mut self.history);
        history.push_front(Arc::new(record));
        history.truncate(GateLimits::HISTORY_PER_RULE);
    }
}

struct ExecFrame {
    steps: Vec<StepDef>,
    idx: usize,
    attempt: u32,
    for_each: Option<ForEachState>,
}

struct ForEachState {
    item_var: String,
    items: Vec<Value>,
    item_idx: usize,
    taint: Taint,
}

enum WaitState {
    Ready,
    PausedAtStep,
    Sleeping(u64),
    Retrying(u64),
    WaitingForAction {
        token: u64,
        action_cancel: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    },
    WaitingForMsg {
        token: u64,
        message: String,
        where_expr: Option<Expr>,
    },
    WaitingForCall {
        token: u64,
        child_id: Option<u64>,
        target_rule: String,
    },
    WaitingForParallel {
        token: u64,
        join: JoinMode,
        total: usize,
        succeeded: usize,
        failed: usize,
        last_err: Option<String>,
        child_ids: Vec<u64>,
        branch_merges: Vec<Option<BranchMergeData>>,
    },
}

struct RunState {
    run_id: u64,
    rule_name: String,
    trigger_desc: String,
    dry: bool,
    locked_run: bool,
    internal: bool,
    hop: u8,
    start_ms: i64,
    started: Instant,
    payload: Value,
    steps_results: HashMap<String, Value>,
    locals: HashMap<String, Value>,
    steps_written: HashMap<String, Value>,
    locals_written: HashMap<String, Value>,
    dry_vars: Option<HashMap<String, Value>>,
    step_records: Vec<StepRecord>,
    suppressed_records: u32,
    steps_executed: Arc<AtomicU32>,
    call_chain: Vec<String>,
    stack: Vec<ExecFrame>,
    wait: WaitState,
    cancel: Arc<AtomicBool>,
    parent_call: Option<(u64, u64)>,
    parent_parallel: Option<(u64, u64, usize)>,
    last_value: Value,
    tainted: bool,
    outside: bool,
    taint: RunTaint,
    images: HashMap<String, Arc<ShotImage>>,
    reply_run: Option<(u64, String)>,
    own_lock: Option<Instant>,
    vars: VarsMark,
}

struct Scheduler {
    host: Arc<dyn GateHost>,
    cfg: GateConfig,
    vars: HashMap<String, Value>,
    var_defaults: HashMap<String, Value>,
    vars_epoch: u64,
    clock_shift: i64,
    clock_zone: i32,
    vars_dirty: bool,
    vars_clear_owed: bool,
    vars_save_scheduled: bool,
    rules: Vec<RuleRuntime>,
    rule_index: HashMap<String, usize>,
    runs: HashMap<u64, RunState>,
    ready_queue: VecDeque<u64>,
    ready_set: HashSet<u64>,
    waiters: HashMap<String, Vec<u64>>,
    timers: BinaryHeap<TimerEntry>,
    timer_seq: u64,
    next_token: u64,
    next_run_id: u64,
    rate_limiter: RateLimiter,
    paused: bool,
    locked: bool,
    default_while_locked: bool,
    current_run: Option<u64>,
    act_tx: mpsc::Sender<ActionJob>,
    quick_tx: mpsc::Sender<ActionJob>,
    sched_tx: mpsc::Sender<SchedMsg>,
    snapshot: Arc<Mutex<SharedSnapshot>>,
    shutdown: Arc<AtomicBool>,
    tainted_vars: TaintMap,
    replies: Arc<ReplyBox>,
    shot_slots: Arc<Mutex<HashMap<u64, Arc<ShotImage>>>>,
    remote_http: HashMap<u64, (u64, String)>,
}

impl Scheduler {
    #[allow(clippy::too_many_arguments)]
    fn new(
        host: Arc<dyn GateHost>,
        cfg: GateConfig,
        vars: HashMap<String, Value>,
        tainted_vars: TaintMap,
        act_tx: mpsc::Sender<ActionJob>,
        quick_tx: mpsc::Sender<ActionJob>,
        sched_tx: mpsc::Sender<SchedMsg>,
        snapshot: Arc<Mutex<SharedSnapshot>>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            clock_shift: host.wall_ms() - steady_ms(),
            host,
            cfg,
            vars,
            var_defaults: HashMap::new(),
            vars_epoch: 0,
            clock_zone: Local::now().offset().local_minus_utc(),
            vars_dirty: false,
            vars_clear_owed: false,
            vars_save_scheduled: false,
            rules: Vec::new(),
            rule_index: HashMap::new(),
            runs: HashMap::new(),
            ready_queue: VecDeque::new(),
            ready_set: HashSet::new(),
            waiters: HashMap::new(),
            timers: BinaryHeap::new(),
            timer_seq: 0,
            next_token: 1,
            next_run_id: 1,
            rate_limiter: RateLimiter::new(60),
            paused: false,
            locked: false,
            default_while_locked: true,
            current_run: None,
            act_tx,
            quick_tx,
            sched_tx,
            snapshot,
            shutdown,
            tainted_vars,
            replies: Arc::new(ReplyBox::default()),
            shot_slots: Arc::new(Mutex::new(HashMap::new())),
            remote_http: HashMap::new(),
        }
    }

    fn alloc_token(&mut self) -> u64 {
        let t = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        t
    }

    fn enqueue_ready(&mut self, run_id: u64) {
        if self.ready_set.insert(run_id) {
            self.ready_queue.push_back(run_id);
        }
    }

    fn drain_ready(&mut self) {
        while let Some(run_id) = self.ready_queue.pop_front() {
            self.ready_set.remove(&run_id);
            self.current_run = Some(run_id);
            let res = catch_unwind(AssertUnwindSafe(|| self.advance_run_one_burst(run_id)));
            self.current_run = None;
            if res.is_err() {
                self.host
                    .log(GateLogLevel::Error, "gate run recovered from internal panic");
                self.finish_run(run_id, "error: internal error".to_string(), false);
            }
        }
    }

    fn recover_panicked_run(&mut self) {
        if let Some(run_id) = self.current_run.take() {
            self.finish_run(run_id, "error: internal error".to_string(), false);
        }
    }

    fn run_loop(&mut self, rx: mpsc::Receiver<SchedMsg>) {
        self.publish_snapshot();
        let (mut drained, mut busy_passes) = (0usize, 0u32);
        loop {
            // LOCK: timers run once no message is left from before `now` and the runs it woke have moved on, so an answer that came in time never loses to its own timeout.
            let now = steady_ms();
            while drained < MAX_DRAIN_PER_PASS {
                let Ok(m) = rx.try_recv() else {
                    break;
                };
                drained += 1;
                if self.handle_msg_caught(m) {
                    self.flush_shutdown();
                    return;
                }
            }
            busy_passes = if drained > 0 { busy_passes + 1 } else { 0 };
            let timers = busy_passes == 0 || busy_passes.is_multiple_of(MAX_BUSY_PASSES);
            drained = 0;

            if catch_unwind(AssertUnwindSafe(|| {
                if timers {
                    self.process_due_timers(now);
                    self.process_clock_rules();
                }
                self.drain_ready();
                self.maybe_compact_timers();
            }))
            .is_err()
            {
                self.host
                    .log(GateLogLevel::Error, "gate scheduler timer pass recovered from panic");
                self.recover_panicked_run();
            }
            self.publish_snapshot();

            let wait = if busy_passes == 0 { self.next_timeout() } else { Some(Duration::ZERO) };
            let first = match wait {
                Some(d) => match rx.recv_timeout(d) {
                    Ok(m) => Some(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };

            if let Some(m) = first {
                drained = 1;
                if self.handle_msg_caught(m) {
                    break;
                }
            }
        }
        self.flush_shutdown();
    }

    fn handle_msg_caught(&mut self, msg: SchedMsg) -> bool {
        catch_unwind(AssertUnwindSafe(|| self.handle_msg(msg))).unwrap_or_else(|_| {
            self.host.log(GateLogLevel::Error, "gate scheduler recovered from panic in message handler");
            self.recover_panicked_run();
            false
        })
    }

    fn flush_shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        for r in self.runs.values() {
            r.cancel.store(true, Ordering::Release);
            if let WaitState::WaitingForAction { ref action_cancel, .. } = r.wait {
                action_cancel.store(true, Ordering::Release);
            }
        }
        self.runs.clear();
        self.ready_queue.clear();
        self.ready_set.clear();
        self.waiters.clear();
        if self.vars_dirty {
            self.persist_vars();
        }
        self.publish_snapshot();
    }

    fn handle_msg(&mut self, msg: SchedMsg) -> bool {
        match msg {
            SchedMsg::Load(set) => {
                self.handle_load(set);
                false
            }
            SchedMsg::SetConfig(cfg) => {
                let webhooks_off = self.cfg.webhooks_out && !cfg.webhooks_out;
                let home_assistant_off = self.cfg.home_assistant && !cfg.home_assistant;
                let http_off = self.cfg.http_out && !cfg.http_out;
                let hosts_changed = self.cfg.allow_hosts != cfg.allow_hosts;
                self.cfg = cfg;
                if webhooks_off || home_assistant_off {
                    self.drop_integration_sends(webhooks_off, home_assistant_off);
                }
                if http_off || hosts_changed {
                    let allow = self.cfg.allow_hosts.clone();
                    self.drop_remote_http(http_off, &allow);
                }
                false
            }
            SchedMsg::Event(ev) => {
                self.handle_event(ev, 0);
                false
            }
            SchedMsg::EventFor(ev, rules) => {
                let taint = event_taint(&ev);
                self.dispatch_event(ev, 0, false, taint, self.fresh_vars(), Some(&rules));
                false
            }
            SchedMsg::EmittedMessage { name, payload, hop, tainted, outside, taint, vars } => {
                if hop > MAX_MESSAGE_HOPS {
                    self.host.log(
                        GateLogLevel::Warn,
                        "gate message dropped: hop limit exceeded",
                    );
                    return false;
                }
                self.dispatch_event(
                    GateEvent::Message { name, payload, origin: MessageOrigin::Rule, tainted },
                    hop,
                    outside,
                    taint,
                    vars,
                    None,
                );
                false
            }
            SchedMsg::OutsideEmit { name, origin, payload, reply } => {
                let heard = self.handle_outside_emit(name, origin, payload);
                let _ = reply.send(heard);
                false
            }
            SchedMsg::DropHeld { what, again } => {
                self.drop_held_data(&what, again);
                false
            }
            SchedMsg::ManualRun {
                rule,
                dry,
                source,
                payload,
                caller,
                reply,
            } => {
                let res = self.handle_manual_run(&rule, dry, &source, payload, caller);
                let _ = reply.send(res);
                false
            }
            SchedMsg::CancelShots => {
                self.cancel_shot_sends();
                false
            }
            SchedMsg::SetPaused {
                paused,
                locked,
                default_while_locked,
            } => {
                self.handle_set_paused(paused, locked, default_while_locked);
                false
            }
            SchedMsg::ActionStarted { run_id, token, timeout } => {
                let waiting = self.runs.get(&run_id).is_some_and(|r| {
                    matches!(r.wait, WaitState::WaitingForAction { token: t, .. } if t == token)
                });
                if waiting {
                    let due = steady_ms().saturating_add(timeout.as_millis() as i64);
                    self.push_timer(due, TimerKind::ActionTimeout { run_id, token });
                }
                false
            }
            SchedMsg::ActionHeld { run_id, token } => {
                self.handle_action_held(run_id, token);
                false
            }
            SchedMsg::ActionDone { run_id, token, res } => {
                self.current_run = Some(run_id);
                self.handle_action_done(run_id, token, res);
                self.current_run = None;
                false
            }
            SchedMsg::Shutdown => true,
        }
    }

    fn next_timeout(&self) -> Option<Duration> {
        let until = |due: i64, now: i64| Duration::from_millis(due.saturating_sub(now).max(0) as u64);
        let timer = self.timers.peek().map(|t| until(t.due_ms, steady_ms()));
        let clock = self.rules.iter().filter(|r| r.def.enabled).filter_map(|r| r.clock_due).min();
        let clock = clock.map(|due| until(due, self.host.wall_ms()));
        // LOCK: a wait does not count the time the PC sleeps, and a clock change sends no message, so no wait is long.
        [timer, clock].into_iter().flatten().min().map(|d| d.min(LONGEST_WAIT))
    }

    fn push_timer(&mut self, due_ms: i64, kind: TimerKind) {
        self.timer_seq = self.timer_seq.wrapping_add(1);
        self.timers.push(TimerEntry {
            due_ms,
            seq: self.timer_seq,
            kind,
        });
    }

    fn live_timer_estimate(&self) -> usize {
        let sched = self
            .rules
            .iter()
            .filter(|r| r.def.enabled && matches!(r.def.trigger.kind, TriggerKind::Schedule(_)))
            .count();
        let debounce = self
            .rules
            .iter()
            .filter(|r| r.debounce_pending.is_some())
            .count();
        let run_timers = self
            .runs
            .values()
            .filter(|r| {
                matches!(
                    r.wait,
                    WaitState::Sleeping(_)
                        | WaitState::Retrying(_)
                        | WaitState::WaitingForMsg { .. }
                        | WaitState::WaitingForAction { .. }
                        | WaitState::WaitingForCall { .. }
                        | WaitState::WaitingForParallel { .. }
                )
            })
            .count();
        sched + debounce + run_timers + usize::from(self.vars_save_scheduled)
    }

    fn timer_is_live(&self, kind: &TimerKind) -> bool {
        match kind {
            TimerKind::Schedule { rule, token } => self
                .rule_index
                .get(rule)
                .is_some_and(|&i| self.rules[i].def.enabled && self.rules[i].sched_token == *token),
            TimerKind::Debounce { rule, token } => self.rule_index.get(rule).is_some_and(|&i| {
                self.rules[i].def.enabled
                    && self.rules[i].debounce_token == *token
                    && self.rules[i].debounce_pending.is_some()
            }),
            TimerKind::RunResume { run_id, token } => self
                .runs
                .get(run_id)
                .is_some_and(|r| matches!(r.wait, WaitState::Sleeping(t) if t == *token)),
            TimerKind::RunRetry { run_id, token } => self
                .runs
                .get(run_id)
                .is_some_and(|r| matches!(r.wait, WaitState::Retrying(t) if t == *token)),
            TimerKind::WaitTimeout { run_id, token } => self.runs.get(run_id).is_some_and(|r| {
                matches!(r.wait, WaitState::WaitingForMsg { token: t, .. } if t == *token)
            }),
            TimerKind::ActionTimeout { run_id, token } => self.runs.get(run_id).is_some_and(|r| {
                matches!(r.wait, WaitState::WaitingForAction { token: t, .. } if t == *token)
            }),
            TimerKind::CallTimeout { run_id, token } => self.runs.get(run_id).is_some_and(|r| {
                matches!(r.wait, WaitState::WaitingForCall { token: t, .. } if t == *token)
            }),
            TimerKind::ParallelTimeout { run_id, token } => self.runs.get(run_id).is_some_and(|r| {
                matches!(r.wait, WaitState::WaitingForParallel { token: t, .. } if t == *token)
            }),
            TimerKind::SaveVars => self.vars_save_scheduled,
        }
    }

    fn maybe_compact_timers(&mut self) {
        let live = self.live_timer_estimate();
        if self.timers.len() > 64 && self.timers.len() > live * 2 + 16 {
            let old = std::mem::take(&mut self.timers);
            for entry in old {
                if self.timer_is_live(&entry.kind) {
                    self.timers.push(entry);
                }
            }
        }
    }

    fn handle_load(&mut self, set: RuleSet) {
        self.rate_limiter.set_limit(set.actions_per_minute);

        let mut new_vars = HashMap::new();
        for (k, default_v) in &set.vars {
            let val = self.vars.get(k).cloned().unwrap_or_else(|| default_v.clone());
            new_vars.insert(k.clone(), val);
        }
        self.vars = new_vars;
        self.var_defaults = set.vars.clone();
        let before_taint = self.tainted_vars.len();
        self.tainted_vars.retain(|k, _| self.vars.contains_key(k));
        if self.tainted_vars.len() != before_taint {
            self.mark_vars_dirty();
        }

        let mut old_history: HashMap<String, RunHistory> = HashMap::new();
        let mut old_meta: HashMap<String, OldRuleMeta> = HashMap::new();
        let mut old_missed: HashMap<String, (String, Firing)> = HashMap::new();
        let mut old_debounce: HashMap<String, (String, u64, Firing)> = HashMap::new();
        let mut old_queues: HashMap<String, VecDeque<QueuedTrigger>> = HashMap::new();
        let mut old_timers: HashMap<String, OldTimer> = HashMap::new();
        for rt in self.rules.drain(..) {
            if rt.def.enabled && matches!(rt.def.trigger.kind, TriggerKind::Schedule(_)) {
                old_timers.insert(rt.def.name.clone(), (rt.def.trigger.trigger_key.clone(), rt.sched_token, rt.clock_due, rt.clock_fired));
            }
            old_meta.insert(
                rt.def.name.clone(),
                (rt.last_run, rt.last_finished, rt.last_result, rt.locked_run),
            );
            if let Some(m) = rt.missed_while_paused {
                old_missed.insert(rt.def.name.clone(), (rt.def.trigger.trigger_key.clone(), m));
            }
            if let Some(p) = rt.debounce_pending {
                old_debounce.insert(rt.def.name.clone(), (rt.def.trigger.trigger_key.clone(), rt.debounce_token, p));
            }
            if !rt.queue.is_empty() {
                old_queues.insert(rt.def.name.clone(), rt.queue);
            }
            old_history.insert(rt.def.name, rt.history);
        }
        self.rule_index.clear();

        let mut enabled_names = HashMap::new();
        let mut to_schedule = Vec::new();
        for def in set.rules {
            let name = def.name.clone();
            enabled_names.insert(name.clone(), def.enabled);
            let st = self.alloc_token();
            let dt = self.alloc_token();
            let mut rt = RuleRuntime::new(def, st, dt);
            if let Some((lr, lf, lres, locked_run)) = old_meta.remove(&name) {
                rt.last_run = lr;
                rt.last_finished = lf;
                rt.last_result = lres;
                rt.locked_run = locked_run;
            }
            if let Some(h) = old_history.remove(&name) {
                rt.history = h;
            }
            if rt.def.enabled
                && let Some(mut q) = old_queues.remove(&name)
            {
                if !rt.def.outside {
                    q.retain(|e| e.fire.desc != "manual:outside");
                }
                rt.queue = q;
            }
            if (self.paused
                || (self.locked && !rt.def.while_locked.unwrap_or(self.default_while_locked)))
                && rt.def.enabled
                && let Some((old_key, missed)) = old_missed.remove(&name)
                && old_key == rt.def.trigger.trigger_key
            {
                rt.missed_while_paused = Some(missed);
            }
            if rt.def.enabled
                && let Some((old_key, token, pending)) = old_debounce.remove(&name)
            {
                if old_key == rt.def.trigger.trigger_key {
                    rt.debounce_token = token;
                    rt.debounce_pending = Some(pending);
                } else {
                    rt.last_result = Some("skipped: trigger changed while waiting".to_string());
                }
            }
            let idx = self.rules.len();
            match old_timers.remove(&name) {
                Some((old_key, token, due, fired)) if rt.def.enabled && old_key == rt.def.trigger.trigger_key => {
                    rt.sched_token = token;
                    rt.clock_due = due;
                    rt.clock_fired = fired;
                }
                _ => to_schedule.push(idx),
            }
            self.rule_index.insert(name, idx);
            self.rules.push(rt);
        }

        let to_cancel: Vec<u64> = self
            .runs
            .iter()
            .filter(|(_, r)| !r.internal && !enabled_names.get(&r.rule_name).copied().unwrap_or(false))
            .map(|(id, _)| *id)
            .collect();
        for id in to_cancel {
            self.cancel_run(id, "cancelled: rule removed or disabled");
        }
        for (_, q) in old_queues {
            for queued in q {
                if let Some((caller_id, caller_token)) = queued.parent_call {
                    self.on_call_child_done(
                        caller_id,
                        caller_token,
                        false,
                        "cancelled: rule removed or disabled".to_string(),
                        (Value::Null, Taint::Clean),
                    );
                }
            }
        }

        let now = steady_ms();
        for i in to_schedule {
            self.schedule_rule_next(i, now);
        }
        for i in 0..self.rules.len() {
            self.drain_rule_queue(i);
        }
        self.maybe_compact_timers();
        self.publish_snapshot();
    }

    fn schedule_clock_rule(&mut self, idx: usize, wall: i64) {
        let rt = &mut self.rules[idx];
        let fired = rt.clock_fired.filter(|f| *f - wall <= SMALL_CLOCK_CHANGE_MS);
        let floor = fired.map_or(wall, |f| f.max(wall));
        rt.clock_due = match &rt.def.trigger.kind {
            TriggerKind::Schedule(spec) if rt.def.enabled => spec.next_due_ms(floor).filter(|due| *due > floor),
            _ => None,
        };
    }

    fn process_clock_rules(&mut self) {
        if self.rules.iter().all(|r| r.clock_due.is_none()) {
            return;
        }
        let wall = self.host.wall_ms();
        let shift = wall - steady_ms();
        let zone = Local::now().offset().local_minus_utc();
        let jump = shift - self.clock_shift;
        let far = jump > SMALL_CLOCK_CHANGE_MS;
        let again = jump.abs() > CLOCK_JUMP_MS || zone != self.clock_zone;
        self.clock_shift = shift;
        self.clock_zone = zone;
        for idx in 0..self.rules.len() {
            let Some(due) = self.rules[idx].clock_due.filter(|_| self.rules[idx].def.enabled) else {
                continue;
            };
            if due > wall || far {
                if again {
                    self.schedule_clock_rule(idx, wall);
                }
                continue;
            }
            self.rules[idx].clock_fired = Some(due);
            self.schedule_clock_rule(idx, wall);
            self.fire_schedule(idx, due);
        }
    }

    fn fire_schedule(&mut self, idx: usize, scheduled_at: i64) {
        let fire = Firing {
            payload: json!({ "scheduledAt": scheduled_at }),
            desc: "schedule".to_string(),
            hop: 0,
            outside: false,
            taint: TaintMap::new(),
            vars: self.fresh_vars(),
        };
        self.offer_trigger(idx, fire);
    }

    fn schedule_rule_next(&mut self, rule_idx: usize, after_ms: i64) {
        let token = self.alloc_token();
        if matches!(&self.rules[rule_idx].def.trigger.kind, TriggerKind::Schedule(s) if s.uses_the_clock()) {
            self.rules[rule_idx].sched_token = token;
            self.schedule_clock_rule(rule_idx, self.host.wall_ms());
            return;
        }
        let now = steady_ms();
        let floor = after_ms.max(now);
        let (name, enabled, due) = {
            let rt = &mut self.rules[rule_idx];
            rt.sched_token = token;
            let due = match &rt.def.trigger.kind {
                TriggerKind::Schedule(spec) if rt.def.enabled => spec.next_due_ms(floor),
                _ => None,
            };
            (rt.def.name.clone(), rt.def.enabled, due)
        };
        if enabled
            && let Some(due_ms) = due
            && due_ms > floor
        {
            self.push_timer(due_ms, TimerKind::Schedule { rule: name, token });
        }
    }

    fn handle_set_paused(&mut self, paused: bool, locked: bool, default_while_locked: bool) {
        if locked && !self.locked {
            self.cancel_shot_sends();
        }
        self.paused = paused;
        self.locked = locked;
        self.default_while_locked = default_while_locked;
        if !paused {
            let paused_runs: Vec<u64> = self
                .runs
                .iter()
                .filter(|(_, r)| {
                    matches!(r.wait, WaitState::PausedAtStep) && !self.run_held(&r.rule_name)
                })
                .map(|(id, _)| *id)
                .collect();
            for run_id in paused_runs {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                }
                self.enqueue_ready(run_id);
            }

            let mut to_run = Vec::new();
            let locked_now = self.locked;
            let default_wl = self.default_while_locked;
            for (idx, rt) in self.rules.iter_mut().enumerate() {
                if rt.def.enabled
                    && !(locked_now && !rt.def.while_locked.unwrap_or(default_wl))
                    && let Some(fire) = rt.missed_while_paused.take()
                {
                    to_run.push((idx, fire));
                }
            }
            for (idx, fire) in to_run {
                self.trigger_rule_after_debounce(idx, fire, false);
            }

            let rule_count = self.rules.len();
            for idx in 0..rule_count {
                self.drain_rule_queue(idx);
            }
        }
        self.publish_snapshot();
    }

    fn runs_while_locked(&self, idx: usize) -> bool {
        self.rules[idx]
            .def
            .while_locked
            .unwrap_or(self.default_while_locked)
    }

    fn held(&self, idx: usize) -> bool {
        self.paused || (self.locked && !self.runs_while_locked(idx))
    }

    fn run_held(&self, rule_name: &str) -> bool {
        match self.rule_index.get(rule_name) {
            Some(&idx) => self.held(idx),
            None => self.paused,
        }
    }

    fn hold_missed(&mut self, idx: usize, fire: Firing) {
        if self.paused || self.rules[idx].def.while_locked.is_none() {
            self.host.missed_while_paused(&self.rules[idx].def.name);
        }
        self.rules[idx].missed_while_paused = Some(fire);
    }

    // PRIVACY: panic and purge drop every trigger and run that still carries captured data: debounce, held, queued and parked ones.
    fn drop_held_data(&mut self, what: &HeldDrop, again: bool) {
        let all = matches!(what, HeldDrop::Panic) && !again;
        if matches!(what, HeldDrop::Panic) {
            for run in self.runs.values_mut() {
                run.own_lock = None;
            }
        }
        let mut dropped = 0usize;
        let mut calls = Vec::new();
        for rt in &mut self.rules {
            for q in std::mem::take(&mut rt.queue) {
                let hit = what.hits_firing(&q.fire);
                match q.parent_call {
                    Some(call) if hit => calls.push(call),
                    None if all || hit => {}
                    _ => {
                        rt.queue.push_back(q);
                        continue;
                    }
                }
                dropped += 1;
            }
            for slot in [&mut rt.missed_while_paused, &mut rt.debounce_pending] {
                if slot.as_ref().is_some_and(|f| all || what.hits_firing(f)) {
                    *slot = None;
                    dropped += 1;
                }
            }
        }
        for (caller_id, caller_token) in calls {
            let stopped = (Value::Null, Taint::Clean);
            self.on_call_child_done(caller_id, caller_token, false, "cancelled: stopped".to_string(), stopped);
        }
        let mut runs: Vec<u64> = Vec::new();
        for run in self.runs.values().filter(|r| what.hits_run(r)) {
            let mut top = run;
            while let Some(parent) = top.parent_parallel.and_then(|(id, ..)| self.runs.get(&id)) {
                top = parent;
            }
            if !runs.contains(&top.run_id) {
                runs.push(top.run_id);
            }
        }
        dropped += runs.len();
        for id in runs {
            self.cancel_run_inner(id, "cancelled: stopped", false);
        }
        if dropped > 0 {
            self.host.log(GateLogLevel::Info, &format!("gate dropped {dropped} held runs"));
        }
        if what.clears_vars() && !again {
            self.clear_vars();
        }
        for idx in 0..self.rules.len() {
            self.drain_rule_queue(idx);
        }
        // LOCK: a message a run sent just before this one is still in the channel behind it, so a second pass follows.
        if !again {
            let _ = self.sched_tx.send(SchedMsg::DropHeld { what: what.clone(), again: true });
        }
        self.publish_snapshot();
    }

    fn drop_rule_queue(&mut self, idx: usize, reason: &str) {
        let dropped: Vec<QueuedTrigger> = self.rules[idx].queue.drain(..).collect();
        for q in dropped {
            if let Some((caller_id, caller_token)) = q.parent_call {
                self.on_call_child_done(
                    caller_id,
                    caller_token,
                    false,
                    reason.to_string(),
                    (Value::Null, Taint::Clean),
                );
            }
        }
    }

    fn drain_rule_queue(&mut self, idx: usize) {
        if !self.rules[idx].def.enabled {
            self.drop_rule_queue(idx, "rule disabled");
            return;
        }
        if self.held(idx) {
            return;
        }
        loop {
            if self.active_top_runs() >= GateLimits::MAX_RUNS {
                break;
            }
            let rule_name = self.rules[idx].def.name.clone();
            if self.active_runs_for_rule(&rule_name) >= self.rules[idx].def.max_running {
                break;
            }
            let Some(queued) = self.rules[idx].queue.pop_front() else {
                break;
            };
            let child_id = self.start_run(
                idx,
                queued.fire,
                false,
                queued.parent_call,
                queued.call_chain,
            );
            if let Some((caller_id, caller_token)) = queued.parent_call
                && let Some(caller) = self.runs.get_mut(&caller_id)
                && let WaitState::WaitingForCall {
                    token,
                    child_id: ref mut cid,
                    ..
                } = caller.wait
                && token == caller_token
            {
                *cid = Some(child_id);
            }
        }
    }

    fn handle_manual_run(
        &mut self,
        rule: &str,
        dry: bool,
        source: &str,
        outside_payload: Option<Value>,
        caller: Option<String>,
    ) -> Result<u64, String> {
        let Some(&idx) = self.rule_index.get(rule) else {
            return Err(format!("rule not found: {rule}"));
        };
        // PRIVACY: outside callers only reach rules that opt in with outside = true.
        if source == "outside" && !self.rules[idx].def.outside {
            return Err("rule does not accept outside runs (set outside = true)".to_string());
        }
        if source != "ui" && !self.rules[idx].def.enabled {
            return Err("rule disabled".to_string());
        }
        let mut payload = json!({ "source": source });
        if let Some(p) = outside_payload {
            payload["payload"] = p;
        }
        let fire = Firing {
            payload: clamp_json_payload(payload),
            desc: format!("manual:{source}"),
            hop: 0,
            outside: source != "ui",
            taint: TaintMap::new(),
            vars: self.fresh_vars(),
        };
        if self.held(idx) && !dry {
            if source == "ui" {
                return Err(if self.paused {
                    "Recall Gate is paused".to_string()
                } else {
                    "Rule does not run while BetterRecall is locked".to_string()
                });
            }
            // LOCK: a held outside or MCP run waits in the rule queue until unlock; panic and turning Recall Gate off drop it.
            if self.rules[idx].queue.len() >= MAX_RULE_QUEUE {
                return Err("rule queue is full".to_string());
            }
            self.rules[idx].queue.push_back(QueuedTrigger {
                fire,
                parent_call: None,
                call_chain: None,
            });
            self.rules[idx].last_result = Some("held: waiting for unlock".to_string());
            self.publish_snapshot();
            return Ok(0);
        }
        if source != "ui" && !dry && self.active_runs_for_rule(rule) >= self.rules[idx].def.max_running {
            match self.rules[idx].def.on_busy {
                OnBusy::Drop => return Err("rule is busy".to_string()),
                OnBusy::Queue => {
                    if self.rules[idx].queue.len() >= MAX_RULE_QUEUE {
                        return Err("rule queue is full".to_string());
                    }
                    self.rules[idx].queue.push_back(QueuedTrigger { fire, parent_call: None, call_chain: None });
                    return Ok(0);
                }
                OnBusy::Replace => self.cancel_rule_runs(rule, "cancelled: replaced"),
            }
        }
        if self.active_top_runs() >= GateLimits::MAX_RUNS {
            return Err("maximum concurrent runs reached".to_string());
        }
        let wants_reply = !dry && source == "outside" && steps_have_reply(&self.rules[idx].def.steps);
        let run_id = self.start_run(idx, fire, dry, None, None);
        if wants_reply
            && let Some(c) = caller
            && let Some(run) = self.runs.get_mut(&run_id)
        {
            run.reply_run = Some((run_id, c));
            self.replies.register(run_id);
        }
        self.drain_ready();
        self.publish_snapshot();
        Ok(run_id)
    }

    fn handle_event(&mut self, ev: GateEvent, hop: u8) {
        let taint = event_taint(&ev);
        let outside = matches!(&ev, GateEvent::Message { origin: MessageOrigin::Outside | MessageOrigin::Mcp, .. });
        self.dispatch_event(ev, hop, outside, taint, self.fresh_vars(), None);
    }

    fn dispatch_event(&mut self, ev: GateEvent, hop: u8, outside: bool, taint: TaintMap, vars: VarsMark, only: Option<&[String]>) {
        let payload = clamp_json_payload(event_to_payload(&ev));
        // PRIVACY: messages from other programs or MCP reach only triggers that opt in; never wait_for or cancel_on.
        if let GateEvent::Message { ref name, origin: MessageOrigin::Rule, tainted, .. } = ev {
            self.deliver_message_to_waiters(name, &payload, (tainted, outside), max_taint(&taint), vars);
            self.deliver_cancel_on(name, &payload);
        }

        let fire = Firing { payload, desc: event_trigger_desc(&ev), hop, outside, taint, vars };
        let matched: Vec<usize> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rt)| rt.def.enabled && event_matches(&ev, &rt.def.trigger.kind))
            .filter(|(_, rt)| only.is_none_or(|names| names.contains(&rt.def.name)))
            .map(|(i, _)| i)
            .collect();

        for idx in matched {
            let mut fire = fire.clone();
            if matches!(self.rules[idx].def.trigger.kind, TriggerKind::Update { changelog: false, .. })
                && let Some(p) = fire.payload.as_object_mut()
            {
                p.retain(|k, _| !matches!(k.as_str(), "changelog" | "changelog_url" | "banner"));
            }
            self.offer_trigger(idx, fire);
        }
    }

    fn handle_outside_emit(&mut self, name: String, origin: MessageOrigin, payload: Option<Value>) -> Result<usize, String> {
        let heard = self
            .rules
            .iter()
            .filter(|rt| {
                rt.def.enabled
                    && matches!(&rt.def.trigger.kind, TriggerKind::Message { name: n, from } if *n == name && origin.heard_by(*from))
            })
            .count();
        if heard == 0 {
            return Ok(0);
        }
        if !self.rate_limiter.try_take() {
            self.host.log(GateLogLevel::Warn, "gate outside message dropped: rate limited");
            return Err(br_core::CommandProcessor::ERR_RATE.to_string());
        }
        let source = if origin == MessageOrigin::Mcp { "mcp" } else { "outside" };
        let payload = json!({ "source": source, "payload": payload.unwrap_or(Value::Null) });
        self.handle_event(GateEvent::Message { name, payload, origin, tainted: true }, 0);
        self.publish_snapshot();
        Ok(heard)
    }

    fn deliver_message_to_waiters(&mut self, msg_name: &str, payload: &Value, (tainted, outside): (bool, bool), taint: Taint, vars: VarsMark) {
        let Some(run_ids) = self.waiters.get(msg_name).cloned() else {
            return;
        };
        let now_str = now_iso();
        let mut resumed = Vec::new();
        for run_id in run_ids {
            let matches = if let Some(run) = self.runs.get(&run_id) {
                match &run.wait {
                    WaitState::WaitingForMsg {
                        message,
                        where_expr,
                        ..
                    } if message == msg_name => match where_expr {
                        None => true,
                        Some(expr) => {
                            let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
                            let ctx = EvalContext {
                                payload,
                                state: state_ref,
                                run_id: run.run_id,
                                rule_name: &run.rule_name,
                                run_start: run.start_ms,
                                steps: &run.steps_results,
                                locals: &run.locals,
                                now: &now_str,
                            };
                            catch_unwind(AssertUnwindSafe(|| expr.eval_bool(&ctx)))
                                .ok()
                                .and_then(Result::ok)
                                .unwrap_or(false)
                        }
                    },
                    _ => false,
                }
            } else {
                false
            };
            if matches {
                resumed.push(run_id);
            }
        }
        if !resumed.is_empty()
            && let Some(list) = self.waiters.get_mut(msg_name)
        {
            list.retain(|id| !resumed.contains(id));
            if list.is_empty() {
                self.waiters.remove(msg_name);
            }
        }
        for run_id in resumed {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.wait = WaitState::Ready;
                let sid = run
                    .stack
                    .last()
                    .and_then(|f| f.steps.get(f.idx))
                    .and_then(|s| s.id.clone());
                if let Some(sid) = sid {
                    put_taint(&mut run.taint.steps, &sid, taint);
                    run.steps_results.insert(sid.clone(), payload.clone());
                    run.steps_written.insert(sid, payload.clone());
                }
                run.last_value = payload.clone();
                run.taint.last = taint;
                run.tainted |= tainted;
                run.outside |= outside;
                run.vars = run.vars.join(vars);
                push_step_record(run, "wait_for".to_string(), "ok".to_string());
                if let Some(frame) = run.stack.last_mut() {
                    frame.idx += 1;
                    frame.attempt = 0;
                }
            }
            self.enqueue_ready(run_id);
        }
    }

    fn deliver_cancel_on(&mut self, msg_name: &str, payload: &Value) {
        let now_str = now_iso();
        let mut to_cancel = Vec::new();
        for (run_id, run) in &self.runs {
            if run.internal {
                continue;
            }
            let Some(&ridx) = self.rule_index.get(&run.rule_name) else {
                continue;
            };
            let Some(ref cancel_on) = self.rules[ridx].def.trigger.cancel_on else {
                continue;
            };
            if cancel_on.message != msg_name {
                continue;
            }
            let ok = match &cancel_on.where_expr {
                None => true,
                Some(expr) => {
                    let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
                    let ctx = EvalContext {
                        payload,
                        state: state_ref,
                        run_id: run.run_id,
                        rule_name: &run.rule_name,
                        run_start: run.start_ms,
                        steps: &run.steps_results,
                        locals: &run.locals,
                        now: &now_str,
                    };
                    catch_unwind(AssertUnwindSafe(|| expr.eval_bool(&ctx)))
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(false)
                }
            };
            if ok {
                to_cancel.push(*run_id);
            }
        }
        for id in to_cancel {
            self.cancel_run(id, "cancelled: cancel_on");
        }
    }

    fn offer_trigger(&mut self, idx: usize, fire: Firing) {
        if let Some(w) = self.rules[idx].def.between
            && !w.contains_now()
        {
            self.rules[idx].last_result = Some("skipped: outside time window".to_string());
            return;
        }
        if let Some(ref when_expr) = self.rules[idx].def.trigger.when {
            let now_str = now_iso();
            let empty_steps = HashMap::new();
            let empty_locals = HashMap::new();
            let ctx = EvalContext {
                payload: &fire.payload,
                state: &self.vars,
                run_id: 0,
                rule_name: &self.rules[idx].def.name,
                run_start: now_ms(),
                steps: &empty_steps,
                locals: &empty_locals,
                now: &now_str,
            };
            let eval = catch_unwind(AssertUnwindSafe(|| when_expr.eval_bool(&ctx)));
            match eval {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    self.rules[idx].last_result = Some("skipped: condition false".to_string());
                    return;
                }
                Ok(Err(_)) | Err(_) => {
                    self.rules[idx].last_result = Some("error: expression error".to_string());
                    return;
                }
            }
        }
        if let Some(debounce_ms) = self.rules[idx].def.debounce_ms {
            let token = self.alloc_token();
            let rule_name = {
                let rt = &mut self.rules[idx];
                rt.debounce_token = token;
                rt.debounce_pending = Some(fire);
                rt.def.name.clone()
            };
            let due = steady_ms().saturating_add(debounce_ms as i64);
            self.push_timer(
                due,
                TimerKind::Debounce {
                    rule: rule_name,
                    token,
                },
            );
            return;
        }
        if self.held(idx) {
            self.hold_missed(idx, fire);
            return;
        }
        self.trigger_rule_after_debounce(idx, fire, false);
    }

    fn trigger_rule_after_debounce(&mut self, idx: usize, fire: Firing, skip_cooldown: bool) {
        if self.held(idx) {
            self.hold_missed(idx, fire);
            return;
        }
        let now = steady_ms();
        if let Some(throttle_ms) = self.rules[idx].def.throttle_ms
            && let Some(last) = self.rules[idx].last_run
            && now.saturating_sub(last.steady) < throttle_ms as i64
        {
            self.rules[idx].last_result = Some("skipped: throttled".to_string());
            return;
        }
        if !skip_cooldown
            && let Some(cooldown_ms) = self.rules[idx].def.cooldown_ms
            && let Some(last_fin) = self.rules[idx].last_finished
            && now.saturating_sub(last_fin.steady) < cooldown_ms as i64
        {
            self.rules[idx].last_result = Some("skipped: cooldown".to_string());
            return;
        }
        let rule_name = self.rules[idx].def.name.clone();
        let active_for_rule = self.active_runs_for_rule(&rule_name);
        if active_for_rule >= self.rules[idx].def.max_running {
            match self.rules[idx].def.on_busy {
                OnBusy::Drop => {
                    self.rules[idx].last_result = Some("skipped: busy".to_string());
                    return;
                }
                OnBusy::Queue => {
                    if self.rules[idx].queue.len() < MAX_RULE_QUEUE {
                        self.rules[idx].queue.push_back(QueuedTrigger {
                            fire,
                            parent_call: None,
                            call_chain: None,
                        });
                    } else {
                        self.rules[idx].last_result = Some("skipped: queue full".to_string());
                    }
                    return;
                }
                OnBusy::Replace => self.cancel_rule_runs(&rule_name, "cancelled: replaced"),
            }
        }
        if self.active_top_runs() >= GateLimits::MAX_RUNS {
            self.rules[idx].last_result = Some("skipped: max runs".to_string());
            return;
        }
        self.start_run(idx, fire, false, None, None);
    }

    fn cancel_rule_runs(&mut self, rule_name: &str, reason: &str) {
        let existing: Vec<u64> = self
            .runs
            .iter()
            .filter(|(_, r)| !r.internal && r.rule_name == rule_name)
            .map(|(id, _)| *id)
            .collect();
        for id in existing {
            self.cancel_run_inner(id, reason, false);
        }
    }

    fn process_due_timers(&mut self, now: i64) {
        while let Some(top) = self.timers.peek() {
            if top.due_ms > now {
                break;
            }
            let Some(entry) = self.timers.pop() else {
                break;
            };
            match entry.kind {
                TimerKind::Schedule { rule, token } => {
                    let Some(&idx) = self.rule_index.get(&rule) else {
                        continue;
                    };
                    if self.rules[idx].sched_token != token || !self.rules[idx].def.enabled {
                        continue;
                    }
                    self.schedule_rule_next(idx, now.max(entry.due_ms));
                    self.fire_schedule(idx, now_ms() - (steady_ms() - entry.due_ms));
                }
                TimerKind::Debounce { rule, token } => {
                    let Some(&idx) = self.rule_index.get(&rule) else {
                        continue;
                    };
                    if self.rules[idx].debounce_token != token || !self.rules[idx].def.enabled {
                        continue;
                    }
                    if let Some(fire) = self.rules[idx].debounce_pending.take() {
                        self.trigger_rule_after_debounce(idx, fire, false);
                    }
                }
                TimerKind::RunResume { run_id, token } => {
                    self.current_run = Some(run_id);
                    let ready = self.runs.get(&run_id).is_some_and(|r| {
                        matches!(r.wait, WaitState::Sleeping(t) if t == token)
                    });
                    if ready {
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                            if let Some(frame) = run.stack.last_mut() {
                                frame.idx += 1;
                                frame.attempt = 0;
                            }
                        }
                        self.enqueue_ready(run_id);
                    }
                    self.current_run = None;
                }
                TimerKind::RunRetry { run_id, token } => {
                    self.current_run = Some(run_id);
                    let ready = self.runs.get(&run_id).is_some_and(|r| {
                        matches!(r.wait, WaitState::Retrying(t) if t == token)
                    });
                    if ready {
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        self.enqueue_ready(run_id);
                    }
                    self.current_run = None;
                }
                TimerKind::WaitTimeout { run_id, token } => {
                    self.current_run = Some(run_id);
                    let msg_name = self.runs.get(&run_id).and_then(|r| match &r.wait {
                        WaitState::WaitingForMsg {
                            token: t, message, ..
                        } if *t == token => Some(message.clone()),
                        _ => None,
                    });
                    if let Some(msg_name) = msg_name {
                        if let Some(list) = self.waiters.get_mut(&msg_name) {
                            list.retain(|id| *id != run_id);
                            if list.is_empty() {
                                self.waiters.remove(&msg_name);
                            }
                        }
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        self.handle_step_error(run_id, "wait_for", "timed out".to_string());
                    }
                    self.current_run = None;
                }
                TimerKind::ActionTimeout { run_id, token } => {
                    self.current_run = Some(run_id);
                    let cancel_and_label = self.runs.get(&run_id).and_then(|r| {
                        let WaitState::WaitingForAction {
                            token: t,
                            ref action_cancel,
                            ref done,
                        } = r.wait
                        else {
                            return None;
                        };
                        // LOCK: a step that has ended keeps its result, also when this thread was held up and its timer is read before that result.
                        if t != token || done.load(Ordering::Acquire) {
                            return None;
                        }
                        let label = r
                            .stack
                            .last()
                            .and_then(|f| f.steps.get(f.idx))
                            .map(|s| step_label(&s.action))
                            .unwrap_or_else(|| "action".to_string());
                        Some((action_cancel.clone(), label))
                    });
                    if let Some((action_cancel, label)) = cancel_and_label {
                        action_cancel.store(true, Ordering::Release);
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        self.handle_step_error(run_id, &label, "timed out".to_string());
                    }
                    self.current_run = None;
                }
                TimerKind::CallTimeout { run_id, token } => {
                    self.current_run = Some(run_id);
                    let call_info = self.runs.get(&run_id).and_then(|r| match &r.wait {
                        WaitState::WaitingForCall {
                            token: t,
                            child_id,
                            target_rule,
                        } if *t == token => Some((*child_id, target_rule.clone())),
                        _ => None,
                    });
                    if let Some((child_id, target_rule)) = call_info {
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        if let Some(cid) = child_id {
                            self.cancel_run(cid, "cancelled: timed out");
                        } else if let Some(&ridx) = self.rule_index.get(&target_rule) {
                            self.rules[ridx]
                                .queue
                                .retain(|q| q.parent_call != Some((run_id, token)));
                        }
                        self.handle_step_error(run_id, "call", "timed out".to_string());
                    }
                    self.current_run = None;
                }
                TimerKind::ParallelTimeout { run_id, token } => {
                    self.current_run = Some(run_id);
                    let cids = self.runs.get_mut(&run_id).and_then(|r| match &mut r.wait {
                        WaitState::WaitingForParallel {
                            token: t,
                            child_ids,
                            ..
                        } if *t == token => Some(std::mem::take(child_ids)),
                        _ => None,
                    });
                    if let Some(child_ids) = cids {
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        for cid in child_ids {
                            self.cancel_run(cid, "cancelled: timed out");
                        }
                        self.handle_step_error(run_id, "parallel", "timed out".to_string());
                    }
                    self.current_run = None;
                }
                TimerKind::SaveVars => {
                    self.vars_save_scheduled = false;
                    if self.vars_dirty {
                        self.persist_vars();
                    }
                }
            }
        }
    }

    fn start_run(
        &mut self,
        rule_idx: usize,
        fire: Firing,
        dry: bool,
        parent_call: Option<(u64, u64)>,
        call_chain: Option<Vec<String>>,
    ) -> u64 {
        let Firing { payload, desc: trigger_desc, hop, outside, taint: payload_taint, vars } = fire;
        let run_id = self.next_run_id;
        self.next_run_id = self.next_run_id.wrapping_add(1).max(1);
        let start_ms = now_ms();
        let locked_run = self.locked && !dry;
        let (rule_name, steps) = {
            let rt = &mut self.rules[rule_idx];
            if !dry {
                rt.last_run = Some(Stamp { wall: start_ms, steady: steady_ms() });
                if locked_run {
                    rt.locked_run = true;
                }
            }
            (rt.def.name.clone(), rt.def.steps.clone())
        };
        let dry_vars = if dry { Some(self.vars.clone()) } else { None };
        let tainted = desc_tainted(&trigger_desc)
            || parent_call.is_some_and(|(pid, _)| self.runs.get(&pid).is_some_and(|r| r.tainted));
        let locked_tag = if locked_run { " [locked]" } else { "" };
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {rule_name} #{run_id} start ({}){locked_tag}",
                trigger_log_desc(&trigger_desc)
            ),
        );
        let chain = match call_chain {
            Some(mut c) => {
                c.push(rule_name.clone());
                c
            }
            None => vec![rule_name.clone()],
        };
        let run = RunState {
            run_id,
            rule_name,
            trigger_desc,
            dry,
            locked_run,
            internal: false,
            hop,
            start_ms,
            started: Instant::now(),
            payload,
            steps_results: HashMap::new(),
            locals: HashMap::new(),
            steps_written: HashMap::new(),
            locals_written: HashMap::new(),
            dry_vars,
            step_records: Vec::new(),
            suppressed_records: 0,
            steps_executed: Arc::new(AtomicU32::new(0)),
            call_chain: chain,
            stack: vec![ExecFrame {
                steps,
                idx: 0,
                attempt: 0,
                for_each: None,
            }],
            wait: WaitState::Ready,
            cancel: Arc::new(AtomicBool::new(false)),
            parent_call,
            parent_parallel: None,
            last_value: Value::Null,
            tainted,
            outside,
            taint: RunTaint { payload: payload_taint, ..RunTaint::default() },
            images: HashMap::new(),
            reply_run: None,
            own_lock: None,
            vars,
        };
        if !dry {
            self.public_event(rule_idx, json!({ "event": "started", "runId": run_id, "ts": start_ms }));
        }
        self.runs.insert(run_id, run);
        self.enqueue_ready(run_id);
        run_id
    }

    fn public_event(&self, rule_idx: usize, mut line: Value) {
        if let Some(rt) = self.rules.get(rule_idx)
            && rt.def.public_name
        {
            line["rule"] = Value::String(rt.def.name.clone());
        }
        self.host.public_event(&line.to_string());
    }

    fn start_parallel_branch(
        &mut self,
        parent_id: u64,
        parent_token: u64,
        branch_idx: usize,
        steps: Vec<StepDef>,
    ) -> Option<u64> {
        let (
            rule_name,
            trigger_desc,
            dry,
            locked_run,
            hop,
            payload,
            steps_results,
            locals,
            dry_vars,
            steps_executed,
            call_chain,
            tainted,
            outside,
            taint,
            images,
            reply_run,
            vars,
        ) = {
            let parent = self.runs.get(&parent_id)?;
            (
                parent.rule_name.clone(),
                parent.trigger_desc.clone(),
                parent.dry,
                parent.locked_run,
                parent.hop,
                parent.payload.clone(),
                parent.steps_results.clone(),
                parent.locals.clone(),
                parent.dry_vars.clone(),
                parent.steps_executed.clone(),
                parent.call_chain.clone(),
                parent.tainted,
                parent.outside,
                parent.taint.clone(),
                parent.images.clone(),
                parent.reply_run.clone(),
                parent.vars,
            )
        };
        let branch_id = self.next_run_id;
        self.next_run_id = self.next_run_id.wrapping_add(1).max(1);
        let run = RunState {
            run_id: branch_id,
            rule_name,
            trigger_desc,
            dry,
            locked_run,
            internal: true,
            hop,
            start_ms: now_ms(),
            started: Instant::now(),
            payload,
            steps_results,
            locals,
            steps_written: HashMap::new(),
            locals_written: HashMap::new(),
            dry_vars,
            step_records: Vec::new(),
            suppressed_records: 0,
            steps_executed,
            call_chain,
            stack: vec![ExecFrame {
                steps,
                idx: 0,
                attempt: 0,
                for_each: None,
            }],
            wait: WaitState::Ready,
            cancel: Arc::new(AtomicBool::new(false)),
            parent_call: None,
            parent_parallel: Some((parent_id, parent_token, branch_idx)),
            last_value: Value::Null,
            tainted,
            outside,
            taint,
            images,
            reply_run,
            own_lock: None,
            vars,
        };
        self.runs.insert(branch_id, run);
        self.enqueue_ready(branch_id);
        Some(branch_id)
    }
}

enum StepControl {
    Continue,
    Parked,
    Failed(String, String),
}

fn step_label(action: &ActionDef) -> String {
    match action {
        ActionDef::Sleep { ms } => format!("sleep {ms}ms"),
        ActionDef::Emit { .. } => "emit".to_string(),
        ActionDef::Set { .. } => "set".to_string(),
        ActionDef::Let { .. } => "let".to_string(),
        ActionDef::Ipc { .. } => "ipc".to_string(),
        ActionDef::Notify { .. } => "notify".to_string(),
        ActionDef::PowerShell { .. } => "powershell".to_string(),
        ActionDef::Program { .. } => "program".to_string(),
        ActionDef::WriteFile { append: true, .. } => "append".to_string(),
        ActionDef::WriteFile { append: false, .. } => "write".to_string(),
        ActionDef::Http { .. } => "http".to_string(),
        ActionDef::Webhook { .. } => "webhook".to_string(),
        ActionDef::HomeAssistant { .. } => "home_assistant".to_string(),
        ActionDef::Pipe { .. } => "pipe".to_string(),
        ActionDef::Screenshot { .. } => "screenshot".to_string(),
        ActionDef::Reply { .. } => "reply".to_string(),
        ActionDef::WaitFor { .. } => "wait_for".to_string(),
        ActionDef::Call { rule, .. } => format!("call {rule}"),
        ActionDef::Stop { rule } => format!("stop {rule}"),
        ActionDef::Reset { rule } => format!("reset {rule}"),
        ActionDef::ForEach { .. } => "for_each".to_string(),
        ActionDef::Parallel { .. } => "parallel".to_string(),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const VARS_ENVELOPE_KEY: &str = "__br_gate_vars";

fn parse_persisted_vars(vars_json: Option<&str>) -> (HashMap<String, Value>, TaintMap) {
    let Some(s) = vars_json else {
        return (HashMap::new(), TaintMap::new());
    };
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(s) else {
        return (HashMap::new(), TaintMap::new());
    };
    let has_app_names = matches!(obj.get("appNames"), Some(Value::Array(_)));
    let (vars_val, tainted_val, app_names_val) = if obj.len() == if has_app_names { 4 } else { 3 }
        && obj.get(VARS_ENVELOPE_KEY).and_then(Value::as_u64) == Some(1)
        && matches!(obj.get("vars"), Some(Value::Object(_)))
        && matches!(obj.get("tainted"), Some(Value::Array(_)))
    {
        (obj.remove("vars"), obj.remove("tainted"), obj.remove("appNames"))
    } else {
        (Some(Value::Object(obj)), None, None)
    };
    let mut vars: HashMap<String, Value> = vars_val
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    if serde_json::to_vec(&vars).is_ok_and(|b| b.len() > GateLimits::MAX_PAYLOAD_BYTES) {
        vars.clear();
        return (vars, TaintMap::new());
    }
    let mut tainted = TaintMap::new();
    for (names, taint) in [(app_names_val, Taint::AppName), (tainted_val, Taint::Full)] {
        for k in names.iter().filter_map(Value::as_array).flatten().filter_map(Value::as_str) {
            if vars.contains_key(k) {
                tainted.insert(k.to_string(), taint);
            }
        }
    }
    (vars, tainted)
}

fn format_persisted_vars(
    vars: &HashMap<String, Value>,
    tainted_vars: &TaintMap,
) -> Option<String> {
    let names = |want: Taint| {
        let mut out: Vec<&str> = tainted_vars
            .iter()
            .filter(|(k, t)| **t == want && vars.contains_key(*k))
            .map(|(k, _)| k.as_str())
            .collect();
        out.sort_unstable();
        out
    };
    let mut map = Map::with_capacity(4);
    map.insert(VARS_ENVELOPE_KEY.to_string(), Value::from(1u64));
    map.insert("vars".to_string(), serde_json::to_value(vars).ok()?);
    map.insert("tainted".to_string(), serde_json::to_value(names(Taint::Full)).ok()?);
    let app_names = names(Taint::AppName);
    if !app_names.is_empty() {
        map.insert("appNames".to_string(), serde_json::to_value(app_names).ok()?);
    }
    serde_json::to_string(&Value::Object(map)).ok()
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    type StartedBy = (String, Option<(String, i64)>);

    #[derive(Default)]
    struct FakeHost {
        notes: Mutex<Vec<String>>,
        vars: Mutex<String>,
        on_ipc: Mutex<Option<GateEngine>>,
        started_by: Mutex<Vec<StartedBy>>,
        commands: Mutex<Vec<(String, bool)>>,
        hold_log: Mutex<Option<HeldLog>>,
        clock_moved: std::sync::atomic::AtomicI64,
        on_confirm: Mutex<Option<Box<dyn Fn() + Send>>>,
        shots: Mutex<Vec<String>>,
    }

    type HeldLog = (String, mpsc::Sender<()>, mpsc::Receiver<()>);
    type HeldState = Arc<(Mutex<(Vec<String>, Vec<String>)>, std::sync::Condvar)>;

    struct HeldServer {
        addr: std::net::SocketAddr,
        state: HeldState,
    }

    impl HeldServer {
        fn start() -> HeldServer {
            use std::io::{Read, Write};
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = server.local_addr().unwrap();
            let state = Arc::new((Mutex::new((Vec::new(), Vec::new())), std::sync::Condvar::new()));
            let shared = state.clone();
            thread::spawn(move || {
                for mut conn in server.incoming().flatten() {
                    let shared: HeldState = shared.clone();
                    thread::spawn(move || {
                        let mut buf = [0u8; 4096];
                        let n = conn.read(&mut buf).unwrap_or(0);
                        let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                        let mut g = shared.0.lock().unwrap();
                        g.0.push(path.clone());
                        shared.1.notify_all();
                        let (g, out) = shared.1.wait_timeout_while(g, Duration::from_secs(60), |s| !s.1.contains(&path)).unwrap();
                        drop(g);
                        if !out.timed_out() {
                            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
                        }
                    });
                }
            });
            HeldServer { addr, state }
        }

        fn wait_for(&self, paths: &[&str]) {
            let g = self.state.0.lock().unwrap();
            let all = |s: &mut (Vec<String>, Vec<String>)| !paths.iter().all(|p| s.0.iter().any(|x| x == p));
            let timed_out = self.state.1.wait_timeout_while(g, Duration::from_secs(20), all).unwrap().1.timed_out();
            assert!(!timed_out, "{paths:?} not asked for");
        }

        fn asked(&self, path: &str) -> bool {
            self.state.0.lock().unwrap().0.iter().any(|p| p == path)
        }

        fn answer(&self, path: &str) {
            self.state.0.lock().unwrap().1.push(path.to_string());
            self.state.1.notify_all();
        }
    }

    impl GateHost for FakeHost {
        fn ipc(&self, rule: &str, line: &str, _relock_ok: bool, outside: bool, started_by: Option<(String, i64)>) -> Result<String, String> {
            self.commands.lock().unwrap().push((rule.to_string(), outside));
            self.started_by.lock().unwrap().push((rule.to_string(), started_by));
            if let Some(engine) = &*self.on_ipc.lock().unwrap() {
                engine.set_paused(true, true, true);
            }
            Ok(json!({ "line": line, "text": "'; Start-Process calc; '" }).to_string())
        }
        fn notify(&self, _title: &str, text: &str) {
            self.notes.lock().unwrap().push(text.to_string());
        }
        fn confirm_shot(&self, _rule: &str, _dest: &ShotDest, _img: &ShotImage, _cancel: &AtomicBool) -> Result<bool, String> {
            if let Some(f) = &*self.on_confirm.lock().unwrap() {
                f();
            }
            Ok(true)
        }
        fn shot_audit(&self, _rule: &str, _dest: &ShotDest, _bytes: usize, outcome: &str) {
            self.shots.lock().unwrap().push(outcome.to_string());
        }
        fn log(&self, _level: GateLogLevel, line: &str) {
            let hold = self.hold_log.lock().unwrap().take_if(|h| line.starts_with(&h.0) && line.contains(" ms"));
            if let Some((_, held, release)) = hold {
                let _ = held.send(());
                let _ = release.recv_timeout(Duration::from_secs(20));
            }
        }
        fn changelog_banner(&self) -> Option<ShotImage> {
            ShotImage::shipped_png([b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x01".as_slice(), b"rest"].concat())
        }
        fn save_vars(&self, vars_json: &str) -> bool {
            *self.vars.lock().unwrap() = vars_json.to_string();
            true
        }
        fn wall_ms(&self) -> i64 {
            now_ms() + self.clock_moved.load(Ordering::Acquire)
        }
    }

    fn rig_config(dir: &Path) -> GateConfig {
        GateConfig {
            write_folders: vec![dir.join("out")],
            allow_hosts: Vec::new(),
            http_out: false,
            webhooks_out: false,
            home_assistant: false,
            home_assistant_url: String::new(),
            data_home: dir.join("home"),
            protect_system: false,
            screenshots_out: false,
        }
    }

    struct Rig {
        engine: GateEngine,
        host: Arc<FakeHost>,
        dir: std::path::PathBuf,
    }

    impl Rig {
        fn new(name: &str, rules: &str) -> Rig {
            let base = std::env::var("BR_TEST_TMP").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
            let dir = base.join(format!("gate-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("out")).unwrap();
            let host = Arc::new(FakeHost::default());
            let engine = GateEngine::start(host.clone(), rig_config(&dir), None);
            let rig = Rig { engine, host, dir };
            rig.load(rules);
            rig
        }

        fn load(&self, rules: &str) {
            let out = self.dir.join("out").to_string_lossy().replace('\\', "\\\\");
            let text = format!("version = 1\n[limits]\nactions_per_minute = 600\n{}", rules.replace("@OUT@", &out));
            self.engine.load(RuleSet::parse(&text).unwrap_or_else(|e| panic!("{e:?}\n{text}")));
        }

        fn result(&self, rule: &str) -> String {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(30) {
                if let Some(r) = self.engine.history(rule).first() {
                    return r.result.clone();
                }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("rule {rule} did not finish");
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.engine.shutdown();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn capture(text: &str) -> GateEvent {
        GateEvent::Capture {
            id: "c1".to_string(),
            ts: 0,
            kind: "screen".to_string(),
            app: "notes.exe".to_string(),
            title: Some("..\\..\\evil".to_string()),
            text: Some(text.to_string()),
            entities: Vec::new(),
        }
    }

    #[test]
    fn a_step_knows_the_capture_that_started_its_run() {
        let _why = br_testwhy::why!("hand check 38: a capture rule with the step latest got a newer capture than the one that started it; only runs started by a capture pass it on");
        let rig = Rig::new("started-by", r#"
[[rule]]
name = "own"
trigger = { capture = true }
step = [{ ipc = "latest" }, { emit = { message = "m", payload = { id = "x", ts = 5 } } }]

[[rule]]
name = "hears"
trigger = { message = "m" }
step = [{ ipc = "latest" }]
"#);
        rig.engine.event(capture("a"));
        assert_eq!("ok", rig.result("own"));
        assert_eq!("ok", rig.result("hears"));
        let seen = rig.host.started_by.lock().unwrap().clone();
        assert!(seen.contains(&("own".to_string(), Some(("c1".to_string(), 0)))), "{seen:?}");
        assert!(seen.contains(&("hears".to_string(), None)), "{seen:?}");
    }

    #[test]
    fn an_update_result_reaches_its_rules_with_the_shipped_changelog() {
        let _why = br_testwhy::why!("0.8.0 update trigger, verified 2026-12-28: result, both versions, short changelog and banner reach a rule that asks for them, without the permission for screenshots; a rule that does not ask gets no changelog, and a failed update has none");
        let rig = Rig::new("update", r#"
[[rule]]
name = "news"
trigger = { update = { result = "successful", changelog = true } }
step = [{ write = { path = "@OUT@\\news.txt", text = "{{ payload.version }}|{{ payload.running }}|{{ payload.changelog }}|{{ payload.changelog_url }}" } }, { write = { path = "@OUT@\\news.png", image = "changelog" } }]

[[rule]]
name = "plain"
trigger = { update = true }
step = [{ write = { path = "@OUT@\\plain-{{ payload.result }}.txt", text = "{{ payload }}" } }]

[[rule]]
name = "failed"
trigger = { update = { result = "failed", changelog = true } }
step = [{ write = { path = "@OUT@\\failed.png", image = "changelog" } }, { write = { path = "@OUT@\\failed.txt", text = "{{ payload.version }} {{ payload.running }} [{{ payload.changelog }}]" } }]
"#);
        let read = |f: &str| std::fs::read(rig.dir.join("out").join(f)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        rig.engine.event(GateEvent::Update(UpdateNews {
            successful: true,
            version: "0.8.1".to_string(),
            running: "0.8.1".to_string(),
            recording: true,
            changelog: "short text".to_string(),
            changelog_url: "https://example.org/0.8.1".to_string(),
            banner: true,
            ..Default::default()
        }));
        assert_eq!("ok", rig.result("news"));
        assert_eq!("0.8.1|0.8.1|short text|https://example.org/0.8.1", read("news.txt"));
        assert!(read("news.png").contains("PNG") && read("news.png").ends_with("rest"));
        assert_eq!("ok", rig.result("plain"));
        assert!(read("plain-successful.txt").contains("0.8.1") && !read("plain-successful.txt").contains("changelog"), "{}", read("plain-successful.txt"));
        rig.engine.event(GateEvent::Update(UpdateNews {
            version: "0.8.2".to_string(),
            running: "0.8.1".to_string(),
            ..Default::default()
        }));
        assert_eq!("ok", rig.result("failed"));
        assert_eq!("0.8.2 0.8.1 []", read("failed.txt"));
        assert!(!rig.dir.join("out").join("failed.png").exists(), "no picture of a version that is not installed");
        let bad = RuleSet::parse("version = 1\n[[rule]]\nname = \"p\"\ntrigger = { update = true }\nstep = [{ write = { path = \"C:\\\\x.png\", image = \"changelog\" } }]\n");
        assert!(bad.is_err(), "the picture needs changelog = true");
    }

    #[test]
    fn screen_text_never_becomes_a_command_path_or_host() {
        let _why = br_testwhy::why!("s20 G12: a web page could close the quote in powershell = { command = \"... '{{ payload.text }}'\" } and run its own commands, because capture, transcript, app_switch and home_assistant payloads were not marked as outside data; text, title, state and path fields are tainted, app may only name a file");
        let rig = Rig::new("taint", r#"
[vars]
last = ""
seen = false

[[rule]]
name = "direct"
trigger = { capture = true }
step = [{ powershell = { command = "Write-Output '{{ payload.text }}'" } }]

[[rule]]
name = "through-let"
trigger = { capture = true }
step = [{ let = { t = "payload.title" } }, { program = { path = "C:\\Tools\\{{ t }}.exe" } }]

[[rule]]
name = "through-state"
trigger = { capture = true }
step = [{ set = { last = "payload.text" } }, { set = { seen = "payload.text contains \"a\"" } }, { write = { path = "@OUT@\\seen-{{ state.seen }}.txt", text = "x" } }, { write = { path = "@OUT@\\{{ state.last }}.txt", text = "x" } }]

[[rule]]
name = "through-search"
trigger = { capture = true }
step = [{ id = "s", ipc = "latest 1" }, { powershell = { command = "Write-Output '{{ steps.s.result.text }}'" } }]

[[rule]]
name = "through-gpu"
trigger = { capture = true }
step = [{ id = "g", ipc = "gpu" }, { powershell = { command = "Write-Output '{{ steps.g.result.text }}'" } }]

[[rule]]
name = "through-branch-error"
trigger = { capture = true }
step = [{ parallel = [[{ program = { path = "C:\\none\\{{ payload.text }}.exe" } }]], on_error = [{ powershell = { command = "Write-Output '{{ error }}'" } }] }]

[[rule]]
name = "host"
trigger = { capture = true }
step = [{ http = { url = "http://{{ payload.title }}/x" } }]

[[rule]]
name = "shell"
trigger = { capture = true }
step = [{ program = { path = "C:\\Windows\\System32\\cmd.exe", args = ["/c", "echo {{ payload.text }}"] } }]

[[rule]]
name = "app-in-script"
trigger = { capture = true }
step = [{ powershell = { command = "Write-Output '{{ payload.app }}'" } }]

[[rule]]
name = "app-in-file-name"
trigger = { capture = true }
step = [{ let = { a = "payload.app" } }, { append = { path = "@OUT@\\{{ a }}-{{ payload.id }}.txt", text = "{{ payload.text }}" } }]

[[rule]]
name = "sender"
trigger = { capture = true }
step = [{ emit = { message = "m", payload = { app = "{{ payload.app }}", text = "{{ payload.text }}" } } }]

[[rule]]
name = "hears-app"
trigger = { message = "m" }
step = [{ append = { path = "@OUT@\\{{ payload.app }}.txt", text = "x" } }]

[[rule]]
name = "hears-text"
trigger = { message = "m" }
step = [{ powershell = { command = "Write-Output '{{ payload.text }}'" } }]

[[rule]]
name = "with-args"
trigger = { capture = true }
step = [{ powershell = { command = "if ($args[0] -like '*Start-Process*') { exit 0 } else { exit 3 }", args = ["{{ payload.text }}"] } }]
"#);
        rig.engine.event(capture("a'; Start-Process calc; '"));
        for (rule, what) in [
            ("direct", "PowerShell command"),
            ("through-let", "program path"),
            ("through-state", "file path"),
            ("through-search", "PowerShell command"),
            ("through-gpu", "PowerShell command"),
            ("through-branch-error", "PowerShell command"),
            ("host", "web address host"),
            ("shell", "shell command line"),
            ("app-in-script", "PowerShell command"),
            ("hears-text", "PowerShell command"),
        ] {
            let r = rig.result(rule);
            assert!(r.starts_with(&format!("error: refused: the {what} is built from outside data")), "{rule}: {r}");
        }
        assert!(rig.result("direct").contains("Pass it with args"), "the refusal says what to do");
        for rule in ["app-in-file-name", "hears-app", "with-args"] {
            assert_eq!(rig.result(rule), "ok", "{rule}");
        }
        assert!(rig.dir.join("out").join("seen-true.txt").exists());
        assert!(rig.dir.join("out").join("notes.exe-c1.txt").exists());
    }

    #[test]
    fn filled_in_powershell_args_arrive_as_text() {
        let _why = br_testwhy::why!("D-11: filled-in PowerShell args are no longer scanned as code, which is safe only while every value reaches $args unchanged; quotes, line breaks, $() and PowerShell's Unicode quotes must not end the value or start a command");
        let dir = std::env::var("BR_TEST_TMP").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir()).join(format!("gate-argtext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = rig_config(&dir);
        let values: Vec<String> = [
            "a'; exit 7; '", "a\"; exit 7; \"", "`\"; exit 7", "$(exit 7)", "$env:TEMP %TEMP%", "l1\nexit 7\nl2", "a\r\nexit 7", "\u{201C}; exit 7; \u{201D}\u{201E}",
            "\u{2018}; exit 7; \u{2019}\u{201A}\u{201B}", "C:\\a b\\", "\\\\\"", "a\\\\\\\"b", "", " ", "@args", "{exit 7}", "; exit 7", "| iex", "&calc", "#c", "C:\\*",
            "/Command", "a\u{A0}b\u{2028}c", "a\x0bb\x0cc",
        ]
        .map(str::to_string)
        .into_iter()
        .chain([format!("{}\"", "x".repeat(20_000))])
        .collect();
        let out = dir.join("out.txt");
        let args: Vec<String> = std::iter::once(out.to_string_lossy().into_owned()).chain(values.iter().cloned()).collect();
        let script = "[IO.File]::WriteAllText($args[0], (($args | Select-Object -Skip 1) -join [string][char]1))";
        let off = Arc::new(AtomicBool::new(false));
        run_powershell(None, Some(script), &args, Some(60_000), &cfg, &off, &off).unwrap();
        let got = std::fs::read_to_string(&out).unwrap();
        assert_eq!(got.split('\u{1}').collect::<Vec<_>>(), values);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_window_title_in_powershell_args_does_not_block_the_rule() {
        let _why = br_testwhy::why!("D-11: with gate.protectSystem on, a rule that passes a window title in args was blocked by the title 'How to use netsh'; args keep the user's own text for the scan and fill in values as plain text");
        let rig = Rig::new("argscan", "");
        rig.engine.set_config(GateConfig { protect_system: true, ..rig_config(&rig.dir) });
        let rule = |name: &str, args: &str| {
            format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ capture = true }}\nstep = [{{ powershell = {{ command = \"exit 0\", args = [{args}] }} }}]\n")
        };
        rig.load(&format!(
            "{}{}{}{}",
            rule("title", "\"{{ payload.text }}\""),
            rule("own", "\"netsh\", \"{{ payload.text }}\""),
            rule("parameter", "\"-{{ payload.text }}\""),
            rule("named", "\"-Title:{{ payload.text }}\""),
        ));
        rig.engine.event(capture("How to use netsh"));
        assert_eq!(rig.result("title"), "ok");
        assert_eq!(rig.result("named"), "ok");
        assert_ne!(rig.result("own"), "ok");
        assert_ne!(rig.result("parameter"), "ok", "a value that starts with a dash names a parameter");
        rig.load(&rule("path", "\"{{ payload.text }}\""));
        rig.engine.event(capture(&rig.dir.join("home").join("store.db").to_string_lossy()));
        assert_ne!(rig.result("path"), "ok");
    }

    #[test]
    fn outside_marks_on_saved_variables_survive_a_restart() {
        let _why = br_testwhy::why!("s20 G12: saved variables that hold screen text or an app name must keep their mark after a restart, or the next run could splice them into a script");
        let vars: HashMap<String, Value> = [("a", "x"), ("b", "y"), ("c", "z")].map(|(k, v)| (k.to_string(), json!(v))).into();
        let taint: TaintMap = [("a".to_string(), Taint::Full), ("b".to_string(), Taint::AppName), ("gone".to_string(), Taint::Full)].into();
        let (v2, t2) = parse_persisted_vars(format_persisted_vars(&vars, &taint).as_deref());
        assert_eq!(v2, vars);
        assert_eq!(t2, [("a".to_string(), Taint::Full), ("b".to_string(), Taint::AppName)].into());
        let (v3, t3) = parse_persisted_vars(Some(r#"{"__br_gate_vars":1,"vars":{"a":1},"tainted":["a"]}"#));
        assert_eq!((v3.len(), t3.get("a")), (1, Some(&Taint::Full)));
        assert_eq!(parse_persisted_vars(Some(r#"{"a":1,"b":2}"#)).0.len(), 2);
    }

    #[test]
    fn long_steps_neither_time_out_nor_block_other_rules() {
        let _why = br_testwhy::why!("s20 E11: two long program steps held both workers while every other step's timeout already ran in the queue, so notifications of other rules failed with 'timed out' without ever running; the clock starts when a worker takes the step and quick steps have their own worker");
        let web = HeldServer::start();
        let get = |name: &str, on: &str, timeout: &str| {
            format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ {on} = true }}\nstep = [{{ timeout = \"{timeout}\", http = {{ url = \"http://{}/{name}\" }} }}]\n", web.addr)
        };
        let rig = Rig::new("lanes", &format!(
            "{}{}{}{}[[rule]]\nname = \"note\"\ntrigger = {{ idle = true }}\nstep = [{{ notify = {{ text = \"quick\" }} }}]\n",
            get("long1", "active", "60s"),
            get("long2", "active", "60s"),
            get("queued", "idle", "5s"),
            get("slow", "locked", "1s"),
        ));
        rig.engine.event(GateEvent::Active);
        web.wait_for(&["/long1", "/long2"]);
        let queued_at = Instant::now();
        rig.engine.event(GateEvent::Idle);
        assert_eq!(rig.result("note"), "ok");
        assert!(rig.engine.history("long1").is_empty() && rig.engine.history("long2").is_empty(), "the notification ran beside the long steps");
        thread::sleep(Duration::from_millis(5_500).saturating_sub(queued_at.elapsed()));
        assert!(!web.asked("/queued") && rig.engine.history("queued").is_empty(), "it waits for a worker, longer than its own timeout");
        web.answer("/queued");
        web.answer("/long1");
        web.answer("/long2");
        assert_eq!(rig.result("queued"), "ok", "waiting for a worker does not count as run time");
        assert_eq!((rig.result("long1").as_str(), rig.result("long2").as_str()), ("ok", "ok"));
        rig.engine.event(GateEvent::Locked);
        assert_eq!(rig.result("slow"), "error: timed out", "a running step still ends at its timeout");
    }

    #[test]
    fn writes_to_a_network_folder_do_not_use_the_quick_worker() {
        let _why = br_testwhy::why!("R2: a write step to an unreachable network folder held the one quick worker, so notifications of other rules waited for it; writes to network paths go to the long pool");
        let write = |p: &str| {
            ActionJobKind::WriteFile { path: p.to_string(), text: String::new(), append: false }.is_quick()
        };
        for p in [r"\\server\share\a.txt", "//server/share/a.txt", r"\\?\UNC\server\share\a.txt", r"\\?\unc\s\a"] {
            assert!(!write(p), "{p}");
        }
        let local = std::env::current_exe().unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_string();
        assert!(write(&local) && write(&format!(r"\\?\{local}")) && write("a"));
        assert!(ActionJobKind::Notify { title: String::new(), text: String::new() }.is_quick());
    }

    #[test]
    fn a_finished_step_never_times_out_because_the_scheduler_was_held_up() {
        let _why = br_testwhy::why!("long_steps review 2026-12-23: the scheduler reads due timers before waiting results, so a step that had ended in time was recorded as 'timed out' (and could be retried, sent twice) when the scheduler thread was held up; a worker marks the step as ended before it sends the result");
        let web = HeldServer::start();
        let rig = Rig::new("heldup", &format!(
            "[[rule]]\nname = \"step\"\ntrigger = {{ active = true }}\nstep = [{{ timeout = \"4s\", http = {{ url = \"http://{}/step\" }} }}]\n[[rule]]\nname = \"block\"\ntrigger = {{ idle = true }}\nstep = []\n",
            web.addr
        ));
        rig.engine.event(GateEvent::Active);
        web.wait_for(&["/step"]);
        let asked_at = Instant::now();
        let (held, release) = (mpsc::channel(), mpsc::channel());
        *rig.host.hold_log.lock().unwrap() = Some(("gate run block".to_string(), held.0, release.1));
        rig.engine.event(GateEvent::Idle);
        held.1.recv_timeout(Duration::from_secs(20)).expect("the scheduler thread is held in its log call");
        web.answer("/step");
        thread::sleep(Duration::from_millis(4_500).saturating_sub(asked_at.elapsed()));
        release.0.send(()).unwrap();
        assert_eq!(rig.result("step"), "ok");
    }

    #[test]
    fn a_message_that_came_in_time_beats_the_wait_timeout() {
        let _why = br_testwhy::why!("0.8.0 gate wave 2: wait_for and parallel ended with 'timed out' although the message or the last branch had arrived in time, when the scheduler was held up past the timeout; what already waits is handled before the timers");
        let web = HeldServer::start();
        let get = |path: &str| format!("{{ http = {{ url = \"http://{}/{path}\" }} }}", web.addr);
        let rig = Rig::new("intime", &format!(
            "[[rule]]\nname = \"both\"\ntrigger = {{ active = true }}\nstep = [{{ timeout = \"4s\", parallel = [[{}]] }}]\n[[rule]]\nname = \"wait\"\ntrigger = {{ active = true }}\nstep = [{{ wait_for = {{ message = \"m\", timeout = \"4s\" }} }}]\n[[rule]]\nname = \"send\"\ntrigger = {{ active = true }}\nstep = [{}, {{ emit = \"m\" }}]\n[[rule]]\nname = \"block\"\ntrigger = {{ idle = true }}\nstep = []\n",
            get("branch"), get("send")
        ));
        rig.engine.event(GateEvent::Active);
        web.wait_for(&["/branch", "/send"]);
        let waits_since = Instant::now();
        let (held, release) = (mpsc::channel(), mpsc::channel());
        *rig.host.hold_log.lock().unwrap() = Some(("gate run block".to_string(), held.0, release.1));
        rig.engine.event(GateEvent::Idle);
        held.1.recv_timeout(Duration::from_secs(20)).expect("the scheduler thread is held in its log call");
        web.answer("/branch");
        web.answer("/send");
        thread::sleep(Duration::from_millis(4_500).saturating_sub(waits_since.elapsed()));
        release.0.send(()).unwrap();
        assert_eq!((rig.result("both").as_str(), rig.result("wait").as_str()), ("ok", "ok"));
    }

    #[test]
    fn a_clock_change_neither_repeats_nor_skips_a_timed_rule_d13() {
        let _why = br_testwhy::why!("D13: timers ran on the wall clock, so a clock set back stopped every running timer and cooldown for that long and let at and cron rules run twice; timers use a steady clock, a rule for a clock time follows the clock and keeps the time it last ran for");
        let at = (Local::now() + chrono::Duration::minutes(5)).format("%H:%M").to_string();
        let rig = Rig::new("clock", &format!("[[rule]]\nname = \"at\"\ntrigger = {{ schedule = {{ at = \"{at}\" }} }}\nstep = [{{ notify = {{ text = \"at\" }} }}]\n"));
        let set_clock = |minutes: i64| {
            rig.host.clock_moved.store(minutes * 60_000, Ordering::Release);
            for _ in 0..3 {
                rig.engine.event(GateEvent::Active);
                thread::sleep(Duration::from_millis(100));
            }
            rig.host.notes.lock().unwrap().len()
        };
        assert_eq!(set_clock(0), 0);
        assert_eq!(set_clock(6), 1, "a small step forward past the time still runs it");
        assert_eq!(set_clock(0), 1);
        assert_eq!(set_clock(6), 1, "the same time does not run twice");
        assert_eq!(set_clock(-60), 1);
        assert_eq!(set_clock(60), 1, "a time the clock jumped over is left out");
    }

    #[test]
    fn a_due_rule_still_runs_when_the_clock_goes_back_a_little() {
        let _why = br_testwhy::why!("0.8.0 review G-R2: a rule that was already due when the clock went back a few seconds, as after sleep and a time sync, moved to the next day; only a big step forward leaves a passed time out");
        let rig = Rig::new("clockback", "");
        let ahead = 60_000 - now_ms().rem_euclid(60_000) - 3_000;
        rig.host.clock_moved.store(ahead, Ordering::Release);
        let at = (Local::now() + chrono::Duration::milliseconds(ahead + 4_000)).format("%H:%M").to_string();
        rig.load(&format!("[[rule]]\nname = \"at\"\ntrigger = {{ schedule = {{ at = \"{at}\" }} }}\nstep = [{{ notify = {{ text = \"at\" }} }}]\n[[rule]]\nname = \"block\"\ntrigger = {{ idle = true }}\nstep = []\n"));
        thread::sleep(Duration::from_millis(300));
        let (held, release) = (mpsc::channel(), mpsc::channel());
        *rig.host.hold_log.lock().unwrap() = Some(("gate run block".to_string(), held.0, release.1));
        rig.engine.event(GateEvent::Idle);
        held.1.recv_timeout(Duration::from_secs(20)).expect("the scheduler thread is held in its log call");
        assert!(rig.host.notes.lock().unwrap().is_empty(), "not due yet");
        thread::sleep(Duration::from_millis(7_000));
        rig.host.clock_moved.store(ahead - 3_000, Ordering::Release);
        release.0.send(()).unwrap();
        assert_eq!(rig.result("at"), "ok");
    }

    #[test]
    fn saving_another_rule_keeps_a_waiting_debounce() {
        let _why = br_testwhy::why!("s20 A5: saving or toggling any rule dropped the triggers that waited in every rule's debounce time; handle_load moves the waiting trigger and its timer token to the reloaded rule");
        let a = "[[rule]]\nname = \"a\"\ndebounce = \"1s\"\ntrigger = { active = true }\nstep = [{ notify = { text = \"ran\" } }]\n";
        let rig = Rig::new("debounce", a);
        rig.engine.event(GateEvent::Active);
        rig.load(&format!("{a}[[rule]]\nname = \"b\"\ntrigger = {{ manual = true }}\nstep = []\n"));
        assert_eq!(rig.result("a"), "ok");
        assert_eq!(rig.host.notes.lock().unwrap().as_slice(), ["ran"]);

        rig.engine.event(GateEvent::Active);
        rig.load(&a.replace("active", "idle"));
        thread::sleep(Duration::from_millis(1_400));
        assert_eq!(rig.host.notes.lock().unwrap().len(), 1, "a changed trigger drops the waiting run");
        assert_eq!(rig.engine.list()[0].last_result.as_deref(), Some("skipped: trigger changed while waiting"));
    }

    #[test]
    fn a_step_waiting_for_a_worker_does_not_start_after_the_lock() {
        let _why = br_testwhy::why!("s21 D7: the lock was checked only when a step was handed out, so a step of a while_locked = false rule that waited for a free worker started seconds after the lock; the worker checks again and the step runs after the unlock");
        let web = HeldServer::start();
        let get = |name: &str, on: &str, extra: &str| {
            format!("[[rule]]\nname = \"{name}\"\n{extra}trigger = {{ {on} = true }}\nstep = [{{ timeout = \"60s\", http = {{ url = \"http://{}/{name}\" }} }}]\n", web.addr)
        };
        let rig = Rig::new("hold", &format!(
            "{}{}{}{}",
            get("long1", "active", ""),
            get("long2", "active", ""),
            get("late", "idle", "while_locked = false\n"),
            get("next", "locked", "while_locked = true\n"),
        ));
        rig.engine.set_paused(false, false, true);
        rig.engine.event(GateEvent::Active);
        web.wait_for(&["/long1", "/long2"]);
        rig.engine.event(GateEvent::Idle);
        let begin = Instant::now();
        while !rig.engine.list().iter().any(|r| r.name == "late" && r.running == 1) {
            assert!(begin.elapsed() < Duration::from_secs(20), "the late step waits for a worker");
            thread::sleep(Duration::from_millis(5));
        }
        rig.engine.set_paused(false, true, true);
        rig.engine.event(GateEvent::Locked);
        web.answer("/long1");
        web.answer("/long2");
        web.wait_for(&["/next"]);
        thread::sleep(Duration::from_millis(500));
        assert!(!web.asked("/late") && rig.engine.history("late").is_empty(), "the step ran while locked");
        web.answer("/next");
        web.answer("/late");
        rig.engine.set_paused(false, false, true);
        assert_eq!(rig.result("late"), "ok");
    }

    #[test]
    fn a_delete_also_stops_runs_that_read_a_clean_variable() {
        let _why = br_testwhy::why!("0.8.0 gate wave 2: a run that had read a variable without a mark before the user deleted data went on and wrote the old value out; a run, or a run started by its message, that holds a changed variable is dropped, a run that read none goes on");
        let rig = Rig::new("heldvar", r#"
[vars]
note = ""
[[rule]]
name = "store"
trigger = { manual = true }
step = [{ set = { note = "'secret'" } }]
[[rule]]
name = "local"
trigger = { active = true }
step = [{ let = { x = "state.note" } }, { sleep = "3s" }, { notify = { text = "local {{ x }}" } }]
[[rule]]
name = "sender"
trigger = { active = true }
step = [{ emit = { message = "m", payload = "{{ state.note }}" } }]
[[rule]]
name = "heard"
trigger = { message = "m" }
step = [{ sleep = "3s" }, { notify = { text = "heard {{ payload }}" } }]
[[rule]]
name = "other"
trigger = { active = true }
step = [{ sleep = "3s" }, { notify = { text = "other" } }]
"#);
        rig.engine.run_from("store", false, "ui", None, None).unwrap();
        assert_eq!(rig.result("store"), "ok");
        rig.engine.event(GateEvent::Active);
        assert_eq!(rig.result("sender"), "ok");
        rig.engine.drop_held(HeldDrop::Purge { ids: HashSet::new(), from: None, to: None, by_user: true });
        assert_eq!(rig.result("other"), "ok");
        for name in ["local", "heard"] {
            assert_eq!(rig.result(name), "cancelled: stopped", "{name}");
        }
        assert_eq!(rig.host.notes.lock().unwrap().as_slice(), ["other"]);
    }

    #[test]
    fn a_rule_that_locks_finishes_its_next_steps() {
        let _why = br_testwhy::why!("s21 review R3: since a lock holds rules at once, steps after ipc = \"lock\" waited for the unlock even with while_locked = true; the run that locked may start steps for one more second, other runs and later steps wait");
        let rule = |name: &str, wl: bool, rest: &str| {
            format!("[[rule]]\nname = \"{name}\"\nwhile_locked = {wl}\ntrigger = {{ active = true }}\nstep = [{{ ipc = \"lock\" }}, {rest}]\n")
        };
        let note = |t: &str| format!("{{ notify = {{ text = \"{t}\" }} }}");
        let rig = Rig::new("ownlock", &format!(
            "{}{}",
            rule("yes", true, &format!("{}, {{ sleep = \"2s\" }}, {}", note("next"), note("later"))),
            rule("no", false, &note("no")),
        ));
        *rig.host.on_ipc.lock().unwrap() = Some(rig.engine.clone());
        rig.engine.event(GateEvent::Active);
        thread::sleep(Duration::from_millis(3_000));
        assert_eq!(rig.host.notes.lock().unwrap().as_slice(), ["next"]);
        *rig.host.on_ipc.lock().unwrap() = None;
        rig.engine.set_paused(false, false, true);
        assert_eq!((rig.result("yes").as_str(), rig.result("no").as_str()), ("ok", "ok"));
    }

    #[test]
    fn outside_runs_keep_to_max_running() {
        let _why = br_testwhy::why!("s21 D8: gate run from other programs and MCP ignored max_running and on_busy, so a caller that retried started the same rule several times at once; drop answers busy, queue waits, replace stops the running one");
        let rule = |name: &str, busy: &str| {
            format!("[[rule]]\nname = \"{name}\"\noutside = true\non_busy = \"{busy}\"\ntrigger = {{ manual = true }}\nstep = [{{ sleep = \"1s\" }}]\n")
        };
        let rig = Rig::new("busy", &["drop", "queue", "replace"].map(|b| rule(b, b)).concat());
        let run = |rule: &str| rig.engine.run_from(rule, false, "outside", None, None);
        let running = |rule: &str| rig.engine.list().iter().find(|r| r.name == rule).map(|r| r.running);
        for name in ["drop", "queue", "replace"] {
            assert!(run(name).unwrap() > 0);
        }
        assert_eq!(run("drop"), Err("rule is busy".to_string()));
        assert_eq!(run("queue"), Ok(0));
        assert!(run("replace").unwrap() > 0);
        assert_eq!(rig.result("replace"), "cancelled: replaced");
        assert_eq!((running("drop"), running("queue"), running("replace")), (Some(1), Some(1), Some(1)));
        assert!(rig.engine.run_from("drop", false, "ui", None, None).unwrap() > 0, "Run in the window still starts it");
        thread::sleep(Duration::from_millis(2_600));
        assert_eq!(rig.engine.history("queue").len(), 2, "the queued run follows");
    }

    #[test]
    fn saving_rules_does_not_restart_interval_timers() {
        let _why = br_testwhy::why!("s21 D9: every save started all schedule timers again, so every = \"1h\" never fired while any rule was saved more often than that; a rule keeps its due time while its trigger stays the same");
        let every = |s: u32| format!("[[rule]]\nname = \"tick\"\ntrigger = {{ schedule = {{ every = \"{s}s\" }} }}\nstep = [{{ notify = {{ text = \"tick\" }} }}]\n");
        let rig = Rig::new("every", &every(2));
        for i in 0..5 {
            thread::sleep(Duration::from_millis(700));
            rig.load(&format!("{}[[rule]]\nname = \"b{i}\"\ntrigger = {{ manual = true }}\nstep = []\n", every(2)));
        }
        let ticks = || rig.host.notes.lock().unwrap().len();
        assert_eq!(ticks(), 1);
        rig.load(&every(60));
        thread::sleep(Duration::from_millis(1_500));
        assert_eq!(ticks(), 1, "a changed interval drops the old timer");
        assert_eq!(rig.engine.list()[0].last_result.as_deref(), Some("ok"));
    }

    #[test]
    fn a_rule_started_from_outside_is_not_the_users_own_run_m6() {
        let _why = br_testwhy::why!("M6 (0.8.0): the user's own rules may pause without 'Allow control'; a run that another program or MCP started, also through call, emit, wait_for or parallel, still needs the switch");
        let pause = |name: &str, trigger: &str, step: &str| format!("[[rule]]\nname = \"{name}\"\noutside = true\ntrigger = {trigger}\nstep = [{step}]\n");
        let ipc = "{ ipc = \"pause\" }";
        let rules = [
            pause("own", "{ manual = true }", ipc),
            pause("branch", "{ manual = true }", &format!("{{ parallel = [[{ipc}]] }}")),
            pause("caller", "{ manual = true }", "{ call = \"called\" }"),
            pause("called", "{ manual = true }", ipc),
            pause("sender", "{ manual = true }", "{ emit = \"go\" }"),
            pause("heard", "{ message = \"go\" }", ipc),
            pause("mail", "{ message = { name = \"m\", from = \"outside\" } }", ipc),
        ];
        let rig = Rig::new("own-run", &rules.concat());
        let ran = |source: &str, rule: &str, by: &str| {
            rig.host.commands.lock().unwrap().clear();
            let runs = || (rig.engine.history(rule).len(), rig.engine.history(by).len());
            let before = runs();
            rig.engine.run_from(rule, false, source, None, None).unwrap();
            let t = Instant::now();
            loop {
                let now = runs();
                if now.0 > before.0 && now.1 > before.1 && rig.engine.list().iter().all(|r| r.running == 0) {
                    break;
                }
                assert!(t.elapsed() < Duration::from_secs(60), "{rule} did not finish");
                thread::sleep(Duration::from_millis(10));
            }
            let sent = rig.host.commands.lock().unwrap().clone();
            assert_eq!(by, sent[0].0);
            sent[0].1
        };
        for (rule, by) in [("own", "own"), ("branch", "branch"), ("caller", "called"), ("sender", "heard")] {
            assert!(!ran("ui", rule, by), "{rule}");
            assert!(ran("outside", rule, by), "{rule}");
            assert!(ran("mcp", rule, by), "{rule}");
        }
        rig.host.commands.lock().unwrap().clear();
        assert_eq!(rig.engine.emit_outside("m", MessageOrigin::Outside, None), Ok(1));
        rig.result("mail");
        assert_eq!(vec![("mail".to_string(), true)], *rig.host.commands.lock().unwrap());
    }

    #[test]
    fn a_rate_limited_message_is_an_error() {
        let _why = br_testwhy::why!("s21 D14: a message over the action limit was dropped with ok and heard 0, which reads as no rule listens; the caller gets the rate limit error, HTTP 429");
        let rig = Rig::new("rate", "");
        rig.engine.load(RuleSet::parse("version = 1\n[limits]\nactions_per_minute = 1\n[[rule]]\nname = \"a\"\ntrigger = { message = { name = \"m\", from = \"outside\" } }\nstep = []\n").unwrap());
        let emit = |name: &str| rig.engine.emit_outside(name, MessageOrigin::Outside, None);
        assert_eq!(emit("m"), Ok(1));
        let err = emit("m").unwrap_err();
        let line = br_contracts::framing::Envelope::error(&err);
        assert_eq!(br_core::ipc::local_api::status_for_line(&line), 429, "{line}");
        assert_eq!(emit("nobody"), Ok(0));
    }

    #[test]
    fn battery_level_rules_fire_once_when_the_level_is_crossed() {
        let _why = br_testwhy::why!("s21 D3: the agent sent power events without a battery level and only on plug or unplug, so power = { on_battery = true, below = 20 } never fired; the level is sent, and a rule fires when it falls below its value or the power source changes below it; R7: a switch while the level cannot be read counts with the last known level");
        let kind = |on_battery, below| TriggerKind::Power { on_battery, below };
        let fires = |k: &TriggerKind, on_battery, switched, before, now| {
            crate::host::AgentHost::power_event(on_battery, switched, before, now).is_some_and(|e| event_matches(&e, k))
        };
        let low = kind(Some(true), Some(20));
        let falling: Vec<u8> = (16..=22).rev().collect();
        let hits: Vec<u8> = falling.windows(2).filter(|w| fires(&low, true, false, Some(w[0]), Some(w[1]))).map(|w| w[1]).collect();
        assert_eq!(hits, [19]);
        assert!(fires(&low, true, false, Some(50), Some(8)), "a big drop during sleep counts");
        assert!(fires(&low, true, true, Some(15), Some(15)), "unplugged below the level");
        assert!(!fires(&low, false, true, Some(15), Some(15)) && !fires(&low, true, true, Some(80), Some(80)));
        assert!(!fires(&low, true, false, None, Some(15)) && fires(&low, true, true, Some(15), None));
        let source = kind(Some(true), None);
        assert!(fires(&source, true, true, Some(80), Some(80)) && fires(&source, true, true, None, None));
        assert!(!fires(&source, true, false, Some(80), Some(79)), "a rule without a level fires on the switch only");
    }

    #[test]
    fn an_unknown_battery_reading_does_not_lose_a_crossing() {
        let _why = br_testwhy::why!("D-11b: one unknown battery reading replaced the last level, so a rule with below = 20 never fired when the level went 21, unknown, 19; the last known level stays");
        let low = TriggerKind::Power { on_battery: Some(true), below: Some(20) };
        let mut last = None;
        let hits: Vec<bool> = [Some(21), None, Some(19), None, Some(19), Some(18)]
            .into_iter()
            .map(|p| {
                let before = crate::host::AgentHost::note_battery_level(&mut last, p);
                crate::host::AgentHost::power_event(true, false, before, p).is_some_and(|e| event_matches(&e, &low))
            })
            .collect();
        assert_eq!(hits, [false, false, true, false, false, false]);
    }

    #[test]
    fn a_filled_in_profile_folder_stays_text() {
        let _why = br_testwhy::why!("0.8.0 final review: a value filled into a write path was expanded when it began with %USERPROFILE%; only the text the user wrote may name the profile folder, so such a value stays text and the path is refused as not absolute");
        let rig = Rig::new("profile-value", "[[rule]]\nname = \"w\"\ntrigger = { manual = true }\nstep = [{ write = { path = \"{{ payload.payload.path }}\", text = \"x\" } }]\n");
        let payload = serde_json::json!({ "path": "%USERPROFILE%\\br-not-allowed\\a.txt" });
        rig.engine.run_from("w", false, "ui", Some(payload), None).unwrap();
        rig.result("w");
        let steps = format!("{:?}", rig.engine.history("w")[0].steps);
        assert!(steps.contains("write path must be absolute"), "{steps}");
    }

    #[test]
    fn a_write_path_may_start_with_the_profile_folder() {
        let _why = br_testwhy::why!("sandbox G2: a write path with %USERPROFILE% passed the import and failed at each run with 'write path must be absolute'; the path is filled in before the folder and protection checks");
        let profile = std::env::var("USERPROFILE").unwrap();
        let rig = Rig::new("profile", "");
        let out = rig.dir.join("out").to_string_lossy().into_owned();
        assert_eq!(crate::host::gate_host::expand_profile("%UserProfile%\\a.txt"), format!("{profile}\\a.txt"));
        assert_eq!(crate::host::gate_host::expand_profile(&out), out);
        rig.load("[[rule]]\nname = \"w\"\ntrigger = { manual = true }\nstep = [{ write = { path = \"%USERPROFILE%\\\\br-not-allowed\\\\a.txt\", text = \"x\" } }]\n");
        rig.engine.run_from("w", false, "ui", None, None).unwrap();
        rig.result("w");
        let steps = format!("{:?}", rig.engine.history("w")[0].steps);
        assert!(!steps.contains("absolute") && steps.contains("parent directory"), "{steps}");
        let set = RuleSet::parse("version = 1\n[[rule]]\nname = \"p\"\ntrigger = { manual = true }\nstep = [{ write = { path = \"%USERPROFILE%\\\\home\\\\a.txt\", text = \"x\" } }]\n").unwrap();
        assert_eq!(set.protect_violations(&Path::new(&profile).join("home")).len(), 1);
    }

    #[test]
    fn a_write_path_that_is_not_absolute_is_named_in_the_log() {
        let _why = br_testwhy::why!("hand check 54: the log said only 'write error' when a filled in write path was not absolute; the reason is logged, never the path");
        assert_eq!(classify_error("write path must be absolute"), "write path not absolute");
        assert_eq!(classify_error("parent directory does not exist"), "write error");
    }

    #[test]
    fn integration_errors_keep_their_reason_in_history() {
        let _why = br_testwhy::why!("s20 verified 2026-12-21: integration errors were all 'step error' in history; classify_error keeps off / secret missing / not set up / too large");
        assert_eq!(classify_error(super::super::integrations::WEBHOOKS_OFF), "integration off");
        assert_eq!(classify_error(super::super::integrations::HOME_ASSISTANT_OFF), "integration off");
        assert_eq!(classify_error(super::super::integrations::HTTP_OFF), "integration off");
        assert_eq!(classify_error("Home Assistant token not set (Settings > Integrations)"), "secret missing");
        assert_eq!(classify_error("webhook secret not found (Settings > Integrations)"), "secret missing");
        assert_eq!(classify_error("Home Assistant URL is not set (Settings > Integrations)"), "integration not set up");
        assert_eq!(classify_error("webhook body is larger than 60 KB"), "payload too large");
        assert_eq!(classify_error("http error"), "http error");
    }

    #[test]
    fn run_log_drops_app_names() {
        let _why = br_testwhy::why!("S18-2-07: 'gate run ... start (capture:<app>)' put exe names into agent logs; the log line keeps only the trigger kind");
        let ev = GateEvent::Capture {
            id: "1".to_string(),
            ts: 0,
            kind: "screen".to_string(),
            app: "secret.exe".to_string(),
            title: None,
            text: None,
            entities: Vec::new(),
        };
        assert_eq!(trigger_log_desc(&event_trigger_desc(&ev)), "capture");
        let sw = GateEvent::AppSwitch { app: "secret.exe".to_string(), title: String::new() };
        assert_eq!(trigger_log_desc(&event_trigger_desc(&sw)), "app_switch");
        assert_eq!(trigger_log_desc("manual:ui"), "manual:ui");
    }

    #[test]
    fn a_disabled_rule_does_not_run_for_callers_from_outside() {
        let _why = br_testwhy::why!("sweep 20 A3 (af943ab7): 'gate run' from outside or over MCP started a rule that was turned off, and a run that waited for the unlock still came after the rule was turned off and on again");
        let rules = |on: bool| format!("[[rule]]\nname = \"r\"\nenabled = {on}\noutside = true\nwhile_locked = false\ntrigger = {{ manual = true }}\nstep = [{{ notify = {{ text = \"ran\" }} }}]\n");
        let rig = Rig::new("s25-disabled", &rules(false));
        for source in ["outside", "mcp"] {
            assert_eq!(Err("rule disabled".to_string()), rig.engine.run_from("r", false, source, None, None).map(|_| ()), "{source}");
        }
        rig.load(&rules(true));
        rig.engine.set_paused(false, true, false);
        let _ = rig.engine.run_from("r", false, "outside", None, None);
        rig.load(&rules(false));
        rig.load(&rules(true));
        rig.engine.set_paused(false, false, false);
        thread::sleep(Duration::from_millis(500));
        assert!(rig.host.notes.lock().unwrap().is_empty(), "the old run is gone");
        rig.engine.run_from("r", false, "outside", None, None).unwrap();
        assert_eq!("ok", rig.result("r"), "control: a new run works");
        assert_eq!(1, rig.host.notes.lock().unwrap().len());
    }

    #[test]
    fn a_screenshot_waiting_for_the_question_follows_the_switches_of_now() {
        let _why = br_testwhy::why!("sweep 20 A4 (af943ab7): HTTP was turned off, or the host removed, while the question for a screenshot was open, and the screenshot was still uploaded");
        let mut cfg = rig_config(Path::new("C:\\none"));
        cfg.screenshots_out = true;
        cfg.http_out = true;
        cfg.allow_hosts = vec!["shots.invalid".to_string()];
        assert!(http_shot_allowed("https://shots.invalid/up", &cfg).is_ok());
        assert!(http_shot_allowed("http://127.0.0.1:9/up", &cfg).is_ok());
        assert!(http_shot_allowed("https://other.invalid/up", &cfg).is_err());
        for (off, want) in [(true, super::super::integrations::HTTP_OFF), (false, "host not allowed")] {
            let switches = Arc::new(IntegrationSwitches::from_cfg(&cfg));
            let mut later = cfg.clone();
            if off {
                later.http_out = false;
            } else {
                later.allow_hosts.clear();
            }
            let host = FakeHost::default();
            let at_question = switches.clone();
            *host.on_confirm.lock().unwrap() = Some(Box::new(move || at_question.store(&later)));
            let send = || {
                switches.store(&cfg);
                super::super::shots::set_locked(false);
                let to = ShotOut::Http { url: "https://shots.invalid/up".to_string(), method: HttpMethod::Post, headers: Vec::new(), multipart: None, timeout_ms: Some(2000) };
                let image = Arc::new(ShotImage::new(vec![1; 8], super::super::shots::ShotFormat::Png, 1, 1));
                let no = || Arc::new(AtomicBool::new(false));
                deliver_shot(&host, "r", &image, to, &cfg, &switches, Instant::now() + Duration::from_secs(5), &no(), &no())
            };
            // Another test of this process can lock the shared state in between; that attempt says nothing.
            let res = (0..50).map(|_| send()).find(|r| r.as_ref().is_err_and(|e| e != super::super::shots::ERR_SHOT_CANCELLED)).unwrap();
            assert!(res.as_ref().is_err_and(|e| e.contains(want)), "{res:?} {:?}", host.shots.lock().unwrap());
        }
    }

    #[test]
    fn an_app_filter_matches_with_and_without_exe() {
        let _why = br_testwhy::why!("0.7.1 hand check x-capture-app: capture = { app = \"notepad.exe\" } never started, because captures carry the name without .exe and app_switch carries it with; both forms match both");
        for (pattern, app) in [("notepad.exe", "notepad"), ("notepad", "notepad.exe"), ("Notepad.EXE", "notepad"), ("note*", "notepad.exe"), ("notepad", "Notepad")] {
            assert!(app_matches(pattern, app), "{pattern} {app}");
        }
        assert!(!app_matches("notepad.exe", "notepad2"));
        assert!(!app_matches("pad.exe", "notepad"));
    }

    #[test]
    fn processed_data_events_match_their_filters() {
        let _why = br_testwhy::why!("s19 verified 2026-12-21: transcript source/text, blocked reason/app, dropped reason and capture entity filters match only the right events; blocked logs keep only the trigger kind");
        let trig = |t: &str| {
            let rs = RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\n{t}\n[[rule.step]]\nnotify = {{ text = \"x\" }}\n")).unwrap();
            rs.rules[0].trigger.kind.clone()
        };
        let tr = GateEvent::Transcript { ts: 1, delay_ms: 0, source: "mic".to_string(), text: "Budget talk".to_string() };
        assert!(event_matches(&tr, &trig("transcript = { text_contains = \"budget\", source = \"any\" }")));
        assert!(!event_matches(&tr, &trig("transcript = { source = \"system\" }")));
        let bl = GateEvent::Blocked { ts: 1, delay_ms: 0, app: "chrome.exe".to_string(), reason: "private_browser".to_string() };
        assert!(event_matches(&bl, &trig("blocked = { reason = [\"no_ocr\", \"private_browser\"], app = \"chrome*\" }")));
        assert!(!event_matches(&bl, &trig("blocked = { reason = \"nsfw\" }")));
        assert_eq!(trigger_log_desc(&event_trigger_desc(&bl)), "blocked");
        let dr = GateEvent::Dropped { ts: 1, reason: "duplicate".to_string() };
        assert!(event_matches(&dr, &trig("dropped = true")));
        assert!(!event_matches(&dr, &trig("dropped = { reason = \"encode_budget\" }")));
        let cap = |entities: Vec<String>| GateEvent::Capture {
            id: "1".to_string(),
            ts: 0,
            kind: "screen".to_string(),
            app: "a.exe".to_string(),
            title: None,
            text: None,
            entities,
        };
        let want = trig("capture = { entity = [\"email\"] }");
        assert!(event_matches(&cap(vec!["email".to_string(), "person".to_string()]), &want));
        assert!(!event_matches(&cap(vec!["person".to_string()]), &want));
        let fl = GateEvent::Model { kind: "nsfw".to_string(), result: "flagged", component: String::new(), fallback: String::new(), ts: 0, delay_ms: 0 };
        assert!(event_matches(&fl, &trig("model = { kind = \"nsfw\", result = \"flagged\" }")));
        assert!(!event_matches(&fl, &trig("model = { result = \"failed\" }")));
    }
}
