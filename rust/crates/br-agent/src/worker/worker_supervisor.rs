// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker process supervision: private named pipe, PID verification, hello, backoff, liveness,
//! idle exit, and graceful settings-change restarts (`WorkerSupervisor.cs`).

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::embedding_models::is_own_model;
use br_contracts::placement::PLACEMENT_OP;
use br_contracts::{CHECK_FLAG, CheckRequest, CrashTrace, DataPaths, PREPARE_MODELS_FLAG, PipeNames, Placement, WorkerHello, WorkerRequest, WorkerResponse};
use br_core::{CancelSource, CancelToken, PipeStream, win32 as core_win32};
use windows::Win32::Foundation::{HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::PCWSTR;

const KILLED_EXIT_WAIT: Duration = Duration::from_secs(5);

use crate::native::{liveness_now_ms, tick_count64, to_wide_z};
use crate::scheduling::Governance;
use crate::util::AgentLog;
use crate::worker::kill_on_close_job::{KillOnCloseJob, MemoryLimitedJob};
use crate::worker::placement_book::PlacementBook;
use crate::worker::prepare_helper::PrepareRequest;
use crate::worker::vc_runtime::VcRuntime;
use crate::worker::worker_connection::{PipeWorkerStream, WorkerConnection, WorkerError};

pub const MODELS_REMOVED_PAUSE: &str = "Worker paused while models are removed.";
pub const NO_PREPARE_HELPER_ENV: &str = "BR_NO_PREPARE_HELPER";
pub const RETIRE_WAIT: Duration = Duration::from_secs(5);

pub trait WorkerLauncher: Send + Sync {
    fn start(&self, pipe_name: &str, home: &Path) -> Result<u32, WorkerError>;
    fn kill(&self, pid: u32);
    fn has_exited(&self, pid: u32) -> bool;
    fn exit_code(&self, _pid: u32) -> Option<i32> {
        None
    }
}

static WORKER_JOB: LazyLock<Option<KillOnCloseJob>> = LazyLock::new(|| {
    let j = KillOnCloseJob::try_create();
    if j.is_none() {
        AgentLog::warn("worker job object unavailable: a worker could outlive the agent");
    }
    j
});

#[derive(Debug, Clone)]
pub struct LastLaunchInfo {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stdin_redirected: bool,
}

pub type SettingsJsonProvider = Arc<dyn Fn() -> String + Send + Sync>;
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct ProcessWorkerLauncher {
    worker_exe: PathBuf,
    eco_qos: Arc<dyn Fn() -> bool + Send + Sync>,
    settings_json: Option<SettingsJsonProvider>,
    processes: Mutex<HashMap<u32, Child>>,
    helpers: Mutex<HashMap<u32, JoinHandle<()>>>,
    last_start_info: Mutex<Option<LastLaunchInfo>>,
}

impl ProcessWorkerLauncher {
    pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

    pub fn new(
        worker_exe: PathBuf,
        eco_qos: impl Fn() -> bool + Send + Sync + 'static,
        settings_json: Option<SettingsJsonProvider>,
    ) -> Self {
        Self {
            worker_exe,
            eco_qos: Arc::new(eco_qos),
            settings_json,
            processes: Mutex::new(HashMap::new()),
            helpers: Mutex::new(HashMap::new()),
            last_start_info: Mutex::new(None),
        }
    }

    pub fn last_start_info(&self) -> Option<LastLaunchInfo> {
        self.last_start_info
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn start_check(&self, request: &CheckRequest, home: &Path, job: &MemoryLimitedJob) -> io::Result<Child> {
        let args = [
            PREPARE_MODELS_FLAG.to_string(),
            "--home".to_string(),
            home.to_string_lossy().into_owned(),
            CHECK_FLAG.to_string(),
            serde_json::to_string(request).map_err(io::Error::other)?,
        ];
        let settings = self.settings_json.as_ref().map_or_else(|| "{}".to_string(), |f| f());
        let eco_qos = (self.eco_qos)();
        spawn_worker_exe(&self.worker_exe, &args, home, Some(settings.as_bytes()), eco_qos, Some(job))
    }

    fn helper_gone(&self, pid: u32) -> bool {
        let mut helpers = self.helpers.lock().unwrap_or_else(|e| e.into_inner());
        if helpers.get(&pid).is_some_and(|h| !h.is_finished()) {
            return false;
        }
        helpers.remove(&pid);
        true
    }
}

fn spawn_worker_exe(
    exe: &Path,
    args: &[String],
    home: &Path,
    settings: Option<&[u8]>,
    eco_qos: bool,
    check: Option<&MemoryLimitedJob>,
) -> io::Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .current_dir(worker_work_dir(home))
        .stdin(if settings.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(if check.is_some() { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    let raw_handle = HANDLE(child.as_raw_handle());

    // SAFETY: child stays alive through this call, so raw_handle is valid and WORKER_JOB outlives the assignment.
    if let Some(ref job) = *WORKER_JOB
        // SAFETY: raw_handle is the live process handle of child and WORKER_JOB stays open for the process lifetime.
        && !unsafe { job.assign(raw_handle) }
    {
        AgentLog::warn("worker not in the job object: it could outlive the agent");
    }
    // SAFETY: raw_handle is the live process handle of child, which waits for its settings and has loaded nothing yet.
    if check.is_some_and(|job| !unsafe { job.assign(raw_handle) }) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no memory limit"));
    }
    if eco_qos {
        // SAFETY: raw_handle is a valid live process handle owned by child for the duration of the call.
        unsafe {
            Governance::apply_eco_qos(raw_handle, false);
        }
    }
    if let Some(bytes) = settings {
        let write_res = match child.stdin.take() {
            Some(mut stdin) => stdin.write_all(bytes).and_then(|()| stdin.flush()),
            None => Err(io::Error::new(io::ErrorKind::BrokenPipe, "no stdin")),
        };
        if write_res.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
    }
    Ok(child)
}

impl WorkerLauncher for ProcessWorkerLauncher {
    fn start(&self, pipe_name: &str, home: &Path) -> Result<u32, WorkerError> {
        if !self.worker_exe.is_file() {
            let name = self
                .worker_exe
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("BetterRecall.Worker.exe");
            return Err(WorkerError::Transport(format!("Worker not found: {name}.")));
        }
        if !VcRuntime::present() {
            return Err(WorkerError::Transport(
                VcRuntime::MISSING_MESSAGE.to_string(),
            ));
        }

        let mut args = vec![
            "--pipe".to_string(),
            pipe_name.to_string(),
            "--home".to_string(),
            home.to_string_lossy().into_owned(),
        ];

        let settings_bytes = self
            .settings_json
            .as_ref()
            .map(|f| f().into_bytes());

        if let Some(ref bytes) = settings_bytes {
            if bytes.len() > Self::MAX_SETTINGS_BYTES {
                return Err(WorkerError::Transport(
                    "Worker settings too large.".to_string(),
                ));
            }
            args.push("--settings-stdin".to_string());
        }

        {
            let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
            procs.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
        }

        *self
            .last_start_info
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(LastLaunchInfo {
            program: self.worker_exe.clone(),
            args: args.clone(),
            stdin_redirected: settings_bytes.is_some(),
        });

        let prepare = settings_bytes
            .as_ref()
            .filter(|_| std::env::var_os(NO_PREPARE_HELPER_ENV).is_none_or(|v| v != "1"))
            .and_then(|_| PrepareRequest::create(pipe_name));

        let eco_qos = (self.eco_qos)();
        let child = spawn_worker_exe(&self.worker_exe, &args, home, settings_bytes.as_deref(), eco_qos, None)
            .map_err(|e| {
                WorkerError::Transport(if e.kind() == io::ErrorKind::BrokenPipe {
                    "Worker did not take its settings.".to_string()
                } else {
                    "Worker failed to start.".to_string()
                })
            })?;
        let pid = child.id();

        if let (Some(request), Some(bytes), Ok(worker)) =
            (prepare, settings_bytes, child.as_handle().try_clone_to_owned())
        {
            let exe = self.worker_exe.clone();
            let home = home.to_path_buf();
            let helper_args = vec![
                PREPARE_MODELS_FLAG.to_string(),
                "--home".to_string(),
                home.to_string_lossy().into_owned(),
            ];
            let watch = request.watch(
                worker,
                Arc::new(move || spawn_worker_exe(&exe, &helper_args, &home, Some(&bytes), eco_qos, None)),
            );
            if let Some(thread) = watch {
                let mut helpers = self.helpers.lock().unwrap_or_else(|e| e.into_inner());
                helpers.retain(|_, h| !h.is_finished());
                helpers.insert(pid, thread);
            }
        }

        self.processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid, child);
        Ok(pid)
    }

    fn kill(&self, pid: u32) {
        let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = procs.get_mut(&pid)
            && !matches!(child.try_wait(), Ok(Some(_)))
        {
            let _ = child.kill();
        }
    }

    fn has_exited(&self, pid: u32) -> bool {
        let exited = {
            let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
            match procs.get_mut(&pid) {
                None => true,
                Some(child) => matches!(child.try_wait(), Ok(Some(_))),
            }
        };
        exited && self.helper_gone(pid)
    }

    fn exit_code(&self, pid: u32) -> Option<i32> {
        let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        match procs.get_mut(&pid)?.try_wait() {
            Ok(Some(status)) => status.code(),
            _ => None,
        }
    }
}

pub type HelloCallback = Arc<dyn Fn(&WorkerHello) + Send + Sync>;

struct StartState {
    conn: Option<Arc<WorkerConnection>>,
    in_flight: Option<Arc<SharedStart>>,
    pid: u32,
}

struct SharedStart {
    result: Mutex<Option<Result<Arc<WorkerConnection>, WorkerError>>>,
    cv: Condvar,
}

impl SharedStart {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn complete(&self, res: Result<Arc<WorkerConnection>, WorkerError>) {
        let mut g = self.result.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(res);
        self.cv.notify_all();
    }

    fn wait(self: &Arc<Self>, ct: &CancelToken) -> Result<Arc<WorkerConnection>, WorkerError> {
        let me = self.clone();
        let _reg = ct.on_cancel(move || {
            let _g = me.result.lock().unwrap_or_else(|e| e.into_inner());
            me.cv.notify_all();
        });
        let mut g = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(ref res) = *g {
                return res.clone();
            }
            if ct.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub struct SupervisorOptions {
    pub connect_timeout: Duration,
    pub hello_timeout: Duration,
    pub verify_client_pid: bool,
    pub unresponsive_after: Duration,
    pub liveness_clock: Option<ClockFn>,
    pub check_clock: Option<ClockFn>,
    pub start_timer: bool,
    pub backoff_base_ms: i64,
    pub integrity_dialog: bool,
    pub hold_wait: Duration,
    #[doc(hidden)]
    pub start_stack_bytes_for_test: Option<usize>,
    pub auto_placement: bool,
}

impl Default for SupervisorOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            hello_timeout: Duration::from_secs(600),
            verify_client_pid: true,
            unresponsive_after: Duration::from_secs(90),
            liveness_clock: None,
            check_clock: None,
            start_timer: true,
            backoff_base_ms: 1000,
            integrity_dialog: true,
            hold_wait: Duration::from_secs(30),
            start_stack_bytes_for_test: None,
            auto_placement: PlacementBook::on_by_env(),
        }
    }
}

struct SupervisorInner {
    launcher: Arc<dyn WorkerLauncher>,
    home: PathBuf,
    idle_exit_s: Arc<dyn Fn() -> i32 + Send + Sync>,
    opts: SupervisorOptions,
    start_gate: Mutex<StartState>,
    lifetime: CancelSource,
    failures: AtomicI32,
    next_attempt_ticks: AtomicI64,
    disposed: AtomicBool,
    restart_for: Mutex<Option<String>>,
    only_when_idle: AtomicBool,
    draining: AtomicBool,
    hello: Mutex<Option<WorkerHello>>,
    hello_listeners: Mutex<Vec<(u64, HelloCallback)>>,
    on_filter_missing: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    next_hello_id: AtomicI64,
    last_check_ms: AtomicI64,
    grace_until_ms: AtomicI64,
    recycled: AtomicI32,
    last_pid: AtomicU32,
    timer_stop: Mutex<bool>,
    timer_cv: Condvar,
    integrity_failed: AtomicBool,
    holds: AtomicI32,
    shutdown_gate: Mutex<()>,
    retiring: Mutex<Vec<u32>>,
    placement: Arc<PlacementBook>,
    placement_sending: AtomicBool,
    trace: Mutex<Option<Arc<CrashTrace>>>,
}

pub struct WorkerSupervisor {
    inner: Arc<SupervisorInner>,
    timer_thread: Mutex<Option<JoinHandle<()>>>,
}

impl WorkerSupervisor {
    pub const FROZEN_GAP_MS: i64 = 30_000;
    pub const DRAIN_MAX: Duration = Duration::from_secs(10);
    const CRASH_CODE_WAIT: Duration = Duration::from_secs(2);
    pub const FROZEN_GRACE_MS: i64 = 45_000;

    pub fn new(
        launcher: Arc<dyn WorkerLauncher>,
        home: PathBuf,
        idle_exit_s: impl Fn() -> i32 + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_options(launcher, home, idle_exit_s, SupervisorOptions::default())
    }

    pub fn with_options(
        launcher: Arc<dyn WorkerLauncher>,
        home: PathBuf,
        idle_exit_s: impl Fn() -> i32 + Send + Sync + 'static,
        opts: SupervisorOptions,
    ) -> Arc<Self> {
        let start_timer = opts.start_timer;
        let placement = Arc::new(PlacementBook::new(opts.auto_placement));
        let inner = Arc::new(SupervisorInner {
            launcher,
            home,
            idle_exit_s: Arc::new(idle_exit_s),
            opts,
            start_gate: Mutex::new(StartState {
                conn: None,
                in_flight: None,
                pid: 0,
            }),
            lifetime: CancelSource::new(),
            failures: AtomicI32::new(0),
            next_attempt_ticks: AtomicI64::new(0),
            disposed: AtomicBool::new(false),
            restart_for: Mutex::new(None),
            only_when_idle: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            hello: Mutex::new(None),
            hello_listeners: Mutex::new(Vec::new()),
            on_filter_missing: Mutex::new(None),
            next_hello_id: AtomicI64::new(1),
            last_check_ms: AtomicI64::new(i64::MIN),
            grace_until_ms: AtomicI64::new(i64::MIN),
            recycled: AtomicI32::new(0),
            last_pid: AtomicU32::new(0),
            timer_stop: Mutex::new(false),
            timer_cv: Condvar::new(),
            integrity_failed: AtomicBool::new(false),
            holds: AtomicI32::new(0),
            shutdown_gate: Mutex::new(()),
            retiring: Mutex::new(Vec::new()),
            placement,
            placement_sending: AtomicBool::new(false),
            trace: Mutex::new(None),
        });

        let sup = Arc::new(Self {
            inner: inner.clone(),
            timer_thread: Mutex::new(None),
        });

        if start_timer {
            let weak = Arc::downgrade(&sup);
            let h = thread::Builder::new()
                .name("BetterRecall.WorkerSupervisor".to_string())
                .spawn(move || {
                    loop {
                        let Some(s) = weak.upgrade() else { return };
                        {
                            let stop = s
                                .inner
                                .timer_stop
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if *stop {
                                return;
                            }
                            let (stop, _) = s
                                .inner
                                .timer_cv
                                .wait_timeout(stop, Duration::from_secs(5))
                                .unwrap_or_else(|e| e.into_inner());
                            if *stop {
                                return;
                            }
                        }
                        s.check_idle();
                        s.send_placement_if_changed();
                    }
                })
                .ok();
            *sup.timer_thread.lock().unwrap_or_else(|e| e.into_inner()) = h;
        }

        sup
    }

    pub fn pipe_sddl(sid: &str) -> String {
        format!("O:{sid}D:P(D;;GA;;;NU)(A;;GA;;;{sid})")
    }

    pub fn on_hello_received(&self, cb: HelloCallback) -> u64 {
        let id = self.inner.next_hello_id.fetch_add(1, Ordering::Relaxed) as u64;
        self.inner
            .hello_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        id
    }

    pub fn set_on_filter_missing(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.inner.on_filter_missing.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn note_refusal(&self, err: &super::WorkerError) {
        if !err.model_missing() || !err.message().contains(br_contracts::nsfw::FILTER_COMPONENT) {
            return;
        }
        let cb = self.inner.on_filter_missing.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn remove_hello_listener(&self, id: u64) {
        self.inner
            .hello_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(i, _)| *i != id);
    }

    pub fn hello(&self) -> Option<WorkerHello> {
        self.inner
            .hello
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn placement(&self) -> &Arc<PlacementBook> {
        &self.inner.placement
    }

    pub fn is_running(&self) -> bool {
        self.connection().is_some()
    }

    pub fn connection(&self) -> Option<Arc<WorkerConnection>> {
        self.inner
            .start_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .conn
            .as_ref()
            .filter(|c| !c.is_closed())
            .cloned()
    }

    pub fn is_starting(&self) -> bool {
        let st = self
            .inner
            .start_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.in_flight.is_some() && st.conn.as_ref().is_none_or(|c| c.is_closed())
    }

    pub fn pid(&self) -> u32 {
        self.inner.last_pid.load(Ordering::Acquire)
    }

    pub fn failures(&self) -> i32 {
        self.inner.failures.load(Ordering::Acquire)
    }

    pub fn recycled(&self) -> i32 {
        self.inner.recycled.load(Ordering::Acquire)
    }

    pub fn restart_pending(&self) -> bool {
        self.inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn integrity_failed(&self) -> bool {
        self.inner.integrity_failed.load(Ordering::Acquire)
    }

    pub fn mark_healthy(&self) {
        self.inner.failures.store(0, Ordering::Release);
    }

    pub fn clear_backoff(&self) {
        self.inner.failures.store(0, Ordering::Release);
        self.inner.next_attempt_ticks.store(0, Ordering::Release);
    }

    // LOCK: Release start_gate before waiting on SharedStart so concurrent callers can join in_flight without holding start_gate across pipe I/O.
    pub fn ensure(self: &Arc<Self>, ct: &CancelToken) -> Result<Arc<WorkerConnection>, WorkerError> {
        if self.inner.draining.load(Ordering::Acquire) {
            let waited = Instant::now();
            while self.inner.draining.load(Ordering::Acquire)
                && waited.elapsed() < Self::DRAIN_MAX + Duration::from_secs(5)
            {
                if ct.is_cancelled() {
                    return Err(WorkerError::Cancelled);
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        let shared = {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref c) = st.conn
                && !c.is_closed()
            {
                return Ok(c.clone());
            }
            if self.inner.disposed.load(Ordering::Acquire) {
                return Err(WorkerError::Transport(
                    "WorkerSupervisor is disposed.".to_string(),
                ));
            }
            if self.integrity_failed() {
                return Err(WorkerError::Transport(integrity_message()));
            }
            if self.inner.holds.load(Ordering::Acquire) > 0 {
                return Err(WorkerError::Transport(MODELS_REMOVED_PAUSE.to_string()));
            }
            if let Some(ref s) = st.in_flight {
                s.clone()
            } else {
                let wait = self
                    .inner
                    .next_attempt_ticks
                    .load(Ordering::Acquire)
                    .saturating_sub(tick_count64());
                if wait > 0 {
                    return Err(WorkerError::Transport(format!(
                        "Worker restart backoff ({wait} ms)."
                    )));
                }
                let s = SharedStart::new();
                st.in_flight = Some(s.clone());
                let sup = self.clone();
                let s_bg = s.clone();
                let mut builder =
                    thread::Builder::new().name("BetterRecall.WorkerStart".to_string());
                if let Some(bytes) = self.inner.opts.start_stack_bytes_for_test {
                    builder = builder.stack_size(bytes);
                }
                let spawned = builder.spawn(move || {
                    let mut res = sup.start_shared();
                    if let Ok(ref conn) = res
                        && sup.inner.holds.load(Ordering::Acquire) > 0
                    {
                        conn.dispose();
                        let pid = sup
                            .inner
                            .start_gate
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .pid;
                        sup.stop_process(pid);
                        res = Err(WorkerError::Transport(MODELS_REMOVED_PAUSE.to_string()));
                    }
                    {
                        let mut g = sup
                            .inner
                            .start_gate
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if let Ok(ref conn) = res
                            && !sup.inner.disposed.load(Ordering::Acquire)
                        {
                            g.conn = Some(conn.clone());
                        }
                        g.in_flight = None;
                    }
                    s_bg.complete(res);
                });
                if let Err(e) = spawned {
                    st.in_flight = None;
                    drop(st);
                    self.note_failure();
                    AgentLog::warn_err("worker start thread", &e.to_string());
                    s.complete(Err(WorkerError::Transport(
                        "Worker start thread failed.".to_string(),
                    )));
                }
                s
            }
        };
        shared.wait(ct)
    }

    fn start_shared(self: &Arc<Self>) -> Result<Arc<WorkerConnection>, WorkerError> {
        match self.start_once(&self.inner.lifetime.token()) {
            Ok(c) => {
                if self.inner.disposed.load(Ordering::Acquire) {
                    c.dispose();
                    return Err(WorkerError::Transport(
                        "WorkerSupervisor is disposed.".to_string(),
                    ));
                }
                Ok(c)
            }
            Err(e) => {
                if !self.inner.disposed.load(Ordering::Acquire) {
                    self.note_failure();
                    AgentLog::warn_err("worker start failed", e.message());
                }
                Err(match e {
                    WorkerError::Cancelled => {
                        WorkerError::Transport("Worker start timed out.".to_string())
                    }
                    other => other,
                })
            }
        }
    }

    fn note_integrity_failure(&self) {
        if self.inner.integrity_failed.swap(true, Ordering::AcqRel) {
            return;
        }
        AgentLog::error(
            "worker refused to start: the install folder failed its integrity check (exit 86); no further worker starts until BetterRecall is reinstalled and restarted",
        );
        if self.inner.opts.integrity_dialog {
            br_core::install_integrity::show_failure_dialog_async(integrity_message());
        }
    }

    fn note_failure(&self) {
        let f = self.inner.failures.fetch_add(1, Ordering::AcqRel) + 1;
        let shift = (f - 1).clamp(0, 6) as u32;
        let base = self.inner.opts.backoff_base_ms.max(1);
        let delay = 60_000i64.min(base << shift);
        self.inner
            .next_attempt_ticks
            .store(tick_count64() + delay, Ordering::Release);
    }

    fn start_once(
        self: &Arc<Self>,
        ct: &CancelToken,
    ) -> Result<Arc<WorkerConnection>, WorkerError> {
        *self
            .inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let name = PipeNames::new_worker();
        let server = create_worker_pipe(&name)
            .map_err(|e| WorkerError::Transport(format!("Worker pipe create failed: {e}")))?;
        let cleanup = |server: &PipeStream, pid: u32, launcher: &Arc<dyn WorkerLauncher>| {
            server.close();
            if pid != 0 {
                launcher.kill(pid);
            }
        };

        self.wait_for_retired();
        let sw = Instant::now();
        let trace = PlacementBook::on_by_env().then(|| CrashTrace::create(&name)).flatten().map(Arc::new);
        *self.inner.trace.lock().unwrap_or_else(|e| e.into_inner()) = trace.clone();
        let pid = match self.inner.launcher.start(&name, &self.inner.home) {
            Ok(p) => p,
            Err(e) => {
                server.close();
                return Err(e);
            }
        };
        self.inner.last_pid.store(pid, Ordering::Release);
        {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.pid = pid;
        }

        let exit_watch = ExitWatch::start(self.inner.launcher.clone(), pid, ct);
        let watch_ct = exit_watch.token();
        let conn_res = wait_with_timeout(self.inner.opts.connect_timeout, &watch_ct, |t| {
            server.wait_for_connection(t)
        });
        let exit_code = exit_watch.finish();
        if conn_res.is_err() {
            cleanup(&server, pid, &self.inner.launcher);
            if exit_code == Some(br_core::install_integrity::INTEGRITY_EXIT_CODE) {
                self.note_integrity_failure();
                return Err(WorkerError::Transport(integrity_message()));
            }
            if exit_code == Some(br_core::install_integrity::INTEGRITY_IO_EXIT_CODE) {
                return Err(WorkerError::Transport(
                    "Worker could not read its install files (exit code 87); retrying.".to_string(),
                ));
            }
            if let Some(code) = exit_code {
                return Err(WorkerError::Transport(format!(
                    "Worker exited before connecting (exit code {code})."
                )));
            }
            return Err(WorkerError::Transport("Worker start timed out.".to_string()));
        }

        // PRIVACY: Reject any worker pipe client whose PID does not match the spawned worker process.
        if self.inner.opts.verify_client_pid && client_pid(&server) != pid {
            cleanup(&server, pid, &self.inner.launcher);
            return Err(WorkerError::Transport(
                "Worker pipe client is not the started process.".to_string(),
            ));
        }

        let clock = self
            .inner
            .opts
            .liveness_clock
            .clone()
            .unwrap_or_else(|| Arc::new(liveness_now_ms));
        let conn = WorkerConnection::new(Arc::new(PipeWorkerStream::new(server.clone())), Some(clock));

        let (worker_no, first) = self.inner.placement.worker_started();
        let book = self.inner.placement.clone();
        conn.set_placement_handler(Arc::new(move |report| book.note_report(worker_no, report)));
        if let Some(p) = first {
            wait_with_timeout(self.inner.opts.connect_timeout, ct, |t| {
                self.send_placement(&conn, worker_no, p, t);
                Ok::<(), WorkerError>(())
            })
            .ok();
        }

        let hello_res = wait_with_timeout(self.inner.opts.hello_timeout, ct, |t| {
            conn.send(
                WorkerRequest {
                    id: 0,
                    op: "hello".to_string(),
                    ..Default::default()
                },
                &[],
                t,
                false,
            )
        });
        let reply = match hello_res {
            Ok(r) => r,
            Err(e) => {
                self.note_bad_end(trace.as_deref(), pid, false);
                conn.dispose();
                cleanup(&server, pid, &self.inner.launcher);
                return Err(e);
            }
        };
        if !reply.header.ok {
            let msg = reply
                .header
                .error
                .unwrap_or_else(|| "Worker hello failed.".to_string());
            conn.dispose();
            cleanup(&server, pid, &self.inner.launcher);
            return Err(WorkerError::Transport(msg));
        }
        let Some(hello) = reply.header.hello else {
            conn.dispose();
            cleanup(&server, pid, &self.inner.launcher);
            return Err(WorkerError::Transport("Worker hello failed.".to_string()));
        };
        if conn.is_closed() {
            conn.dispose();
            cleanup(&server, pid, &self.inner.launcher);
            return Err(WorkerError::Transport(
                "Worker closed right after hello.".to_string(),
            ));
        }
        let sup_weak = Arc::downgrade(self);
        let conn_weak = Arc::downgrade(&conn);
        let conn_pid = pid;
        conn.set_closed_handler(Arc::new(move |err, pending| {
            if let (Some(sup), Some(conn)) = (sup_weak.upgrade(), conn_weak.upgrade()) {
                if !conn.recycled() && !conn.shutting_down() {
                    sup.note_bad_end(trace.as_deref(), conn_pid, false);
                }
                sup.inner.placement.worker_ended(worker_no);
                sup.on_closed(&conn, conn_pid, err, pending);
            }
        }));

        *self.inner.hello.lock().unwrap_or_else(|e| e.into_inner()) = Some(hello.clone());
        AgentLog::info(&format!(
            "worker up pid={pid} device={} ep={} dim={} nsfw={} lanes={} in {} ms",
            hello.device,
            hello.ep,
            hello.dim,
            hello.nsfw_device.as_deref().unwrap_or("not loaded"),
            hello.lanes.unwrap_or(1),
            sw.elapsed().as_millis()
        ));
        self.raise_hello(&hello);
        Ok(conn)
    }

    // LOCK: Clone and drop hello_listeners before invoking callbacks so listeners cannot deadlock on supervisor locks.
    fn raise_hello(&self, hello: &WorkerHello) {
        let listeners: Vec<HelloCallback> = self
            .inner
            .hello_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(hello))).is_err() {
                AgentLog::warn("hello handler panicked");
            }
        }
    }

    fn note_bad_end(&self, trace: Option<&CrashTrace>, pid: u32, hung: bool) {
        let Some(active) = trace.map(CrashTrace::active).filter(|a| !a.is_empty()) else {
            return;
        };
        let code = if hung {
            None
        } else {
            self.wait_exited(pid, Self::CRASH_CODE_WAIT);
            self.inner.launcher.exit_code(pid)
        };
        if !hung && !code.is_some_and(crate::worker::device_check::is_crash) {
            return;
        }
        let list: Vec<String> = active
            .iter()
            .map(|a| format!("{} {}", a.model, if a.loading { "loading" } else { "running" }))
            .collect();
        AgentLog::warn(&format!("worker ended badly ({}, code {:#x}): {}", if hung { "no answer" } else { "crash" }, code.unwrap_or(0), list.join(", ")));
        self.inner.placement.note_bad_end(&active, hung);
    }

    fn on_closed(
        &self,
        conn: &Arc<WorkerConnection>,
        pid: u32,
        err: Option<String>,
        pending_at_close: usize,
    ) {
        let crashed = err.is_some() || pending_at_close > 0;
        if let Some(ref e) = err {
            AgentLog::warn(&format!("worker pipe closed with error {e} (pid {pid}, {pending_at_close} waiting)"));
        } else {
            AgentLog::info(&format!("worker pipe closed (pid {pid}, {pending_at_close} waiting)"));
        }
        if conn.recycled() {
        } else if crashed
            && !self.inner.disposed.load(Ordering::Acquire)
            && !conn.shutting_down()
        {
            self.note_failure();
        } else {
            self.inner.failures.store(0, Ordering::Release);
        }
        {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                st.conn = None;
                self.retire(pid);
            }
        }
        if crashed && !conn.recycled() && !conn.shutting_down() && pid != 0 {
            self.inner.launcher.kill(pid);
        }
        let conn_bg = conn.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.WorkerDispose".to_string())
            .spawn(move || conn_bg.dispose());
    }

    fn send_placement(&self, conn: &WorkerConnection, worker_no: u64, p: Placement, ct: &CancelToken) {
        let generation = p.generation;
        let req = WorkerRequest {
            op: PLACEMENT_OP.to_string(),
            placement: Some(p),
            ..Default::default()
        };
        match conn.send(req, &[], ct, false) {
            Ok(r) if r.header.ok => self.inner.placement.note_sent(worker_no, generation),
            Ok(r) => AgentLog::warn(&format!(
                "worker refused placement {generation}: {}",
                r.header.error.as_deref().unwrap_or("no reason")
            )),
            Err(e) => AgentLog::warn_err("worker placement not sent", e.message()),
        }
    }

    pub fn send_placement_if_changed(self: &Arc<Self>) {
        self.send_places(self.inner.placement.to_send());
    }

    pub fn ask_worker_models(self: &Arc<Self>) {
        self.send_places(self.inner.placement.to_ask());
    }

    fn send_places(self: &Arc<Self>, places: Option<(u64, Placement)>) {
        let Some((worker_no, p)) = places else {
            return;
        };
        let Some(conn) = self.connection() else { return };
        if self.inner.placement_sending.swap(true, Ordering::AcqRel) {
            return;
        }
        let sup = self.clone();
        let spawned = thread::Builder::new()
            .name("BetterRecall.WorkerPlacement".to_string())
            .spawn(move || {
                sup.send_placement(&conn, worker_no, p, &sup.inner.lifetime.token());
                sup.inner.placement_sending.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.inner.placement_sending.store(false, Ordering::Release);
        }
    }

    pub fn note_embedder(&self, r: &WorkerResponse) {
        let (Some(model), Some(revision)) = (r.model.as_deref(), r.revision.as_deref()) else {
            return;
        };
        if model.is_empty() || revision.is_empty() {
            return;
        }
        let next = {
            let mut g = self.inner.hello.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref h) = *g else { return };
            let device = r.device.as_deref().unwrap_or(&h.device);
            let same_model = h.model == model && h.revision == revision && h.index_version == r.index_version;
            if same_model && h.device == device {
                return;
            }
            let mut updated = h.clone();
            if h.model != model || h.revision != revision {
                updated.text_revision = None;
            }
            updated.model = model.to_string();
            updated.revision = revision.to_string();
            updated.index_version = r.index_version;
            updated.device = device.to_string();
            if let Some(dim) = r.dim {
                updated.dim = dim;
            }
            let line = format!(
                "worker embedder now {} rev {} on {} (was {} rev {} on {})",
                updated.model, updated.revision, updated.device, h.model, h.revision, h.device
            );
            if !h.revision.is_empty() && (h.model != updated.model || h.revision != updated.revision)
            {
                let again = if is_own_model(&h.model) && is_own_model(&updated.model) && h.index_version == updated.index_version {
                    ""
                } else {
                    "; stored rows will be embedded again"
                };
                AgentLog::warn(&format!("{line}{again}"));
            } else {
                AgentLog::info(&line);
            }
            *g = Some(updated.clone());
            updated
        };
        self.raise_hello(&next);
    }

    fn add_restart_reason(&self, why: &str) {
        self.inner.placement.forget_for_restart(why);
        self.inner.only_when_idle.store(false, Ordering::Release);
        let mut slot = self
            .inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(merge_reasons(slot.take(), why));
    }

    pub fn request_restart(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        self.add_restart_reason(why);
        self.check_idle();
    }

    pub fn request_restart_in_place(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        let mut slot = self.inner.restart_for.lock().unwrap_or_else(|e| e.into_inner());
        let first = slot.is_none();
        if first {
            self.inner.only_when_idle.store(true, Ordering::Release);
        }
        *slot = Some(merge_reasons(slot.take(), why));
        drop(slot);
        self.check_idle();
        if first {
            let sup = Arc::downgrade(self);
            let _ = thread::Builder::new()
                .name("BetterRecall.WorkerIdleWait".to_string())
                .spawn(move || Self::restart_in_a_gap(&sup));
        }
    }

    // LOCK: this only looks for a moment without requests and never holds one back, so no screen waits for it.
    fn restart_in_a_gap(sup: &Weak<Self>) {
        while let Some(s) = sup.upgrade() {
            let waits = s.restart_pending() && s.inner.only_when_idle.load(Ordering::Acquire);
            if !waits || s.inner.disposed.load(Ordering::Acquire) {
                return;
            }
            if s.connection().is_none_or(|c| c.pending() == 0) {
                s.check_idle();
            }
            drop(s);
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn request_restart_drain(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        self.add_restart_reason(why);
        if !self.is_running() {
            self.check_idle();
            return;
        }
        self.start_drain();
    }

    // LOCK: the drain takes the pending restart, so a read that finds one starts at most one drain, and `ensure` holds the next read until the new worker runs.
    pub fn drain_if_pending(self: &Arc<Self>) -> bool {
        let pending = self.restart_pending() && !self.inner.only_when_idle.load(Ordering::Acquire);
        if pending && !self.inner.disposed.load(Ordering::Acquire) {
            self.start_drain();
        }
        pending
    }

    fn start_drain(self: &Arc<Self>) {
        if self.inner.draining.swap(true, Ordering::AcqRel) {
            return;
        }
        let sup = self.clone();
        let spawned = thread::Builder::new()
            .name("BetterRecall.WorkerDrain".to_string())
            .spawn(move || sup.drain_and_restart());
        if spawned.is_err() {
            self.inner.draining.store(false, Ordering::Release);
            self.check_idle();
        }
    }

    fn drain_and_restart(self: &Arc<Self>) {
        let started = Instant::now();
        loop {
            match self.connection() {
                None => break,
                Some(c) if c.pending() == 0 => break,
                Some(c) => {
                    if started.elapsed() >= Self::DRAIN_MAX {
                        AgentLog::warn(&format!(
                            "worker restart: {} request(s) still running after {} s; restarting anyway",
                            c.pending(),
                            Self::DRAIN_MAX.as_secs()
                        ));
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let why = self
            .inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(why) = why
            && self.is_running()
        {
            AgentLog::info(&format!(
                "worker restart: {why} changed (drained in {} ms)",
                started.elapsed().as_millis()
            ));
            self.shutdown();
        }
        self.inner.draining.store(false, Ordering::Release);
    }

    pub fn restart_now(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        self.inner.placement.forget_for_restart(why);
        self.restart_in_place_now(why);
    }

    pub fn restart_in_place_now(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        *self
            .inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let active = {
            let st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.in_flight.is_some() || st.conn.as_ref().is_some_and(|c| !c.is_closed())
        };
        if active {
            AgentLog::info(&format!("worker restart: {why} changed (immediate)"));
            let _hold = self.hold_stopped();
        } else {
            let _sd = self
                .inner
                .shutdown_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn request_restart_now(self: &Arc<Self>, why: &str) {
        if self.inner.disposed.load(Ordering::Acquire) {
            return;
        }
        self.add_restart_reason(why);
        let sup = self.clone();
        let why_owned = why.to_string();
        let _ = thread::Builder::new()
            .name("BetterRecall.WorkerRestart".to_string())
            .spawn(move || sup.restart_now(&why_owned));
    }

    pub fn check_now(self: &Arc<Self>) {
        self.check_idle();
    }

    pub fn is_unresponsive(serving_op: &str, serving_ms: i64, silence_ms: i64) -> bool {
        serving_op != "bench" && serving_op != "hello" && serving_ms >= silence_ms
    }

    fn check_idle(self: &Arc<Self>) {
        let now_ms = match self.inner.opts.check_clock {
            Some(ref f) => f(),
            None => tick_count64(),
        };
        let last = self.inner.last_check_ms.swap(now_ms, Ordering::AcqRel);
        if last != i64::MIN && now_ms.saturating_sub(last) > Self::FROZEN_GAP_MS {
            self.inner
                .grace_until_ms
                .store(now_ms + Self::FROZEN_GRACE_MS, Ordering::Release);
            AgentLog::info(&format!(
                "liveness: agent did not run for {} s (sleep, standby or freeze), grace {} s",
                (now_ms - last) / 1000,
                Self::FROZEN_GRACE_MS / 1000
            ));
        }
        let grace = now_ms < self.inner.grace_until_ms.load(Ordering::Acquire);

        // LOCK: Lock order is start_gate before restart_for; drop start_gate before spawning recycle or shutdown threads.
        let c = {
            let st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.conn.as_ref().is_none_or(|c| c.is_closed()) {
                if st.in_flight.is_none() {
                    *self
                        .inner
                        .restart_for
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                }
                return;
            }
            st.conn.clone().unwrap()
        };

        if !grace
            && let Some((op, ms)) = c.oldest()
            && Self::is_unresponsive(
                &op,
                ms,
                self.inner.opts.unresponsive_after.as_millis() as i64,
            )
        {
            AgentLog::warn(&format!(
                "worker not answering ({op} for {} s, {} waiting), restarting it",
                ms / 1000,
                c.pending()
            ));
            let sup = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.WorkerRecycle".to_string())
                .spawn(move || sup.recycle(&c));
            return;
        }

        if c.pending() > 0 || self.inner.draining.load(Ordering::Acquire) {
            return;
        }
        let restart_why = self
            .inner
            .restart_for
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(why) = restart_why {
            AgentLog::info(&format!("worker restart: {why} changed"));
            let sup = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.WorkerRestart".to_string())
                .spawn(move || sup.shutdown());
            return;
        }
        let idle_limit_ms = ((self.inner.idle_exit_s)() as i64 + 15) * 1000;
        if c.idle_ms() > idle_limit_ms {
            AgentLog::info("worker idle, sending shutdown");
            let sup = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.WorkerIdleStop".to_string())
                .spawn(move || sup.shutdown());
        }
    }

    fn recycle(&self, c: &Arc<WorkerConnection>) {
        let pid = {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !st.conn.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, c)) || c.recycled() {
                return;
            }
            self.note_failure();
            let p = st.pid;
            c.set_recycled(true);
            st.conn = None;
            self.retire(p);
            p
        };
        let trace = self.inner.trace.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.note_bad_end(trace.as_deref(), pid, true);
        self.inner.recycled.fetch_add(1, Ordering::AcqRel);
        if pid != 0 {
            self.inner.launcher.kill(pid);
        }
        c.dispose();
    }

    pub fn abort(&self, c: &Arc<WorkerConnection>, why: &str) {
        let pid = {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !st.conn.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, c)) || c.recycled() {
                return;
            }
            let p = st.pid;
            c.set_aborted(true);
            c.set_recycled(true);
            st.conn = None;
            self.retire(p);
            p
        };
        AgentLog::info(&format!("worker stopped: {why}"));
        if pid != 0 {
            self.inner.launcher.kill(pid);
        }
        c.dispose();
    }

    // LOCK: Increment holds before waiting for any in-flight start so ensure() refuses new starts while the hold is active.
    pub fn hold_stopped(&self) -> WorkerHold<'_> {
        self.inner.holds.fetch_add(1, Ordering::AcqRel);
        let hold = WorkerHold { inner: &self.inner };
        let busy = || {
            self.inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight
                .is_some()
        };
        let waited = Instant::now();
        while busy() && waited.elapsed() < self.inner.opts.hold_wait {
            thread::sleep(Duration::from_millis(100));
        }
        if busy() {
            let pid = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pid;
            AgentLog::info("worker start still running under a hold; stopping it");
            self.stop_process(pid);
            let after = Instant::now();
            while busy() && after.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(100));
            }
        }
        self.shutdown();
        self.wait_for_retired();
        hold
    }

    pub fn is_held(&self) -> bool {
        self.inner.holds.load(Ordering::Acquire) > 0
    }

    fn retire(&self, pid: u32) {
        if pid != 0 {
            self.inner
                .retiring
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(pid);
        }
    }

    fn wait_exited(&self, pid: u32, max: Duration) -> bool {
        let until = Instant::now() + max;
        loop {
            if self.inner.launcher.has_exited(pid) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_retired(&self) {
        let pids = std::mem::take(
            &mut *self
                .inner
                .retiring
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for pid in pids {
            let sw = Instant::now();
            if self.wait_exited(pid, RETIRE_WAIT) {
                if sw.elapsed() >= Duration::from_millis(100) {
                    AgentLog::info(&format!(
                        "waited {} ms for the old worker (pid {pid}) to exit",
                        sw.elapsed().as_millis()
                    ));
                }
                continue;
            }
            self.inner.launcher.kill(pid);
            if !self.wait_exited(pid, Duration::from_secs(2)) {
                AgentLog::warn(&format!(
                    "old worker (pid {pid}) still running after kill; going on without it"
                ));
            }
        }
    }

    fn stop_process(&self, pid: u32) {
        if pid == 0 || self.inner.launcher.has_exited(pid) {
            return;
        }
        self.inner.launcher.kill(pid);
        self.wait_exit(pid, KILLED_EXIT_WAIT);
    }

    fn wait_exit(&self, pid: u32, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while !self.inner.launcher.has_exited(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        true
    }

    // LOCK: Take shutdown_gate before start_gate, then release start_gate before blocking pipe I/O or waiting for worker exit.
    pub fn shutdown(&self) {
        let _sd = self
            .inner
            .shutdown_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (c, pid) = {
            let mut st = self
                .inner
                .start_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(conn) = st.conn.take() else {
                return;
            };
            self.retire(st.pid);
            (conn, st.pid)
        };
        self.inner.placement.worker_closing();
        c.set_shutting_down(true);
        let _ = wait_with_timeout(Duration::from_secs(2), &CancelToken::none(), |t| {
            c.send(
                WorkerRequest {
                    id: 0,
                    op: "shutdown".to_string(),
                    ..Default::default()
                },
                &[],
                t,
                false,
            )
        });
        c.dispose();
        if pid != 0 && !self.wait_exit(pid, Duration::from_secs(2)) {
            self.stop_process(pid);
        }
    }

    pub fn dispose(&self) {
        self.inner.disposed.store(true, Ordering::Release);
        {
            let mut stop = self
                .inner
                .timer_stop
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *stop = true;
            self.inner.timer_cv.notify_all();
        }
        if let Some(h) = self
            .timer_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        self.inner.lifetime.cancel();
        let in_flight = self
            .inner
            .start_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .clone();
        if let Some(s) = in_flight {
            let _ = s.wait(&CancelToken::none());
        }
        self.shutdown();
    }
}

impl Drop for WorkerSupervisor {
    fn drop(&mut self) {
        self.dispose();
    }
}

pub fn merge_reasons(current: Option<String>, why: &str) -> String {
    match current {
        Some(cur) if cur.split(", ").any(|r| r == why) => cur,
        Some(cur) if !cur.is_empty() => format!("{cur}, {why}"),
        _ => why.to_string(),
    }
}

pub fn create_worker_pipe(name: &str) -> io::Result<PipeStream> {
    let sid = PipeNames::user_sid()?;
    // PRIVACY: Restrict the worker named pipe DACL to the current user and deny network logons.
    let sddl = WorkerSupervisor::pipe_sddl(&sid);
    let sddl_w = to_wide_z(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sddl_w is NUL-terminated UTF-16 alive for the call and sd is a valid out-pointer freed below via LocalFree.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(core_win32::win32_to_io)?;

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let full_name = format!(r"\\.\pipe\{}", PipeNames::base(name));
    let full_w = to_wide_z(&full_name);
    let open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE;
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: full_w is NUL-terminated UTF-16 and sa points to the live security descriptor sd for the duration of the call.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(full_w.as_ptr()),
            open_mode,
            pipe_mode,
            1,
            0,
            0,
            0,
            Some(&sa),
        )
    };
    // SAFETY: sd was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW and is freed once here.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: handle is an owned valid named pipe handle returned by CreateNamedPipeW and transferred exclusively to PipeStream.
    unsafe { PipeStream::from_raw_handle(handle) }
}

fn client_pid(server: &PipeStream) -> u32 {
    let mut pid = 0u32;
    // SAFETY: server.raw_handle() is a live connected pipe handle owned by server and pid is a valid writable u32.
    if unsafe { GetNamedPipeClientProcessId(server.raw_handle(), &mut pid) }.is_ok() {
        pid
    } else {
        0
    }
}

fn integrity_message() -> String {
    br_core::install_integrity::failure_message_for(br_contracts::InstallLayout::WORKER_EXE)
}

struct ExitWatch {
    source: Arc<CancelSource>,
    code: Arc<Mutex<Option<i32>>>,
    done: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl ExitWatch {
    const POLL: Duration = Duration::from_millis(100);

    fn start(launcher: Arc<dyn WorkerLauncher>, pid: u32, parent: &CancelToken) -> Self {
        let source = Arc::new(CancelSource::linked(parent));
        let code = Arc::new(Mutex::new(None));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let (src, code_bg, done_bg) = (source.clone(), code.clone(), done.clone());
        let thread = thread::Builder::new()
            .name("BetterRecall.WorkerExitWatch".to_string())
            .spawn(move || {
                let (lock, cv) = &*done_bg;
                let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*finished {
                    if let Some(c) = launcher.exit_code(pid) {
                        *code_bg.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
                        src.cancel();
                        return;
                    }
                    finished = cv
                        .wait_timeout(finished, Self::POLL)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            })
            .ok();
        Self {
            source,
            code,
            done,
            thread,
        }
    }

    fn token(&self) -> CancelToken {
        self.source.token()
    }

    fn finish(mut self) -> Option<i32> {
        {
            let (lock, cv) = &*self.done;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        *self.code.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn wait_with_timeout<T, E>(
    timeout: Duration,
    parent: &CancelToken,
    op: impl FnOnce(&CancelToken) -> Result<T, E>,
) -> Result<T, E> {
    let child = Arc::new(CancelSource::new());
    let child_for_parent = child.clone();
    let _reg = parent.on_cancel(move || child_for_parent.cancel());

    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let done_bg = done.clone();
    let child_bg = child.clone();
    let timer = thread::Builder::new()
        .name("BetterRecall.Timeout".to_string())
        .spawn(move || {
            let (lock, cv) = &*done_bg;
            let g = lock.lock().unwrap_or_else(|e| e.into_inner());
            if *g {
                return;
            }
            let (g2, _) = cv
                .wait_timeout_while(g, timeout, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            if !*g2 {
                child_bg.cancel();
            }
        })
        .ok();

    let res = op(&child.token());
    {
        let (lock, cv) = &*done;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = true;
        cv.notify_all();
    }
    if let Some(h) = timer {
        let _ = h.join();
    }
    res
}

pub struct WorkerHold<'a> {
    inner: &'a SupervisorInner,
}

impl Drop for WorkerHold<'_> {
    fn drop(&mut self) {
        self.inner.holds.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn worker_work_dir(home: &Path) -> PathBuf {
    DataPaths::ensure_run_dir(home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_work_dir_is_outside_install_and_worker_folders() {
        let _why = br_testwhy::why!("5cecacf: Intel GPU driver wrote kernel.errors.txt into the signed install dir causing worker exit 86; worker cwd must live in home cache/run");
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("worker-cwd-{}", std::process::id()));
        let install_dir = root.join("install");
        let worker_dir = install_dir.join("worker");
        let home = root.join("home");

        let dir = worker_work_dir(&home);
        assert!(dir.is_dir(), "work dir must be created: {}", dir.display());
        assert!(
            !dir.starts_with(&install_dir),
            "work dir {} must not be inside install dir {}",
            dir.display(),
            install_dir.display()
        );
        assert!(
            !dir.starts_with(&worker_dir),
            "work dir {} must not be inside worker dir {}",
            dir.display(),
            worker_dir.display()
        );
        assert!(
            dir.starts_with(&home),
            "work dir {} should live under home {}",
            dir.display(),
            home.display()
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
