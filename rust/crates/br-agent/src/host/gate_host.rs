// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate runtime in the agent: engine start/stop, guarded rules file, watcher, events, `gate` verb.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::gate_names::{GATE_RULE_NAME_ERROR, gate_rule_name_ok};
use br_contracts::edition::is_on;
use br_contracts::{CaptureMeta, DataPaths, Edition, PrivacySettings, PurgeNotice, Settings};
use br_core::{
    AgentError, ClientSession, CoreHost, GateCall, GateGuard, GateSource, GateStartOutcome,
    PipeKind,
};
use br_core::cancel::CancelToken;
use br_core::integration_secrets::IntegrationSecrets;
use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

use super::gate::engine::{HeldDrop, MessageOrigin};
use super::gate::model::refused_verb;
use super::gate::shots::{self, ReplyOutcome, ShotDest, ShotImage, ShotRequest};
use super::gate::{
    GateConfig, GateEngine, GateEvent, GateHost, GateLogLevel, RuleSet,
};
use crate::guardrails::{GuardSnapshot, GuardrailPolicy, WindowInfo};
use crate::native::{idle_milliseconds, to_wide_z};
use crate::privacy::{RedactionOptions, Redactor};
use crate::util::AgentLog;

const VARS_META_KEY: &str = br_core::GATE_VARS_META_KEY;
const IDLE_AFTER_MS: i64 = 5 * 60 * 1000;
const MAX_RULES_BYTES: usize = 1024 * 1024;
const IPC_VERBS: [&str; 12] = [
    "ping", "version", "status", "search", "latest", "get", "pauses",
    "pause", "resume", "lock", "replay", "gpu",
];
const ERR_PRESENCE: &str = br_core::ERR_GATE_PRESENCE;
const ERR_LOCKED: &str = "Store is locked.";
const ERR_NOT_OPEN: &str = "Store is not open.";
const ERR_NOT_RUNNING: &str = "Recall Gate is not running.";
pub const ERR_GATE_OFF: &str = "Recall Gate is off.";

pub type NotifyFn = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type PublicFn = Arc<dyn Fn(&str) + Send + Sync>;
type PublicSink = Arc<Mutex<Option<PublicFn>>>;

const MAX_WAITING_CAPTURES: usize = 1_000;
const FILE_POLL: Duration = Duration::from_secs(2);
const FILE_MAX: usize = 20_000;
const FILE_SLOW: Duration = Duration::from_secs(1);
const FILE_RETRY: Duration = Duration::from_secs(60);
const WATCH_STOP_WAIT: Duration = Duration::from_secs(2);

pub type ShotTakeFn = Arc<dyn Fn(&str, &ShotRequest, &std::sync::atomic::AtomicBool) -> Result<ShotImage, String> + Send + Sync>;
pub type ShotConfirmFn = Arc<dyn Fn(&str, &ShotDest, &ShotImage, &std::sync::atomic::AtomicBool) -> Result<bool, String> + Send + Sync>;

#[derive(Clone)]
pub struct ShotHooks {
    pub take: ShotTakeFn,
    pub confirm: ShotConfirmFn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaitReason {
    #[default]
    None,
    TimedRelock,
    UserLock,
    Panic,
    Passphrase,
}

struct Bridge {
    core: Arc<CoreHost>,
    notify: NotifyFn,
    missed: Arc<dyn Fn(&str) + Send + Sync>,
    public: PublicSink,
    shots: ShotHooks,
    program_ran: Arc<std::sync::atomic::AtomicBool>,
}

impl GateHost for Bridge {
    fn changelog_banner(&self) -> Option<ShotImage> {
        crate::host::update_news::banner()
    }

    fn program_starts(&self) {
        self.program_ran.store(true, std::sync::atomic::Ordering::Release);
    }

    fn ipc(&self, rule: &str, line: &str, relock_ok: bool, outside: bool, started_by: Option<(String, i64)>) -> Result<String, String> {
        let verb = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if let Some(why) = refused_verb(&verb) {
            return Err(why.to_string());
        }
        if !IPC_VERBS.contains(&verb.as_str()) {
            return Err(format!("Recall Gate can't run '{verb}'."));
        }
        if verb == "replay" {
            let sub = line.split_whitespace().nth(1).unwrap_or("").to_ascii_lowercase();
            if sub != "save" {
                return Err("Recall Gate can only run 'replay save'.".to_string());
            }
        }
        let Some(processor) = self.core.processor() else {
            return Err("BetterRecall is starting.".to_string());
        };
        let mut session =
            ClientSession::new(PipeKind::Public, std::process::id() as i32, format!("Recall Gate: {rule}"));
        session.set_internal();
        session.set_relock_ok(relock_ok || processor.ui_unlocked());
        session.set_own_rule(!outside);
        session.set_latest_from(started_by);
        let reply = processor.handle(&mut session, &pause_seconds(line), &CancelToken::none());
        if reply.stream.is_some() || reply.subscribe != br_core::Subscription::None {
            return Err(format!("Recall Gate can't run '{verb}'."));
        }
        match br_contracts::framing::Envelope::parse(&reply.line) {
            Ok((true, data, _)) => Ok(data.map(|d| d.to_string()).unwrap_or_else(|| "null".to_string())),
            Ok((false, _, err)) => Err(err.unwrap_or_else(|| "error".to_string())),
            Err(_) => Err("bad reply".to_string()),
        }
    }

    fn notify(&self, title: &str, text: &str) {
        (self.notify)(title, text);
    }

    fn log(&self, level: GateLogLevel, line: &str) {
        match level {
            GateLogLevel::Info => AgentLog::info(line),
            GateLogLevel::Warn => AgentLog::warn(line),
            GateLogLevel::Error => AgentLog::error(line),
        }
    }

    fn missed_while_paused(&self, rule: &str) {
        (self.missed)(rule);
    }

    fn public_event(&self, line: &str) {
        let sink = self.public.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(f) = sink {
            f(line);
        }
    }

    fn audit(&self, verb: &str, ok: bool) {
        audit_integration(&self.core, verb, ok);
    }

    fn save_vars(&self, vars_json: &str) -> bool {
        let Some(st) = self.core.store() else {
            return false;
        };
        if let Err(e) = st.set_meta(VARS_META_KEY, Some(vars_json)) {
            AgentLog::warn_err("recall gate vars save failed", &e.to_string());
            return false;
        }
        true
    }

    fn screenshot(&self, rule: &str, req: &ShotRequest, cancel: &std::sync::atomic::AtomicBool) -> Result<ShotImage, String> {
        (self.shots.take)(rule, req, cancel)
    }

    fn confirm_shot(&self, rule: &str, dest: &ShotDest, img: &ShotImage, cancel: &std::sync::atomic::AtomicBool) -> Result<bool, String> {
        (self.shots.confirm)(rule, dest, img, cancel)
    }

    fn shot_audit(&self, rule: &str, dest: &ShotDest, bytes: usize, outcome: &str) {
        let Some(st) = self.core.store() else {
            return;
        };
        let target: String = dest
            .target()
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        let verb = format!("gate screenshot {} {target} ({outcome})", dest.kind());
        let _ = st.append_audit(&br_contracts::AuditEntry {
            ts: chrono::Utc::now(),
            pipe: "gate".to_string(),
            client_pid: std::process::id() as i32,
            client_image: format!("rule:{rule}"),
            verb,
            result_count: bytes.min(i32::MAX as usize) as i32,
            query_sha256: String::new(),
        });
    }
}

fn pause_seconds(line: &str) -> std::borrow::Cow<'_, str> {
    match line.split_whitespace().collect::<Vec<_>>()[..] {
        [verb, time] if verb.eq_ignore_ascii_case("pause") && !time.bytes().all(|b| b.is_ascii_digit()) => {
            super::gate::schedule::parse_duration_ms(time)
                .map_or(line.into(), |ms| format!("pause {}", ms.div_ceil(1000)).into())
        }
        _ => line.into(),
    }
}

fn audit_integration(core: &CoreHost, verb: &str, ok: bool) {
    let Some(st) = core.store() else { return };
    if let Err(e) = st.append_audit(&br_contracts::AuditEntry {
        ts: chrono::Utc::now(),
        pipe: "integration".to_string(),
        client_pid: std::process::id() as i32,
        client_image: String::new(),
        verb: verb.chars().take(200).collect(),
        result_count: i32::from(ok),
        query_sha256: String::new(),
    }) {
        AgentLog::warn_err("audit append for integration failed", &e.to_string());
    }
}

struct DirWatcher {
    stop: HANDLE,
    wake: HANDLE,
    thread: Option<thread::JoinHandle<()>>,
}

// SAFETY: the stop and wake event handles are only signalled and closed; event handles may be used from any thread.
unsafe impl Send for DirWatcher {}

impl DirWatcher {
    fn start(dir: &Path, on_change: impl Fn() + Send + 'static, on_wake: impl Fn() + Send + 'static) -> Option<DirWatcher> {
        if let Err(e) = std::fs::create_dir_all(dir) {
            AgentLog::warn_err("recall gate folder create failed", &e.to_string());
            return None;
        }
        // SAFETY: anonymous manual-reset event, no security attributes; handle owned by DirWatcher.
        let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
        // SAFETY: anonymous auto-reset event, no security attributes; handle owned by DirWatcher.
        let Ok(wake) = (unsafe { CreateEventW(None, false, false, PCWSTR::null()) }) else {
            // SAFETY: stop is a valid event handle created above.
            unsafe {
                let _ = CloseHandle(stop);
            }
            return None;
        };
        let wide = to_wide_z(&dir.to_string_lossy());
        // SAFETY: wide is a NUL-terminated path buffer alive for the call; the returned handle is closed by the thread.
        let change = unsafe {
            FindFirstChangeNotificationW(
                PCWSTR(wide.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE,
            )
        };
        let change = match change {
            Ok(h) if !h.is_invalid() => h,
            _ => {
                // SAFETY: stop and wake are valid event handles created above.
                unsafe {
                    let _ = CloseHandle(stop);
                    let _ = CloseHandle(wake);
                }
                AgentLog::warn("recall gate folder watch failed");
                return None;
            }
        };
        let stop_raw = stop.0 as usize;
        let wake_raw = wake.0 as usize;
        let change_raw = change.0 as usize;
        let thread = thread::Builder::new()
            .name("BetterRecall.RecallGateWatch".to_string())
            .spawn(move || {
                let stop = HANDLE(stop_raw as *mut _);
                let wake = HANDLE(wake_raw as *mut _);
                let change = HANDLE(change_raw as *mut _);
                let handles = [stop, wake, change];
                let mut live = handles.len();
                loop {
                    // SAFETY: all handles stay valid until this thread exits (stop and wake are closed only after join).
                    let w = unsafe { WaitForMultipleObjects(&handles[..live], false, u32::MAX) };
                    if w == WAIT_OBJECT_0 {
                        break;
                    }
                    if w.0 == WAIT_OBJECT_0.0 + 1 {
                        on_wake();
                    } else if w.0 == WAIT_OBJECT_0.0 + 2 {
                        thread::sleep(Duration::from_millis(200));
                        on_change();
                        // SAFETY: change is the live notification handle owned by this thread.
                        if unsafe { FindNextChangeNotification(change) }.is_err() {
                            AgentLog::warn("recall gate folder watch ended, file triggers keep running");
                            live -= 1;
                        }
                    } else if w != WAIT_TIMEOUT {
                        break;
                    }
                }
                // SAFETY: change is owned by this thread and closed exactly once here.
                unsafe {
                    let _ = FindCloseChangeNotification(change);
                }
            })
            .ok();
        Some(DirWatcher { stop, wake, thread })
    }

    fn wake(&self) {
        // SAFETY: wake is a valid event handle owned by self.
        unsafe {
            let _ = SetEvent(self.wake);
        }
    }

    fn stop(mut self) {
        // SAFETY: stop is a valid event handle owned by self.
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            // LOCK: a network folder that does not answer can hold the thread; it keeps the handles and ends on its own.
            if !crate::util::join_within(t, WATCH_STOP_WAIT) {
                AgentLog::warn("recall gate folder watch is still busy, not waiting");
                return;
            }
        }
        // SAFETY: the watcher thread has exited, so nothing else uses the handles.
        unsafe {
            let _ = CloseHandle(self.stop);
            let _ = CloseHandle(self.wake);
        }
    }
}

#[derive(Default)]
struct Inner {
    engine: Option<GateEngine>,
    rules: Option<RuleSet>,
    watcher: Option<DirWatcher>,
    edits: HashMap<String, PathBuf>,
    edit_bases: HashMap<String, String>,
    reviewed: HashMap<PathBuf, String>,
    idle: bool,
    lock_state: Option<(bool, bool, bool)>,
    told_passphrase: bool,
    wait_reason: WaitReason,
    told_missed: bool,
    told_unlock: bool,
    ever_allowed: bool,
    purged: bool,
    loaded: bool,
    enabled: bool,
    procs: crate::host::gate::proc_watch::ProcWatch,
    files: FileWatch,
    ha: Option<crate::host::gate::ha_watch::HaWatch>,
    models_seen: Option<ModelsSeen>,
    ignore_until: i64,
    purges: u64,
    waiting: std::collections::VecDeque<WaitingCapture>,
    told_waiting_full: bool,
}

struct WaitingCapture {
    meta: CaptureMeta,
    entities: Vec<String>,
    rules: Vec<(String, String)>,
}

fn capture_gate_event(m: &CaptureMeta, entities: Vec<String>, text: Option<String>) -> GateEvent {
    GateEvent::Capture {
        id: m.id.clone(),
        ts: m.ts.timestamp_millis(),
        kind: format!("{:?}", m.kind).to_ascii_lowercase(),
        app: m.app.clone(),
        title: Some(m.title.clone()),
        text,
        entities,
    }
}

type ModelsSeen = (u64, std::collections::BTreeMap<String, (String, i64)>);

#[derive(Default)]
struct FileWatch {
    last: Option<Instant>,
    seen: HashMap<String, FileList>,
    refused: HashMap<String, ScanError>,
    retry_at: HashMap<String, Instant>,
}

type FileList = HashMap<String, (u64, u64)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanError {
    NoAccess,
    TooMany,
}

pub struct GateRuntime {
    core: Arc<CoreHost>,
    notify: NotifyFn,
    public: PublicSink,
    shots: ShotHooks,
    inner: Mutex<Inner>,
    // PRIVACY: a started program can outlive its rule and Recall Gate, so it counts for the no-network guarantee until BetterRecall ends.
    program_ran: Arc<std::sync::atomic::AtomicBool>,
    // LOCK: held from reading the rules to saving them, and while the watcher compares the file; always taken before `inner`, never while `inner` is held.
    rules_file: Mutex<()>,
    // LOCK: held while an engine starts from the saved variables or stops and saves them, and while a delete clears them, so no engine brings deleted ones back; taken after `rules_file` and before `inner`.
    vars_gate: Mutex<()>,
    me: Mutex<Weak<GateRuntime>>,
}

impl GateRuntime {
    pub fn new(core: Arc<CoreHost>, notify: NotifyFn, shots: ShotHooks) -> Arc<Self> {
        let rt = Arc::new(Self {
            core,
            notify,
            public: Arc::new(Mutex::new(None)),
            shots,
            program_ran: Arc::default(),
            inner: Mutex::new(Inner::default()),
            rules_file: Mutex::new(()),
            vars_gate: Mutex::new(()),
            me: Mutex::new(Weak::new()),
        });
        *rt.me.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&rt);
        rt
    }

    fn home(&self) -> PathBuf {
        self.core.home().to_path_buf()
    }

    pub fn set_public_sink(&self, f: Option<PublicFn>) {
        *self.public.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    // PRIVACY: rules pause first, so nothing starts between the drop and the next tick; captures from before the panic that arrive late are ignored.
    pub fn on_panic(&self) {
        crate::host::gate_signals::clear();
        let default_wl = self.core.settings().current().ipc.work_while_locked;
        {
            let mut g = self.lock();
            g.ignore_until = chrono::Utc::now().timestamp_millis();
            g.waiting.clear();
            if let Some(engine) = &g.engine {
                engine.set_paused(true, true, default_wl);
                engine.drop_held(HeldDrop::Panic);
            }
        }
        self.update_lock(true, true, default_wl);
    }

    pub fn on_purged(&self, n: &PurgeNotice) {
        let _vars = self.vars_gate();
        let engine = {
            let mut g = self.lock();
            g.purges += 1;
            let (from, to) = (n.from, n.to);
            g.waiting.retain(|w| {
                let in_window = matches!((from, to), (Some(f), Some(t)) if w.meta.ts >= f && w.meta.ts <= t);
                !in_window && !n.ids.contains(&w.meta.id)
            });
            g.engine.clone()
        };
        if let Some(engine) = engine {
            engine.drop_held(HeldDrop::Purge {
                ids: n.ids.iter().cloned().collect(),
                from: n.from.map(|t| t.timestamp_millis()),
                to: n.to.map(|t| t.timestamp_millis()),
                by_user: n.by_user(),
            });
        } else if n.by_user()
            && let Some(st) = self.core.store()
            && let Err(e) = st.set_meta(VARS_META_KEY, None)
        {
            AgentLog::warn_err("recall gate vars clear failed", &e.to_string());
        }
    }

    fn vars_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.vars_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn rules_file(&self) -> std::sync::MutexGuard<'_, ()> {
        self.rules_file.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn config(&self, s: &Settings) -> GateConfig {
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        let write_folders = s
            .gate
            .write_folders
            .iter()
            .filter_map(|f| expand_write_folder(f, &profile))
            .collect();
        GateConfig {
            write_folders,
            allow_hosts: s.gate.allow_hosts.clone(),
            http_out: s.integrations.http,
            webhooks_out: s.integrations.webhooks,
            home_assistant: s.integrations.home_assistant,
            home_assistant_url: s.integrations.home_assistant_url.clone(),
            data_home: self.home(),
            protect_system: s.gate.protect_system,
            screenshots_out: s.gate.screenshots_out,
        }
    }

    fn spawn_engine(&self, store: &Arc<br_core::EncryptedStore>, rules: Option<&RuleSet>) -> GateEngine {
        let vars = store.get_meta(VARS_META_KEY).ok().flatten();
        let me_missed = self.me.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let bridge = Arc::new(Bridge {
            core: self.core.clone(),
            notify: self.notify.clone(),
            program_ran: self.program_ran.clone(),
            missed: Arc::new(move |_rule: &str| {
                if let Some(rt) = me_missed.upgrade() {
                    rt.on_missed();
                }
            }),
            public: self.public.clone(),
            shots: self.shots.clone(),
        });
        let settings = self.core.settings().current();
        let engine = GateEngine::start(bridge, self.config(&settings), vars.as_deref());
        if let Some(set) = rules {
            engine.load(set.clone());
        }
        engine
    }

    fn attach_engine(&self, g: &mut Inner, engine: GateEngine) {
        // LOCK: lock state is unknown until the first gate tick, so started rules see a locked store until then.
        let default_wl = self.core.settings().current().ipc.work_while_locked;
        let (paused, locked, default_wl) = g.lock_state.unwrap_or((false, true, default_wl));
        engine.set_paused(paused, locked, default_wl);
        engine.event(GateEvent::Started);
        g.engine = Some(engine);
    }

    pub fn set_enabled(&self, on: bool) {
        let (loaded, has_engine) = {
            let mut g = self.lock();
            if g.enabled == on {
                return;
            }
            g.enabled = on;
            (g.loaded, g.engine.is_some())
        };
        if !on {
            self.reset_watch();
            let vars = self.vars_gate();
            let engine = {
                let mut g = self.lock();
                g.waiting.clear();
                g.engine.take()
            };
            if let Some(e) = engine {
                e.shutdown();
                drop(vars);
                AgentLog::info("recall gate turned off, rules stopped");
            }
            super::gate::integrations::clear_all_alerts();
            return;
        }
        if !loaded || has_engine {
            return;
        }
        let Some(store) = self.core.store() else {
            return;
        };
        let rules = self.lock().rules.clone();
        let _vars = self.vars_gate();
        let engine = self.spawn_engine(&store, rules.as_ref());
        let mut g = self.lock();
        if g.engine.is_some() || !g.enabled || !g.loaded {
            drop(g);
            engine.shutdown();
            return;
        }
        self.attach_engine(&mut g, engine);
        AgentLog::info("recall gate turned on");
    }

    pub fn start(&self) {
        if self.lock().loaded {
            return;
        }
        let home = self.home();
        let file = self.rules_file();
        let Some(store) = self.core.store() else {
            return;
        };
        let outcome = GateGuard::check_at_start(&home, self.core.keys(), Some(&store));
        let text = match outcome {
            GateStartOutcome::Empty => None,
            GateStartOutcome::Trusted(t) => Some(t),
            GateStartOutcome::Restored { text, .. } => {
                (self.notify)(
                    "Recall Gate",
                    "The rules file was changed while BetterRecall was off. The last saved rules were restored.",
                );
                Some(text)
            }
            GateStartOutcome::Untrusted { .. } => {
                (self.notify)(
                    "Recall Gate",
                    "A rules file BetterRecall did not save was set aside. Review it in Settings > Recall Gate.",
                );
                None
            }
        };
        let rules = match text.as_deref().map(RuleSet::parse_saved) {
            Some(Ok((set, ignored))) => {
                for e in ignored.iter().take(20) {
                    AgentLog::warn(&format!("recall gate: saved rules, line {}: a key is ignored", e.line.unwrap_or(0)));
                }
                Some(set)
            }
            Some(Err(errs)) => {
                AgentLog::warn(&format!("recall gate: saved rules invalid ({} errors), none loaded", errs.len()));
                None
            }
            None => None,
        };
        let vars = self.vars_gate();
        let engine = self.lock().enabled.then(|| self.spawn_engine(&store, rules.as_ref()));
        let me = self.me.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let me_scan = me.clone();
        let watcher = DirWatcher::start(
            &DataPaths::gate_dir(&home),
            move || {
                if let Some(rt) = me.upgrade() {
                    rt.check_rules_file();
                }
            },
            move || {
                if let Some(rt) = me_scan.upgrade() {
                    rt.file_scan();
                }
            },
        );
        let mut g = self.lock();
        if g.loaded {
            drop(g);
            drop(file);
            if let Some(w) = watcher {
                w.stop();
            }
            if let Some(e) = engine {
                e.shutdown();
            }
            return;
        }
        let running = engine.is_some();
        if let Some(engine) = engine {
            self.attach_engine(&mut g, engine);
        }
        g.loaded = true;
        g.rules = rules;
        g.watcher = watcher;
        AgentLog::info(&format!(
            "recall gate {}, {} rules",
            if running { "started" } else { "loaded while off" },
            g.rules.as_ref().map(|r| r.rule_names().len()).unwrap_or(0)
        ));
        drop(g);
        drop(vars);
        drop(file);
        self.clear_unused_integration_alerts();
    }

    pub fn cancel_shots(&self) {
        shots::cancel_all();
        if let Some(engine) = self.lock().engine.clone() {
            engine.cancel_shots();
        }
    }

    pub fn stop(&self) {
        shots::cancel_all();
        crate::host::gate_signals::set_wanted(0);
        crate::host::gate_signals::clear();
        let vars = self.vars_gate();
        let (engine, watcher, edits) = {
            let mut g = self.lock();
            g.loaded = false;
            g.waiting.clear();
            if let Some(ha) = g.ha.take() {
                ha.stop();
            }
            (g.engine.take(), g.watcher.take(), std::mem::take(&mut g.edits))
        };
        if let Some(e) = engine {
            e.shutdown();
        }
        drop(vars);
        if let Some(w) = watcher {
            w.stop();
        }
        super::gate::integrations::clear_all_alerts();
        for (_, p) in edits {
            let _ = std::fs::remove_file(p);
        }
    }

    // PRIVACY: the store is already gone here, so once `rules_file` is free no later save, repair or start finds one; what an earlier one wrote is deleted after this returns.
    pub fn on_purge_all(&self) {
        self.stop();
        let file = self.rules_file();
        let mut g = self.lock();
        g.rules = None;
        g.purged = true;
        drop(g);
        drop(file);
        self.stop();
        AgentLog::info("recall gate: rules cleared after purge all");
    }

    pub fn restart_after_purge(&self) {
        if !self.lock().purged || self.core.store().is_none() {
            return;
        }
        self.start();
        let mut g = self.lock();
        if g.loaded {
            g.purged = false;
        }
    }

    pub fn check_rules_file(&self) {
        let home = self.home();
        let path = DataPaths::gate_rules_file(&home);
        let file = self.rules_file();
        let bytes = std::fs::read(&path).unwrap_or_default();
        let has_rules = self.lock().rules.is_some();
        if GateGuard::is_own_write(&home, &bytes) || (!has_rules && !path.exists()) {
            return;
        }
        let Some(store) = self.core.store() else {
            return;
        };
        let restored = GateGuard::restore_last_good(&home, self.core.keys(), Some(&store));
        drop(file);
        match restored {
            Ok(None) => {
                AgentLog::warn("recall gate: rules file changed outside BetterRecall; set aside");
                (self.notify)(
                    "Recall Gate",
                    "The rules file was changed outside BetterRecall. It was set aside and not loaded.",
                );
            }
            Ok(Some(_)) => {
                AgentLog::warn("recall gate: rules file changed outside BetterRecall; restored");
                (self.notify)(
                    "Recall Gate",
                    "The rules file was changed outside BetterRecall. The change was undone and your rules keep running.",
                );
            }
            Err(e) => AgentLog::warn_err("recall gate restore failed", &e.to_string()),
        }
    }

    pub fn event(&self, e: GateEvent) {
        if let Some(engine) = &self.lock().engine {
            engine.event(e);
        }
    }

    // PRIVACY: with the sensitive-image filter on, a rule that uses screen text runs only once the capture passed the check and is visible; until then only its id and details wait here, never its text.
    pub fn capture_event(&self, m: &CaptureMeta) {
        let entities = crate::host::gate_signals::take_entities(m.ts.timestamp_millis(), m.monitor);
        let filter_on = self.core.settings().current().privacy.nsfw_filter;
        let split = |g: &Inner| g.rules.as_ref().map(|r| r.split_capture_rules(filter_on)).unwrap_or_default();
        let waits = {
            let mut g = self.lock();
            if g.engine.is_none() || m.ts.timestamp_millis() <= g.ignore_until {
                return;
            }
            let rules = split(&g).0;
            let waits = !rules.is_empty();
            if waits {
                if g.waiting.len() >= MAX_WAITING_CAPTURES {
                    g.waiting.pop_front();
                    if !std::mem::replace(&mut g.told_waiting_full, true) {
                        AgentLog::warn("recall gate: too many captures wait to be indexed, rules that wait for them miss the oldest");
                    }
                }
                g.waiting.push_back(WaitingCapture { meta: m.clone(), entities: entities.clone(), rules });
            }
            waits
        };
        // PRIVACY: a capture that is gone reaches no rule, and a purge during the read makes it read again; the text stays out of logs.
        loop {
            let purges = self.lock().purges;
            let text = match self.core.store() {
                Some(s) if filter_on => match s.capture_visible(&m.id) {
                    Ok(None) => {
                        self.lock().waiting.retain(|w| w.meta.id != m.id);
                        return;
                    }
                    _ => None,
                },
                Some(s) if self.lock().rules.as_ref().is_some_and(|r| r.has_capture_rules()) => match s.get_stored_text(&m.id) {
                    Ok(None) => {
                        self.lock().waiting.retain(|w| w.meta.id != m.id);
                        return;
                    }
                    Ok(Some(t)) => Some(t).filter(|t| !t.is_empty()),
                    Err(_) => None,
                },
                _ => None,
            };
            let g = self.lock();
            if g.purges != purges {
                continue;
            }
            if m.ts.timestamp_millis() <= g.ignore_until {
                return;
            }
            let Some(engine) = &g.engine else { return };
            let event = capture_gate_event(m, entities, text);
            engine.event_for(event, split(&g).1);
            break;
        }
        // LOCK: indexing may have finished before the capture was put on the list, so it is looked at once here.
        if waits {
            self.capture_checked(&m.id);
        }
    }

    pub fn capture_checked(&self, id: &str) {
        loop {
            let purges = {
                let g = self.lock();
                if !g.waiting.iter().any(|w| w.meta.id == id) {
                    return;
                }
                g.purges
            };
            let Some(store) = self.core.store() else { return };
            let text = match store.capture_visible(id) {
                Ok(Some(None)) | Err(_) => return,
                Ok(Some(Some(true))) => store.get_stored_text(id).ok().flatten(),
                Ok(None | Some(Some(false))) => None,
            };
            let mut g = self.lock();
            if g.purges != purges {
                continue;
            }
            let Some(w) = g.waiting.iter().position(|w| w.meta.id == id).and_then(|i| g.waiting.remove(i)) else {
                return;
            };
            if g.waiting.len() < MAX_WAITING_CAPTURES / 2 {
                g.told_waiting_full = false;
            }
            if let (Some(text), Some(engine)) = (text, &g.engine) {
                let names = w.rules.into_iter().map(|(name, _)| name).collect();
                engine.event_for(capture_gate_event(&w.meta, w.entities, Some(text).filter(|t| !t.is_empty())), names);
            }
            return;
        }
    }

    pub fn set_wait_reason(&self, reason: WaitReason) {
        let mut g = self.lock();
        if g.wait_reason != reason {
            g.wait_reason = reason;
            g.told_missed = false;
        }
    }

    fn on_missed(&self) {
        let mut g = self.lock();
        if g.told_missed {
            return;
        }
        let message = match g.wait_reason {
            WaitReason::TimedRelock => Some(
                "A Recall Gate rule couldn't run because BetterRecall locked itself. It runs once you unlock. To keep rules running, turn on \"Keep scripts, MCP and Recall Gate working while BetterRecall locks itself\" in Settings.",
            ),
            WaitReason::UserLock => Some(
                "A Recall Gate rule couldn't run because BetterRecall is locked. It runs once you unlock.",
            ),
            _ => None,
        };
        let Some(m) = message else {
            return;
        };
        g.told_missed = true;
        drop(g);
        AgentLog::info("recall gate: rule held while locked");
        (self.notify)("Recall Gate", m);
    }

    pub fn update_lock(&self, paused: bool, locked: bool, default_while_locked: bool) {
        shots::set_locked(locked);
        let mut g = self.lock();
        if !paused {
            g.ignore_until = 0;
        }
        let prev = g.lock_state.replace((paused, locked, default_while_locked));
        if prev == Some((paused, locked, default_while_locked)) {
            return;
        }
        if let Some(engine) = &g.engine {
            engine.set_paused(paused, locked, default_while_locked);
            match prev {
                Some((_, was_locked, _)) if was_locked != locked => {
                    engine.event(if locked { GateEvent::Locked } else { GateEvent::Unlocked });
                }
                None if locked => engine.event(GateEvent::Locked),
                _ => {}
            }
        }
    }

    pub fn wait_check(&self, store_open: bool, needs_passphrase: bool, allowed: bool, user_locked: bool) {
        let mut g = self.lock();
        if allowed {
            g.ever_allowed = true;
        }
        let has_rules = if store_open {
            g.rules.as_ref().is_some_and(|r| !r.rule_names().is_empty())
        } else {
            DataPaths::gate_rules_file(&self.home()).exists()
        };
        if !has_rules {
            return;
        }
        let message = if !store_open && needs_passphrase && !g.told_passphrase {
            g.told_passphrase = true;
            Some("Your Recall Gate rules are waiting. Open BetterRecall and enter your passphrase to start them.")
        } else if store_open && !allowed && !user_locked && !g.ever_allowed && !g.told_unlock {
            g.told_unlock = true;
            Some("Your Recall Gate rules are waiting. Unlock BetterRecall to start them.")
        } else {
            None
        };
        drop(g);
        if let Some(m) = message {
            AgentLog::info("recall gate: rules waiting for unlock");
            (self.notify)("Recall Gate", m);
        }
    }

    pub fn pause_changed(&self, paused: bool) {
        self.event(if paused { GateEvent::Paused } else { GateEvent::Resumed });
    }

    pub fn process_tick(&self) {
        let mut g = self.lock();
        let wanted = g.engine.is_some() && g.rules.as_ref().is_some_and(|r| r.has_process_rules());
        if !wanted {
            g.procs.reset();
            return;
        }
        let changes = g.procs.tick();
        if let Some(engine) = &g.engine {
            for c in changes {
                engine.event(GateEvent::AppProcess { exit: c.exit, path: c.path, pid: c.pid });
            }
        }
    }

    pub fn reset_watch(&self) {
        crate::host::gate_signals::set_wanted(0);
        crate::host::gate_signals::clear();
        let mut g = self.lock();
        g.models_seen = None;
        g.procs.reset();
        if let Some(ha) = g.ha.take() {
            ha.stop();
        }
        g.files = FileWatch::default();
    }

    pub fn file_tick(&self) {
        let mut g = self.lock();
        let wanted = g.engine.is_some() && g.rules.as_ref().is_some_and(|r| !r.file_folders().is_empty());
        if !wanted {
            g.files = FileWatch::default();
            return;
        }
        if g.files.last.is_some_and(|t| t.elapsed() < FILE_POLL) {
            return;
        }
        g.files.last = Some(Instant::now());
        if let Some(w) = &g.watcher {
            w.wake();
        }
    }

    // LOCK: runs on the RecallGateWatch thread and never holds `inner` while it reads folders, so a slow network folder cannot stall lock or pause.
    fn file_scan(&self) {
        let folders: Vec<String> = {
            let mut g = self.lock();
            let g = &mut *g;
            let now = Instant::now();
            let (Some(_), Some(r)) = (&g.engine, &g.rules) else { return };
            let used = r.file_folders();
            g.files.seen.retain(|f, _| used.contains(f));
            used.into_iter()
                .filter(|f| g.files.retry_at.get(f).is_none_or(|t| *t <= now))
                .collect()
        };
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        let s = self.core.settings().current();
        let allowed: Vec<PathBuf> = s
            .gate
            .write_folders
            .iter()
            .chain(s.gate.watch_folders.iter())
            .filter_map(|f| expand_write_folder(f, &profile))
            .collect();
        for folder in folders {
            let started = Instant::now();
            let dir = expand_write_folder(&folder, &profile).unwrap_or_default();
            let res = scan_folder(&dir, &allowed, FILE_MAX);
            let slow = started.elapsed() > FILE_SLOW;
            let mut g = self.lock();
            let g = &mut *g;
            let (Some(engine), Some(rules)) = (&g.engine, &g.rules) else {
                return;
            };
            if !rules.file_folders().contains(&folder) {
                continue;
            }
            match res {
                Ok(now) => {
                    g.files.refused.remove(&folder);
                    g.files.retry_at.remove(&folder);
                    if let Some(before) = g.files.seen.get(&folder) {
                        for e in file_events(&folder, &dir, before, &now) {
                            engine.event(e);
                        }
                    }
                    g.files.seen.insert(folder, now);
                }
                Err(why) => {
                    if why == ScanError::TooMany {
                        g.files.seen.remove(&folder);
                    }
                    if slow {
                        g.files.retry_at.insert(folder.clone(), Instant::now() + FILE_RETRY);
                    }
                    if g.files.refused.insert(folder, why) != Some(why) {
                        AgentLog::warn(match why {
                            ScanError::NoAccess => "recall gate: a file trigger folder is not in gate.writeFolders or gate.watchFolders, or cannot be read",
                            ScanError::TooMany => "recall gate: a file trigger folder has too many files, its file triggers do not fire",
                        });
                    }
                }
            }
        }
    }

    pub fn ha_tick(&self) {
        let s = self.core.settings().current();
        self.ha_sync(&s);
    }

    fn ha_sync(&self, s: &Settings) {
        use crate::host::gate::ha_watch::HaWatch;
        let mut g = self.lock();
        let url = s.integrations.home_assistant_url.trim().to_string();
        let entities = match (&g.engine, &g.rules) {
            (Some(_), Some(r)) if g.enabled && s.gate.enabled && s.integrations.home_assistant && !url.is_empty() => {
                r.home_assistant_entities()
            }
            _ => Vec::new(),
        };
        if entities.is_empty() {
            if let Some(ha) = g.ha.take() {
                ha.stop();
            }
            crate::host::fallbacks::clear(crate::host::gate::ha_watch::HA_LINK_FALLBACK_ID);
            return;
        }
        let token_at = IntegrationSecrets::new(&self.home()).changed_at(IntegrationSecrets::HOME_ASSISTANT);
        let key = HaWatch::key_for(&url, &entities, token_at);
        if g.ha.as_ref().is_some_and(|w| w.key() == key) {
            return;
        }
        if let Some(ha) = g.ha.take() {
            ha.stop();
        }
        let me = self.me.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let core = self.core.clone();
        g.ha = HaWatch::start(
            key,
            &url,
            entities,
            self.home(),
            Arc::new(move |st| {
                if let Some(rt) = me.upgrade() {
                    rt.event(GateEvent::HomeAssistant { ts: st.ts, entity: st.entity, from: st.from, to: st.to });
                }
            }),
            Arc::new(move |verb: &str, ok: bool| audit_integration(&core, verb, ok)),
        );
    }

    pub fn tell_update(&self, news: impl FnOnce() -> crate::host::gate::engine::UpdateNews) {
        let g = self.lock();
        if let Some(engine) = &g.engine
            && g.rules.as_ref().is_some_and(|r| r.has_update_rules())
        {
            engine.event(GateEvent::Update(news()));
        }
    }

    pub fn has_engine(&self) -> bool {
        self.lock().engine.is_some()
    }

    pub fn model_tick(&self) {
        let mut g = self.lock();
        let wanted = g.engine.is_some() && g.rules.as_ref().is_some_and(|r| r.has_model_rules());
        if !wanted {
            g.models_seen = None;
            return;
        }
        let gen_now = crate::host::fallbacks::generation();
        if g.models_seen.as_ref().is_some_and(|(seen_gen, _)| *seen_gen == gen_now) {
            return;
        }
        let now: std::collections::BTreeMap<String, (String, i64)> = crate::host::fallbacks::snapshot()
            .into_iter()
            .filter(|f| f.id != crate::host::fallbacks::SHELL_SURFACE_ID)
            .map(|f| (f.component, (f.fallback, f.since_unix_ms)))
            .collect();
        let before = g.models_seen.replace((gen_now, now.clone()));
        let Some((_, before)) = before else { return };
        let Some(engine) = &g.engine else { return };
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (component, (fallback, since)) in &now {
            if !before.contains_key(component) {
                engine.event(GateEvent::Model {
                    kind: crate::host::gate::model::model_kind_of(component).to_string(),
                    result: "failed",
                    component: component.clone(),
                    fallback: fallback.clone(),
                    ts: *since,
                    delay_ms: (now_ms - since).max(0),
                });
            }
        }
        for (component, (fallback, _)) in &before {
            if !now.contains_key(component) {
                engine.event(GateEvent::Model {
                    kind: crate::host::gate::model::model_kind_of(component).to_string(),
                    result: "recovered",
                    component: component.clone(),
                    fallback: fallback.clone(),
                    ts: now_ms,
                    delay_ms: 0,
                });
            }
        }
    }

    pub fn signal_tick(&self) {
        use crate::host::gate_signals::{self as gs, Signal};
        let g = self.lock();
        let mask = match (&g.engine, &g.rules) {
            (Some(_), Some(r)) => r.wanted_signals(),
            _ => 0,
        };
        gs::set_wanted(mask);
        let Some(engine) = &g.engine else { return };
        let now_ms = gs::now_ms();
        for sig in gs::drain() {
            engine.event(match sig {
                Signal::Transcript { ts, source, text } => GateEvent::Transcript {
                    ts,
                    delay_ms: (now_ms - ts).max(0),
                    source: source.to_string(),
                    text,
                },
                Signal::Blocked { ts, app, reason } => GateEvent::Blocked {
                    ts,
                    delay_ms: (now_ms - ts).max(0),
                    app,
                    reason: reason.to_string(),
                },
                Signal::Dropped { ts, reason } => GateEvent::Dropped { ts, reason: reason.to_string() },
                Signal::ModelFlagged { ts, kind } => GateEvent::Model {
                    kind,
                    result: "flagged",
                    component: String::new(),
                    fallback: String::new(),
                    ts,
                    delay_ms: (now_ms - ts).max(0),
                },
            });
        }
    }

    pub fn idle_tick(&self) {
        let idle = idle_milliseconds() >= IDLE_AFTER_MS;
        let mut g = self.lock();
        if g.idle != idle {
            g.idle = idle;
            if let Some(engine) = &g.engine {
                engine.event(if idle { GateEvent::Idle } else { GateEvent::Active });
            }
        }
    }

    pub fn runs_programs(&self) -> bool {
        let g = self.lock();
        g.enabled && g.rules.as_ref().is_some_and(RuleSet::runs_programs)
    }

    pub fn program_ran(&self) -> bool {
        self.program_ran.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn settings_changed(&self, s: &Settings) {
        let cfg = self.config(s);
        if !cfg.screenshots_out {
            shots::cancel_all();
        }
        if let Some(engine) = self.lock().engine.clone() {
            if !cfg.screenshots_out {
                engine.cancel_shots();
            }
            engine.set_config(cfg);
        }
        self.ha_sync(s);
    }

    fn current_text(&self) -> String {
        self.lock()
            .rules
            .as_ref()
            .map(|r| r.text().to_string())
            .unwrap_or_default()
    }

    fn presence_names(&self, new: &RuleSet, all: bool) -> Vec<String> {
        let old = if all { None } else { self.lock().rules.clone() };
        let default_wl = self.core.settings().current().ipc.work_while_locked;
        new.presence_changes(old.as_ref(), default_wl)
    }

    fn needs_presence(&self, new: &RuleSet) -> bool {
        !self.presence_names(new, false).is_empty()
    }

    fn presence_error(&self, new: &RuleSet, all: bool) -> AgentError {
        let names = self.presence_names(new, all);
        let default_wl = self.core.settings().current().ipc.work_while_locked;
        let mut msg = ERR_PRESENCE.to_string();
        for line in new.presence_summary(&names, default_wl) {
            msg.push('\n');
            msg.push_str(&line);
        }
        AgentError::InvalidOperation(msg)
    }

    fn apply(&self, text: &str, presence_ok: bool) -> Result<String, AgentError> {
        let set = self.checked(text)?;
        if self.needs_presence(&set) && !presence_ok {
            return Err(self.presence_error(&set, false));
        }
        self.save(set)
    }

    // PRIVACY: another program can change these files at any time, so only the exact text whose changes were shown is saved; other text is shown first.
    fn apply_file(&self, path: &Path, text: &str, presence_ok: bool, all: bool) -> Result<String, AgentError> {
        let set = self.checked(text)?;
        let hash = br_core::rules_hash(text);
        if all || self.needs_presence(&set) {
            let shown = self.lock().reviewed.insert(path.to_path_buf(), hash.clone());
            if !presence_ok || shown.as_ref() != Some(&hash) {
                return Err(self.presence_error(&set, all));
            }
        }
        let r = self.save(set)?;
        self.lock().reviewed.remove(path);
        Ok(r)
    }

    fn checked(&self, text: &str) -> Result<RuleSet, AgentError> {
        if text.len() > MAX_RULES_BYTES {
            return Err(AgentError::InvalidOperation("This rules file is too large.".to_string()));
        }
        let set = RuleSet::parse(text).map_err(|errs| {
            AgentError::InvalidOperation(
                errs.iter()
                    .take(20)
                    .map(|e| match (e.line, e.column) {
                        (Some(l), Some(c)) => format!("Line {l}, column {c}: {}", e.message),
                        (Some(l), None) => format!("Line {l}: {}", e.message),
                        _ => e.message.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })?;
        if let Some(e) = self.name_error(&set) {
            return Err(e);
        }
        let saved = self.lock().rules.clone();
        let refused = set.new_refused_commands(saved.as_ref());
        if !refused.is_empty() {
            return Err(AgentError::InvalidOperation(refused.join("\n")));
        }
        if let Some(e) = self.protect_error(&set) {
            return Err(e);
        }
        Ok(set)
    }

    fn name_error(&self, set: &RuleSet) -> Option<AgentError> {
        let known = self.lock().rules.as_ref().map(RuleSet::rule_names).unwrap_or_default();
        let bad = set
            .rules
            .iter()
            .find(|r| !gate_rule_name_ok(&r.name) && !known.contains(&r.name))?;
        let shown: String = bad.name.chars().filter(|c| !c.is_control()).take(40).collect();
        Some(AgentError::InvalidOperation(format!("Rule \"{shown}\": {GATE_RULE_NAME_ERROR}")))
    }

    fn protect_error(&self, set: &RuleSet) -> Option<AgentError> {
        if !self.core.settings().current().gate.protect_system {
            return None;
        }
        let saved = self.lock().rules.clone();
        let hits = set.new_protect_violations(saved.as_ref(), &self.home());
        if hits.is_empty() {
            return None;
        }
        AgentLog::warn(&format!("recall gate protection refused rules: {}", hits.join(" | ")));
        Some(AgentError::InvalidOperation(hits.join("\n")))
    }

    fn clear_unused_integration_alerts(&self) {
        let (enabled, webhook_used, ha_action_used, ha_trigger_used) = {
            let g = self.lock();
            let enabled = g.enabled && g.engine.is_some();
            let (wh, ha_act, ha_trig) = g
                .rules
                .as_ref()
                .map(|r| {
                    (
                        r.has_webhook_rules(),
                        r.has_home_assistant_action_rules(),
                        !r.home_assistant_entities().is_empty(),
                    )
                })
                .unwrap_or((false, false, false));
            (enabled, wh, ha_act, ha_trig)
        };
        if !enabled || !webhook_used {
            super::gate::integrations::clear_webhook_alert();
        }
        if !enabled || !ha_action_used {
            super::gate::integrations::clear_home_assistant_alert();
        }
        if !enabled || !ha_trigger_used {
            crate::host::fallbacks::clear(super::gate::ha_watch::HA_LINK_FALLBACK_ID);
        }
    }

    fn not_open_error(&self) -> AgentError {
        let text = if self.core.keys().needs_passphrase() { ERR_LOCKED } else { ERR_NOT_OPEN };
        AgentError::InvalidOperation(text.to_string())
    }

    fn save(&self, set: RuleSet) -> Result<String, AgentError> {
        let Some(store) = self.core.store() else {
            return Err(self.not_open_error());
        };
        if let Some(e) = self.protect_error(&set) {
            return Err(e);
        }
        GateGuard::write(&self.home(), self.core.keys(), Some(&store), set.text())
            .map_err(|e| AgentError::InvalidOperation(format!("Couldn't save the rules: {e}")))?;
        let mut g = self.lock();
        if let Some(engine) = &g.engine {
            engine.load(set.clone());
        }
        let now = [set.capture_rules(true), set.capture_rules(false)].concat();
        for w in &mut g.waiting {
            w.rules.retain(|r| now.contains(r));
        }
        g.waiting.retain(|w| !w.rules.is_empty());
        g.rules = Some(set);
        drop(g);
        self.clear_unused_integration_alerts();
        self.ha_sync(&self.core.settings().current());
        Ok("null".to_string())
    }

    fn list_json(&self) -> Value {
        let g = self.lock();
        let s = self.core.settings().current();
        let default_wl = s.ipc.work_while_locked;
        let (mut rules, status) = match &g.engine {
            Some(e) => (e.list(), json!(e.status())),
            None => (rule_statuses_off(g.rules.as_ref(), default_wl), Value::Null),
        };
        let edition = Edition::parse(&s.inference.edition);
        let never = g.rules.as_ref().map(|r| r.rules_that_never_start(|f| is_on(f, edition, 0))).unwrap_or_default();
        for r in rules.iter_mut().filter(|r| r.last_result.is_none() && never.contains(&r.name)) {
            r.last_result = Some("never runs: its trigger is not part of BetterRecall Lite".to_string());
        }
        let powerful = g.rules.as_ref().map(|r| r.powerful_rules()).unwrap_or_default();
        drop(g);
        json!({
            "rules": rules,
            "status": status,
            "rejected": self.rejected_json(),
            "powerful": powerful,
        })
    }

    fn rejected_json(&self) -> Vec<Value> {
        GateGuard::rejected_files(&self.home())
            .iter()
            .map(|p| {
                let time = std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                json!({
                    "name": p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    "time": time,
                })
            })
            .collect()
    }

    fn rejected_path(&self, name: &str) -> Result<PathBuf, AgentError> {
        GateGuard::rejected_files(&self.home())
            .into_iter()
            .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)))
            .ok_or_else(|| AgentError::InvalidOperation("That file is gone.".to_string()))
    }

    pub fn call(&self, call: GateCall, unlocked: bool) -> Result<String, AgentError> {
        let needs_unlock = !matches!(
            call,
            GateCall::Run { source: GateSource::Outside, .. }
                | GateCall::Emit { source: GateSource::Outside, .. }
                | GateCall::OutsideList
                | GateCall::OutsideHistory { .. }
        );
        if needs_unlock && !unlocked {
            return Err(AgentError::InvalidOperation(ERR_LOCKED.to_string()));
        }
        if self.core.store().is_none() {
            return Err(self.not_open_error());
        }
        let ser = |v: Value| Ok(v.to_string());
        let _file = matches!(
            call,
            GateCall::Set { .. }
                | GateCall::Import { .. }
                | GateCall::Enable { .. }
                | GateCall::WhileLocked { .. }
                | GateCall::AcceptRejected { .. }
                | GateCall::EditBegin
                | GateCall::EditApply { .. }
                | GateCall::SetRule { .. }
                | GateCall::DeleteRule { .. }
        )
        .then(|| self.rules_file());
        match call {
            GateCall::List | GateCall::OutsideList => ser(self.list_json()),
            GateCall::Get | GateCall::Export => ser(json!({ "toml": self.current_text() })),
            GateCall::Set { toml, base, presence_ok } => {
                same_base(base.as_deref(), &self.current_text())?;
                self.apply(&toml, presence_ok)
            }
            GateCall::Import { toml, presence_ok } => self.apply(&toml, presence_ok),
            GateCall::Run { rule, dry, source, payload, caller } => {
                let (engine, wants_reply) = {
                    let g = self.lock();
                    let Some(engine) = g.engine.clone() else {
                        let msg = if g.enabled { ERR_NOT_RUNNING } else { ERR_GATE_OFF };
                        return Err(AgentError::InvalidOperation(msg.to_string()));
                    };
                    let wants_reply = !dry
                        && source == GateSource::Outside
                        && g.rules.as_ref().is_some_and(|r| r.rule_has_reply(&rule));
                    (engine, wants_reply)
                };
                let id = engine
                    .run_from(&rule, dry, source.as_str(), payload, if wants_reply { caller } else { None })
                    .map_err(AgentError::InvalidOperation)?;
                if id == 0 {
                    return ser(json!({ "held": true }));
                }
                if wants_reply {
                    return match engine.wait_reply(id, Duration::from_millis(shots::REPLY_WAIT_MS)) {
                        ReplyOutcome::Image(img) => {
                            let mut data = br_contracts::dotnet_base64::encode(&img.bytes);
                            let reply = format!(
                                r#"{{"runId":{id},"image":{{"mime":{:?},"width":{},"height":{},"bytes":{},"data":"{data}"}}}}"#,
                                img.mime,
                                img.width,
                                img.height,
                                img.bytes.len(),
                            );
                            // PRIVACY: zeroize the temporary base64 buffer and drop image bytes right after serializing.
                            zeroize::Zeroize::zeroize(&mut data);
                            drop(img);
                            Ok(reply)
                        }
                        ReplyOutcome::Cancelled => ser(json!({ "runId": id, "cancelled": true })),
                        ReplyOutcome::Done => ser(json!({ "runId": id })),
                    };
                }
                ser(json!({ "runId": id }))
            }
            GateCall::Emit { message, source, payload } => {
                let Some(origin) = MessageOrigin::parse(source.as_str()) else {
                    return Err(AgentError::InvalidOperation("Only other programs and MCP can send messages here.".to_string()));
                };
                // LOCK: release `inner` before waiting for the engine; a held rule makes the engine thread call on_missed, which takes it.
                let engine = {
                    let g = self.lock();
                    let Some(engine) = g.engine.clone() else {
                        let msg = if g.enabled { ERR_NOT_RUNNING } else { ERR_GATE_OFF };
                        return Err(AgentError::InvalidOperation(msg.to_string()));
                    };
                    engine
                };
                engine
                    .emit_outside(&message, origin, payload)
                    .map(|heard| json!({ "heard": heard }).to_string())
                    .map_err(AgentError::InvalidOperation)
            }
            GateCall::RuleMcp { rule } => {
                let mcp = self.lock().rules.as_ref().and_then(|r| r.rule_mcp(&rule));
                ser(json!({ "exists": mcp.is_some(), "mcp": mcp.unwrap_or(false) }))
            }
            GateCall::Enable { rule, on, presence_ok } => {
                let cur = self.lock().rules.clone();
                let Some(cur) = cur else {
                    return Err(AgentError::InvalidOperation("No such rule.".to_string()));
                };
                let next = cur
                    .set_enabled(&rule, on)
                    .map_err(|e| AgentError::InvalidOperation(e.message))?;
                if on && self.needs_presence(&next) && !presence_ok {
                    return Err(self.presence_error(&next, false));
                }
                self.save(next)
            }
            GateCall::WhileLocked { rule, on } => {
                let cur = self.lock().rules.clone();
                let Some(cur) = cur else {
                    return Err(AgentError::InvalidOperation("No such rule.".to_string()));
                };
                let next = cur
                    .set_while_locked(&rule, on)
                    .map_err(|e| AgentError::InvalidOperation(e.message))?;
                self.save(next)
            }
            GateCall::History { rule } | GateCall::OutsideHistory { rule } => {
                let g = self.lock();
                let hist = g.engine.as_ref().map(|e| e.history(&rule)).unwrap_or_default();
                ser(json!(hist))
            }
            GateCall::Rejected => {
                let files = self.rejected_json();
                let first = GateGuard::rejected_files(&self.home())
                    .first()
                    .and_then(|p| {
                        let text = GateGuard::read_rejected(p).ok()?;
                        Some(json!({
                            "name": p.file_name()?.to_string_lossy(),
                            "toml": text,
                        }))
                    })
                    .unwrap_or(Value::Null);
                ser(json!({ "files": files, "first": first }))
            }
            GateCall::AcceptRejected { name, presence_ok } => {
                let path = self.rejected_path(&name)?;
                let text = GateGuard::read_rejected(&path)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't read the file: {e}")))?;
                let r = self.apply_file(&path, &text, presence_ok, true)?;
                let _ = GateGuard::delete_rejected(&path);
                Ok(r)
            }
            GateCall::DiscardRejected { name } => {
                let path = self.rejected_path(&name)?;
                GateGuard::delete_rejected(&path)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't delete the file: {e}")))?;
                Ok("null".to_string())
            }
            GateCall::EditBegin => {
                let dir = DataPaths::gate_edit_dir(&self.home());
                std::fs::create_dir_all(&dir)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't create the edit folder: {e}")))?;
                let nonce = new_nonce();
                let path = dir.join(format!("rules-{nonce}.toml"));
                let text = self.current_text();
                std::fs::write(&path, &text)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't create the edit file: {e}")))?;
                let mut g = self.lock();
                g.edits.insert(nonce.clone(), path.clone());
                g.edit_bases.insert(nonce.clone(), br_core::rules_hash(&text));
                drop(g);
                ser(json!({ "nonce": nonce, "path": path.to_string_lossy() }))
            }
            GateCall::EditApply { nonce, presence_ok } => {
                let path = self
                    .lock()
                    .edits
                    .get(&nonce)
                    .cloned()
                    .ok_or_else(|| AgentError::InvalidOperation("That edit has ended.".to_string()))?;
                let now = self.current_text();
                let mut g = self.lock();
                let base = g.edit_bases.insert(nonce.clone(), br_core::rules_hash(&now));
                let unchanged = same_base(base.as_deref(), &now);
                if unchanged.is_err() {
                    g.reviewed.remove(&path);
                }
                drop(g);
                unchanged?;
                let meta = std::fs::metadata(&path)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't read the edit file: {e}")))?;
                if meta.len() as usize > MAX_RULES_BYTES {
                    return Err(AgentError::InvalidOperation("This rules file is too large.".to_string()));
                }
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| AgentError::InvalidOperation(format!("Couldn't read the edit file: {e}")))?;
                let r = self.apply_file(&path, &text, presence_ok, false)?;
                let mut g = self.lock();
                g.edits.remove(&nonce);
                g.edit_bases.remove(&nonce);
                drop(g);
                let _ = std::fs::remove_file(&path);
                Ok(r)
            }
            GateCall::EditCancel { nonce } => {
                let mut g = self.lock();
                g.edit_bases.remove(&nonce);
                if let Some(p) = g.edits.remove(&nonce) {
                    g.reviewed.remove(&p);
                    let _ = std::fs::remove_file(p);
                }
                Ok("null".to_string())
            }
            GateCall::GetRule { rule } => match rule_text(&self.current_text(), &rule) {
                Some(text) => ser(json!({ "rule": rule, "toml": text })),
                None => Err(AgentError::InvalidOperation(ERR_NO_RULE.to_string())),
            },
            GateCall::SetRule { toml, presence_ok, dry } => {
                if toml.len() > MAX_RULES_BYTES {
                    return Err(AgentError::InvalidOperation("This rule is too large.".to_string()));
                }
                let cur = self.current_text();
                let (text, name, added) = replace_rule(&cur, &toml).map_err(AgentError::InvalidOperation)?;
                if dry {
                    let set = self.checked(&text)?;
                    let old = rule_text(&cur, &name);
                    let new = rule_text(&text, &name);
                    let same_meaning = match (&old, &new) {
                        (Some(o), Some(n)) => rule_canon(o).is_some() && rule_canon(o) == rule_canon(n),
                        _ => false,
                    };
                    return ser(json!({
                        "rule": name,
                        "added": added,
                        "old": old,
                        "new": new,
                        "sameMeaning": same_meaning,
                        "needsPresence": self.needs_presence(&set),
                    }));
                }
                self.apply(&text, presence_ok)?;
                ser(json!({ "rule": name, "added": added }))
            }
            GateCall::McpChange { rule, toml, marked } => {
                let cur = self.current_text();
                let (text, name) = match toml {
                    Some(toml) => replace_rule(&cur, &toml).map(|(text, name, _)| (text, name)),
                    None => delete_rule(&cur, &rule).map(|text| (text, rule)),
                }
                .map_err(AgentError::InvalidOperation)?;
                let parse = |t: &str| {
                    let empty = if t.trim().is_empty() { "version = 1\n" } else { t };
                    RuleSet::parse(empty).map_err(|_| AgentError::InvalidOperation(ERR_NO_RULE.to_string()))
                };
                let needs = super::gate::mcp_change::check(&parse(&cur)?, &parse(&text)?, &name, marked.as_deref())
                    .map_err(|e| AgentError::InvalidOperation(e.to_string()))?;
                ser(json!({ "needsPresence": needs }))
            }
            GateCall::DeleteRule { rule, presence_ok, dry } => {
                let cur = self.current_text();
                let text = delete_rule(&cur, &rule).map_err(AgentError::InvalidOperation)?;
                if dry {
                    let set = self.checked(&text)?;
                    return ser(json!({
                        "rule": rule,
                        "old": rule_text(&cur, &rule),
                        "needsPresence": self.needs_presence(&set),
                    }));
                }
                self.apply(&text, presence_ok)?;
                ser(json!({ "deleted": rule }))
            }
        }
    }
}

const ERR_NO_RULE: &str = "No such rule.";

fn same_base(base: Option<&str>, current: &str) -> Result<(), AgentError> {
    match base {
        Some(b) if !b.eq_ignore_ascii_case(&br_core::rules_hash(current)) => {
            Err(AgentError::InvalidOperation(br_core::ERR_RULES_CHANGED.to_string()))
        }
        _ => Ok(()),
    }
}

fn rules_doc(text: &str) -> Result<toml_edit::DocumentMut, String> {
    let text = if text.trim().is_empty() { "version = 1\n" } else { text };
    text.parse::<toml_edit::DocumentMut>().map_err(|e| e.message().to_string())
}

fn rule_pos(doc: &toml_edit::DocumentMut, name: &str) -> Option<usize> {
    doc.get("rule")?
        .as_array_of_tables()?
        .iter()
        .position(|t| t.get("name").and_then(toml_edit::Item::as_str).map(str::trim) == Some(name))
}

fn rule_statuses_off(rules: Option<&RuleSet>, default_wl: bool) -> Vec<super::gate::RuleStatus> {
    rules
        .map(|set| {
            set.rules
                .iter()
                .map(|d| super::gate::RuleStatus {
                    name: d.name.clone(),
                    enabled: d.enabled,
                    trigger: d.trigger.summary.clone(),
                    last_run: None,
                    last_result: None,
                    running: 0,
                    locked_run: false,
                    while_locked: d.while_locked.unwrap_or(default_wl),
                    while_locked_default: d.while_locked.is_none(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn canon_value(v: &toml_edit::Value, out: &mut String) {
    match v {
        toml_edit::Value::String(s) => out.push_str(&format!("{:?}", s.value())),
        toml_edit::Value::Integer(i) => out.push_str(&i.value().to_string()),
        toml_edit::Value::Float(f) => out.push_str(&f.value().to_string()),
        toml_edit::Value::Boolean(b) => out.push_str(&b.value().to_string()),
        toml_edit::Value::Datetime(d) => out.push_str(&d.value().to_string()),
        toml_edit::Value::Array(a) => {
            out.push('[');
            for x in a.iter() {
                canon_value(x, out);
                out.push(',');
            }
            out.push(']');
        }
        toml_edit::Value::InlineTable(t) => {
            let mut keys: Vec<(&str, &toml_edit::Value)> = t.iter().collect();
            keys.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (k, x) in keys {
                out.push_str(&format!("{k:?}="));
                canon_value(x, out);
                out.push(',');
            }
            out.push('}');
        }
    }
}
fn canon_item(i: &toml_edit::Item, out: &mut String) {
    match i {
        toml_edit::Item::None => {}
        toml_edit::Item::Value(v) => canon_value(v, out),
        toml_edit::Item::Table(t) => {
            let mut keys: Vec<(&str, &toml_edit::Item)> = t.iter().collect();
            keys.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (k, x) in keys {
                out.push_str(&format!("{k:?}="));
                canon_item(x, out);
                out.push(',');
            }
            out.push('}');
        }
        toml_edit::Item::ArrayOfTables(a) => {
            out.push('[');
            for t in a.iter() {
                canon_item(&toml_edit::Item::Table(t.clone()), out);
                out.push(',');
            }
            out.push(']');
        }
    }
}

pub(crate) fn item_canon(i: &toml_edit::Item) -> String {
    let mut out = String::new();
    canon_item(i, &mut out);
    out
}

pub fn rule_canon(text: &str) -> Option<String> {
    let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    Some(item_canon(doc.as_item()))
}

pub fn rule_text(full: &str, name: &str) -> Option<String> {
    let doc = rules_doc(full).ok()?;
    let i = rule_pos(&doc, name)?;
    let table = doc.get("rule")?.as_array_of_tables()?.get(i)?.clone();
    let mut arr = toml_edit::ArrayOfTables::new();
    arr.push(table);
    let mut out = toml_edit::DocumentMut::new();
    out.insert("rule", toml_edit::Item::ArrayOfTables(arr));
    Some(out.to_string().trim_start().to_string())
}

pub fn replace_rule(full: &str, one: &str) -> Result<(String, String, bool), String> {
    let incoming = one.parse::<toml_edit::DocumentMut>().map_err(|e| e.message().to_string())?;
    if let Some((k, _)) = incoming.iter().find(|(k, _)| *k != "rule" && *k != "version") {
        return Err(format!("Send one [[rule]] only ('{k}' is not allowed here)."));
    }
    let mut table = incoming
        .get("rule")
        .and_then(toml_edit::Item::as_array_of_tables)
        .filter(|a| a.len() == 1)
        .and_then(|a| a.get(0).cloned())
        .ok_or_else(|| "Send exactly one [[rule]].".to_string())?;
    let name = table
        .get("name")
        .and_then(toml_edit::Item::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "The rule needs a name.".to_string())?
        .to_string();
    let mut doc = rules_doc(full)?;
    let pos = rule_pos(&doc, &name);
    let last_position = max_position(doc.as_table());
    if doc.get("rule").is_none() {
        doc.insert("rule", toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let rules = doc
        .get_mut("rule")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .ok_or_else(|| "'rule' must be an array of tables.".to_string())?;
    match pos.and_then(|i| rules.get_mut(i)) {
        Some(slot) => {
            *table.decor_mut() = slot.decor().clone();
            place_tables(&mut table, slot.position().unwrap_or(0));
            *slot = table;
        }
        None => {
            if !rules.is_empty() {
                table.decor_mut().set_prefix("\n");
            }
            place_tables(&mut table, last_position + 1);
            rules.push(table);
        }
    }
    Ok((doc.to_string(), name, pos.is_none()))
}

fn max_position(t: &toml_edit::Table) -> isize {
    let mut m = t.position().unwrap_or(0);
    for (_, item) in t.iter() {
        match item {
            toml_edit::Item::Table(sub) => m = m.max(max_position(sub)),
            toml_edit::Item::ArrayOfTables(arr) => {
                for sub in arr.iter() {
                    m = m.max(max_position(sub));
                }
            }
            _ => {}
        }
    }
    m
}

fn place_tables(t: &mut toml_edit::Table, pos: isize) {
    t.set_position(pos);
    for (_, item) in t.iter_mut() {
        match item {
            toml_edit::Item::Table(sub) => place_tables(sub, pos),
            toml_edit::Item::ArrayOfTables(arr) => {
                for sub in arr.iter_mut() {
                    place_tables(sub, pos);
                }
            }
            _ => {}
        }
    }
}

pub fn delete_rule(full: &str, name: &str) -> Result<String, String> {
    let mut doc = rules_doc(full)?;
    let i = rule_pos(&doc, name).ok_or_else(|| ERR_NO_RULE.to_string())?;
    if let Some(rules) = doc.get_mut("rule").and_then(toml_edit::Item::as_array_of_tables_mut) {
        rules.remove(i);
    }
    Ok(doc.to_string())
}

fn scan_folder(dir: &Path, allowed: &[PathBuf], max: usize) -> Result<FileList, ScanError> {
    let real = std::fs::canonicalize(dir).map_err(|_| ScanError::NoAccess)?;
    let under = |a: &Path| {
        let (d, a) = (dir.to_string_lossy().to_lowercase(), a.to_string_lossy().to_lowercase());
        d.starts_with(a.trim_end_matches('\\'))
    };
    let (near, far): (Vec<&PathBuf>, Vec<&PathBuf>) = allowed.iter().partition(|a| under(a));
    // PRIVACY: file triggers only watch folders listed in gate.writeFolders or gate.watchFolders.
    if !near.into_iter().chain(far).any(|a| std::fs::canonicalize(a).is_ok_and(|a| real.starts_with(a))) {
        return Err(ScanError::NoAccess);
    }
    let mut now = FileList::new();
    for entry in std::fs::read_dir(&real).map_err(|_| ScanError::NoAccess)? {
        let entry = entry.map_err(|_| ScanError::NoAccess)?;
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if now.len() >= max {
            return Err(ScanError::TooMany);
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        now.insert(entry.file_name().to_string_lossy().into_owned(), (mtime, meta.len()));
    }
    Ok(now)
}

fn file_events(folder: &str, dir: &Path, before: &FileList, now: &FileList) -> Vec<GateEvent> {
    let event = |name: &String, event: &'static str| GateEvent::File {
        folder: folder.to_string(),
        path: dir.join(name).to_string_lossy().into_owned(),
        name: name.clone(),
        event,
    };
    let mut out = Vec::new();
    for (name, meta) in now {
        match before.get(name) {
            None => out.push(event(name, "created")),
            Some(old) if old != meta => out.push(event(name, "changed")),
            _ => {}
        }
    }
    out.extend(before.keys().filter(|n| !now.contains_key(*n)).map(|n| event(n, "deleted")));
    out
}

// PRIVACY: a window the guard refuses, or has not judged yet, gives rules only its app name; other titles are redacted like stored ones.
pub fn app_switch_title(snap: &GuardSnapshot, w: &WindowInfo, p: &PrivacySettings) -> String {
    let judged = snap.foreground.as_ref().is_some_and(|f| f.hwnd == w.hwnd && f.title == w.title);
    if !judged || !snap.decision.allow {
        return String::new();
    }
    Redactor::apply(&[], &[], RedactionOptions::from_privacy(p), &GuardrailPolicy::filter_title(&w.title, p)).title
}

pub fn expand_profile(path: &str) -> String {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    expand_write_folder(path, &profile).map_or_else(|| path.to_string(), |p| p.to_string_lossy().into_owned())
}

pub fn expand_write_folder(f: &str, profile: &str) -> Option<PathBuf> {
    match f.get(..13) {
        Some(p) if p.eq_ignore_ascii_case("%USERPROFILE%") => {
            if profile.is_empty() {
                return None;
            }
            Some(PathBuf::from(format!("{profile}{}", &f[13..])))
        }
        _ => Some(PathBuf::from(f)),
    }
}

fn new_nonce() -> String {
    let mut b = [0u8; 12];
    br_core::win32::fill_random(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// LOCK: serialize screenshot confirmation dialogs so concurrent rules cannot overlap prompts or steal focus.
static SHOT_PROMPT_LOCK: Mutex<()> = Mutex::new(());

#[allow(clippy::too_many_arguments)]
pub fn ask_shot_prompt(
    install_dir: &Path,
    rule: &str,
    dest: &ShotDest,
    img: &ShotImage,
    theme: &str,
    accent: &str,
    language: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<bool, String> {
    use std::sync::atomic::Ordering;
    use zeroize::{Zeroize, Zeroizing};

    use super::ui_prompt::{PromptOutcome, run_ui_prompt};

    let _guard = SHOT_PROMPT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let start_epoch = shots::epoch();
    if cancel.load(Ordering::Acquire) || shots::locked() || img.epoch != start_epoch {
        return Err(shots::ERR_SHOT_CANCELLED.to_string());
    }
    let mut b64 = br_contracts::dotnet_base64::encode(&img.bytes);
    let payload = Zeroizing::new(json!({
        "rule": rule,
        "destKind": dest.kind(),
        "destTarget": dest.target(),
        "destText": dest.describe(),
        "imageBase64": b64,
        "mime": img.mime,
        "width": img.width,
        "height": img.height,
        "bytes": img.bytes.len(),
        "redaction": img.redaction,
        "timeoutMs": shots::CONFIRM_TIMEOUT_MS,
        "theme": theme,
        "accent": accent,
        "language": language,
    })
    .to_string());
    b64.zeroize();

    let cancelled =
        || cancel.load(Ordering::Acquire) || shots::locked() || shots::epoch() != start_epoch;
    let limit = Duration::from_millis(shots::CONFIRM_TIMEOUT_MS);
    match run_ui_prompt(install_dir, "--shot-prompt", payload, limit, &cancelled) {
        PromptOutcome::Answer(line) if line.trim() == "send" => Ok(true),
        PromptOutcome::Cancelled => Err(shots::ERR_SHOT_CANCELLED.to_string()),
        // PRIVACY: no clear "send" within the time limit blocks the screenshot.
        _ => Err(shots::ERR_SHOT_BLOCKED.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn rules_are_locked_while_the_store_waits_for_the_passphrase() {
        let _why = br_testwhy::why!("Optiplex 0.7.1 D1: with Developer Mode on and a key passphrase, the Recall Gate Editor said after a restart that the store is not open and had no Unlock; the gate commands answer locked while the key waits for its passphrase");
        for (mode, expected) in [("passphrase", ERR_LOCKED), ("dpapi", ERR_NOT_OPEN)] {
            let home = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
                .join(format!("gate-passphrase-{mode}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(DataPaths::settings_file(&home), format!(r#"{{"security":{{"keyProtection":"{mode}"}}}}"#)).unwrap();
            let options = br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
            let core = CoreHost::create_with_hello_probe(options, false);
            let hooks = ShotHooks {
                take: Arc::new(|_, _, _| Err(String::new())),
                confirm: Arc::new(|_, _, _, _| Err(String::new())),
            };
            let rt = GateRuntime::new(core.clone(), Arc::new(|_, _| {}), hooks);
            let answer = rt.call(GateCall::Get, true);
            assert!(
                matches!(&answer, Err(AgentError::InvalidOperation(m)) if m == expected),
                "{mode}: {answer:?}"
            );
            core.shutdown();
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn delete_everything_during_a_rule_save_leaves_no_rules_s22_b1() {
        let _why = br_testwhy::why!("s22 B1: Delete everything did not wait for a running rule save, which then put rules.toml back on disk and in memory; on_purge_all waits for the rules file, and later saves find no store");
        let home = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
            .join(format!("gate-purge-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(DataPaths::settings_file(&home), r#"{"security":{"keyProtection":"dpapi"},"gate":{"enabled":true}}"#).unwrap();
        let options = br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let core = CoreHost::create_with_hello_probe(options, false);
        core.open_store(&br_core::CancelToken::none()).unwrap();
        let hooks = ShotHooks {
            take: Arc::new(|_, _, _| Err(String::new())),
            confirm: Arc::new(|_, _, _, _| Err(String::new())),
        };
        let rt = GateRuntime::new(core.clone(), Arc::new(|_, _| {}), hooks);
        rt.start();
        let toml = "version = 1\n[[rule]]\nname = \"a\"\ntrigger = { manual = true }\nstep = []\n";
        let set = |rt: &GateRuntime| rt.call(GateCall::Set { toml: toml.to_string(), base: None, presence_ok: true }, true);
        set(&rt).unwrap();
        let [reached, cleared] = [(); 2].map(|()| Arc::new(AtomicBool::new(false)));
        let late = Arc::new(Mutex::new(None));
        let (purged, was_reached, was_cleared, late_save) = (rt.clone(), reached.clone(), cleared.clone(), late.clone());
        let _guard = core.on_purged(move |_| {
            was_reached.store(true, Ordering::Release);
            purged.on_purge_all();
            was_cleared.store(true, Ordering::Release);
            purged.start();
            *late_save.lock().unwrap() = Some(set(&purged).is_err() && purged.lock().rules.is_none());
        });
        let rules = DataPaths::gate_rules_file(&home);
        assert!(rules.exists());

        let watcher = rt.lock().watcher.take().unwrap();
        watcher.stop();
        let saving = rt.rules_file();
        let store = core.store().unwrap();
        let host = core.clone();
        let purge = std::thread::spawn(move || host.purge_all(&br_core::CancelToken::none()));
        while !reached.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(500));
        assert!(!cleared.load(Ordering::Acquire), "Delete everything waits for the save");
        GateGuard::write(&home, core.keys(), Some(&store), toml).unwrap();
        rt.lock().rules = Some(RuleSet::parse(toml).unwrap());
        drop(saving);
        purge.join().unwrap();
        assert!(!rules.exists() && rt.lock().rules.is_none(), "save first, then Delete everything");
        assert_eq!(Some(true), *late.lock().unwrap(), "Delete everything first, then a start and a save");

        core.open_store(&br_core::CancelToken::none()).unwrap();
        rt.restart_after_purge();
        set(&rt).unwrap();
        assert!(rules.exists() && rt.lock().rules.is_some(), "new rules can be saved afterwards");
        rt.stop();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rules_changed_elsewhere_are_not_overwritten_s20_e6() {
        let _why = br_testwhy::why!("s20 E6: saving in the editor undid a rule switched off elsewhere in the meantime; gate set names the rules it started from and is refused when they changed, clients that name none keep working");
        let opened = br_core::rules_hash("version = 1\n");
        assert!(same_base(Some(&opened), "version = 1\n").is_ok());
        assert!(same_base(None, "anything").is_ok());
        let Err(AgentError::InvalidOperation(msg)) = same_base(Some(&opened), "version = 1\n# new\n") else {
            panic!("changed rules are refused");
        };
        assert_eq!(br_core::ERR_RULES_CHANGED, msg);
    }

    #[test]
    fn a_rule_pause_takes_a_duration_m6() {
        let _why = br_testwhy::why!("M6 (0.8.0): the documented step ipc = \"pause 15m\" failed with the usage text because the command only takes seconds; the rule bridge turns the time into seconds");
        for (line, sent) in [("pause 15m", "pause 900"), ("PAUSE 500ms", "pause 1"), ("pause 60", "pause 60"), ("pause", "pause"), ("pause x", "pause x"), ("search 15m", "search 15m")] {
            assert_eq!(sent, pause_seconds(line));
        }
    }

    #[test]
    fn non_ascii_write_folder_does_not_panic() {
        let _why = br_testwhy::why!("S18-3-03/S18-2-03: f[..13] on gate.writeFolders panicked when byte 13 split a multi-byte char (C:\\Users\\田中\\x); prefix check uses get(..13)");
        let cjk = "C:\\Users\\田中\\x";
        assert_eq!(expand_write_folder(cjk, "C:\\Users\\me"), Some(PathBuf::from(cjk)));
        assert_eq!(
            expand_write_folder("%userprofile%\\Đỗ\\out", "C:\\Users\\Đỗ"),
            Some(PathBuf::from("C:\\Users\\Đỗ\\Đỗ\\out"))
        );
        assert_eq!(expand_write_folder("%USERPROFILE%\\out", ""), None);
    }

    #[test]
    fn big_folders_never_report_files_that_did_not_change() {
        let _why = br_testwhy::why!("s20 A6: only the first 2000 directory entries were compared, so one new file pushed another out of the list and rules got a false 'deleted'; every file counts up to a limit, folders do not, and past the limit the folder gives no events");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("gate-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for i in 0..5 {
            std::fs::create_dir_all(root.join("in").join(format!("sub{i}"))).unwrap();
        }
        let dir = root.join("in");
        for i in 0..3 {
            std::fs::write(dir.join(format!("m{i}.txt")), "x").unwrap();
        }
        let allowed = [root.join("gone"), root.clone()];
        let before = scan_folder(&dir, &allowed, 4).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let now = scan_folder(&dir, &allowed, 4).unwrap();
        let names: Vec<(String, &str)> = file_events("in", &dir, &before, &now)
            .into_iter()
            .map(|e| match e {
                GateEvent::File { name, event, .. } => (name, event),
                other => panic!("{other:?}"),
            })
            .collect();
        std::fs::write(dir.join("b.txt"), "x").unwrap();
        let over = scan_folder(&dir, &allowed, 4);
        let outside = scan_folder(&dir, &[root.join("in").join("sub1")], 4);
        let missing = scan_folder(&root.join("gone"), &allowed, 4);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(before.len(), 3);
        assert_eq!(names, [("a.txt".to_string(), "created")]);
        assert_eq!(over, Err(ScanError::TooMany));
        assert_eq!((outside, missing), (Err(ScanError::NoAccess), Err(ScanError::NoAccess)));
    }

    #[test]
    fn app_switch_hides_titles_of_refused_windows() {
        let _why = br_testwhy::why!("s20 G9: the app_switch event sent raw titles, also of Incognito, password manager and excluded windows; the title is empty unless the guard allowed this very window, and other titles are redacted");
        use crate::guardrails::{BadgeResult, GuardDecision, GuardReason};
        let p = PrivacySettings { redact_emails: true, ..PrivacySettings::default() };
        let w = WindowInfo {
            hwnd: 7,
            pid: 1,
            exe_path: "C:\\x\\mail.exe".to_string(),
            title: "Inbox ann.example@example.com".to_string(),
            class_name: String::new(),
        };
        let snap = |decision, foreground: Option<WindowInfo>| GuardSnapshot {
            foreground,
            decision,
            badge: BadgeResult::NotBrowser,
            is_closed_sentinel: false,
            ..GuardSnapshot::closed()
        };
        let ok = app_switch_title(&snap(GuardDecision::ALLOWED, Some(w.clone())), &w, &p);
        assert!(ok.starts_with("Inbox") && !ok.contains("ann.example@"), "{ok}");
        let denied = GuardDecision::deny(GuardReason::PrivateBadge);
        assert_eq!(app_switch_title(&snap(denied, Some(w.clone())), &w, &p), "");
        let other = WindowInfo { hwnd: 8, ..w.clone() };
        assert_eq!(app_switch_title(&snap(GuardDecision::ALLOWED, Some(other)), &w, &p), "");
        assert_eq!(app_switch_title(&GuardSnapshot::closed(), &w, &p), "");
        let hidden = PrivacySettings { deny_title_patterns: vec!["Inbox*".to_string()], ..p };
        assert_eq!(app_switch_title(&snap(GuardDecision::ALLOWED, Some(w.clone())), &w, &hidden), "");
    }
}
