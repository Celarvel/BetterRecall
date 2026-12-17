// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate scheduler thread, timer heap, action pool and run state machine.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::scheduling::Governance;

use super::actions::{
    GateConfig, RateLimiter, run_http, run_powershell, run_program_outbound, run_write_file,
};
use super::expr::{EvalContext, Expr, glob_match};
use super::model::{
    ActionDef, GateLimits, HttpMethod, JoinMode, OnBusy, PayloadTemplate, RuleDef, RuleSet,
    StepDef, TriggerKind, ValueExpr, check_json_payload_size,
};

const SAVE_VARS_DEBOUNCE_MS: i64 = 5_000;
const MAX_RULE_QUEUE: usize = 16;
const ACTION_POOL_THREADS: usize = 2;

type OldRuleMeta = (Option<i64>, Option<i64>, Option<String>, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateLogLevel {
    Info,
    Warn,
    Error,
}

pub trait GateHost: Send + Sync + 'static {
    fn ipc(&self, rule: &str, line: &str) -> Result<String, String>;
    fn notify(&self, title: &str, text: &str);
    fn log(&self, level: GateLogLevel, line: &str);
    fn save_vars(&self, vars_json: &str);
}

#[derive(Debug, Clone)]
pub enum GateEvent {
    Capture {
        id: i64,
        ts: i64,
        kind: String,
        app: String,
        title: Option<String>,
        text: Option<String>,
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
    },
    Started,
    Message {
        name: String,
        payload: Value,
    },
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

#[derive(Default)]
struct SharedSnapshot {
    rules: Vec<RuleStatus>,
    history: HashMap<String, Vec<RunRecord>>,
    status: GateStatus,
}

struct EngineInner {
    tx: Mutex<Option<mpsc::Sender<SchedMsg>>>,
    snapshot: Arc<Mutex<SharedSnapshot>>,
    shutdown: Arc<AtomicBool>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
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
        let act_rx = Arc::new(Mutex::new(act_rx));
        let snapshot = Arc::new(Mutex::new(SharedSnapshot::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::with_capacity(1 + ACTION_POOL_THREADS);

        for _ in 0..ACTION_POOL_THREADS {
            let rx = act_rx.clone();
            let tx_back = sched_tx.clone();
            let host_c = host.clone();
            let shutdown_c = shutdown.clone();
            if let Ok(h) = thread::Builder::new()
                .name("BetterRecall.GateAction".to_string())
                .spawn(move || action_worker(rx, tx_back, host_c, shutdown_c))
            {
                threads.push(h);
            }
        }

        let initial_vars: HashMap<String, Value> = vars_json
            .and_then(|s| serde_json::from_str::<HashMap<String, Value>>(s).ok())
            .unwrap_or_default();

        let snap_c = snapshot.clone();
        let shutdown_c = shutdown.clone();
        let sched_tx_c = sched_tx.clone();
        if let Ok(h) = thread::Builder::new()
            .name("BetterRecall.RecallGate".to_string())
            .spawn(move || {
                Governance::apply_eco_qos_to_current_thread();
                let mut sched = Scheduler::new(
                    host,
                    cfg,
                    initial_vars,
                    act_tx,
                    sched_tx_c,
                    snap_c,
                    shutdown_c,
                );
                sched.run_loop(sched_rx);
            })
        {
            threads.push(h);
        }

        GateEngine {
            inner: Arc::new(EngineInner {
                tx: Mutex::new(Some(sched_tx)),
                snapshot,
                shutdown,
                threads: Mutex::new(threads),
            }),
        }
    }

    pub fn load(&self, set: RuleSet) {
        self.send(SchedMsg::Load(set));
    }

    pub fn set_config(&self, cfg: GateConfig) {
        self.send(SchedMsg::SetConfig(cfg));
    }

    pub fn event(&self, e: GateEvent) {
        self.send(SchedMsg::Event(e));
    }

    pub fn run(&self, rule: &str, dry: bool, source: &str) -> Result<u64, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let msg = SchedMsg::ManualRun {
            rule: rule.to_string(),
            dry,
            source: source.to_string(),
            reply: reply_tx,
        };
        if !self.send(msg) {
            return Err("gate engine is shut down".to_string());
        }
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "gate engine did not respond".to_string())?
    }

    pub fn set_paused(&self, paused: bool, locked: bool) {
        self.send(SchedMsg::SetPaused { paused, locked });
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
        self.inner
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .history
            .get(rule)
            .cloned()
            .unwrap_or_default()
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
        for h in handles {
            let _ = h.join();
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
    ManualRun {
        rule: String,
        dry: bool,
        source: String,
        reply: mpsc::SyncSender<Result<u64, String>>,
    },
    SetPaused {
        paused: bool,
        locked: bool,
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
    cfg: GateConfig,
    cancel: Arc<AtomicBool>,
    kind: ActionJobKind,
}

enum ActionJobKind {
    Ipc {
        line: String,
    },
    Notify {
        title: String,
        text: String,
    },
    PowerShell {
        file: Option<String>,
        command: Option<String>,
        args: Vec<String>,
        timeout_ms: Option<u64>,
    },
    Program {
        path: String,
        args: Vec<String>,
        timeout_ms: Option<u64>,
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
        timeout_ms: Option<u64>,
    },
}

fn action_worker(
    rx: Arc<Mutex<mpsc::Receiver<ActionJob>>>,
    tx_back: mpsc::Sender<SchedMsg>,
    host: Arc<dyn GateHost>,
    shutdown: Arc<AtomicBool>,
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
        if shutdown.load(Ordering::Acquire) || job.cancel.load(Ordering::Acquire) {
            let _ = tx_back.send(SchedMsg::ActionDone {
                run_id: job.run_id,
                token: job.token,
                res: Err("cancelled".to_string()),
            });
            continue;
        }
        let res = catch_unwind(AssertUnwindSafe(|| match job.kind {
            ActionJobKind::Ipc { line } => host.ipc(&job.rule_name, &line).map(|reply| {
                serde_json::from_str::<Value>(&reply).unwrap_or(Value::String(reply))
            }),
            ActionJobKind::Notify { title, text } => {
                host.notify(&title, &text);
                Ok(Value::Null)
            }
            ActionJobKind::PowerShell {
                file,
                command,
                args,
                timeout_ms,
            } => run_powershell(
                file.as_deref(),
                command.as_deref(),
                &args,
                timeout_ms,
                &job.cfg.data_home,
                &job.cancel,
                &shutdown,
            ),
            ActionJobKind::Program {
                path,
                args,
                timeout_ms,
            } => run_program_outbound(&path, &args, timeout_ms, &job.cancel, &shutdown),
            ActionJobKind::WriteFile { path, text, append } => {
                run_write_file(&path, &text, append, &job.cfg)
            }
            ActionJobKind::Http {
                url,
                method,
                body,
                timeout_ms,
            } => run_http(&url, method, body.as_deref(), timeout_ms, &job.cfg),
        }))
        .unwrap_or_else(|_| Err("action panicked".to_string()));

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
    Schedule { rule: String, generation: u64 },
    Debounce { rule: String, token: u64 },
    RunResume { run_id: u64, token: u64 },
    RunRetry { run_id: u64, token: u64 },
    WaitTimeout { run_id: u64, token: u64 },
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

struct RuleRuntime {
    def: RuleDef,
    last_run: Option<i64>,
    last_finished: Option<i64>,
    last_result: Option<String>,
    locked_run: bool,
    sched_gen: u64,
    debounce_token: u64,
    debounce_pending: Option<(Value, String)>,
    missed_while_paused: Option<(Value, String)>,
    queue: VecDeque<(Value, String)>,
    history: VecDeque<RunRecord>,
}

impl RuleRuntime {
    fn new(def: RuleDef) -> Self {
        Self {
            def,
            last_run: None,
            last_finished: None,
            last_result: None,
            locked_run: false,
            sched_gen: 0,
            debounce_token: 0,
            debounce_pending: None,
            missed_while_paused: None,
            queue: VecDeque::new(),
            history: VecDeque::new(),
        }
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
}

enum WaitState {
    Ready,
    Sleeping(u64),
    Retrying(u64),
    WaitingForAction(u64),
    WaitingForMsg {
        token: u64,
        message: String,
        where_expr: Option<Expr>,
    },
    WaitingForCall {
        token: u64,
        child_id: u64,
    },
    WaitingForParallel {
        token: u64,
        join: JoinMode,
        total: usize,
        succeeded: usize,
        failed: usize,
        last_err: Option<String>,
        child_ids: Vec<u64>,
    },
}

struct RunState {
    run_id: u64,
    rule_name: String,
    trigger_desc: String,
    dry: bool,
    locked_run: bool,
    internal: bool,
    start_ms: i64,
    payload: Value,
    steps_results: HashMap<String, Value>,
    locals: HashMap<String, Value>,
    dry_vars: Option<HashMap<String, Value>>,
    step_records: Vec<StepRecord>,
    stack: Vec<ExecFrame>,
    wait: WaitState,
    token: u64,
    cancel: Arc<AtomicBool>,
    parent_call: Option<(u64, u64)>,
    parent_parallel: Option<(u64, u64)>,
    last_value: Value,
}

struct Scheduler {
    host: Arc<dyn GateHost>,
    cfg: GateConfig,
    vars: HashMap<String, Value>,
    vars_dirty: bool,
    vars_save_scheduled: bool,
    rules: Vec<RuleRuntime>,
    rule_index: HashMap<String, usize>,
    runs: HashMap<u64, RunState>,
    waiters: HashMap<String, Vec<u64>>,
    timers: BinaryHeap<TimerEntry>,
    timer_seq: u64,
    next_run_id: u64,
    rate_limiter: RateLimiter,
    paused: bool,
    locked: bool,
    act_tx: mpsc::Sender<ActionJob>,
    sched_tx: mpsc::Sender<SchedMsg>,
    snapshot: Arc<Mutex<SharedSnapshot>>,
    shutdown: Arc<AtomicBool>,
}

impl Scheduler {
    fn new(
        host: Arc<dyn GateHost>,
        cfg: GateConfig,
        vars: HashMap<String, Value>,
        act_tx: mpsc::Sender<ActionJob>,
        sched_tx: mpsc::Sender<SchedMsg>,
        snapshot: Arc<Mutex<SharedSnapshot>>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            host,
            cfg,
            vars,
            vars_dirty: false,
            vars_save_scheduled: false,
            rules: Vec::new(),
            rule_index: HashMap::new(),
            runs: HashMap::new(),
            waiters: HashMap::new(),
            timers: BinaryHeap::new(),
            timer_seq: 0,
            next_run_id: 1,
            rate_limiter: RateLimiter::new(60),
            paused: false,
            locked: false,
            act_tx,
            sched_tx,
            snapshot,
            shutdown,
        }
    }

    fn run_loop(&mut self, rx: mpsc::Receiver<SchedMsg>) {
        self.publish_snapshot();
        loop {
            self.process_due_timers();
            let wait = self.next_timeout();
            let msg = match wait {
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
            if let Some(m) = msg
                && self.handle_msg(m)
            {
                break;
            }
            while let Ok(m) = rx.try_recv() {
                if self.handle_msg(m) {
                    self.flush_shutdown();
                    return;
                }
            }
            self.publish_snapshot();
        }
        self.flush_shutdown();
    }

    fn flush_shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let ids: Vec<u64> = self.runs.keys().copied().collect();
        for id in ids {
            if let Some(r) = self.runs.get(&id) {
                r.cancel.store(true, Ordering::Release);
            }
        }
        self.runs.clear();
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
                self.cfg = cfg;
                false
            }
            SchedMsg::Event(ev) => {
                self.handle_event(ev);
                false
            }
            SchedMsg::ManualRun {
                rule,
                dry,
                source,
                reply,
            } => {
                let res = self.handle_manual_run(&rule, dry, &source);
                let _ = reply.send(res);
                false
            }
            SchedMsg::SetPaused { paused, locked } => {
                self.handle_set_paused(paused, locked);
                false
            }
            SchedMsg::ActionDone { run_id, token, res } => {
                self.handle_action_done(run_id, token, res);
                false
            }
            SchedMsg::Shutdown => true,
        }
    }

    fn next_timeout(&self) -> Option<Duration> {
        let top = self.timers.peek()?;
        let now = now_ms();
        let diff = top.due_ms.saturating_sub(now);
        Some(Duration::from_millis(diff.max(0) as u64))
    }

    fn push_timer(&mut self, due_ms: i64, kind: TimerKind) {
        self.timer_seq = self.timer_seq.wrapping_add(1);
        self.timers.push(TimerEntry {
            due_ms,
            seq: self.timer_seq,
            kind,
        });
    }

    fn handle_load(&mut self, set: RuleSet) {
        self.rate_limiter.set_limit(set.actions_per_minute);

        let mut new_vars = HashMap::new();
        for (k, default_v) in &set.vars {
            let val = self.vars.get(k).cloned().unwrap_or_else(|| default_v.clone());
            new_vars.insert(k.clone(), val);
        }
        self.vars = new_vars;

        let mut old_history: HashMap<String, VecDeque<RunRecord>> = HashMap::new();
        let mut old_meta: HashMap<String, OldRuleMeta> = HashMap::new();
        for rt in self.rules.drain(..) {
            old_meta.insert(
                rt.def.name.clone(),
                (rt.last_run, rt.last_finished, rt.last_result, rt.locked_run),
            );
            old_history.insert(rt.def.name, rt.history);
        }
        self.rule_index.clear();

        let mut enabled_names = HashMap::new();
        for def in set.rules {
            let name = def.name.clone();
            enabled_names.insert(name.clone(), def.enabled);
            let mut rt = RuleRuntime::new(def);
            if let Some((lr, lf, lres, locked_run)) = old_meta.remove(&name) {
                rt.last_run = lr;
                rt.last_finished = lf;
                rt.last_result = lres;
                rt.locked_run = locked_run;
            }
            if let Some(h) = old_history.remove(&name) {
                rt.history = h;
            }
            let idx = self.rules.len();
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

        let now = now_ms();
        for i in 0..self.rules.len() {
            self.schedule_rule_next(i, now);
        }
        self.publish_snapshot();
    }

    fn schedule_rule_next(&mut self, rule_idx: usize, after_ms: i64) {
        let (name, enabled, due, generation) = {
            let rt = &mut self.rules[rule_idx];
            rt.sched_gen = rt.sched_gen.wrapping_add(1);
            let due = match &rt.def.trigger.kind {
                TriggerKind::Schedule(spec) if rt.def.enabled => spec.next_due_ms(after_ms),
                _ => None,
            };
            (rt.def.name.clone(), rt.def.enabled, due, rt.sched_gen)
        };
        if enabled
            && let Some(due_ms) = due
        {
            self.push_timer(due_ms, TimerKind::Schedule { rule: name, generation });
        }
    }

    fn handle_set_paused(&mut self, paused: bool, locked: bool) {
        let was_paused = self.paused;
        self.paused = paused;
        self.locked = locked;
        if was_paused && !paused {
            let mut to_run = Vec::new();
            for (idx, rt) in self.rules.iter_mut().enumerate() {
                if rt.def.enabled
                    && let Some((payload, trigger_desc)) = rt.missed_while_paused.take()
                {
                    to_run.push((idx, payload, trigger_desc));
                }
            }
            for (idx, payload, trigger_desc) in to_run {
                self.trigger_rule_after_debounce(idx, payload, trigger_desc);
            }
        }
        self.publish_snapshot();
    }

    fn handle_manual_run(&mut self, rule: &str, dry: bool, source: &str) -> Result<u64, String> {
        if self.paused && !dry {
            return Err("gate is paused".to_string());
        }
        let Some(&idx) = self.rule_index.get(rule) else {
            return Err(format!("rule not found: {rule}"));
        };
        if self.active_top_runs() >= GateLimits::MAX_RUNS {
            return Err("maximum concurrent runs reached".to_string());
        }
        let payload = json!({ "source": source });
        let trigger_desc = format!("manual:{source}");
        let run_id = self.start_run(idx, payload, trigger_desc, dry, None);
        self.publish_snapshot();
        Ok(run_id)
    }

    fn handle_event(&mut self, ev: GateEvent) {
        if let GateEvent::Message {
            ref name,
            ref payload,
        } = ev
        {
            self.deliver_message_to_waiters(name, payload);
            self.deliver_cancel_on(name, payload);
        }

        let payload = event_to_payload(&ev);
        let trigger_desc = event_trigger_desc(&ev);
        let matched: Vec<usize> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rt)| rt.def.enabled && event_matches(&ev, &rt.def.trigger.kind))
            .map(|(i, _)| i)
            .collect();

        for idx in matched {
            self.offer_trigger(idx, payload.clone(), trigger_desc.clone());
        }
    }

    fn deliver_message_to_waiters(&mut self, msg_name: &str, payload: &Value) {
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
                            expr.eval_bool(&ctx).unwrap_or(false)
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
                if let Some(frame) = run.stack.last_mut() {
                    if let Some(step) = frame.steps.get(frame.idx)
                        && let Some(ref sid) = step.id
                    {
                        run.steps_results.insert(sid.clone(), payload.clone());
                    }
                    run.last_value = payload.clone();
                    run.step_records.push(StepRecord {
                        step: format!("wait_for {msg_name}"),
                        result: "ok".to_string(),
                    });
                    frame.idx += 1;
                    frame.attempt = 0;
                }
            }
            self.advance_run(run_id);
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
                    expr.eval_bool(&ctx).unwrap_or(false)
                }
            };
            if ok {
                to_cancel.push(*run_id);
            }
        }
        for id in to_cancel {
            self.cancel_run(id, &format!("cancelled: message {msg_name}"));
        }
    }

    fn offer_trigger(&mut self, idx: usize, payload: Value, trigger_desc: String) {
        if self.paused {
            self.rules[idx].missed_while_paused = Some((payload, trigger_desc));
            return;
        }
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
                payload: &payload,
                state: &self.vars,
                run_id: 0,
                rule_name: &self.rules[idx].def.name,
                run_start: now_ms(),
                steps: &empty_steps,
                locals: &empty_locals,
                now: &now_str,
            };
            match when_expr.eval_bool(&ctx) {
                Ok(true) => {}
                Ok(false) => {
                    self.rules[idx].last_result = Some("skipped: condition false".to_string());
                    return;
                }
                Err(e) => {
                    self.rules[idx].last_result = Some(format!("error: {e}"));
                    return;
                }
            }
        }
        if let Some(debounce_ms) = self.rules[idx].def.debounce_ms {
            let rt = &mut self.rules[idx];
            rt.debounce_token = rt.debounce_token.wrapping_add(1);
            let token = rt.debounce_token;
            let rule_name = rt.def.name.clone();
            rt.debounce_pending = Some((payload, trigger_desc));
            let due = now_ms().saturating_add(debounce_ms as i64);
            self.push_timer(
                due,
                TimerKind::Debounce {
                    rule: rule_name,
                    token,
                },
            );
            return;
        }
        self.trigger_rule_after_debounce(idx, payload, trigger_desc);
    }

    fn trigger_rule_after_debounce(&mut self, idx: usize, payload: Value, trigger_desc: String) {
        if self.paused {
            self.rules[idx].missed_while_paused = Some((payload, trigger_desc));
            return;
        }
        let now = now_ms();
        if let Some(throttle_ms) = self.rules[idx].def.throttle_ms
            && let Some(last) = self.rules[idx].last_run
            && now.saturating_sub(last) < throttle_ms as i64
        {
            self.rules[idx].last_result = Some("skipped: throttled".to_string());
            return;
        }
        if let Some(cooldown_ms) = self.rules[idx].def.cooldown_ms
            && let Some(last_fin) = self.rules[idx].last_finished
            && now.saturating_sub(last_fin) < cooldown_ms as i64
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
                        self.rules[idx].queue.push_back((payload, trigger_desc));
                    } else {
                        self.rules[idx].last_result = Some("skipped: queue full".to_string());
                    }
                    return;
                }
                OnBusy::Replace => {
                    let existing: Vec<u64> = self
                        .runs
                        .iter()
                        .filter(|(_, r)| !r.internal && r.rule_name == rule_name)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in existing {
                        self.cancel_run(id, "cancelled: replaced");
                    }
                }
            }
        }
        if self.active_top_runs() >= GateLimits::MAX_RUNS {
            self.rules[idx].last_result = Some("skipped: max runs".to_string());
            return;
        }
        self.start_run(idx, payload, trigger_desc, false, None);
    }

    fn process_due_timers(&mut self) {
        let now = now_ms();
        while let Some(top) = self.timers.peek() {
            if top.due_ms > now {
                break;
            }
            let Some(entry) = self.timers.pop() else {
                break;
            };
            match entry.kind {
                TimerKind::Schedule { rule, generation } => {
                    let Some(&idx) = self.rule_index.get(&rule) else {
                        continue;
                    };
                    if self.rules[idx].sched_gen != generation || !self.rules[idx].def.enabled {
                        continue;
                    }
                    self.schedule_rule_next(idx, now.max(entry.due_ms));
                    let payload = json!({ "scheduledAt": entry.due_ms });
                    self.offer_trigger(idx, payload, "schedule".to_string());
                }
                TimerKind::Debounce { rule, token } => {
                    let Some(&idx) = self.rule_index.get(&rule) else {
                        continue;
                    };
                    if self.rules[idx].debounce_token != token || !self.rules[idx].def.enabled {
                        continue;
                    }
                    if let Some((payload, trigger_desc)) = self.rules[idx].debounce_pending.take() {
                        self.trigger_rule_after_debounce(idx, payload, trigger_desc);
                    }
                }
                TimerKind::RunResume { run_id, token } => {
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
                        self.advance_run(run_id);
                    }
                }
                TimerKind::RunRetry { run_id, token } => {
                    let ready = self.runs.get(&run_id).is_some_and(|r| {
                        matches!(r.wait, WaitState::Retrying(t) if t == token)
                    });
                    if ready {
                        if let Some(run) = self.runs.get_mut(&run_id) {
                            run.wait = WaitState::Ready;
                        }
                        self.advance_run(run_id);
                    }
                }
                TimerKind::WaitTimeout { run_id, token } => {
                    let msg_name = self.runs.get(&run_id).and_then(|r| match &r.wait {
                        WaitState::WaitingForMsg { token: t, message, .. } if *t == token => {
                            Some(message.clone())
                        }
                        _ => None,
                    });
                    if let Some(msg_name) = msg_name {
                        if let Some(list) = self.waiters.get_mut(&msg_name) {
                            list.retain(|id| *id != run_id);
                            if list.is_empty() {
                                self.waiters.remove(&msg_name);
                            }
                        }
                        self.handle_step_error(
                            run_id,
                            &format!("wait_for {msg_name}"),
                            "wait_for timed out".to_string(),
                        );
                    }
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
        payload: Value,
        trigger_desc: String,
        dry: bool,
        parent_call: Option<(u64, u64)>,
    ) -> u64 {
        let run_id = self.next_run_id;
        self.next_run_id = self.next_run_id.wrapping_add(1).max(1);
        let start_ms = now_ms();
        let locked_run = self.locked && !dry;
        let (rule_name, steps) = {
            let rt = &mut self.rules[rule_idx];
            if !dry {
                rt.last_run = Some(start_ms);
                if locked_run {
                    rt.locked_run = true;
                }
            }
            (rt.def.name.clone(), rt.def.steps.clone())
        };
        let dry_vars = if dry { Some(self.vars.clone()) } else { None };
        let locked_tag = if locked_run { " [locked]" } else { "" };
        self.host.log(
            GateLogLevel::Info,
            &format!("gate run {rule_name} #{run_id} start ({trigger_desc}){locked_tag}"),
        );
        let run = RunState {
            run_id,
            rule_name,
            trigger_desc,
            dry,
            locked_run,
            internal: false,
            start_ms,
            payload,
            steps_results: HashMap::new(),
            locals: HashMap::new(),
            dry_vars,
            step_records: Vec::new(),
            stack: vec![ExecFrame {
                steps,
                idx: 0,
                attempt: 0,
                for_each: None,
            }],
            wait: WaitState::Ready,
            token: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            parent_call,
            parent_parallel: None,
            last_value: Value::Null,
        };
        self.runs.insert(run_id, run);
        self.advance_run(run_id);
        run_id
    }

    fn start_parallel_branch(
        &mut self,
        parent_id: u64,
        parent_token: u64,
        steps: Vec<StepDef>,
    ) -> Option<u64> {
        let (rule_name, trigger_desc, dry, locked_run, payload, steps_results, locals, dry_vars) = {
            let parent = self.runs.get(&parent_id)?;
            (
                parent.rule_name.clone(),
                parent.trigger_desc.clone(),
                parent.dry,
                parent.locked_run,
                parent.payload.clone(),
                parent.steps_results.clone(),
                parent.locals.clone(),
                parent.dry_vars.clone(),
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
            start_ms: now_ms(),
            payload,
            steps_results,
            locals,
            dry_vars,
            step_records: Vec::new(),
            stack: vec![ExecFrame {
                steps,
                idx: 0,
                attempt: 0,
                for_each: None,
            }],
            wait: WaitState::Ready,
            token: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            parent_call: None,
            parent_parallel: Some((parent_id, parent_token)),
            last_value: Value::Null,
        };
        self.runs.insert(branch_id, run);
        Some(branch_id)
    }

    fn advance_run(&mut self, run_id: u64) {
        loop {
            let Some(is_ready) = self.runs.get(&run_id).map(|r| matches!(r.wait, WaitState::Ready)) else {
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
                            run.locals.insert(var, val);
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

            let step_outcome = catch_unwind(AssertUnwindSafe(|| self.exec_step(run_id, &step)));
            match step_outcome {
                Ok(StepControl::Continue) => {}
                Ok(StepControl::Parked) => return,
                Ok(StepControl::Failed(label, err)) => {
                    self.handle_step_error(run_id, &label, err);
                }
                Err(_) => {
                    self.finish_run(run_id, "error: internal panic".to_string(), false);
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
            self.record_and_advance(run_id, step_label(&step.action), "skipped: outside time window");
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
                    self.record_and_advance(run_id, step_label(&step.action), "skipped: condition false");
                    return StepControl::Continue;
                }
                Err(e) => return StepControl::Failed(step_label(&step.action), e),
            }
        }

        let dry = self.runs.get(&run_id).is_some_and(|r| r.dry);
        match &step.action {
            ActionDef::Sleep { ms } => {
                if dry {
                    self.record_and_advance(run_id, "sleep".to_string(), &format!("dry: would sleep {ms}ms"));
                    return StepControl::Continue;
                }
                let token = self.bump_token(run_id);
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Sleeping(token);
                    run.step_records.push(StepRecord {
                        step: format!("sleep {ms}ms"),
                        result: "ok".to_string(),
                    });
                }
                let due = now_ms().saturating_add(*ms as i64);
                self.push_timer(due, TimerKind::RunResume { run_id, token });
                StepControl::Parked
            }
            ActionDef::Emit { message, payload } => {
                let (msg_name, val) = match self.render_emit(run_id, message, payload.as_ref(), &now_str) {
                    Ok(v) => v,
                    Err(e) => return StepControl::Failed("emit".to_string(), e),
                };
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("emit {msg_name}"),
                        &format!("dry: would emit {msg_name}"),
                    );
                    return StepControl::Continue;
                }
                self.record_and_advance(run_id, format!("emit {msg_name}"), "ok");
                let _ = self.sched_tx.send(SchedMsg::Event(GateEvent::Message {
                    name: msg_name,
                    payload: val,
                }));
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
                let mut changed = false;
                for (k, v) in evaluated {
                    if self.vars.get(&k) != Some(&v) {
                        self.vars.insert(k, v);
                        changed = true;
                    }
                }
                if changed {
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
                if let Some(run) = self.runs.get_mut(&run_id) {
                    for (k, v) in evaluated {
                        run.locals.insert(k, v);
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
                    self.record_and_advance(run_id, "ipc".to_string(), &format!("dry: would run ipc '{rendered}'"));
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("ipc".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(run_id, ActionJobKind::Ipc { line: rendered })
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
                    self.record_and_advance(run_id, "notify".to_string(), &format!("dry: would notify '{t}'"));
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("notify".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(run_id, ActionJobKind::Notify { title: t, text: body })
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
                for a in args {
                    match self.render_tpl(run_id, a, &now_str) {
                        Ok(s) => r_args.push(s),
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    }
                }
                if dry {
                    let target = f.as_deref().unwrap_or("<command>");
                    self.record_and_advance(
                        run_id,
                        "powershell".to_string(),
                        &format!("dry: would run powershell {target}"),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("powershell".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    ActionJobKind::PowerShell {
                        file: f,
                        command: c,
                        args: r_args,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::Program { path, args } => {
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
                if dry {
                    self.record_and_advance(
                        run_id,
                        "program".to_string(),
                        &format!("dry: would run program {p}"),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("program".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    ActionJobKind::Program {
                        path: p,
                        args: r_args,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::WriteFile { path, text, append } => {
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
                        &format!("dry: would {label} {p}"),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed(label.to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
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
                timeout_ms,
            } => {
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
                if dry {
                    self.record_and_advance(
                        run_id,
                        "http".to_string(),
                        &format!("dry: would {} {u}", method.as_str()),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("http".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    ActionJobKind::Http {
                        url: u,
                        method: *method,
                        body: b,
                        timeout_ms: timeout_ms.or(step.timeout_ms),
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
                        format!("wait_for {message}"),
                        &format!("dry: would wait_for {message}"),
                    );
                    return StepControl::Continue;
                }
                let token = self.bump_token(run_id);
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForMsg {
                        token,
                        message: message.clone(),
                        where_expr: where_expr.clone(),
                    };
                }
                self.waiters.entry(message.clone()).or_default().push(run_id);
                let due = now_ms().saturating_add(*timeout_ms as i64);
                self.push_timer(due, TimerKind::WaitTimeout { run_id, token });
                StepControl::Parked
            }
            ActionDef::Call { rule, payload } => {
                let Some(&target_idx) = self.rule_index.get(rule) else {
                    return StepControl::Failed(
                        format!("call {rule}"),
                        format!("target rule not found: {rule}"),
                    );
                };
                let val = match payload {
                    Some(pt) => match self.render_payload(run_id, pt, &now_str) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed(format!("call {rule}"), e),
                    },
                    None => Value::Null,
                };
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("call {rule}"),
                        &format!("dry: would call {rule}"),
                    );
                    return StepControl::Continue;
                }
                if self.active_top_runs() >= GateLimits::MAX_RUNS {
                    return StepControl::Failed(
                        format!("call {rule}"),
                        "maximum concurrent runs reached".to_string(),
                    );
                }
                let token = self.bump_token(run_id);
                let child_id = self.start_run(
                    target_idx,
                    val,
                    format!("call:{run_id}"),
                    false,
                    Some((run_id, token)),
                );
                if self.runs.contains_key(&child_id)
                    && let Some(run) = self.runs.get_mut(&run_id)
                {
                    run.wait = WaitState::WaitingForCall { token, child_id };
                    return StepControl::Parked;
                }
                StepControl::Continue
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
                    let rt = &mut self.rules[ridx];
                    rt.last_run = None;
                    rt.last_finished = None;
                    rt.debounce_pending = None;
                    rt.debounce_token = rt.debounce_token.wrapping_add(1);
                    rt.missed_while_paused = None;
                    rt.queue.clear();
                    self.schedule_rule_next(ridx, now_ms());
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
                if !items.is_empty()
                    && !body.is_empty()
                    && let Some(run) = self.runs.get_mut(&run_id)
                {
                    let first = items[0].clone();
                    run.locals.insert(item_var.clone(), first);
                    run.stack.push(ExecFrame {
                        steps: body.clone(),
                        idx: 0,
                        attempt: 0,
                        for_each: Some(ForEachState {
                            item_var: item_var.clone(),
                            items,
                            item_idx: 0,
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
                let token = self.bump_token(run_id);
                let mut child_ids = Vec::with_capacity(branches.len());
                for b in branches {
                    if let Some(cid) = self.start_parallel_branch(run_id, token, b.clone()) {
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
                        child_ids: child_ids.clone(),
                    };
                }
                for cid in child_ids {
                    self.advance_run(cid);
                }
                if self
                    .runs
                    .get(&run_id)
                    .is_some_and(|r| matches!(r.wait, WaitState::Ready))
                {
                    StepControl::Continue
                } else {
                    StepControl::Parked
                }
            }
        }
    }

    fn dispatch_action(&mut self, run_id: u64, kind: ActionJobKind) -> StepControl {
        let token = self.bump_token(run_id);
        let (rule_name, cancel) = match self.runs.get_mut(&run_id) {
            Some(run) => {
                run.wait = WaitState::WaitingForAction(token);
                (run.rule_name.clone(), run.cancel.clone())
            }
            None => return StepControl::Parked,
        };
        let job = ActionJob {
            run_id,
            token,
            rule_name,
            cfg: self.cfg.clone(),
            cancel,
            kind,
        };
        if self.act_tx.send(job).is_err() {
            return StepControl::Failed("action".to_string(), "action pool closed".to_string());
        }
        StepControl::Parked
    }

    fn handle_action_done(&mut self, run_id: u64, token: u64, res: Result<Value, String>) {
        let valid = self.runs.get(&run_id).is_some_and(|r| {
            matches!(r.wait, WaitState::WaitingForAction(t) if t == token)
        });
        if !valid {
            return;
        }
        let step_info = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            Some((step_label(&s.action), s.id.clone()))
        });
        let Some((label, step_id)) = step_info else {
            return;
        };
        match res {
            Ok(val) => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                    if let Some(sid) = step_id {
                        run.steps_results.insert(sid, val.clone());
                    }
                    run.last_value = val;
                    run.step_records.push(StepRecord {
                        step: label,
                        result: "ok".to_string(),
                    });
                    if let Some(frame) = run.stack.last_mut() {
                        frame.idx += 1;
                        frame.attempt = 0;
                    }
                }
                self.advance_run(run_id);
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
        let Some(rule_name) = self.runs.get(&run_id).map(|r| r.rule_name.clone()) else {
            return;
        };
        self.host.log(
            GateLogLevel::Warn,
            &format!("gate run {rule_name} #{run_id} step {label} failed: {err}"),
        );
        let retry_and_fallback = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            Some((f.attempt, s.retry.clone(), s.on_error.clone()))
        });
        let Some((attempt, retry, on_error)) = retry_and_fallback else {
            self.finish_run(run_id, format!("error: {err}"), false);
            return;
        };

        if let Some(ref rt) = retry
            && attempt < rt.times
        {
            let token = self.bump_token(run_id);
            if let Some(run) = self.runs.get_mut(&run_id) {
                if let Some(frame) = run.stack.last_mut() {
                    frame.attempt += 1;
                }
                run.step_records.push(StepRecord {
                    step: label.to_string(),
                    result: format!("retry {}: {err}", attempt + 1),
                });
                run.wait = WaitState::Retrying(token);
            }
            let due = now_ms().saturating_add(rt.backoff_ms as i64);
            self.push_timer(due, TimerKind::RunRetry { run_id, token });
            return;
        }

        if !on_error.is_empty() {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.step_records.push(StepRecord {
                    step: label.to_string(),
                    result: format!("error (handled): {err}"),
                });
                run.locals.insert("error".to_string(), Value::String(err));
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
            self.advance_run(run_id);
            return;
        }

        if let Some(run) = self.runs.get_mut(&run_id) {
            run.step_records.push(StepRecord {
                step: label.to_string(),
                result: format!("error: {err}"),
            });
        }
        self.finish_run(run_id, format!("error: {err}"), false);
    }

    fn finish_run(&mut self, run_id: u64, result: String, ok: bool) {
        let Some(run) = self.runs.remove(&run_id) else {
            return;
        };
        run.cancel.store(true, Ordering::Release);
        self.cleanup_run_children(&run);

        if let Some((parent_id, parent_token)) = run.parent_parallel {
            self.on_parallel_branch_done(parent_id, parent_token, run_id, ok, result, run.step_records);
            return;
        }

        let end_ms = now_ms();
        let elapsed = end_ms.saturating_sub(run.start_ms);
        let locked_tag = if run.locked_run { " [locked]" } else { "" };
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {} #{} {} in {} ms{}",
                run.rule_name, run.run_id, result, elapsed, locked_tag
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

        let next_queued = if let Some(&ridx) = self.rule_index.get(&run.rule_name) {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(end_ms);
                rt.last_result = Some(result.clone());
            }
            rt.history.push_front(record);
            while rt.history.len() > GateLimits::HISTORY_PER_RULE {
                rt.history.pop_back();
            }
            if !run.dry && !self.paused {
                rt.queue.pop_front().map(|q| (ridx, q))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(caller_id, caller_token, ok, result, run.last_value);
        }

        if let Some((ridx, (payload, tdesc))) = next_queued {
            self.trigger_rule_after_debounce(ridx, payload, tdesc);
        }
    }

    fn on_call_child_done(
        &mut self,
        caller_id: u64,
        caller_token: u64,
        ok: bool,
        result: String,
        val: Value,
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
                if let Some(frame) = run.stack.last_mut() {
                    if let Some(step) = frame.steps.get(frame.idx)
                        && let Some(ref sid) = step.id
                    {
                        run.steps_results.insert(sid.clone(), val.clone());
                    }
                    run.last_value = val;
                    run.step_records.push(StepRecord {
                        step: "call".to_string(),
                        result: "ok".to_string(),
                    });
                    frame.idx += 1;
                    frame.attempt = 0;
                }
            }
            self.advance_run(caller_id);
        } else {
            if let Some(run) = self.runs.get_mut(&caller_id) {
                run.wait = WaitState::Ready;
            }
            self.handle_step_error(caller_id, "call", result);
        }
    }

    fn on_parallel_branch_done(
        &mut self,
        parent_id: u64,
        parent_token: u64,
        branch_id: u64,
        ok: bool,
        result: String,
        branch_steps: Vec<StepRecord>,
    ) {
        let mut finish_action: Option<(Result<(), String>, Vec<u64>)> = None;
        if let Some(parent) = self.runs.get_mut(&parent_id) {
            parent.step_records.extend(branch_steps);
            if let WaitState::WaitingForParallel {
                token,
                join,
                total,
                succeeded,
                failed,
                last_err,
                child_ids,
            } = &mut parent.wait
                && *token == parent_token
            {
                child_ids.retain(|id| *id != branch_id);
                if ok {
                    *succeeded += 1;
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
                            finish_action = Some((Ok(()), Vec::new()));
                        }
                    }
                    JoinMode::First => {
                        if ok {
                            let rem = std::mem::take(child_ids);
                            finish_action = Some((Ok(()), rem));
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
                Ok(()) => {
                    if let Some(parent) = self.runs.get_mut(&parent_id) {
                        parent.wait = WaitState::Ready;
                        parent.step_records.push(StepRecord {
                            step: "parallel".to_string(),
                            result: "ok".to_string(),
                        });
                        if let Some(frame) = parent.stack.last_mut() {
                            frame.idx += 1;
                            frame.attempt = 0;
                        }
                    }
                    self.advance_run(parent_id);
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
        let Some(run) = self.runs.remove(&run_id) else {
            return;
        };
        run.cancel.store(true, Ordering::Release);
        self.cleanup_run_children(&run);
        if run.internal {
            return;
        }
        let end_ms = now_ms();
        let elapsed = end_ms.saturating_sub(run.start_ms);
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
        if let Some(&ridx) = self.rule_index.get(&run.rule_name) {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(end_ms);
                rt.last_result = Some(reason.to_string());
            }
            rt.history.push_front(record);
            while rt.history.len() > GateLimits::HISTORY_PER_RULE {
                rt.history.pop_back();
            }
        }
        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(
                caller_id,
                caller_token,
                false,
                reason.to_string(),
                Value::Null,
            );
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
            WaitState::WaitingForCall { child_id, .. } => {
                self.cancel_run(*child_id, "cancelled: caller stopped");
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
            self.rules[ridx].queue.clear();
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
            self.cancel_run(id, "cancelled: stopped");
        }
    }

    fn mark_vars_dirty(&mut self) {
        self.vars_dirty = true;
        if !self.vars_save_scheduled {
            self.vars_save_scheduled = true;
            let due = now_ms().saturating_add(SAVE_VARS_DEBOUNCE_MS);
            self.push_timer(due, TimerKind::SaveVars);
        }
    }

    fn persist_vars(&mut self) {
        if let Ok(s) = serde_json::to_string(&self.vars) {
            self.host.save_vars(&s);
        }
        self.vars_dirty = false;
    }

    fn bump_token(&mut self, run_id: u64) -> u64 {
        if let Some(run) = self.runs.get_mut(&run_id) {
            run.token = run.token.wrapping_add(1);
            run.token
        } else {
            0
        }
    }

    fn record_and_advance(&mut self, run_id: u64, step: String, result: &str) {
        if let Some(run) = self.runs.get_mut(&run_id) {
            run.step_records.push(StepRecord {
                step,
                result: result.to_string(),
            });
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
                last_run: rt.last_run,
                last_result: rt.last_result.clone(),
                running,
                locked_run: rt.locked_run,
            });
            history.insert(rt.def.name.clone(), rt.history.iter().cloned().collect());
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
        ActionDef::WaitFor { message, .. } => format!("wait_for {message}"),
        ActionDef::Call { rule, .. } => format!("call {rule}"),
        ActionDef::Stop { rule } => format!("stop {rule}"),
        ActionDef::Reset { rule } => format!("reset {rule}"),
        ActionDef::ForEach { .. } => "for_each".to_string(),
        ActionDef::Parallel { .. } => "parallel".to_string(),
    }
}

fn event_matches(ev: &GateEvent, kind: &TriggerKind) -> bool {
    match (ev, kind) {
        (
            GateEvent::Capture {
                kind: ckind,
                app,
                title,
                text,
                ..
            },
            TriggerKind::Capture {
                app: want_app,
                title_contains,
                text_contains,
                kind: want_kind,
            },
        ) => {
            if let Some(pat) = want_app
                && !glob_match(pat, app, true)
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
                && !glob_match(pat, app, true)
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
            if let Some(b) = below
                && !percent.is_some_and(|p| p < *b)
            {
                return false;
            }
            true
        }
        (GateEvent::Started, TriggerKind::Started) => true,
        (GateEvent::Message { name, .. }, TriggerKind::Message(want)) => name == want,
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
        } => json!({
            "id": id,
            "ts": ts,
            "kind": kind,
            "app": app,
            "title": title,
            "text": text,
        }),
        GateEvent::AppSwitch { app, title } => json!({
            "app": app,
            "title": title,
        }),
        GateEvent::Power {
            on_battery,
            percent,
        } => json!({
            "on_battery": on_battery,
            "percent": percent,
        }),
        GateEvent::Message { payload, .. } => payload.clone(),
        _ => Value::Null,
    }
}

fn event_trigger_desc(ev: &GateEvent) -> String {
    match ev {
        GateEvent::Capture { app, .. } => format!("capture:{app}"),
        GateEvent::AppSwitch { app, .. } => format!("app_switch:{app}"),
        GateEvent::Idle => "idle".to_string(),
        GateEvent::Active => "active".to_string(),
        GateEvent::Locked => "locked".to_string(),
        GateEvent::Unlocked => "unlocked".to_string(),
        GateEvent::Paused => "paused".to_string(),
        GateEvent::Resumed => "resumed".to_string(),
        GateEvent::Power { .. } => "power".to_string(),
        GateEvent::Started => "started".to_string(),
        GateEvent::Message { name, .. } => format!("message:{name}"),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}
