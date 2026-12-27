// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate scheduler thread, timer heap, action pool and run state machine.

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
use super::model::{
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
    fn ipc(&self, rule: &str, line: &str, relock_ok: bool, outside: bool) -> Result<String, String>;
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
    fn public_event(&self, _line: &str) {}
    fn program_starts(&self) {}
    fn wall_ms(&self) -> i64 {
        now_ms()
    }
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

struct ActionJob {
    run_id: u64,
    token: u64,
    rule_name: String,
    while_locked: Option<bool>,
    own_lock: Option<Instant>,
    cfg: GateConfig,
    timeout: Duration,
    action_cancel: Arc<AtomicBool>,
    action_done: Arc<AtomicBool>,
    run_cancel: Arc<AtomicBool>,
    kind: ActionJobKind,
}

enum ActionJobKind {
    Ipc {
        line: String,
        relock_ok: bool,
        outside: bool,
    },
    Notify {
        title: String,
        text: String,
    },
    PowerShell {
        file: Option<String>,
        command: Option<String>,
        args: Vec<String>,
        own_args: Vec<String>,
        timeout_ms: Option<u64>,
    },
    Program {
        path: String,
        args: Vec<String>,
        timeout_ms: Option<u64>,
        io: ProgramIo,
    },
    WriteFile {
        path: String,
        text: String,
        append: bool,
    },
    Http {
        url: String,
        method: HttpMethod,
        body: Option<String>,
        headers: Vec<(String, String)>,
        timeout_ms: Option<u64>,
    },
    Screenshot {
        req: ShotRequest,
        slots: Arc<Mutex<HashMap<u64, Arc<ShotImage>>>>,
    },
    ShotOut {
        image: Arc<ShotImage>,
        to: ShotOut,
    },
    Webhook {
        url: String,
        secret: Option<String>,
        event: String,
        data: String,
        timeout_ms: Option<u64>,
    },
    HomeAssistant {
        service: String,
        data: Value,
        timeout_ms: Option<u64>,
    },
    Pipe {
        name: String,
        send: String,
        read: bool,
        server: Option<super::pipe_action::PipePin>,
        timeout_ms: Option<u64>,
    },
}

impl ActionJobKind {
    fn is_quick(&self) -> bool {
        match self {
            ActionJobKind::Ipc { .. } | ActionJobKind::Notify { .. } => true,
            ActionJobKind::WriteFile { path, .. } => !on_network_drive(path),
            _ => false,
        }
    }
}

pub(crate) fn on_network_drive(path: &str) -> bool {
    let p = path.replace('/', "\\");
    let p = match p.strip_prefix(r"\\?\").or_else(|| p.strip_prefix(r"\\.\")) {
        Some(rest) if rest.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\")) => return true,
        Some(rest) => rest,
        None if p.starts_with(r"\\") => return true,
        None => &p,
    };
    let Some(drive) = p.get(..2).filter(|d| d.ends_with(':')) else {
        return false;
    };
    let root = to_wide_z(&format!("{drive}\\"));
    // SAFETY: root is NUL-terminated UTF-16 alive for the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

enum ShotOut {
    Http {
        url: String,
        method: HttpMethod,
        headers: Vec<(String, String)>,
        multipart: Option<String>,
        timeout_ms: Option<u64>,
    },
    File {
        path: String,
    },
    Pipe {
        name: String,
        read: bool,
        server: Option<super::pipe_action::PipePin>,
        timeout_ms: Option<u64>,
    },
    Reply {
        run_id: u64,
        caller: String,
        replies: Arc<ReplyBox>,
    },
}

impl ShotOut {
    fn dest(&self) -> ShotDest {
        match self {
            ShotOut::Http { url, .. } => ShotDest::Http { host: extract_http_host(url).unwrap_or_default() },
            ShotOut::File { path } => ShotDest::File { path: path.clone() },
            ShotOut::Pipe { name, .. } => ShotDest::Pipe { name: name.clone() },
            ShotOut::Reply { caller, .. } => ShotDest::Caller { display: caller.clone() },
        }
    }
}

fn http_shot_allowed(url: &str, cfg: &GateConfig) -> Result<(), String> {
    let Some(host) = extract_http_host(url) else {
        return Err("invalid http url".to_string());
    };
    let host_ok = is_local_host(&host)
        || cfg
            .allow_hosts
            .iter()
            .any(|h| h.trim().eq_ignore_ascii_case(&host));
    if !host_ok {
        return Err("host not allowed".to_string());
    }
    if !is_local_host(&host) && !cfg.http_out {
        return Err(super::integrations::HTTP_OFF.to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn deliver_shot(
    host: &dyn GateHost,
    rule: &str,
    image: &Arc<ShotImage>,
    to: ShotOut,
    cfg: &GateConfig,
    switches: &IntegrationSwitches,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    use super::shots::{ERR_SHOT_CANCELLED, ERR_SHOT_RATE, ERR_SHOTS_OFF, still_valid};
    let dest = to.dest();
    let n = image.bytes.len();
    let refuse = |outcome: &str, err: &str| -> Result<Value, String> {
        host.shot_audit(rule, &dest, n, outcome);
        host.log(GateLogLevel::Info, &format!("gate screenshot {}: {outcome}, {n} bytes", dest.kind()));
        Err(err.to_string())
    };
    // PRIVACY: a screenshot leaves only when screenshots out is on, the store is unlocked and the image predates no lock, panic or purge.
    if !cfg.screenshots_out {
        return refuse("refused, screenshots out off", ERR_SHOTS_OFF);
    }
    if !still_valid(image) || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return refuse("cancelled", ERR_SHOT_CANCELLED);
    }
    let mut live_cfg = cfg.clone();
    switches.apply(&mut live_cfg);
    if let ShotOut::Http { url, .. } = &to
        && let Err(e) = http_shot_allowed(url, &live_cfg)
    {
        return refuse("refused, http not allowed", &e);
    }
    if !br_core::ipc::image_budget::ImageBudget::try_take(n) {
        return refuse("refused, image rate limit", ERR_SHOT_RATE);
    }
    let confirmed = match host.confirm_shot(rule, &dest, image, cancel) {
        Ok(c) => c,
        Err(e) => return refuse("blocked", &e),
    };
    if !still_valid(image) || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return refuse("cancelled after confirm", ERR_SHOT_CANCELLED);
    }
    // PRIVACY: re-check current integration switches and allowHosts right after confirmation before sending.
    switches.apply(&mut live_cfg);
    let asked = if confirmed { "confirmed" } else { "not asked" };
    let res = match to {
        ShotOut::Http { url, method, mut headers, multipart, timeout_ms } => {
            let (ctype, mut body) = match &multipart {
                Some(field) => super::shots::multipart_body(field, image),
                None => (image.mime.to_string(), image.bytes.clone()),
            };
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                headers.push(("Content-Type".to_string(), ctype));
            }
            let r = super::actions::run_http_bytes(
                &url, method, Some(&body), &headers, timeout_ms, &live_cfg, deadline, cancel, shutdown,
            );
            zeroize::Zeroize::zeroize(&mut body);
            r
        }
        ShotOut::File { path } => match live_cfg
            .protect_system
            .then(|| ProtectScan::write_path(Path::new(&path), &live_cfg.data_home))
            .flatten()
        {
            Some(reason) => Err(format!("blocked by Recall Gate protection: it {reason}")),
            None => super::actions::run_write_bytes(&path, &image.bytes, false, &live_cfg, super::shots::MAX_SHOT_BYTES),
        },
        ShotOut::Pipe { name, read, server, timeout_ms } => {
            host.program_starts();
            super::pipe_action::run_pipe_bytes(
                &name,
                &image.bytes,
                super::shots::MAX_SHOT_BYTES,
                read,
                server.as_ref(),
                timeout_ms,
                Some(image.epoch),
                cancel,
                shutdown,
            )
        }
        ShotOut::Reply { run_id, replies, .. } => {
            if n > super::shots::MAX_REPLY_BYTES {
                Err("reply image is larger than 8 MB; set a smaller max_px or use jpg".to_string())
            } else {
                replies.put(run_id, image.clone()).map(|_| json!({ "bytes": n }))
            }
        }
    };
    let outcome = if res.is_ok() { format!("sent, {asked}") } else { format!("failed, {asked}") };
    host.shot_audit(rule, &dest, n, &outcome);
    host.log(GateLogLevel::Info, &format!("gate screenshot {}: {outcome}, {n} bytes", dest.kind()));
    res
}

fn action_worker(
    rx: Arc<Mutex<mpsc::Receiver<ActionJob>>>,
    tx_back: mpsc::Sender<SchedMsg>,
    host: Arc<dyn GateHost>,
    shutdown: Arc<AtomicBool>,
    switches: Arc<IntegrationSwitches>,
    hold: Arc<HoldFlags>,
) {
    Governance::apply_eco_qos_to_current_thread();
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
            guard.recv()
        };
        let Ok(job) = job else {
            break;
        };
        if shutdown.load(Ordering::Acquire)
            || job.action_cancel.load(Ordering::Acquire)
            || job.run_cancel.load(Ordering::Acquire)
        {
            let _ = tx_back.send(SchedMsg::ActionDone {
                run_id: job.run_id,
                token: job.token,
                res: Err("cancelled".to_string()),
            });
            continue;
        }
        if hold.held(job.while_locked) && !in_grace(job.own_lock) {
            let _ = tx_back.send(SchedMsg::ActionHeld { run_id: job.run_id, token: job.token });
            continue;
        }
        let deadline = Instant::now() + job.timeout;
        let _ = tx_back.send(SchedMsg::ActionStarted {
            run_id: job.run_id,
            token: job.token,
            timeout: job.timeout,
        });
        let combined_cancel = if job.run_cancel.load(Ordering::Acquire) {
            job.run_cancel.clone()
        } else {
            job.action_cancel.clone()
        };
        let mut live_cfg = job.cfg.clone();
        switches.apply(&mut live_cfg);
        let integration: Option<(&'static str, Option<&'static str>, String)> = match &job.kind {
            ActionJobKind::Webhook { url, .. } => Some((
                "webhook",
                Some(super::integrations::WEBHOOK_FALLBACK_ID),
                extract_http_host(url).unwrap_or_default(),
            )),
            ActionJobKind::HomeAssistant { .. } => Some((
                "home_assistant",
                Some(super::integrations::HOME_ASSISTANT_FALLBACK_ID),
                extract_http_host(&live_cfg.home_assistant_url).unwrap_or_default(),
            )),
            ActionJobKind::Http { url, .. } => extract_http_host(url)
                .filter(|h| !is_local_host(h))
                .map(|h| ("http", None, h)),
            _ => None,
        };
        let res = catch_unwind(AssertUnwindSafe(|| match job.kind {
            ActionJobKind::Ipc { line, relock_ok, outside } => match host.ipc(&job.rule_name, &line, relock_ok, outside) {
                Ok(reply) => {
                    if reply.len() > GateLimits::MAX_PAYLOAD_BYTES {
                        Err("reply too large".to_string())
                    } else {
                        Ok(serde_json::from_str::<Value>(&reply).unwrap_or(Value::String(reply)))
                    }
                }
                Err(e) => Err(format!("ipc: {e}")),
            },
            ActionJobKind::Notify { title, text } => {
                host.notify(&title, &text);
                Ok(Value::Null)
            }
            ActionJobKind::PowerShell {
                file,
                command,
                args,
                own_args,
                timeout_ms,
            } => {
                let hit = if job.cfg.protect_system {
                    ProtectScan::powershell_step(
                        file.as_deref(),
                        command.as_deref(),
                        &args,
                        &own_args,
                        &job.cfg.data_home,
                    )
                } else {
                    None
                };
                match hit {
                    Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                    None => {
                        host.program_starts();
                        run_powershell(
                            file.as_deref(),
                            command.as_deref(),
                            &args,
                            timeout_ms,
                            &job.cfg,
                            &combined_cancel,
                            &shutdown,
                        )
                    }
                }
            }
            ActionJobKind::Program {
                path,
                args,
                timeout_ms,
                io,
            } => match job
                .cfg
                .protect_system
                .then(|| ProtectScan::program(&path, &args))
                .flatten()
            {
                Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                None => {
                    host.program_starts();
                    run_program_outbound(
                        &path,
                        &args,
                        &io,
                        timeout_ms,
                        job.cfg.protect_system,
                        &combined_cancel,
                        &shutdown,
                    )
                }
            },
            ActionJobKind::WriteFile { path, text, append } => match job
                .cfg
                .protect_system
                .then(|| ProtectScan::write_path(Path::new(&path), &job.cfg.data_home))
                .flatten()
            {
                Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                None => run_write_file(&path, &text, append, &job.cfg),
            },
            ActionJobKind::Http {
                url,
                method,
                body,
                headers,
                timeout_ms,
            } => run_http(
                &url,
                method,
                body.as_deref(),
                &headers,
                timeout_ms,
                &live_cfg,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Webhook {
                url,
                secret,
                event,
                data,
                timeout_ms,
            } => super::integrations::run_webhook(
                &url,
                secret.as_deref(),
                &event,
                &data,
                timeout_ms,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::HomeAssistant { service, data, timeout_ms } => super::integrations::run_home_assistant(
                &service,
                &data,
                timeout_ms,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Screenshot { req, slots } => {
                let cancel = combined_cancel.clone();
                match host.screenshot(&job.rule_name, &req, &cancel) {
                    Ok(img) if img.bytes.len() > super::shots::MAX_SHOT_BYTES => {
                        drop(img);
                        Err(super::shots::ERR_SHOT_TOO_BIG.to_string())
                    }
                    Ok(img) => {
                        let meta = img.meta_json();
                        slots
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(job.token, Arc::new(img));
                        Ok(meta)
                    }
                    Err(e) => Err(e),
                }
            }
            ActionJobKind::ShotOut { image, to } => deliver_shot(
                &*host,
                &job.rule_name,
                &image,
                to,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Pipe {
                name,
                send,
                read,
                server,
                timeout_ms,
            } => {
                host.program_starts();
                super::pipe_action::run_pipe(
                    &name,
                    &send,
                    read,
                    server.as_ref(),
                    timeout_ms,
                    &combined_cancel,
                    &shutdown,
                )
            }
        }))
        .unwrap_or_else(|_| Err("action panicked".to_string()));

        if let Some((kind, fallback_id, dest)) = integration {
            if let Some(id) = fallback_id {
                super::integrations::note_delivery(id, &res);
            }
            let outcome = super::integrations::result_summary(&res, classify_error);
            let dest = if dest.is_empty() { "-".to_string() } else { dest };
            let line = format!("integration {kind} -> {dest}: {outcome}");
            host.log(GateLogLevel::Info, &line);
            host.audit(&line, res.is_ok());
        }

        job.action_done.store(true, Ordering::Release);
        let _ = tx_back.send(SchedMsg::ActionDone {
            run_id: job.run_id,
            token: job.token,
            res,
        });
    }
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
            self.offer_trigger(idx, fire.clone());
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

    fn advance_run_one_burst(&mut self, run_id: u64) {
        loop {
            let Some(is_ready) = self
                .runs
                .get(&run_id)
                .map(|r| matches!(r.wait, WaitState::Ready))
            else {
                return;
            };
            if !is_ready {
                return;
            }
            let next_step = {
                let Some(run) = self.runs.get_mut(&run_id) else {
                    return;
                };
                loop {
                    let Some(frame) = run.stack.last_mut() else {
                        break None;
                    };
                    if frame.idx < frame.steps.len() {
                        break Some(frame.steps[frame.idx].clone());
                    }
                    if let Some(ref mut fe) = frame.for_each {
                        fe.item_idx += 1;
                        if fe.item_idx < fe.items.len() {
                            let val = fe.items[fe.item_idx].clone();
                            let var = fe.item_var.clone();
                            frame.idx = 0;
                            frame.attempt = 0;
                            put_taint(&mut run.taint.locals, &var, fe.taint);
                            run.locals.insert(var.clone(), val.clone());
                            run.locals_written.insert(var, val);
                            continue;
                        }
                    }
                    run.stack.pop();
                }
            };
            let Some(step) = next_step else {
                let dry = self.runs.get(&run_id).is_some_and(|r| r.dry);
                let result = if dry { "dry" } else { "ok" };
                self.finish_run(run_id, result.to_string(), true);
                return;
            };

            let over_budget = if let Some(run) = self.runs.get(&run_id) {
                run.steps_executed.fetch_add(1, Ordering::AcqRel) + 1 > MAX_STEPS_PER_RUN
            } else {
                return;
            };
            if over_budget {
                self.finish_run(run_id, "error: step budget exceeded".to_string(), false);
                return;
            }

            let step_outcome = catch_unwind(AssertUnwindSafe(|| self.exec_step(run_id, &step)));
            match step_outcome {
                Ok(StepControl::Continue) => {}
                Ok(StepControl::Parked) => return,
                Ok(StepControl::Failed(label, err)) => {
                    self.handle_step_error(run_id, &label, err);
                }
                Err(_) => {
                    self.finish_run(run_id, "error: internal error".to_string(), false);
                    return;
                }
            }
        }
    }

    fn exec_step(&mut self, run_id: u64, step: &StepDef) -> StepControl {
        let now_str = now_iso();
        if let Some(w) = step.between
            && !w.contains_now()
        {
            self.record_and_advance(
                run_id,
                step_label(&step.action),
                "skipped: outside time window",
            );
            return StepControl::Continue;
        }
        if let Some(ref guard) = step.guard {
            let guard_res = {
                let Some(run) = self.runs.get(&run_id) else {
                    return StepControl::Parked;
                };
                let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
                let ctx = EvalContext {
                    payload: &run.payload,
                    state: state_ref,
                    run_id: run.run_id,
                    rule_name: &run.rule_name,
                    run_start: run.start_ms,
                    steps: &run.steps_results,
                    locals: &run.locals,
                    now: &now_str,
                };
                guard.eval_bool(&ctx)
            };
            match guard_res {
                Ok(true) => {}
                Ok(false) => {
                    self.record_and_advance(
                        run_id,
                        step_label(&step.action),
                        "skipped: condition false",
                    );
                    return StepControl::Continue;
                }
                Err(e) => return StepControl::Failed(step_label(&step.action), e),
            }
        }

        let dry = self.runs.get(&run_id).is_some_and(|r| r.dry);
        let held = self
            .runs
            .get(&run_id)
            .is_some_and(|r| self.run_held(&r.rule_name) && !in_grace(r.own_lock));
        if held && !dry && is_pause_gated_action(&step.action) {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.wait = WaitState::PausedAtStep;
            }
            return StepControl::Parked;
        }
        if let Some(refused) = self.taint_refusal(run_id, &step.action) {
            return StepControl::Failed(step_label(&step.action), refused.to_string());
        }
        self.mark_vars_read(run_id, &step.action);

        match &step.action {
            ActionDef::Sleep { ms } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        "sleep".to_string(),
                        &format!("dry: would sleep {ms}ms"),
                    );
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Sleeping(token);
                    push_step_record(run, format!("sleep {ms}ms"), "ok".to_string());
                }
                let due = steady_ms().saturating_add(*ms as i64);
                self.push_timer(due, TimerKind::RunResume { run_id, token });
                StepControl::Parked
            }
            ActionDef::Emit { message, payload, public } => {
                let (msg_name, val) =
                    match self.render_emit(run_id, message, payload.as_ref(), &now_str) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("emit".to_string(), e),
                    };
                if dry {
                    self.record_and_advance(run_id, "emit".to_string(), "dry: would emit");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("emit".to_string(), "rate limited".to_string());
                }
                let next_hop = self
                    .runs
                    .get(&run_id)
                    .map(|r| r.hop.saturating_add(1))
                    .unwrap_or(1);
                self.record_and_advance(run_id, "emit".to_string(), "ok");
                let taint = self.payload_taint(run_id, payload.as_ref());
                let (tainted, outside, ridx, vars) = self
                    .runs
                    .get(&run_id)
                    .map(|r| (r.tainted, r.outside, self.rule_index.get(&r.rule_name).copied(), r.vars))
                    .unwrap_or((true, true, None, VarsMark::default()));
                // PRIVACY: only emit steps marked public = true reach gate subscribe listeners.
                if *public && let Some(ridx) = ridx {
                    self.public_event(
                        ridx,
                        json!({ "event": "emit", "message": msg_name, "payload": val, "ts": now_ms() }),
                    );
                }
                if next_hop > MAX_MESSAGE_HOPS {
                    self.host.log(
                        GateLogLevel::Warn,
                        "gate message dropped: hop limit exceeded",
                    );
                } else {
                    let _ = self.sched_tx.send(SchedMsg::EmittedMessage {
                        name: msg_name,
                        payload: val,
                        hop: next_hop,
                        tainted,
                        outside,
                        taint,
                        vars,
                    });
                }
                StepControl::Continue
            }
            ActionDef::Set { assignments } => {
                let evaluated = match self.eval_assignments(run_id, assignments, &now_str) {
                    Ok(v) => v,
                    Err(e) => return StepControl::Failed("set".to_string(), e),
                };
                if dry {
                    if let Some(run) = self.runs.get_mut(&run_id)
                        && let Some(ref mut dv) = run.dry_vars
                    {
                        for (k, v) in evaluated {
                            dv.insert(k, v);
                        }
                    }
                    self.record_and_advance(run_id, "set".to_string(), "dry: set state");
                    return StepControl::Continue;
                }
                // PRIVACY: a run from before the last delete can still hold a deleted value, also an unmarked one, so it changes no variable any more.
                if self.runs.get(&run_id).is_none_or(|r| r.vars.epoch != self.vars_epoch) {
                    self.record_and_advance(run_id, "set".to_string(), "skipped: variables were cleared");
                    return StepControl::Continue;
                }
                let taints = self.assignment_taints(run_id, assignments);
                let mut candidate = self.vars.clone();
                let mut changed = false;
                let mut taint_changed = false;
                for (k, v) in evaluated {
                    if candidate.get(&k) != Some(&v) {
                        candidate.insert(k, v);
                        changed = true;
                    }
                }
                if changed
                    && serde_json::to_vec(&candidate)
                        .is_ok_and(|b| b.len() > GateLimits::MAX_PAYLOAD_BYTES)
                {
                    return StepControl::Failed(
                        "set".to_string(),
                        "state size limit exceeded".to_string(),
                    );
                }
                for (k, t) in taints {
                    taint_changed |= put_taint(&mut self.tainted_vars, &k, t);
                }
                if changed {
                    self.vars = candidate;
                }
                if changed || taint_changed {
                    self.mark_vars_dirty();
                }
                self.record_and_advance(run_id, "set".to_string(), "ok");
                StepControl::Continue
            }
            ActionDef::Let { bindings } => {
                let evaluated = match self.eval_assignments(run_id, bindings, &now_str) {
                    Ok(v) => v,
                    Err(e) => return StepControl::Failed("let".to_string(), e),
                };
                let taints = self.assignment_taints(run_id, bindings);
                if let Some(run) = self.runs.get_mut(&run_id) {
                    for (k, t) in taints {
                        put_taint(&mut run.taint.locals, &k, t);
                    }
                    for (k, v) in evaluated {
                        run.locals.insert(k.clone(), v.clone());
                        run.locals_written.insert(k, v);
                    }
                }
                self.record_and_advance(run_id, "let".to_string(), "ok");
                StepControl::Continue
            }
            ActionDef::Ipc { line } => {
                let rendered = match self.render_tpl(run_id, line, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("ipc".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "ipc".to_string(), "dry: would run ipc");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("ipc".to_string(), "rate limited".to_string());
                }
                let relock_ok = self
                    .runs
                    .get(&run_id)
                    .and_then(|r| self.rule_index.get(&r.rule_name))
                    .is_some_and(|&idx| self.runs_while_locked(idx));
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Ipc {
                        line: rendered,
                        relock_ok,
                        outside: self.runs.get(&run_id).is_none_or(|r| r.outside),
                    },
                )
            }
            ActionDef::Notify { title, text } => {
                let (t, body) = match (
                    self.render_tpl(run_id, title, &now_str),
                    self.render_tpl(run_id, text, &now_str),
                ) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => return StepControl::Failed("notify".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "notify".to_string(), "dry: would notify");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("notify".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Notify { title: t, text: body },
                )
            }
            ActionDef::PowerShell {
                file,
                command,
                args,
            } => {
                let f = match file {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    },
                    None => None,
                };
                let c = match command {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    },
                    None => None,
                };
                let mut r_args = Vec::with_capacity(args.len());
                let mut own_args = Vec::with_capacity(args.len());
                for a in args {
                    match self.render_tpl(run_id, a, &now_str) {
                        Ok(s) => {
                            // PRIVACY: PowerShell reads an argument that starts with a dash as a parameter name, so such a value keeps the full scan.
                            let names_parameter = s.starts_with(super::protect::is_ps_dash) && !a.literal_prefix().contains(':');
                            own_args.push(if a.has_expr() && !names_parameter { a.raw().to_string() } else { s.clone() });
                            r_args.push(s);
                        }
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "powershell".to_string(),
                        "dry: would run powershell",
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed(
                        "powershell".to_string(),
                        "rate limited".to_string(),
                    );
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::PowerShell {
                        file: f,
                        command: c,
                        args: r_args,
                        own_args,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::Program { path, args, capture, stdin, wait } => {
                let stdin_text = match stdin {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if s.len() > MAX_PROGRAM_STDIN => {
                            return StepControl::Failed("program".to_string(), "stdin is longer than 60 KB".to_string());
                        }
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("program".to_string(), e),
                    },
                    None => None,
                };
                let p = match self.render_tpl(run_id, path, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("program".to_string(), e),
                };
                let mut r_args = Vec::with_capacity(args.len());
                for a in args {
                    match self.render_tpl(run_id, a, &now_str) {
                        Ok(s) => r_args.push(s),
                        Err(e) => return StepControl::Failed("program".to_string(), e),
                    }
                }
                if super::protect::is_shell_program(&p)
                    && let Some(run) = self.runs.get(&run_id)
                {
                    let bad = |t: &Template| roots_taint(&t.roots(), run, &self.tainted_vars) > Taint::Clean;
                    // PRIVACY: a shell (cmd.exe, powershell.exe, ...) run as a program parses its own command line, so outside data never reaches its arguments or stdin, whatever protectSystem says.
                    if args.iter().any(bad) || stdin.as_ref().is_some_and(bad) {
                        return StepControl::Failed(
                            "program".to_string(),
                            "refused: the shell command line is built from outside data. Use a powershell step and pass the value with args.".to_string(),
                        );
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "program".to_string(),
                        "dry: would run program",
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("program".to_string(), "rate limited".to_string());
                }
                if *capture {
                    self.mark_tainted(run_id);
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Program {
                        path: p,
                        args: r_args,
                        timeout_ms: step.timeout_ms,
                        io: ProgramIo { capture: *capture, stdin: stdin_text, detach: !*wait },
                    },
                )
            }
            ActionDef::WriteFile { path, image: Some(img_id), .. } => {
                let p = match self.render_tpl(run_id, path, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("write".to_string(), e),
                };
                self.dispatch_shot(run_id, step, img_id, "write", dry, ShotOut::File { path: p })
            }
            ActionDef::WriteFile { path, text, append, .. } => {
                let label = if *append { "append" } else { "write" };
                let (p, body) = match (
                    self.render_tpl(run_id, path, &now_str),
                    self.render_tpl(run_id, text, &now_str),
                ) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => return StepControl::Failed(label.to_string(), e),
                };
                if dry {
                    self.record_and_advance(
                        run_id,
                        label.to_string(),
                        &format!("dry: would {label} file"),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed(label.to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::WriteFile {
                        path: p,
                        text: body,
                        append: *append,
                    },
                )
            }
            ActionDef::Http {
                url,
                method,
                body,
                headers,
                timeout_ms,
                image,
                multipart,
            } => {
                let mut r_headers = Vec::with_capacity(headers.len());
                for (hk, hv) in headers {
                    match self.render_tpl(run_id, hv, &now_str) {
                        Ok(s) if s.contains(['\r', '\n']) => {
                            return StepControl::Failed("http".to_string(), "header value has a line break".to_string());
                        }
                        Ok(s) => r_headers.push((hk.clone(), s)),
                        Err(e) => return StepControl::Failed("http".to_string(), e),
                    }
                }
                let u = match self.render_tpl(run_id, url, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("http".to_string(), e),
                };
                let b = match body {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("http".to_string(), e),
                    },
                    None => None,
                };
                if let Some(img_id) = image {
                    let eff_timeout = timeout_ms.or(step.timeout_ms);
                    let remote_host = extract_http_host(&u).filter(|h| !is_local_host(h));
                    let to = ShotOut::Http {
                        url: u,
                        method: *method,
                        headers: r_headers,
                        multipart: multipart.clone(),
                        timeout_ms: eff_timeout,
                    };
                    let ctl = self.dispatch_shot(run_id, step, img_id, "http", dry, to);
                    if let Some(host) = remote_host
                        && let Some(RunState { wait: WaitState::WaitingForAction { token, .. }, .. }) = self.runs.get(&run_id)
                    {
                        self.remote_http.insert(run_id, (*token, host));
                    }
                    return ctl;
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "http".to_string(),
                        &format!("dry: would http {}", method.as_str()),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("http".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                let eff_timeout = timeout_ms.or(step.timeout_ms);
                let remote_host = extract_http_host(&u).filter(|h| !is_local_host(h));
                let ctl = self.dispatch_action(
                    run_id,
                    eff_timeout,
                    ActionJobKind::Http {
                        url: u,
                        method: *method,
                        body: b,
                        headers: r_headers,
                        timeout_ms: eff_timeout,
                    },
                );
                if let Some(host) = remote_host
                    && let Some(RunState { wait: WaitState::WaitingForAction { token, .. }, .. }) = self.runs.get(&run_id)
                {
                    self.remote_http.insert(run_id, (*token, host));
                }
                ctl
            }
            ActionDef::Webhook { url, secret, event, data } => {
                let u = match self.render_tpl(run_id, url, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("webhook".to_string(), e),
                };
                let d = match data {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => s,
                        Err(e) => return StepControl::Failed("webhook".to_string(), e),
                    },
                    None => String::new(),
                };
                if dry {
                    self.record_and_advance(run_id, "webhook".to_string(), "dry: would send webhook");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("webhook".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Webhook {
                        url: u,
                        secret: secret.clone(),
                        event: event.clone(),
                        data: d,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::HomeAssistant { service, data } => {
                let data = match self.render_payload(run_id, data, &now_str) {
                    Ok(d) => d,
                    Err(e) => return StepControl::Failed("home_assistant".to_string(), e),
                };
                if data.to_string().len() > super::integrations::MAX_HA_DATA {
                    return StepControl::Failed("home_assistant".to_string(), "home_assistant.data is larger than 16 KB".to_string());
                }
                if dry {
                    self.record_and_advance(run_id, "home_assistant".to_string(), "dry: would call Home Assistant");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("home_assistant".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::HomeAssistant {
                        service: service.clone(),
                        data,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::Pipe { name, read, server, image: Some(img_id), .. } => {
                let to = ShotOut::Pipe {
                    name: name.clone(),
                    read: *read,
                    server: server.clone(),
                    timeout_ms: step.timeout_ms,
                };
                self.dispatch_shot(run_id, step, img_id, "pipe", dry, to)
            }
            ActionDef::Screenshot { source, app, monitor, id, format, max_px } => {
                let app_s = match app {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if !s.trim().is_empty() => Some(s),
                        Ok(_) => return StepControl::Failed("screenshot".to_string(), "screenshot.app is empty".to_string()),
                        Err(e) => return StepControl::Failed("screenshot".to_string(), e),
                    },
                    None => None,
                };
                let id_s = match id {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if !s.trim().is_empty() && s.len() <= 128 => Some(s.trim().to_string()),
                        Ok(_) => return StepControl::Failed("screenshot".to_string(), "screenshot.id is empty or too long".to_string()),
                        Err(e) => return StepControl::Failed("screenshot".to_string(), e),
                    },
                    None => None,
                };
                if dry {
                    self.record_and_advance(run_id, "screenshot".to_string(), "dry: would take a screenshot");
                    return StepControl::Continue;
                }
                // PRIVACY: screenshot steps refuse while screenshots out is off or the store is locked; held runs never capture.
                if !self.cfg.screenshots_out {
                    return StepControl::Failed("screenshot".to_string(), super::shots::ERR_SHOTS_OFF.to_string());
                }
                if self.locked || super::shots::locked() {
                    return StepControl::Failed("screenshot".to_string(), super::shots::ERR_SHOT_LOCKED.to_string());
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("screenshot".to_string(), "rate limited".to_string());
                }
                let req = ShotRequest {
                    source: *source,
                    app: app_s,
                    monitor: *monitor,
                    id: id_s,
                    format: *format,
                    max_px: *max_px,
                };
                let slots = self.shot_slots.clone();
                self.dispatch_action(run_id, Some(step.timeout_ms.unwrap_or(120_000)), ActionJobKind::Screenshot { req, slots })
            }
            ActionDef::Reply { image } => {
                let Some((root, caller)) = self.runs.get(&run_id).and_then(|r| r.reply_run.clone()) else {
                    return StepControl::Failed(
                        "reply".to_string(),
                        "reply needs a caller: start the rule with gate run from another program".to_string(),
                    );
                };
                let to = ShotOut::Reply { run_id: root, caller, replies: self.replies.clone() };
                self.dispatch_shot(run_id, step, image, "reply", dry, to)
            }
            ActionDef::Pipe { name, send, read, server, .. } => {
                let body = match self.render_tpl(run_id, send, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("pipe".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "pipe".to_string(), "dry: would send to pipe");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("pipe".to_string(), "rate limited".to_string());
                }
                if *read {
                    self.mark_tainted(run_id);
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Pipe {
                        name: name.clone(),
                        send: body,
                        read: *read,
                        server: server.clone(),
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::WaitFor {
                message,
                where_expr,
                timeout_ms,
            } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        "wait_for".to_string(),
                        "dry: would wait_for",
                    );
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForMsg {
                        token,
                        message: message.clone(),
                        where_expr: where_expr.clone(),
                    };
                }
                self.waiters.entry(message.clone()).or_default().push(run_id);
                let due = steady_ms().saturating_add(*timeout_ms as i64);
                self.push_timer(due, TimerKind::WaitTimeout { run_id, token });
                StepControl::Parked
            }
            ActionDef::Call { rule, payload } => {
                let Some(&target_idx) = self.rule_index.get(rule) else {
                    return StepControl::Failed("call".to_string(), "rule not found".to_string());
                };
                if !self.rules[target_idx].def.enabled {
                    return StepControl::Failed("call".to_string(), "rule disabled".to_string());
                }
                let val = match payload {
                    Some(pt) => match self.render_payload(run_id, pt, &now_str) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("call".to_string(), e),
                    },
                    None => Value::Null,
                };
                let val_taint = self.payload_taint(run_id, payload.as_ref());
                if let Some(w) = self.rules[target_idx].def.between
                    && !w.contains_now()
                {
                    return StepControl::Failed(
                        "call".to_string(),
                        "outside time window".to_string(),
                    );
                }
                if let Some(ref when_expr) = self.rules[target_idx].def.trigger.when {
                    let empty_steps = HashMap::new();
                    let empty_locals = HashMap::new();
                    let state_ref = self
                        .runs
                        .get(&run_id)
                        .and_then(|r| r.dry_vars.as_ref())
                        .unwrap_or(&self.vars);
                    let ctx = EvalContext {
                        payload: &val,
                        state: state_ref,
                        run_id: 0,
                        rule_name: rule,
                        run_start: now_ms(),
                        steps: &empty_steps,
                        locals: &empty_locals,
                        now: &now_str,
                    };
                    match when_expr.eval_bool(&ctx) {
                        Ok(true) => {}
                        Ok(false) => {
                            return StepControl::Failed(
                                "call".to_string(),
                                "condition false".to_string(),
                            );
                        }
                        Err(e) => return StepControl::Failed("call".to_string(), e),
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("call {rule}"),
                        &format!("dry: would call {rule}"),
                    );
                    return StepControl::Continue;
                }
                let (caller_hop, caller_chain, vars, outside) = match self.runs.get(&run_id) {
                    Some(r) => (r.hop, r.call_chain.clone(), r.vars, r.outside),
                    None => return StepControl::Parked,
                };
                if caller_chain.iter().any(|r| r == rule) {
                    return StepControl::Failed("call".to_string(), "call cycle".to_string());
                }
                if caller_chain.len() >= GateLimits::MAX_DEPTH {
                    return StepControl::Failed(
                        "call".to_string(),
                        "call depth exceeded".to_string(),
                    );
                }
                let fire = Firing {
                    payload: val,
                    desc: format!("call:{run_id}"),
                    hop: caller_hop.saturating_add(1),
                    outside,
                    taint: val_taint,
                    vars,
                };
                let token = self.alloc_token();
                let wait_timeout_ms = step.timeout_ms.unwrap_or(MAX_ACTION_TIMEOUT_MS);
                let active_for_target = self.active_runs_for_rule(rule);
                if active_for_target >= self.rules[target_idx].def.max_running {
                    match self.rules[target_idx].def.on_busy {
                        OnBusy::Drop => {
                            return StepControl::Failed("call".to_string(), "busy".to_string());
                        }
                        OnBusy::Queue => {
                            if self.rules[target_idx].queue.len() >= MAX_RULE_QUEUE {
                                return StepControl::Failed(
                                    "call".to_string(),
                                    "queue full".to_string(),
                                );
                            }
                            if let Some(run) = self.runs.get_mut(&run_id) {
                                run.wait = WaitState::WaitingForCall {
                                    token,
                                    child_id: None,
                                    target_rule: rule.clone(),
                                };
                            }
                            self.rules[target_idx].queue.push_back(QueuedTrigger {
                                fire,
                                parent_call: Some((run_id, token)),
                                call_chain: Some(caller_chain),
                            });
                            let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                            self.push_timer(due, TimerKind::CallTimeout { run_id, token });
                            return StepControl::Parked;
                        }
                        OnBusy::Replace => {
                            let existing: Vec<u64> = self
                                .runs
                                .iter()
                                .filter(|(_, r)| !r.internal && r.rule_name == *rule)
                                .map(|(id, _)| *id)
                                .collect();
                            for id in existing {
                                self.cancel_run_inner(id, "cancelled: replaced", false);
                            }
                        }
                    }
                }
                if self.active_top_runs() >= GateLimits::MAX_RUNS {
                    return StepControl::Failed(
                        "call".to_string(),
                        "maximum concurrent runs reached".to_string(),
                    );
                }
                let child_id = self.start_run(
                    target_idx,
                    fire,
                    false,
                    Some((run_id, token)),
                    Some(caller_chain),
                );
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForCall {
                        token,
                        child_id: Some(child_id),
                        target_rule: rule.clone(),
                    };
                }
                let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                self.push_timer(due, TimerKind::CallTimeout { run_id, token });
                StepControl::Parked
            }
            ActionDef::Stop { rule } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("stop {rule}"),
                        &format!("dry: would stop {rule}"),
                    );
                    return StepControl::Continue;
                }
                self.stop_rule_runs(rule, Some(run_id));
                self.record_and_advance(run_id, format!("stop {rule}"), "ok");
                StepControl::Continue
            }
            ActionDef::Reset { rule } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("reset {rule}"),
                        &format!("dry: would reset {rule}"),
                    );
                    return StepControl::Continue;
                }
                self.stop_rule_runs(rule, Some(run_id));
                if let Some(&ridx) = self.rule_index.get(rule) {
                    let dt = self.alloc_token();
                    let rt = &mut self.rules[ridx];
                    rt.last_run = None;
                    rt.last_finished = None;
                    rt.debounce_pending = None;
                    rt.debounce_token = dt;
                    rt.missed_while_paused = None;
                    rt.queue.clear();
                    self.schedule_rule_next(ridx, steady_ms());
                }
                self.record_and_advance(run_id, format!("reset {rule}"), "ok");
                StepControl::Continue
            }
            ActionDef::ForEach {
                expr,
                item_var,
                max,
                body,
            } => {
                let list_val = {
                    let Some(run) = self.runs.get(&run_id) else {
                        return StepControl::Parked;
                    };
                    let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
                    let ctx = EvalContext {
                        payload: &run.payload,
                        state: state_ref,
                        run_id: run.run_id,
                        rule_name: &run.rule_name,
                        run_start: run.start_ms,
                        steps: &run.steps_results,
                        locals: &run.locals,
                        now: &now_str,
                    };
                    match expr.eval(&ctx) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("for_each".to_string(), e),
                    }
                };
                let items: Vec<Value> = match list_val {
                    Value::Array(arr) => arr
                        .into_iter()
                        .take((*max).min(GateLimits::MAX_FOR_EACH))
                        .collect(),
                    Value::Null => Vec::new(),
                    _ => {
                        return StepControl::Failed(
                            "for_each".to_string(),
                            "for_each expression did not evaluate to an array".to_string(),
                        );
                    }
                };
                self.record_and_advance(
                    run_id,
                    "for_each".to_string(),
                    &format!("{} item(s)", items.len()),
                );
                let mut roots = Vec::new();
                expr.roots(&mut roots);
                let taint = self.taint_of(run_id, &roots);
                if !items.is_empty()
                    && !body.is_empty()
                    && let Some(run) = self.runs.get_mut(&run_id)
                {
                    let first = items[0].clone();
                    put_taint(&mut run.taint.locals, item_var, taint);
                    run.locals.insert(item_var.clone(), first.clone());
                    run.locals_written.insert(item_var.clone(), first);
                    run.stack.push(ExecFrame {
                        steps: body.clone(),
                        idx: 0,
                        attempt: 0,
                        for_each: Some(ForEachState {
                            item_var: item_var.clone(),
                            items,
                            item_idx: 0,
                            taint,
                        }),
                    });
                }
                StepControl::Continue
            }
            ActionDef::Parallel { branches, join } => {
                if branches.is_empty() {
                    self.record_and_advance(run_id, "parallel".to_string(), "ok");
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                let mut child_ids = Vec::with_capacity(branches.len());
                for (b_idx, b) in branches.iter().enumerate() {
                    if let Some(cid) =
                        self.start_parallel_branch(run_id, token, b_idx, b.clone())
                    {
                        child_ids.push(cid);
                    }
                }
                let total = child_ids.len();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForParallel {
                        token,
                        join: *join,
                        total,
                        succeeded: 0,
                        failed: 0,
                        last_err: None,
                        child_ids,
                        branch_merges: vec![None; total],
                    };
                }
                let wait_timeout_ms = step.timeout_ms.unwrap_or(MAX_ACTION_TIMEOUT_MS);
                let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                self.push_timer(due, TimerKind::ParallelTimeout { run_id, token });
                StepControl::Parked
            }
        }
    }

    fn mark_tainted(&mut self, run_id: u64) {
        if let Some(run) = self.runs.get_mut(&run_id) {
            run.tainted = true;
        }
    }

    fn taint_of(&self, run_id: u64, roots: &[ExprRoot]) -> Taint {
        self.runs
            .get(&run_id)
            .map(|run| roots_taint(roots, run, &self.tainted_vars))
            .unwrap_or(Taint::Full)
    }

    fn assignment_taints(&self, run_id: u64, pairs: &[(String, ValueExpr)]) -> Vec<(String, Taint)> {
        let run_tainted = self.runs.get(&run_id).is_none_or(|r| r.tainted);
        pairs
            .iter()
            .map(|(k, v)| {
                let mut roots = Vec::new();
                if let ValueExpr::Expr(e) = v {
                    e.roots(&mut roots);
                }
                let t = if run_tainted { Taint::Full } else { self.taint_of(run_id, &roots) };
                (k.clone(), t)
            })
            .collect()
    }

    fn payload_taint(&self, run_id: u64, payload: Option<&PayloadTemplate>) -> TaintMap {
        let of = |p: &PayloadTemplate| {
            let mut roots = Vec::new();
            payload_roots(p, &mut |t| roots.extend(t.roots()));
            self.taint_of(run_id, &roots)
        };
        let mut out = TaintMap::new();
        match payload {
            Some(PayloadTemplate::Object(fields)) => {
                for (k, v) in fields {
                    put_taint(&mut out, k, of(v));
                }
            }
            Some(p) => {
                put_taint(&mut out, "", of(p));
            }
            None => {}
        }
        out
    }

    fn taint_refusal(&self, run_id: u64, action: &ActionDef) -> Option<&'static str> {
        let run = self.runs.get(&run_id)?;
        let taint = |t: &Template| roots_taint(&t.roots(), run, &self.tainted_vars);
        let bad = |t: &Template| taint(t) > Taint::Clean;
        // PRIVACY: values from outside (screen text, titles, transcripts, payloads, program output, http bodies, pipe replies) never pick a file path, a host, a program or PowerShell text; an app name may name a file.
        match action {
            ActionDef::WriteFile { path, .. } if taint(path) == Taint::Full => Some(
                "refused: the file path is built from outside data. Write the path out and put the value in the text.",
            ),
            ActionDef::Http { url, .. } if !url_host_literal(url) && bad(url) => Some(
                "refused: the web address host is built from outside data. Write the host out and put the value in the body.",
            ),
            ActionDef::Webhook { url, .. } if !url_host_literal(url) && bad(url) => Some(
                "refused: the webhook host is built from outside data. Write the host out and put the value in data.",
            ),
            ActionDef::Program { path, .. } if bad(path) => Some(
                "refused: the program path is built from outside data. Write the path out and pass the value with args.",
            ),
            ActionDef::PowerShell { command: Some(c), .. } if bad(c) => Some(
                "refused: the PowerShell command is built from outside data, such as screen text or a window title. Pass it with args and read it from $args.",
            ),
            ActionDef::PowerShell { file: Some(f), .. } if bad(f) => Some(
                "refused: the PowerShell script path is built from outside data. Write the path out and pass the value with args.",
            ),
            _ => None,
        }
    }

    fn dispatch_shot(
        &mut self,
        run_id: u64,
        step: &StepDef,
        img_id: &str,
        label: &str,
        dry: bool,
        to: ShotOut,
    ) -> StepControl {
        if dry {
            self.record_and_advance(run_id, label.to_string(), &format!("dry: would send screenshot {img_id}"));
            return StepControl::Continue;
        }
        if self.locked || super::shots::locked() {
            return StepControl::Failed(label.to_string(), super::shots::ERR_SHOT_LOCKED.to_string());
        }
        let image = match self.runs.get(&run_id).and_then(|r| r.images.get(img_id).cloned()) {
            Some(i) if super::shots::still_valid(&i) => i,
            _ => {
                return StepControl::Failed(
                    label.to_string(),
                    format!("no screenshot '{img_id}' in this run (it failed, was skipped, or BetterRecall was locked)"),
                );
            }
        };
        if !self.rate_limiter.try_take() {
            return StepControl::Failed(label.to_string(), "rate limited".to_string());
        }
        let timeout = step
            .timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .max(super::shots::CONFIRM_TIMEOUT_MS + DEFAULT_ACTION_TIMEOUT_MS);
        self.dispatch_action(run_id, Some(timeout), ActionJobKind::ShotOut { image, to })
    }

    fn dispatch_action(
        &mut self,
        run_id: u64,
        timeout_ms: Option<u64>,
        kind: ActionJobKind,
    ) -> StepControl {
        let token = self.alloc_token();
        let eff_ms = timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(GateLimits::MIN_TIMER_MS, MAX_ACTION_TIMEOUT_MS);
        let action_cancel = Arc::new(AtomicBool::new(false));
        let action_done = Arc::new(AtomicBool::new(false));
        let (rule_name, own_lock, run_cancel) = match self.runs.get_mut(&run_id) {
            Some(run) => {
                run.wait = WaitState::WaitingForAction {
                    token,
                    action_cancel: action_cancel.clone(),
                    done: action_done.clone(),
                };
                (run.rule_name.clone(), run.own_lock, run.cancel.clone())
            }
            None => return StepControl::Parked,
        };
        // LOCK: the step's clock starts when a worker takes the job; steps that end quickly have their own worker, so long programs and writes to a network folder never hold them up.
        let lane = if kind.is_quick() { &self.quick_tx } else { &self.act_tx };
        let while_locked = self.rule_index.get(&rule_name).and_then(|&i| self.rules[i].def.while_locked);
        let job = ActionJob {
            run_id,
            token,
            rule_name,
            while_locked,
            own_lock,
            cfg: self.cfg.clone(),
            timeout: Duration::from_millis(eff_ms),
            action_cancel,
            action_done,
            run_cancel,
            kind,
        };
        if lane.send(job).is_err() {
            return StepControl::Failed("action".to_string(), "action pool closed".to_string());
        }
        StepControl::Parked
    }

    // LOCK: lock, panic and purge drop every held screenshot and cancel screenshot steps and sends in flight.
    fn cancel_shot_sends(&mut self) {
        self.shot_slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let mut hits: Vec<(u64, u64)> = Vec::new();
        for (id, run) in self.runs.iter_mut() {
            run.images.clear();
            let WaitState::WaitingForAction { token, action_cancel, .. } = &run.wait else {
                continue;
            };
            let Some(step) = run.stack.last().and_then(|f| f.steps.get(f.idx)) else {
                continue;
            };
            if !is_shot_action(&step.action) {
                continue;
            }
            action_cancel.store(true, Ordering::Release);
            hits.push((*id, *token));
        }
        for (run_id, token) in hits {
            self.handle_action_done(run_id, token, Err(super::shots::ERR_SHOT_CANCELLED.to_string()));
        }
    }

    fn drop_integration_sends(&mut self, webhooks_off: bool, home_assistant_off: bool) {
        let mut hits: Vec<(u64, u64, &'static str)> = Vec::new();
        for (id, run) in &self.runs {
            let WaitState::WaitingForAction { token, action_cancel, .. } = &run.wait else {
                continue;
            };
            let Some(step) = run.stack.last().and_then(|f| f.steps.get(f.idx)) else {
                continue;
            };
            let reason = match step.action {
                ActionDef::Webhook { .. } if webhooks_off => super::integrations::WEBHOOKS_OFF,
                ActionDef::HomeAssistant { .. } if home_assistant_off => super::integrations::HOME_ASSISTANT_OFF,
                _ => continue,
            };
            action_cancel.store(true, Ordering::Release);
            hits.push((*id, *token, reason));
        }
        for (run_id, token, reason) in hits {
            self.handle_action_done(run_id, token, Err(reason.to_string()));
        }
    }

    fn drop_remote_http(&mut self, all: bool, allow_hosts: &[String]) {
        let mut keep = HashMap::new();
        let mut hits = Vec::new();
        for (run_id, (token, host)) in self.remote_http.drain() {
            let disallowed = all || !allow_hosts.iter().any(|h| h.trim().eq_ignore_ascii_case(&host));
            if disallowed {
                if let Some(RunState { wait: WaitState::WaitingForAction { token: t, action_cancel, .. }, .. }) = self.runs.get(&run_id)
                    && *t == token
                {
                    action_cancel.store(true, Ordering::Release);
                    let reason = if all {
                        super::integrations::HTTP_OFF
                    } else {
                        "host not allowed"
                    };
                    hits.push((run_id, token, reason));
                }
            } else {
                keep.insert(run_id, (token, host));
            }
        }
        self.remote_http = keep;
        for (run_id, token, reason) in hits {
            self.handle_action_done(run_id, token, Err(reason.to_string()));
        }
    }

    // LOCK: a step that waited for a worker while BetterRecall locked starts over at the unlock.
    fn handle_action_held(&mut self, run_id: u64, token: u64) {
        let Some(run) = self.runs.get_mut(&run_id) else { return };
        if !matches!(run.wait, WaitState::WaitingForAction { token: t, .. } if t == token) {
            return;
        }
        run.wait = WaitState::PausedAtStep;
        let rule = run.rule_name.clone();
        self.remote_http.remove(&run_id);
        if !self.run_held(&rule) {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.wait = WaitState::Ready;
            }
            self.enqueue_ready(run_id);
        }
    }

    fn handle_action_done(&mut self, run_id: u64, token: u64, res: Result<Value, String>) {
        let shot = self
            .shot_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        if self.remote_http.get(&run_id).is_some_and(|(t, _)| *t == token) {
            self.remote_http.remove(&run_id);
        }
        let valid = self.runs.get(&run_id).is_some_and(|r| {
            matches!(r.wait, WaitState::WaitingForAction { token: t, .. } if t == token)
        });
        if !valid {
            return;
        }
        let step_info = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            let taint = if reads_outside_data(&s.action) {
                Taint::Full
            } else {
                roots_taint(&step_roots(&s.action), r, &self.tainted_vars)
            };
            let locks = matches!(&s.action, ActionDef::Ipc { line }
                if line.literal_prefix().split_whitespace().next().is_some_and(|v| v.eq_ignore_ascii_case("lock")));
            let runs_on = self.rule_index.get(&r.rule_name).is_some_and(|&i| self.rules[i].def.while_locked == Some(true));
            let integration = matches!(&s.action, ActionDef::Webhook { .. } | ActionDef::HomeAssistant { .. });
            Some((step_label(&s.action), s.id.clone(), taint, locks && runs_on, integration))
        });
        let Some((label, step_id, taint, locked_itself, integration)) = step_info else {
            return;
        };
        match res {
            Ok(val) => {
                let refused = super::integrations::refused_status(&val).filter(|_| integration);
                let record = refused.map_or("ok".to_string(), |code| format!("error: answered HTTP {code}"));
                let val = if check_json_payload_size(&val).is_ok() {
                    val
                } else {
                    clamp_json_payload(val)
                };
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                    if let (Some(img), Some(sid)) = (shot, step_id.as_ref())
                        && super::shots::still_valid(&img)
                    {
                        run.images.insert(sid.clone(), img);
                    }
                    let taint = if val.is_null() { Taint::Clean } else { taint };
                    if let Some(sid) = step_id {
                        put_taint(&mut run.taint.steps, &sid, taint);
                        run.steps_results.insert(sid.clone(), val.clone());
                        run.steps_written.insert(sid, val.clone());
                    }
                    run.last_value = val;
                    run.taint.last = taint;
                    if locked_itself {
                        run.own_lock = Some(Instant::now() + OWN_LOCK_GRACE);
                    }
                    push_step_record(run, label, record);
                    if let Some(frame) = run.stack.last_mut() {
                        frame.idx += 1;
                        frame.attempt = 0;
                    }
                }
                self.enqueue_ready(run_id);
            }
            Err(err) => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                }
                self.handle_step_error(run_id, &label, err);
            }
        }
    }

    fn handle_step_error(&mut self, run_id: u64, label: &str, err: String) {
        let Some((rule_name, step_idx, step_id)) = self.runs.get(&run_id).map(|r| {
            let (idx, sid) = r
                .stack
                .last()
                .map(|f| (f.idx, f.steps.get(f.idx).and_then(|s| s.id.clone())))
                .unwrap_or((0, None));
            (r.rule_name.clone(), idx, sid)
        }) else {
            return;
        };
        let err_class = classify_error(&err);
        let full_err = cap_error_msg(&err);
        let id_tag = step_id
            .as_deref()
            .map(|id| format!(" id={id}"))
            .unwrap_or_default();
        self.host.log(
            GateLogLevel::Warn,
            &format!(
                "gate run {rule_name} #{run_id} step #{step_idx}{id_tag} ({label}) failed: {err_class}"
            ),
        );
        let retry_and_fallback = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            let taint = if matches!(s.action, ActionDef::Call { .. } | ActionDef::Parallel { .. }) {
                Taint::Full
            } else {
                roots_taint(&step_roots(&s.action), r, &self.tainted_vars)
            };
            Some((f.attempt, s.retry.clone(), s.on_error.clone(), taint))
        });
        let Some((attempt, retry, on_error, taint)) = retry_and_fallback else {
            self.finish_run(run_id, format!("error: {full_err}"), false);
            return;
        };

        if let Some(ref rt) = retry
            && attempt < rt.times
        {
            let token = self.alloc_token();
            if let Some(run) = self.runs.get_mut(&run_id) {
                if let Some(frame) = run.stack.last_mut() {
                    frame.attempt += 1;
                }
                push_step_record(
                    run,
                    label.to_string(),
                    format!("retry {}: {full_err}", attempt + 1),
                );
                run.wait = WaitState::Retrying(token);
            }
            let due = steady_ms().saturating_add(rt.backoff_ms as i64);
            self.push_timer(due, TimerKind::RunRetry { run_id, token });
            return;
        }

        if !on_error.is_empty() {
            if let Some(run) = self.runs.get_mut(&run_id) {
                push_step_record(
                    run,
                    label.to_string(),
                    format!("error (handled): {full_err}"),
                );
                put_taint(&mut run.taint.locals, "error", taint);
                run.locals
                    .insert("error".to_string(), Value::String(full_err.clone()));
                run.locals_written
                    .insert("error".to_string(), Value::String(full_err));
                if let Some(frame) = run.stack.last_mut() {
                    frame.idx += 1;
                    frame.attempt = 0;
                }
                run.stack.push(ExecFrame {
                    steps: on_error,
                    idx: 0,
                    attempt: 0,
                    for_each: None,
                });
                run.wait = WaitState::Ready;
            }
            self.enqueue_ready(run_id);
            return;
        }

        if let Some(run) = self.runs.get_mut(&run_id) {
            push_step_record(run, label.to_string(), format!("error: {full_err}"));
        }
        self.finish_run(run_id, format!("error: {full_err}"), false);
    }

    fn finish_run(&mut self, run_id: u64, result: String, ok: bool) {
        let Some(mut run) = self.runs.remove(&run_id) else {
            return;
        };
        if run.parent_parallel.is_none()
            && let Some((root, _)) = run.reply_run
        {
            self.replies.finish(root);
        }
        run.images.clear();
        run.cancel.store(true, Ordering::Release);
        self.cleanup_run_children(&run);
        for pid in [run.parent_parallel.map(|p| p.0), run.parent_call.map(|p| p.0)].into_iter().flatten() {
            if let Some(parent) = self.runs.get_mut(&pid) {
                parent.tainted |= run.tainted;
                parent.outside |= run.outside;
                parent.vars = parent.vars.join(run.vars);
            }
        }
        if let Some((pid, ..)) = run.parent_parallel
            && let Some(parent) = self.runs.get_mut(&pid)
        {
            for (k, t) in std::mem::take(&mut run.taint.locals) {
                raise_taint(&mut parent.taint.locals, k, t);
            }
            for (k, t) in std::mem::take(&mut run.taint.steps) {
                raise_taint(&mut parent.taint.steps, k, t);
            }
        }

        if let Some((parent_id, parent_token, branch_idx)) = run.parent_parallel {
            self.on_parallel_branch_done(
                parent_id,
                parent_token,
                branch_idx,
                run_id,
                ok,
                result,
                run.step_records,
                (run.locals_written, run.steps_written),
            );
            return;
        }

        if run.suppressed_records > 0 {
            run.step_records.push(StepRecord {
                step: "...".to_string(),
                result: format!("... {} more", run.suppressed_records),
            });
        }

        let elapsed = run.started.elapsed().as_millis() as i64;
        let end_ms = run.start_ms.saturating_add(elapsed);
        let locked_tag = if run.locked_run { " [locked]" } else { "" };
        let log_res = classify_result(&result);
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {} #{} {} in {} ms{}",
                run.rule_name, run.run_id, log_res, elapsed, locked_tag
            ),
        );

        let record = RunRecord {
            run_id: run.run_id,
            rule: run.rule_name.clone(),
            start: run.start_ms,
            end: Some(end_ms),
            result: result.clone(),
            dry: run.dry,
            trigger: run.trigger_desc,
            steps: run.step_records,
        };

        let ridx_opt = self.rule_index.get(&run.rule_name).copied();
        if !run.dry
            && let Some(ridx) = ridx_opt
        {
            let class = classify_result(&result);
            let event = if !ok && public_class(&class) == "error" { "failed" } else { "finished" };
            self.public_event(
                ridx,
                json!({ "event": event, "runId": run.run_id, "ts": end_ms, "result": public_class(&class) }),
            );
        }
        if let Some(ridx) = ridx_opt {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(Stamp::now());
                rt.last_result = Some(result.clone());
            }
            rt.push_history(record);
        }

        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(caller_id, caller_token, ok, result, (run.last_value, run.taint.last));
        }

        if !run.dry
            && let Some(ridx) = ridx_opt
        {
            self.drain_rule_queue(ridx);
        }
    }

    fn on_call_child_done(
        &mut self,
        caller_id: u64,
        caller_token: u64,
        ok: bool,
        result: String,
        (val, taint): (Value, Taint),
    ) {
        let valid = self.runs.get(&caller_id).is_some_and(|r| {
            matches!(r.wait, WaitState::WaitingForCall { token, .. } if token == caller_token)
        });
        if !valid {
            return;
        }
        if ok {
            if let Some(run) = self.runs.get_mut(&caller_id) {
                run.wait = WaitState::Ready;
                let sid = run
                    .stack
                    .last()
                    .and_then(|f| f.steps.get(f.idx))
                    .and_then(|s| s.id.clone());
                if let Some(sid) = sid {
                    put_taint(&mut run.taint.steps, &sid, taint);
                    run.steps_results.insert(sid.clone(), val.clone());
                    run.steps_written.insert(sid, val.clone());
                }
                run.last_value = val;
                run.taint.last = taint;
                push_step_record(run, "call".to_string(), "ok".to_string());
                if let Some(frame) = run.stack.last_mut() {
                    frame.idx += 1;
                    frame.attempt = 0;
                }
            }
            self.enqueue_ready(caller_id);
        } else {
            if let Some(run) = self.runs.get_mut(&caller_id) {
                run.wait = WaitState::Ready;
            }
            self.handle_step_error(caller_id, "call", result);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_parallel_branch_done(
        &mut self,
        parent_id: u64,
        parent_token: u64,
        branch_idx: usize,
        branch_id: u64,
        ok: bool,
        result: String,
        branch_steps: Vec<StepRecord>,
        merge_data: BranchMergeData,
    ) {
        let mut finish_action: Option<FinishAction> = None;
        if let Some(parent) = self.runs.get_mut(&parent_id) {
            for rec in branch_steps {
                push_step_record(parent, rec.step, rec.result);
            }
            if let WaitState::WaitingForParallel {
                token,
                join,
                total,
                succeeded,
                failed,
                last_err,
                child_ids,
                branch_merges,
            } = &mut parent.wait
                && *token == parent_token
            {
                child_ids.retain(|id| *id != branch_id);
                if ok {
                    *succeeded += 1;
                    if let Some(slot) = branch_merges.get_mut(branch_idx) {
                        *slot = Some(merge_data);
                    }
                } else {
                    *failed += 1;
                    *last_err = Some(result);
                }
                match *join {
                    JoinMode::All => {
                        if !ok {
                            let rem = std::mem::take(child_ids);
                            finish_action = Some((
                                Err(last_err
                                    .clone()
                                    .unwrap_or_else(|| "parallel branch failed".to_string())),
                                rem,
                            ));
                        } else if *succeeded >= *total {
                            let merges = std::mem::take(branch_merges)
                                .into_iter()
                                .flatten()
                                .collect();
                            finish_action = Some((Ok(merges), Vec::new()));
                        }
                    }
                    JoinMode::First => {
                        if ok {
                            let rem = std::mem::take(child_ids);
                            let winner = branch_merges
                                .get_mut(branch_idx)
                                .and_then(Option::take)
                                .into_iter()
                                .collect();
                            finish_action = Some((Ok(winner), rem));
                        } else if *failed >= *total {
                            finish_action = Some((
                                Err(last_err
                                    .clone()
                                    .unwrap_or_else(|| "all parallel branches failed".to_string())),
                                Vec::new(),
                            ));
                        }
                    }
                }
            }
        }
        if let Some((outcome, siblings_to_cancel)) = finish_action {
            for cid in siblings_to_cancel {
                self.cancel_run(cid, "cancelled: parallel finished");
            }
            match outcome {
                Ok(merges) => {
                    if let Some(parent) = self.runs.get_mut(&parent_id) {
                        for (loc_w, step_w) in merges {
                            for (k, v) in loc_w {
                                parent.locals.insert(k.clone(), v.clone());
                                parent.locals_written.insert(k, v);
                            }
                            for (k, v) in step_w {
                                parent.steps_results.insert(k.clone(), v.clone());
                                parent.steps_written.insert(k, v);
                            }
                        }
                        parent.wait = WaitState::Ready;
                        push_step_record(parent, "parallel".to_string(), "ok".to_string());
                        if let Some(frame) = parent.stack.last_mut() {
                            frame.idx += 1;
                            frame.attempt = 0;
                        }
                    }
                    self.enqueue_ready(parent_id);
                }
                Err(e) => {
                    if let Some(parent) = self.runs.get_mut(&parent_id) {
                        parent.wait = WaitState::Ready;
                    }
                    self.handle_step_error(parent_id, "parallel", e);
                }
            }
        }
    }

    fn cancel_run(&mut self, run_id: u64, reason: &str) {
        self.cancel_run_inner(run_id, reason, true);
    }

    fn cancel_run_inner(&mut self, run_id: u64, reason: &str, drain_queue: bool) {
        let Some(mut run) = self.runs.remove(&run_id) else {
            return;
        };
        if run.parent_parallel.is_none()
            && let Some((root, _)) = run.reply_run
        {
            self.replies.cancel(root);
        }
        run.images.clear();
        run.cancel.store(true, Ordering::Release);
        if let WaitState::WaitingForAction {
            ref action_cancel, ..
        } = run.wait
        {
            action_cancel.store(true, Ordering::Release);
        }
        self.cleanup_run_children(&run);
        if run.internal {
            return;
        }
        if run.suppressed_records > 0 {
            run.step_records.push(StepRecord {
                step: "...".to_string(),
                result: format!("... {} more", run.suppressed_records),
            });
        }
        let elapsed = run.started.elapsed().as_millis() as i64;
        let end_ms = run.start_ms.saturating_add(elapsed);
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {} #{} {} in {} ms",
                run.rule_name, run.run_id, reason, elapsed
            ),
        );
        let record = RunRecord {
            run_id: run.run_id,
            rule: run.rule_name.clone(),
            start: run.start_ms,
            end: Some(end_ms),
            result: reason.to_string(),
            dry: run.dry,
            trigger: run.trigger_desc,
            steps: run.step_records,
        };
        let ridx_opt = self.rule_index.get(&run.rule_name).copied();
        if !run.dry && run.parent_parallel.is_none() {
            let class = classify_result(reason);
            let res_class = public_class(&class);
            let event = if res_class == "error" { "failed" } else { "finished" };
            let line = json!({ "event": event, "runId": run.run_id, "ts": end_ms, "result": res_class });
            match ridx_opt {
                Some(ridx) => self.public_event(ridx, line),
                None => self.host.public_event(&line.to_string()),
            }
        }
        if let Some(ridx) = ridx_opt {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(Stamp::now());
                rt.last_result = Some(reason.to_string());
            }
            rt.push_history(record);
        }
        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(
                caller_id,
                caller_token,
                false,
                reason.to_string(),
                (Value::Null, Taint::Clean),
            );
        }
        if drain_queue
            && !run.dry
            && let Some(ridx) = ridx_opt
        {
            self.drain_rule_queue(ridx);
        }
    }

    fn cleanup_run_children(&mut self, run: &RunState) {
        match &run.wait {
            WaitState::WaitingForMsg { message, .. } => {
                if let Some(list) = self.waiters.get_mut(message) {
                    list.retain(|id| *id != run.run_id);
                    if list.is_empty() {
                        self.waiters.remove(message);
                    }
                }
            }
            WaitState::WaitingForCall {
                token,
                child_id,
                target_rule,
            } => {
                if let Some(cid) = child_id {
                    self.cancel_run(*cid, "cancelled: caller stopped");
                } else if let Some(&ridx) = self.rule_index.get(target_rule) {
                    self.rules[ridx]
                        .queue
                        .retain(|q| q.parent_call != Some((run.run_id, *token)));
                }
            }
            WaitState::WaitingForParallel { child_ids, .. } => {
                for cid in child_ids.clone() {
                    self.cancel_run(cid, "cancelled: parent stopped");
                }
            }
            _ => {}
        }
    }

    fn stop_rule_runs(&mut self, rule_name: &str, exclude_run: Option<u64>) {
        if let Some(&ridx) = self.rule_index.get(rule_name) {
            let dropped: Vec<QueuedTrigger> = self.rules[ridx].queue.drain(..).collect();
            for q in dropped {
                if let Some((caller_id, caller_token)) = q.parent_call {
                    self.on_call_child_done(
                        caller_id,
                        caller_token,
                        false,
                        "cancelled: stopped".to_string(),
                        (Value::Null, Taint::Clean),
                    );
                }
            }
        }
        let ids: Vec<u64> = self
            .runs
            .iter()
            .filter(|(id, r)| {
                !r.internal && r.rule_name == rule_name && Some(**id) != exclude_run
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.cancel_run_inner(id, "cancelled: stopped", false);
        }
    }

    fn fresh_vars(&self) -> VarsMark {
        VarsMark { epoch: self.vars_epoch, holds: false }
    }

    // PRIVACY: a clean variable can hold a value from before outside data was marked, so a run that read one is dropped with the data.
    fn mark_vars_read(&mut self, run_id: u64, action: &ActionDef) {
        let Some(run) = self.runs.get_mut(&run_id) else {
            return;
        };
        if run.vars.holds || run.locals.contains_key("state") {
            return;
        }
        let vars = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let own = |name: &String, v: &Value| !matches!(v, Value::Null | Value::Bool(_)) && self.var_defaults.get(name) != Some(v);
        run.vars.holds = step_roots(action).iter().filter(|r| r.name == "state").any(|r| match &r.field {
            Some(f) => vars.get(f).is_some_and(|v| own(f, v)),
            None => vars.iter().any(|(k, v)| own(k, v)),
        });
    }

    fn mark_vars_dirty(&mut self) {
        self.vars_dirty = true;
        if !self.vars_save_scheduled {
            self.vars_save_scheduled = true;
            let due = steady_ms().saturating_add(SAVE_VARS_DEBOUNCE_MS);
            self.push_timer(due, TimerKind::SaveVars);
        }
    }

    fn persist_vars(&mut self) {
        let saved = format_persisted_vars(&self.vars, &self.tainted_vars).is_some_and(|s| self.host.save_vars(&s));
        self.vars_dirty = false;
        if saved {
            self.vars_clear_owed = false;
        } else if self.vars_clear_owed {
            self.mark_vars_dirty();
        }
    }

    // PRIVACY: every variable goes back to its value in the rules file, also a clean one: nothing records where a value came from before its mark. The saved copy is replaced at once, and again until it works.
    fn clear_vars(&mut self) {
        self.vars = self.var_defaults.clone();
        self.tainted_vars.clear();
        for run in self.runs.values_mut() {
            if let Some(dry) = &mut run.dry_vars {
                *dry = self.var_defaults.clone();
            }
        }
        self.vars_epoch += 1;
        self.vars_clear_owed = true;
        self.persist_vars();
    }

    fn record_and_advance(&mut self, run_id: u64, step: String, result: &str) {
        if let Some(run) = self.runs.get_mut(&run_id) {
            push_step_record(run, step, result.to_string());
            if let Some(frame) = run.stack.last_mut() {
                frame.idx += 1;
                frame.attempt = 0;
            }
        }
    }

    fn render_tpl(
        &self,
        run_id: u64,
        tpl: &super::expr::Template,
        now_str: &str,
    ) -> Result<String, String> {
        let Some(run) = self.runs.get(&run_id) else {
            return Err("run not found".to_string());
        };
        let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let ctx = EvalContext {
            payload: &run.payload,
            state: state_ref,
            run_id: run.run_id,
            rule_name: &run.rule_name,
            run_start: run.start_ms,
            steps: &run.steps_results,
            locals: &run.locals,
            now: now_str,
        };
        tpl.render(&ctx)
    }

    fn render_payload(
        &self,
        run_id: u64,
        pt: &PayloadTemplate,
        now_str: &str,
    ) -> Result<Value, String> {
        let val = self.render_payload_inner(run_id, pt, now_str)?;
        check_json_payload_size(&val)?;
        Ok(val)
    }

    fn render_payload_inner(
        &self,
        run_id: u64,
        pt: &PayloadTemplate,
        now_str: &str,
    ) -> Result<Value, String> {
        match pt {
            PayloadTemplate::Bool(b) => Ok(Value::Bool(*b)),
            PayloadTemplate::Number(n) => Ok(Value::Number(n.clone())),
            PayloadTemplate::Str(t) => Ok(Value::String(self.render_tpl(run_id, t, now_str)?)),
            PayloadTemplate::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(self.render_payload_inner(run_id, item, now_str)?);
                }
                Ok(Value::Array(out))
            }
            PayloadTemplate::Object(entries) => {
                let mut map = Map::new();
                for (k, v) in entries {
                    map.insert(k.clone(), self.render_payload_inner(run_id, v, now_str)?);
                }
                Ok(Value::Object(map))
            }
        }
    }

    fn render_emit(
        &self,
        run_id: u64,
        msg: &super::expr::Template,
        payload: Option<&PayloadTemplate>,
        now_str: &str,
    ) -> Result<(String, Value), String> {
        let name = self.render_tpl(run_id, msg, now_str)?;
        let val = match payload {
            Some(pt) => self.render_payload(run_id, pt, now_str)?,
            None => Value::Null,
        };
        Ok((name, val))
    }

    fn eval_assignments(
        &self,
        run_id: u64,
        pairs: &[(String, ValueExpr)],
        now_str: &str,
    ) -> Result<Vec<(String, Value)>, String> {
        let Some(run) = self.runs.get(&run_id) else {
            return Err("run not found".to_string());
        };
        let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let ctx = EvalContext {
            payload: &run.payload,
            state: state_ref,
            run_id: run.run_id,
            rule_name: &run.rule_name,
            run_start: run.start_ms,
            steps: &run.steps_results,
            locals: &run.locals,
            now: now_str,
        };
        let mut out = Vec::with_capacity(pairs.len());
        for (k, ve) in pairs {
            let v = match ve {
                ValueExpr::Expr(e) => e.eval(&ctx)?,
                ValueExpr::Literal(val) => val.clone(),
            };
            check_json_payload_size(&v)?;
            out.push((k.clone(), v));
        }
        Ok(out)
    }

    fn active_top_runs(&self) -> usize {
        self.runs.values().filter(|r| !r.internal).count()
    }

    fn active_runs_for_rule(&self, rule_name: &str) -> u32 {
        self.runs
            .values()
            .filter(|r| !r.internal && r.rule_name == rule_name)
            .count() as u32
    }

    fn publish_snapshot(&self) {
        let mut rule_statuses = Vec::with_capacity(self.rules.len());
        let mut history = HashMap::with_capacity(self.rules.len());
        let mut enabled_count = 0u32;
        for rt in &self.rules {
            if rt.def.enabled {
                enabled_count += 1;
            }
            let running = self.active_runs_for_rule(&rt.def.name);
            rule_statuses.push(RuleStatus {
                name: rt.def.name.clone(),
                enabled: rt.def.enabled,
                trigger: rt.def.trigger.summary.clone(),
                last_run: rt.last_run.map(|s| s.wall),
                last_result: rt.last_result.clone(),
                running,
                locked_run: rt.locked_run,
                while_locked: rt.def.while_locked.unwrap_or(self.default_while_locked),
                while_locked_default: rt.def.while_locked.is_none(),
            });
            history.insert(rt.def.name.clone(), Arc::clone(&rt.history));
        }
        let status = GateStatus {
            rules: self.rules.len() as u32,
            enabled: enabled_count,
            running: self.active_top_runs() as u32,
            paused: self.paused,
        };
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.rules = rule_statuses;
        snap.history = history;
        snap.status = status;
    }
}

fn push_step_record(run: &mut RunState, step: String, result: String) {
    if run.step_records.len() < MAX_STEP_RECORDS {
        run.step_records.push(StepRecord { step, result });
    } else {
        run.suppressed_records = run.suppressed_records.saturating_add(1);
    }
}

fn protect_blocked(host: &dyn GateHost, rule: &str, reason: &str) -> Result<Value, String> {
    host.log(
        GateLogLevel::Warn,
        &format!("gate protection blocked rule {rule}: {reason}"),
    );
    host.notify(
        "Recall Gate",
        &format!("Blocked the rule \"{rule}\" because it {reason}. Recall Gate protection is on in Settings."),
    );
    Err(format!("blocked by Recall Gate protection: it {reason}"))
}

// LOCK: a rule with while_locked = true that locks BetterRecall itself may start its next steps for a moment, as long as no panic came.
fn in_grace(until: Option<Instant>) -> bool {
    until.is_some_and(|t| Instant::now() < t)
}

fn is_shot_action(action: &ActionDef) -> bool {
    matches!(
        action,
        ActionDef::Screenshot { .. }
            | ActionDef::Reply { .. }
            | ActionDef::Http { image: Some(_), .. }
            | ActionDef::WriteFile { image: Some(_), .. }
            | ActionDef::Pipe { image: Some(_), .. }
    )
}

fn is_pause_gated_action(action: &ActionDef) -> bool {
    matches!(
        action,
        ActionDef::Ipc { .. }
            | ActionDef::Notify { .. }
            | ActionDef::PowerShell { .. }
            | ActionDef::Program { .. }
            | ActionDef::Pipe { .. }
            | ActionDef::WriteFile { .. }
            | ActionDef::Http { .. }
            | ActionDef::Webhook { .. }
            | ActionDef::HomeAssistant { .. }
            | ActionDef::Screenshot { .. }
            | ActionDef::Reply { .. }
            | ActionDef::Emit { .. }
            | ActionDef::Call { .. }
    )
}

fn cap_error_msg(err: &str) -> String {
    if err.chars().count() <= MAX_ERROR_CHARS {
        err.to_string()
    } else {
        let cut: String = err.chars().take(MAX_ERROR_CHARS.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn classify_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.starts_with("refused: ") {
        return "outside data refused".to_string();
    }
    if let Some(code) = lower.strip_prefix("exit code ")
        && code.trim().chars().all(|c| c.is_ascii_digit())
        && !code.trim().is_empty()
    {
        return format!("exit code {}", code.trim());
    }
    if lower.contains("timed out") {
        "timed out".to_string()
    } else if lower.contains("cancelled") {
        "cancelled".to_string()
    } else if lower.contains("rate limited") {
        "rate limited".to_string()
    } else if lower.contains("host not allowed") {
        "host not allowed".to_string()
    } else if lower.contains("invalid http url") {
        "invalid http url".to_string()
    } else if lower.contains("off (settings > integrations)") {
        "integration off".to_string()
    } else if lower.contains("token not set") || lower.contains("secret not found") {
        "secret missing".to_string()
    } else if lower.contains("url is not set") {
        "integration not set up".to_string()
    } else if lower.contains("larger than") {
        "payload too large".to_string()
    } else if lower.contains("http") {
        "http error".to_string()
    } else if lower.contains("call cycle") {
        "call cycle".to_string()
    } else if lower.contains("call depth") {
        "call depth exceeded".to_string()
    } else if lower.contains("ipc") {
        "ipc error".to_string()
    } else if lower.contains("reply too large") {
        "reply too large".to_string()
    } else if lower.contains("rule disabled") {
        "rule disabled".to_string()
    } else if lower.contains("rule not found") {
        "rule not found".to_string()
    } else if lower.contains("outside time window") {
        "outside time window".to_string()
    } else if lower.contains("condition false") {
        "condition false".to_string()
    } else if lower.contains("queue full") {
        "queue full".to_string()
    } else if lower.contains("busy") {
        "busy".to_string()
    } else if lower.contains("maximum concurrent runs") {
        "max runs reached".to_string()
    } else if lower.contains("reparse") {
        "reparse point blocked".to_string()
    } else if lower.contains("write path must be absolute") {
        "write path not absolute".to_string()
    } else if lower.contains("write") || lower.contains("parent directory") {
        "write error".to_string()
    } else if lower.contains("program path must be absolute") {
        "invalid program path".to_string()
    } else if lower.contains("createprocess") || lower.contains("jobobject") {
        "process error".to_string()
    } else if lower.contains("payload") || lower.contains("state size") {
        "payload too large".to_string()
    } else if lower.contains("budget") {
        "step budget exceeded".to_string()
    } else if lower.contains("division by zero") || lower.contains("overflow") {
        "arithmetic error".to_string()
    } else if lower.contains("panic") {
        "internal panic".to_string()
    } else {
        "step error".to_string()
    }
}

fn classify_result(result: &str) -> String {
    if result == "ok" || result == "dry" || result.starts_with("cancelled") || result.starts_with("skipped") {
        result.to_string()
    } else if let Some(rest) = result.strip_prefix("error: ") {
        format!("error: {}", classify_error(rest))
    } else {
        classify_error(result)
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

fn app_matches(pattern: &str, app: &str) -> bool {
    fn bare(s: &str) -> &str {
        br_contracts::strip_suffix_ci(s, ".exe").unwrap_or(s)
    }
    glob_match(pattern, app, true) || glob_match(bare(pattern), bare(app), true)
}

fn event_matches(ev: &GateEvent, kind: &TriggerKind) -> bool {
    match (ev, kind) {
        (
            GateEvent::Capture {
                kind: ckind,
                app,
                title,
                text,
                entities,
                ..
            },
            TriggerKind::Capture {
                app: want_app,
                title_contains,
                text_contains,
                text_matches,
                kind: want_kind,
                entity: want_entity,
            },
        ) => {
            if !want_entity.is_empty() && !want_entity.iter().any(|w| entities.contains(w)) {
                return false;
            }
            if let Some(pat) = want_app
                && !app_matches(pat, app)
            {
                return false;
            }
            if let Some(wk) = want_kind
                && !ckind.eq_ignore_ascii_case(wk)
            {
                return false;
            }
            if let Some(tc) = title_contains
                && !title
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&tc.to_lowercase()))
            {
                return false;
            }
            if let Some(xc) = text_contains
                && !text
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&xc.to_lowercase()))
            {
                return false;
            }
            if let Some(re) = text_matches
                && !text.as_deref().is_some_and(|t| re.is_match(t))
            {
                return false;
            }
            true
        }
        (
            GateEvent::AppSwitch { app, title },
            TriggerKind::AppSwitch {
                app: want_app,
                title_contains,
            },
        ) => {
            if let Some(pat) = want_app
                && !app_matches(pat, app)
            {
                return false;
            }
            if let Some(tc) = title_contains
                && !title.to_lowercase().contains(&tc.to_lowercase())
            {
                return false;
            }
            true
        }
        (GateEvent::Idle, TriggerKind::Idle) => true,
        (GateEvent::Active, TriggerKind::Active) => true,
        (GateEvent::Locked, TriggerKind::Locked) => true,
        (GateEvent::Unlocked, TriggerKind::Unlocked) => true,
        (GateEvent::Paused, TriggerKind::Paused) => true,
        (GateEvent::Resumed, TriggerKind::Resumed) => true,
        (
            GateEvent::Power {
                on_battery,
                percent,
                before,
                switched,
            },
            TriggerKind::Power {
                on_battery: want_batt,
                below,
            },
        ) => {
            if let Some(wb) = want_batt
                && *on_battery != *wb
            {
                return false;
            }
            let Some(b) = below else { return *switched };
            percent.is_some_and(|p| p < *b) && (*switched || before.is_some_and(|p| p >= *b))
        }
        (GateEvent::Started, TriggerKind::Started) => true,
        (
            GateEvent::AppProcess { exit, path, .. },
            TriggerKind::AppProcess { exit: want_exit, path: want_path, signer },
        ) => {
            if exit != want_exit {
                return false;
            }
            if let Some(pat) = want_path
                && !glob_match(pat, path, true)
            {
                return false;
            }
            if let Some(want) = signer
                && !super::proc_watch::signer_cached(path).is_some_and(|s| s.eq_ignore_ascii_case(want.trim()))
            {
                return false;
            }
            true
        }
        (GateEvent::Model { kind, result, .. }, TriggerKind::Model { kind: want_kind, result: want_result }) => {
            want_kind.as_ref().is_none_or(|k| k == kind) && want_result.as_ref().is_none_or(|r| r == result)
        }
        (GateEvent::Transcript { source, text, .. }, TriggerKind::Transcript { text_contains, source: want_source }) => {
            if let Some(ws) = want_source
                && ws != "any"
                && ws != source
            {
                return false;
            }
            text_contains
                .as_ref()
                .is_none_or(|tc| text.to_lowercase().contains(&tc.to_lowercase()))
        }
        (GateEvent::Blocked { app, reason, .. }, TriggerKind::Blocked { reasons, app: want_app }) => {
            if !reasons.is_empty() && !reasons.contains(reason) {
                return false;
            }
            want_app.as_ref().is_none_or(|pat| app_matches(pat, app))
        }
        (GateEvent::Dropped { reason, .. }, TriggerKind::Dropped { reasons }) => {
            reasons.is_empty() || reasons.contains(reason)
        }
        (GateEvent::Message { name, origin, .. }, TriggerKind::Message { name: want, from }) => {
            name == want && origin.heard_by(*from)
        }
        (GateEvent::File { folder, name, event, .. }, TriggerKind::File { folder: want, pattern, on }) => {
            folder.eq_ignore_ascii_case(want)
                && (on.is_empty() || on.iter().any(|o| o == event))
                && pattern.as_ref().is_none_or(|p| glob_match(p, name, true))
        }
        (
            GateEvent::HomeAssistant { entity, from, to, .. },
            TriggerKind::HomeAssistant { entity: want_entity, from: want_from, to: want_to },
        ) => {
            let same = |want: &Option<String>, got: &Option<String>| {
                want.as_ref().is_none_or(|w| got.as_ref().is_some_and(|g| g.eq_ignore_ascii_case(w)))
            };
            entity.eq_ignore_ascii_case(want_entity) && same(want_from, from) && same(want_to, to)
        }
        _ => false,
    }
}

fn event_to_payload(ev: &GateEvent) -> Value {
    match ev {
        GateEvent::Capture {
            id,
            ts,
            kind,
            app,
            title,
            text,
            entities,
        } => json!({
            "id": id,
            "ts": ts,
            "delay_ms": (now_ms() - ts).max(0),
            "kind": kind,
            "app": app,
            "title": title,
            "text": text,
            "entities": entities,
        }),
        GateEvent::Transcript { ts, delay_ms, source, text } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "source": source,
            "text": text,
        }),
        GateEvent::Blocked { ts, delay_ms, app, reason } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "app": app,
            "reason": reason,
        }),
        GateEvent::Dropped { ts, reason } => json!({
            "ts": ts,
            "reason": reason,
        }),
        GateEvent::AppSwitch { app, title } => json!({
            "app": app,
            "title": title,
        }),
        GateEvent::Power {
            on_battery,
            percent,
            ..
        } => json!({
            "on_battery": on_battery,
            "percent": percent,
        }),
        GateEvent::AppProcess { path, pid, .. } => json!({
            "path": path,
            "pid": pid,
        }),
        GateEvent::Model {
            kind,
            result,
            component,
            fallback,
            ts,
            delay_ms,
        } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "kind": kind,
            "result": result,
            "component": component,
            "fallback": fallback,
        }),
        GateEvent::HomeAssistant { ts, entity, from, to } => json!({
            "ts": ts,
            "entity": entity,
            "from": from,
            "to": to,
        }),
        GateEvent::Message { payload, .. } => payload.clone(),
        GateEvent::File { folder, path, name, event } => json!({
            "folder": folder,
            "path": path,
            "name": name,
            "event": event,
        }),
        _ => Value::Null,
    }
}

fn event_trigger_desc(ev: &GateEvent) -> String {
    match ev {
        GateEvent::Capture { app, .. } => format!("capture:{app}"),
        GateEvent::Transcript { source, .. } => format!("transcript:{source}"),
        GateEvent::Blocked { app, .. } => format!("blocked:{app}"),
        GateEvent::Dropped { reason, .. } => format!("dropped {reason}"),
        GateEvent::AppSwitch { app, .. } => format!("app_switch:{app}"),
        GateEvent::Idle => "idle".to_string(),
        GateEvent::Active => "active".to_string(),
        GateEvent::Locked => "locked".to_string(),
        GateEvent::Unlocked => "unlocked".to_string(),
        GateEvent::Paused => "paused".to_string(),
        GateEvent::Resumed => "resumed".to_string(),
        GateEvent::Power { .. } => "power".to_string(),
        GateEvent::Started => "started".to_string(),
        GateEvent::AppProcess { exit: false, .. } => "app_open".to_string(),
        GateEvent::AppProcess { exit: true, .. } => "app_exit".to_string(),
        GateEvent::Model { .. } => "model".to_string(),
        GateEvent::Message { origin: MessageOrigin::Outside, .. } => "message:outside".to_string(),
        GateEvent::Message { origin: MessageOrigin::Mcp, .. } => "message:mcp".to_string(),
        GateEvent::Message { tainted: true, .. } => "message:tainted".to_string(),
        GateEvent::HomeAssistant { entity, .. } => format!("home_assistant:{entity}"),
        GateEvent::Message { .. } => "message".to_string(),
        GateEvent::File { .. } => "file".to_string(),
    }
}

fn desc_tainted(desc: &str) -> bool {
    matches!(
        desc,
        "manual:outside" | "manual:mcp" | "message:outside" | "message:mcp" | "message:tainted" | "file"
    )
}

fn public_class(class: &str) -> &'static str {
    let head = class.split(':').next().unwrap_or("").trim();
    match head {
        "ok" => "ok",
        "dry" => "dry",
        "cancelled" => "cancelled",
        "skipped" => "skipped",
        "held" => "held",
        _ => "error",
    }
}

fn event_taint(ev: &GateEvent) -> TaintMap {
    // PRIVACY: a web page, a mail, a speaker or another program controls these fields; ids, times, kinds and reasons come from BetterRecall.
    let fields: &[(&str, Taint)] = match ev {
        GateEvent::Capture { .. } => &[("app", Taint::AppName), ("title", Taint::Full), ("text", Taint::Full)],
        GateEvent::AppSwitch { .. } => &[("app", Taint::AppName), ("title", Taint::Full)],
        GateEvent::Transcript { .. } => &[("text", Taint::Full)],
        GateEvent::Blocked { .. } => &[("app", Taint::AppName)],
        GateEvent::AppProcess { .. } => &[("path", Taint::Full)],
        GateEvent::HomeAssistant { .. } => &[("from", Taint::Full), ("to", Taint::Full)],
        _ => &[],
    };
    fields.iter().map(|(k, t)| (k.to_string(), *t)).collect()
}

fn max_taint(map: &TaintMap) -> Taint {
    map.values().copied().max().unwrap_or_default()
}

fn put_taint(map: &mut TaintMap, key: &str, taint: Taint) -> bool {
    if taint == Taint::Clean {
        map.remove(key).is_some()
    } else {
        map.insert(key.to_string(), taint) != Some(taint)
    }
}

fn raise_taint(map: &mut TaintMap, key: String, taint: Taint) {
    let slot = map.entry(key).or_default();
    *slot = (*slot).max(taint);
}

fn roots_taint(roots: &[ExprRoot], run: &RunState, tainted_vars: &TaintMap) -> Taint {
    roots.iter().map(|r| root_taint(r, run, tainted_vars)).max().unwrap_or_default()
}

fn root_taint(r: &ExprRoot, run: &RunState, tainted_vars: &TaintMap) -> Taint {
    let pick = |map: &TaintMap| match &r.field {
        Some(f) => map.get(f).copied().unwrap_or_default(),
        None => max_taint(map),
    };
    let local = run.locals.contains_key(&r.name);
    match r.name.as_str() {
        "state" if !local => pick(tainted_vars),
        "run" | "now" if !local => Taint::Clean,
        _ if run.tainted => Taint::Full,
        name if local => run.taint.locals.get(name).copied().unwrap_or_default(),
        "payload" => pick(&run.taint.payload),
        "steps" => pick(&run.taint.steps),
        _ => Taint::Clean,
    }
}

fn reads_outside_data(action: &ActionDef) -> bool {
    let ActionDef::Ipc { line } = action else {
        return false;
    };
    let verb = line.literal_prefix().split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    !matches!(
        verb.as_str(),
        "ping" | "version" | "pauses" | "pause" | "resume" | "lock" | "replay"
    )
}

fn url_host_literal(tpl: &Template) -> bool {
    if !tpl.has_expr() {
        return true;
    }
    let prefix = tpl.literal_prefix();
    let Some(pos) = prefix.find("://") else {
        return false;
    };
    let authority_prefix = &prefix[pos + 3..];
    !authority_prefix.contains(['\\', '@']) && authority_prefix.contains(['/', '?', '#'])
}

fn step_roots(action: &ActionDef) -> Vec<ExprRoot> {
    let mut out = Vec::new();
    let mut tpl = |t: &Template| out.extend(t.roots());
    match action {
        ActionDef::Ipc { line } => tpl(line),
        ActionDef::Notify { title, text } => {
            tpl(title);
            tpl(text);
        }
        ActionDef::PowerShell { file, command, args } => {
            file.iter().chain(command.iter()).chain(args.iter()).for_each(&mut tpl);
        }
        ActionDef::Program { path, args, stdin, .. } => {
            std::iter::once(path).chain(args.iter()).chain(stdin.iter()).for_each(&mut tpl);
        }
        ActionDef::WriteFile { path, text, .. } => {
            tpl(path);
            tpl(text);
        }
        ActionDef::Http { url, body, headers, .. } => {
            tpl(url);
            body.iter().for_each(&mut tpl);
            headers.iter().for_each(|(_, v)| tpl(v));
        }
        ActionDef::Webhook { url, data, .. } => {
            tpl(url);
            data.iter().for_each(&mut tpl);
        }
        ActionDef::Pipe { send, .. } => tpl(send),
        ActionDef::Emit { payload, message, .. } => {
            tpl(message);
            if let Some(p) = payload {
                payload_roots(p, &mut tpl);
            }
        }
        ActionDef::Call { payload: Some(p), .. } => payload_roots(p, &mut tpl),
        _ => {}
    }
    match action {
        ActionDef::Set { assignments: list } | ActionDef::Let { bindings: list } => {
            for (_, v) in list {
                if let ValueExpr::Expr(e) = v {
                    e.roots(&mut out);
                }
            }
        }
        ActionDef::ForEach { expr, .. } => expr.roots(&mut out),
        _ => {}
    }
    out
}

fn payload_roots(p: &PayloadTemplate, f: &mut dyn FnMut(&Template)) {
    match p {
        PayloadTemplate::Str(t) => f(t),
        PayloadTemplate::Array(items) => items.iter().for_each(|i| payload_roots(i, f)),
        PayloadTemplate::Object(fields) => fields.iter().for_each(|(_, v)| payload_roots(v, f)),
        PayloadTemplate::Bool(_) | PayloadTemplate::Number(_) => {}
    }
}

fn trigger_log_desc(desc: &str) -> &str {
    match desc.split_once(':') {
        Some((kind @ ("capture" | "app_switch" | "transcript" | "blocked"), _)) => kind,
        _ => desc,
    }
}

fn steady_ms() -> i64 {
    crate::native::tick_count64()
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

    #[derive(Default)]
    struct FakeHost {
        notes: Mutex<Vec<String>>,
        vars: Mutex<String>,
        on_ipc: Mutex<Option<GateEngine>>,
        commands: Mutex<Vec<(String, bool)>>,
        hold_log: Mutex<Option<HeldLog>>,
        clock_moved: std::sync::atomic::AtomicI64,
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
        fn ipc(&self, rule: &str, line: &str, _relock_ok: bool, outside: bool) -> Result<String, String> {
            self.commands.lock().unwrap().push((rule.to_string(), outside));
            if let Some(engine) = &*self.on_ipc.lock().unwrap() {
                engine.set_paused(true, true, true);
            }
            Ok(json!({ "line": line, "text": "'; Start-Process calc; '" }).to_string())
        }
        fn notify(&self, _title: &str, text: &str) {
            self.notes.lock().unwrap().push(text.to_string());
        }
        fn log(&self, _level: GateLogLevel, line: &str) {
            let hold = self.hold_log.lock().unwrap().take_if(|h| line.starts_with(&h.0) && line.contains(" ms"));
            if let Some((_, held, release)) = hold {
                let _ = held.send(());
                let _ = release.recv_timeout(Duration::from_secs(20));
            }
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
