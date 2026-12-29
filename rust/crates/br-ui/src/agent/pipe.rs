// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Live named-pipe `PipeAgent: AgentApi`, `AgentExitWatch`, `UiExitPolicy`, and `AgentStart`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use br_contracts as c;
use br_contracts::gate_names::gate_rule_wire;
use br_contracts::{DataPaths, PipeNames};
use br_core::{CancelSource, CancelToken};
use chrono::{DateTime, Utc};
use serde_json::Value;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::PCWSTR;

use crate::agent::client::{
    AgentClient, OneShotClient, PipeTrust, WireAgentApi, chat_stream, models_download_stream,
    update_download_stream,
};
use crate::agent::convert;
use crate::agent::subscription::{StatusSubscription, SubscriptionEvent};
use crate::mock::{AgentApi, AgentError, AgentErrorKind, AgentErrors, types as ui};

#[derive(Debug, Clone)]
pub enum PipeUiEvent {
    StatusChanged,
    StoreRetry,
    ConnectionChanged,
    Reconnected,
    LockedChanged { locked: bool, first: bool },
    SettingsLoaded,
    ConsentNeeded,
    Removed(c::RemovedEvent),
    AgentExited,
}

pub struct UiExitPolicy;

impl UiExitPolicy {
    pub fn should_exit(agent_exited: bool, launcher_visible: bool, main_visible: bool) -> bool {
        agent_exited && !launcher_visible && !main_visible
    }
}

pub struct AgentStart;

impl AgentStart {
    pub fn agent_path(ui_base_dir: &Path) -> Option<PathBuf> {
        let path = PipeTrust::installed_agent_path(ui_base_dir);
        path.is_file().then_some(path)
    }

    pub fn try_start(ui_base_dir: &Path) -> bool {
        let Some(path) = Self::agent_path(ui_base_dir) else {
            return false;
        };
        let mut cmd = Command::new(&path);
        cmd.current_dir(br_contracts::DataPaths::ensure_run_dir(
            &br_contracts::DataPaths::home(),
        ));
        cmd.spawn().is_ok()
    }
}

#[derive(Clone, Copy)]
struct SendHandle(usize);

impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as usize)
    }
    fn as_handle(self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }
}

struct WatchState {
    pid: i32,
    raised: i32,
    disposed: bool,
    watch_failed: bool,
    proc_handle: Option<SendHandle>,
    stop_event: Option<SendHandle>,
    thread: Option<JoinHandle<()>>,
}

pub struct AgentExitWatch {
    state: Mutex<WatchState>,
    on_exit: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl AgentExitWatch {
    pub fn new(on_exit: Option<Arc<dyn Fn() + Send + Sync>>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WatchState {
                pid: 0,
                raised: 0,
                disposed: false,
                watch_failed: false,
                proc_handle: None,
                stop_event: None,
                thread: None,
            }),
            on_exit: Mutex::new(on_exit),
        })
    }

    pub fn set_on_exit(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.on_exit.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn pid(&self) -> i32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pid
    }

    #[cfg(test)]
    pub fn has_exited(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pid > 0 && st.raised == st.pid
    }

    fn mark_watch_failed(&self, pid: i32) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pid == pid {
            st.watch_failed = true;
        }
    }

    pub fn watch(self: &Arc<Self>, pid: i32) {
        if pid <= 0 {
            return;
        }
        // LOCK: take handles and release state before signaling and joining old_thread so watch never deadlocks with raise().
        let (old_stop, old_thread, old_proc) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.disposed || pid == st.pid {
                return;
            }
            st.pid = pid;
            st.raised = 0;
            st.watch_failed = false;
            (
                st.stop_event.take(),
                st.thread.take(),
                st.proc_handle.take(),
            )
        };

        if let Some(stop) = old_stop {
            // SAFETY: old_stop is an owned event handle taken from WatchState and kept open until old_thread joins below.
            unsafe {
                let _ = SetEvent(stop.as_handle());
            }
        }
        if let Some(t) = old_thread {
            let _ = t.join();
        }
        if let Some(stop) = old_stop {
            // SAFETY: old_thread has joined so no waiters remain on old_stop; close it once here.
            unsafe {
                let _ = CloseHandle(stop.as_handle());
            }
        }
        if let Some(proc_h) = old_proc {
            // SAFETY: old_thread has joined so old_proc is closed once here.
            unsafe {
                let _ = CloseHandle(proc_h.as_handle());
            }
        }

        // SAFETY: OpenProcess takes plain integer flags and a positive pid, returning a new owned handle on success.
        let proc_h = match unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid as u32,
            )
        } {
            Ok(h) => h,
            Err(e) => {
                if e.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                    self.raise(pid);
                } else {
                    self.mark_watch_failed(pid);
                }
                return;
            }
        };

        // SAFETY: proc_h is a valid owned process handle opened with PROCESS_SYNCHRONIZE above.
        let wait0 = unsafe { WaitForSingleObject(proc_h, 0) };
        if wait0 == WAIT_OBJECT_0 {
            // SAFETY: proc_h is owned by this function and closed once on the early-exit path.
            unsafe {
                let _ = CloseHandle(proc_h);
            }
            self.raise(pid);
            return;
        }
        if wait0 != WAIT_TIMEOUT {
            // SAFETY: proc_h is owned by this function and closed once on error.
            unsafe {
                let _ = CloseHandle(proc_h);
            }
            self.mark_watch_failed(pid);
            return;
        }

        // SAFETY: unnamed manual-reset stop event with default security attributes.
        let Ok(stop_ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            // SAFETY: proc_h is owned by this function and closed once because stop_ev creation failed.
            unsafe {
                let _ = CloseHandle(proc_h);
            }
            self.mark_watch_failed(pid);
            return;
        };

        let proc_s = SendHandle::from_handle(proc_h);
        let stop_s = SendHandle::from_handle(stop_ev);
        let weak = Arc::downgrade(self);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.disposed || st.pid != pid {
            // SAFETY: handles were never published to WatchState or the watcher thread and are closed once here.
            unsafe {
                let _ = CloseHandle(proc_h);
                let _ = CloseHandle(stop_ev);
            }
            return;
        }
        st.proc_handle = Some(proc_s);
        st.stop_event = Some(stop_s);
        st.thread = thread::Builder::new()
            .name("br-ui-agent-watch".into())
            .spawn(move || {
                let handles = [proc_s.as_handle(), stop_s.as_handle()];
                // SAFETY: proc_s and stop_s stay open in WatchState until watch() or dispose() joins this thread.
                let res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if res == WAIT_OBJECT_0
                    && let Some(this) = weak.upgrade()
                {
                    this.raise(pid);
                }
            })
            .ok();
    }

    pub fn is_alive(&self) -> bool {
        // LOCK: hold state across the 0 ms wait so watch() or dispose() cannot close the handle under it; release before raise().
        let (pid, wait) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.disposed {
                return false;
            }
            if st.pid <= 0 {
                return true;
            }
            if st.raised == st.pid {
                return false;
            }
            if st.watch_failed {
                return true;
            }
            let Some(proc_h) = st.proc_handle else {
                return true;
            };
            // SAFETY: proc_h was opened with PROCESS_SYNCHRONIZE and stays open while the state lock is held; the wait does not block.
            (st.pid, unsafe { WaitForSingleObject(proc_h.as_handle(), 0) })
        };
        if wait == WAIT_TIMEOUT {
            return true;
        }
        self.raise(pid);
        false
    }

    fn raise(&self, pid: i32) {
        // LOCK: release state before locking on_exit and running the callback so callbacks cannot deadlock with AgentExitWatch.
        let should_fire = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.disposed || st.pid != pid || st.raised == pid {
                false
            } else {
                st.raised = pid;
                true
            }
        };
        if should_fire
            && let Some(cb) = self
                .on_exit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        {
            cb();
        }
    }

    pub fn dispose(&self) {
        // LOCK: take handles and release state before joining the watcher thread so raise() can finish cleanly.
        let (stop, thread, proc_h) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.disposed = true;
            (
                st.stop_event.take(),
                st.thread.take(),
                st.proc_handle.take(),
            )
        };
        if let Some(s) = stop {
            // SAFETY: s is an owned event handle taken from WatchState and kept open until thread joins below.
            unsafe {
                let _ = SetEvent(s.as_handle());
            }
        }
        if let Some(t) = thread {
            let _ = t.join();
        }
        if let Some(s) = stop {
            // SAFETY: watcher thread has joined so no waiters remain on s; close it once here.
            unsafe {
                let _ = CloseHandle(s.as_handle());
            }
        }
        if let Some(p) = proc_h {
            // SAFETY: watcher thread has joined so p is closed once here.
            unsafe {
                let _ = CloseHandle(p.as_handle());
            }
        }
    }
}

impl Drop for AgentExitWatch {
    fn drop(&mut self) {
        self.dispose();
    }
}

struct CachedState {
    status: ui::AgentStatus,
    has_status: bool,
    lock_known: bool,
    settings: ui::Settings,
    settings_loaded: bool,
    password_status: ui::PasswordStatus,
    ai_status: ui::AiStatus,
    models_list: ui::ModelsList,
    update_status: ui::UpdateStatus,
    connection: AgentErrorKind,
    agent_exited: bool,
    password_fallback: bool,
    subscription_connects: u32,
    models_refreshed_at: Option<std::time::Instant>,
    subscription_pid: i32,
    last_presence: Option<&'static str>,
}

impl Default for CachedState {
    fn default() -> Self {
        Self {
            status: ui::AgentStatus {
                capturing: false,
                paused: false,
                paused_until: None,
                pause_reason: None,
                locked: false,
                unlocked_until: None,
                audio: ui::AudioState::default(),
                queue: ui::QueueState { pending: 0 },
                device: String::new(),
                store: ui::StoreStats {
                    rows: 0,
                    bytes: 0,
                    thumb_bytes: 0,
                    oldest: None,
                    newest: None,
                    pending_embeddings: 0,
                    vectors: 0,
                },
                retention_days: 30,
                hotkeys_failed: Vec::new(),
                warnings: Vec::new(),
                user_paused: false,
                unlock_needs: "none".to_string(),
                pause_detail: None,
                wrong_account: false,
                developer_mode_used: false,
                reindex: None,
                gpu_yield: None,
                capture_drops: None,
                replay_text: None,
                index_queue: None,
                nsfw_engine: None,
                amd_ep: None,
                fallbacks: Vec::new(),
                excluded_visible: false,
                bypass: Vec::new(),
                bypass_programs: Vec::new(),
                update_offer: None,
                exits: Default::default(),
            },

            has_status: false,
            lock_known: false,
            settings: ui::Settings::default(),
            settings_loaded: false,
            password_status: ui::PasswordStatus {
                set: false,
                hello_available: true,
                retry_after_s: 0,
            },
            ai_status: ui::AiStatus {
                enabled: false,
                key_set: false,
                provider: "gemini".to_string(),
                model: String::new(),
                endpoint: String::new(),
                usage: None,
                local: false,
            },
            models_list: ui::ModelsList {
                models_dir: String::new(),
                repo: String::new(),
                revision: String::new(),
                components: Vec::new(),
                full_bytes: 0,
                minimal_bytes: 0,
                lite_bytes: 0,
                variant_bytes: 0,
                free_bytes: 0,
                downloading: false,
                needed: Vec::new(),
                waits_for_unmetered: Vec::new(),
                agent_download: None,
            },
            update_status: ui::UpdateStatus {
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                latest_version: None,
                available: false,
                can_install: true,
                reason: None,
                notes_url: None,
                published_at: None,
                installer_bytes: None,
                state: "idle".to_string(),
                downloaded_version: None,
                last_check: None,
                auto: false,
                error: None,
                trust_version: None,
                trust_expires: None,
                trust_expiring_soon: false,
                installed_signed_by: None,
                latest_signed_by: None,
                waits_for_unmetered: false,
                metered_download: false,
                model_bytes: None,
                last_result: None,
            },
            connection: AgentErrorKind::None,
            agent_exited: false,
            password_fallback: false,
            subscription_connects: 0,
            models_refreshed_at: None,
            subscription_pid: 0,
            last_presence: None,
        }
    }
}

pub struct PipeAgent {
    pipe_name: String,
    trust: PipeTrust,
    ui_exe_dir: PathBuf,
    main_client: Arc<AgentClient>,
    media_client: Arc<AgentClient>,
    one_shot_client: Arc<OneShotClient>,
    subscription: StatusSubscription,
    exit_watch: Arc<AgentExitWatch>,
    state: Arc<RwLock<CachedState>>,
    describe_session: Mutex<Option<(String, AgentClient)>>,
    store_missed: Arc<AtomicBool>,
    event_tx: async_channel::Sender<PipeUiEvent>,
    cancel: CancelSource,
    started: AtomicBool,
}

impl PipeAgent {
    fn after_password_unlock(&self, unlocked: bool) -> bool {
        if unlocked {
            self.state.write().unwrap().password_fallback = false;
            self.set_locked(false);
            let last = self.state.read().unwrap().last_presence;
            if last == Some("background") {
                let _ = self.send_main_raw("presence background");
            }
        }
        self.refresh_status();
        unlocked
    }

    pub fn new(ui_exe_dir: PathBuf, event_tx: async_channel::Sender<PipeUiEvent>) -> Arc<Self> {
        let sid = PipeNames::user_sid().unwrap_or_default();
        let home = DataPaths::home();
        let pipe_name = PipeNames::ui(&sid, &home);
        let expected_agent = PipeTrust::installed_agent_path(&ui_exe_dir);
        let trust = PipeTrust::InstalledAgent(expected_agent);
        Self::with_pipe(pipe_name, trust, ui_exe_dir, event_tx)
    }

    pub fn with_pipe(
        pipe_name: impl Into<String>,
        trust: PipeTrust,
        ui_exe_dir: PathBuf,
        event_tx: async_channel::Sender<PipeUiEvent>,
    ) -> Arc<Self> {
        let pipe = pipe_name.into();
        let state = Arc::new(RwLock::new(CachedState::default()));
        let exit_watch = AgentExitWatch::new(None);
        let store_missed = Arc::new(AtomicBool::new(false));
        let (pipe_name, pipe_trust, missed) = (pipe.clone(), trust.clone(), store_missed.clone());
        let client = move || AgentClient::new(pipe_name.clone(), pipe_trust.clone()).noting_missed(missed.clone());
        let (main_client, media_client) = (Arc::new(client()), Arc::new(client()));
        let one_shot_client = Arc::new(OneShotClient::new(client, Some(main_client.clone())));
        let subscription = StatusSubscription::new(pipe.clone(), trust.clone());

        let agent = Arc::new(Self {
            pipe_name: pipe,
            trust,
            ui_exe_dir,
            main_client,
            media_client,
            one_shot_client,
            subscription,
            exit_watch,
            state,
            describe_session: Mutex::new(None),
            store_missed,
            event_tx,
            cancel: CancelSource::new(),
            started: AtomicBool::new(false),
        });

        let weak_exit = Arc::downgrade(&agent);
        agent.exit_watch.set_on_exit(Arc::new(move || {
            if let Some(this) = weak_exit.upgrade() {
                this.state.write().unwrap().agent_exited = true;
                this.emit(PipeUiEvent::AgentExited);
            }
        }));

        agent
    }

    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak_sub = Arc::downgrade(self);
        self.subscription.start(Arc::new(move |ev| {
            if let Some(this) = weak_sub.upgrade() {
                this.on_subscription_event(ev);
            }
        }));

        let this = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("br-ui-pipe-init".into())
            .spawn(move || {
                let _ = this.reload_settings();
                this.refresh_status();
                this.refresh_password_status();
                this.refresh_ai_status();
                this.refresh_models_list();
                this.refresh_update_status();
            });
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
        self.exit_watch.dispose();
        self.subscription.stop();
        self.main_client.close();
        self.media_client.close();
        if let Some((_, c)) = self.describe_session.lock().unwrap().take() {
            c.close();
        }
    }

    fn emit(&self, ev: PipeUiEvent) {
        let _ = self.event_tx.try_send(ev);
    }

    fn ct(&self) -> CancelToken {
        self.cancel.token()
    }

    fn new_run_client(&self) -> AgentClient {
        AgentClient::new(self.pipe_name.clone(), self.trust.clone())
    }

    fn before_hello(&self) -> crate::platform::TopmostLowered {
        let pid = self.main_client.server_pid();
        // SAFETY: AllowSetForegroundWindow takes plain integer process IDs and grants foreground focus to the Windows Hello prompt.
        unsafe {
            if pid > 0 {
                let _ = AllowSetForegroundWindow(pid as u32);
            }
            let _ = AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
        }
        if let Some(hwnd) = crate::platform::own_foreground_window() {
            let _ = self.send_main_raw(&format!("hello-owner {hwnd}"));
        }
        crate::platform::lower_own_topmost()
    }

    fn send_main_raw(&self, line: &str) -> crate::agent::client::RawAgentResult {
        let r = self.main_client.send(line, &self.ct());
        self.on_classified(r.kind, self.main_client.server_pid());
        r
    }

    fn send_media_raw(&self, line: &str) -> crate::agent::client::RawAgentResult {
        let r = self.media_client.send(line, &self.ct());
        self.on_classified(r.kind, self.media_client.server_pid());
        r
    }

    fn watch_pid(&self, pid: i32) {
        if pid > 0 {
            if pid != self.exit_watch.pid() {
                self.state.write().unwrap().agent_exited = false;
            }
            self.exit_watch.watch(pid);
        }
    }

    fn on_classified(&self, kind: AgentErrorKind, pid: i32) {
        match kind {
            AgentErrorKind::Locked => {
                self.set_connection(AgentErrorKind::None);
                self.set_locked(true);
            }
            AgentErrorKind::NotOpen => {
                self.set_connection(AgentErrorKind::None);
                let this_pid = pid;
                self.watch_pid(this_pid);
            }
            AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted => {
                self.set_connection(kind);
            }
            _ => {
                self.set_connection(AgentErrorKind::None);
            }
        }
        if !matches!(
            kind,
            AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
        ) {
            self.watch_pid(pid);
        }
    }

    fn set_connection(&self, kind: AgentErrorKind) {
        let (changed, reconnected) = {
            let mut st = self.state.write().unwrap();
            if st.connection == kind {
                return;
            }
            let was_down = matches!(
                st.connection,
                AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
            );
            st.connection = kind;
            let reconnected = was_down && kind == AgentErrorKind::None;
            if reconnected {
                st.agent_exited = false;
                st.password_fallback = false;
            }
            (true, reconnected)
        };
        if changed {
            self.emit(PipeUiEvent::ConnectionChanged);
        }
        if reconnected {
            self.emit(PipeUiEvent::Reconnected);
        }
    }

    fn set_locked(&self, locked: bool) {
        let first = {
            let mut st = self.state.write().unwrap();
            let first = !std::mem::replace(&mut st.lock_known, true);
            if st.status.locked == locked {
                return;
            }
            st.status.locked = locked;
            first
        };
        if locked {
            self.close_describe_session();
        }
        self.emit(PipeUiEvent::LockedChanged { locked, first });
    }

    fn close_describe_session(&self) {
        let session = self.describe_session.lock().unwrap().take();
        if let Some((_, c)) = session {
            c.close();
        }
    }

    fn apply_status(&self, status: ui::AgentStatus, pid: i32) {
        self.watch_pid(pid);
        let locked = status.locked;
        let store_may_be_open =
            !locked && !matches!(status.pause_reason.as_deref(), Some("keylocked" | "keylost" | "storeerror" | br_contracts::PAUSE_HISTORY_NEWER));
        let (lock_changed, first) = {
            let mut st = self.state.write().unwrap();
            let lc = st.status.locked != locked;
            let first = !std::mem::replace(&mut st.lock_known, true);
            st.status = status;
            st.has_status = true;
            (lc, first)
        };
        if lock_changed {
            if locked {
                self.close_describe_session();
            }
            self.emit(PipeUiEvent::LockedChanged { locked, first });
        }
        self.emit(PipeUiEvent::StatusChanged);
        if store_may_be_open && self.store_missed.swap(false, Ordering::AcqRel) {
            self.emit(PipeUiEvent::StoreRetry);
        }
    }

    fn on_subscription_event(self: &Arc<Self>, ev: SubscriptionEvent) {
        match ev {
            SubscriptionEvent::Connected { server_pid } => {
                self.watch_pid(server_pid);
                let should_reload = {
                    let mut st = self.state.write().unwrap();
                    st.subscription_connects = st.subscription_connects.saturating_add(1);
                    st.subscription_pid = server_pid;
                    st.subscription_connects > 1 || !st.settings_loaded
                };
                if should_reload {
                    let this = Arc::clone(self);
                    let _ = thread::Builder::new()
                        .name("br-ui-sub-reload".into())
                        .spawn(move || {
                            let _ = this.reload_settings();
                            this.refresh_password_status();
                            this.refresh_ai_status();
                            this.refresh_models_list();
                            this.refresh_update_status();
                        });
                }
            }
            SubscriptionEvent::Status(status) => {
                self.set_connection(AgentErrorKind::None);
                let pid = self.state.read().unwrap().subscription_pid;
                let pid = if pid > 0 { pid } else { self.main_client.server_pid() };
                self.apply_status(status, pid);
                let due = {
                    let mut st = self.state.write().unwrap();
                    let due = st
                        .models_refreshed_at
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60));
                    if due {
                        st.models_refreshed_at = Some(std::time::Instant::now());
                    }
                    due
                };
                if due {
                    let this = Arc::clone(self);
                    let _ = thread::Builder::new()
                        .name("br-ui-models-refresh".into())
                        .spawn(move || this.refresh_models_list());
                }
            }
            SubscriptionEvent::Removed(rem) => {
                self.emit(PipeUiEvent::Removed(rem));
            }
            SubscriptionEvent::Disconnected(reason) => {
                self.set_connection(reason);
            }
        }
    }

    fn send_settings_line(
        &self,
        line: &str,
        check_consent: bool,
    ) -> Result<ui::Settings, AgentError> {
        let updated = self.send_main_raw(line).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            convert::parse_settings(d).map_err(|_| ())
        })?;
        self.apply_cached_settings(updated.clone(), check_consent);
        Ok(updated)
    }

    fn settings_diff_and_send(&self, mut next: ui::Settings) -> Result<ui::Settings, AgentError> {
        let orig = self.state.read().unwrap().settings.clone();
        // PRIVACY: these change only through their own commands, so an older copy in an open page never writes them back.
        next.security.bypass = orig.security.bypass.clone();
        next.ipc.read_clients = orig.ipc.read_clients.clone();
        next.ipc.read_blocked = orig.ipc.read_blocked.clone();
        next.ui.bypass_notice = orig.ui.bypass_notice;
        next.ui.hardware_notice = orig.ui.hardware_notice.clone();
        next.performance.hardware_moved = orig.performance.hardware_moved;
        let orig_val =
            serde_json::to_value(&orig).map_err(|e| AgentError::server(e.to_string()))?;
        let next_val =
            serde_json::to_value(&next).map_err(|e| AgentError::server(e.to_string()))?;
        let diff = convert::settings_diff_value(&orig_val, &next_val);
        let line = match convert::settings_diff_request_line(&diff) {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(orig),
            Err(msg) => return Err(AgentError::server(msg)),
        };
        self.send_settings_line(&line, false)
    }

    fn send_single_setting(&self, key: &str, val: Value) -> Result<ui::Settings, AgentError> {
        let partial = convert::single_setting_json(key, val)
            .ok_or_else(|| AgentError::server("Invalid setting key."))?;
        let line = format!(
            "settings set {}",
            serde_json::to_string(&partial).unwrap_or_default()
        );
        self.send_settings_line(&line, false)
    }

    fn fetch_settings(&self, check_consent: bool) -> Result<ui::Settings, AgentError> {
        self.send_settings_line("settings get", check_consent)
    }

    fn apply_cached_settings(&self, updated: ui::Settings, check_consent: bool) {
        let needs_consent = check_consent && !updated.capture.consented;
        {
            let mut st = self.state.write().unwrap();
            st.settings = updated;
            st.settings_loaded = true;
        }
        self.emit(PipeUiEvent::SettingsLoaded);
        if needs_consent {
            self.emit(PipeUiEvent::ConsentNeeded);
        }
    }
}

impl Drop for PipeAgent {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct McpTemporaryList {
    temporary: Vec<ui::McpTemporaryApproval>,
}

pub(super) fn bypass_on_line(features: &[c::bypass::BypassFeature], minutes: i64, long_confirmed: bool) -> String {
    let ids: Vec<&str> = features.iter().map(|f| f.id()).collect();
    format!(
        "bypass {}",
        serde_json::json!({ "features": ids, "minutes": minutes, "longConfirmed": long_confirmed })
    )
}

impl PipeAgent {
    fn access_unit(&self, line: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let res = WireAgentApi::new(&*self.main_client).gate_unit(line, &ct);
        self.refresh_status();
        res
    }
}

impl AgentApi for PipeAgent {
    fn is_live(&self) -> bool {
        true
    }

    fn connection_state(&self) -> AgentErrorKind {
        self.state.read().unwrap().connection
    }

    fn has_status(&self) -> bool {
        self.state.read().unwrap().has_status
    }

    fn password_fallback(&self) -> bool {
        self.state.read().unwrap().password_fallback
    }

    fn is_agent_dead(&self) -> bool {
        if self.state.read().unwrap().agent_exited || !self.exit_watch.is_alive() {
            return true;
        }
        let st = self.state.read().unwrap();
        st.agent_exited
            || (self.exit_watch.pid() == 0
                && matches!(
                    st.connection,
                    AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
                ))
    }

    fn ui_exe_dir(&self) -> Option<PathBuf> {
        Some(self.ui_exe_dir.clone())
    }

    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn status(&self) -> ui::AgentStatus {
        self.state.read().unwrap().status.clone()
    }

    fn settings(&self) -> ui::Settings {
        self.state.read().unwrap().settings.clone()
    }

    fn status_known(&self) -> bool {
        self.state.read().unwrap().has_status
    }

    fn settings_known(&self) -> bool {
        self.state.read().unwrap().settings_loaded
    }

    fn apply_settings(&self, next: ui::Settings) -> Result<ui::Settings, AgentError> {
        let updated = self.settings_diff_and_send(next)?;
        self.refresh_ai_status();
        self.refresh_password_status();
        Ok(updated)
    }

    fn set_bool_setting(&self, key: &str, value: bool) -> Result<ui::Settings, AgentError> {
        self.send_single_setting(key, Value::Bool(value))
    }

    fn set_string_setting(&self, key: &str, value: String) -> Result<ui::Settings, AgentError> {
        self.send_single_setting(key, Value::String(value))
    }

    fn set_int_setting(&self, key: &str, value: i64) -> Result<ui::Settings, AgentError> {
        self.send_single_setting(key, Value::Number(value.into()))
    }

    fn settings_effective(&self) -> Result<ui::EffectiveSettingsReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).settings_effective(&ct)
    }

    fn performance_estimate(&self) -> Result<ui::PerformanceEstimateReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).performance_estimate(&ct)
    }

    fn refresh_status(&self) {
        let r = self.send_main_raw("status").into_typed(|d| {
            let st: c::AgentStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_status(st))
        });
        if let Ok(st) = r {
            self.apply_status(st, self.main_client.server_pid());
        }
    }

    fn refresh_settings(&self) -> Result<ui::Settings, AgentError> {
        self.fetch_settings(false)
    }

    fn reload_settings(&self) -> Result<ui::Settings, AgentError> {
        self.fetch_settings(true)
    }

    fn reset_settings(&self) -> Result<ui::Settings, AgentError> {
        let updated = self.send_main_raw("settings reset").into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            convert::parse_settings(d).map_err(|_| ())
        })?;
        self.apply_cached_settings(updated.clone(), false);
        self.refresh_status();
        Ok(updated)
    }

    fn refresh_password_status(&self) {
        let r = self.send_main_raw("password").into_typed(|d| {
            let ps: c::PasswordStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_password_status(ps))
        });
        if let Ok(ps) = r {
            self.state.write().unwrap().password_status = ps;
        }
    }

    fn refresh_ai_status(&self) {
        let r = self.send_main_raw("ai").into_typed(|d| {
            let ai: c::AiStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_ai_status(ai))
        });
        if let Ok(ai) = r {
            self.state.write().unwrap().ai_status = ai;
        }
    }

    fn refresh_models_list(&self) {
        let _ = self.try_refresh_models_list();
    }

    fn try_refresh_models_list(&self) -> Result<ui::ModelsList, AgentError> {
        let m = self.send_main_raw("models list").into_typed(convert::read_models_list)?;
        self.state.write().unwrap().models_list = m.clone();
        Ok(m)
    }

    fn refresh_update_status(&self) {
        let r = self.send_main_raw("update status").into_typed(|d| {
            let u: c::UpdateStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_update_status(u))
        });
        if let Ok(u) = r {
            self.state.write().unwrap().update_status = u;
        }
    }

    fn pause(&self, seconds: Option<u32>) -> Result<(), AgentError> {
        let line = match seconds {
            Some(s) => format!("pause {s}"),
            None => "pause".to_string(),
        };
        self.send_main_raw(&line).into_unit()?;
        self.refresh_status();
        Ok(())
    }

    fn resume(&self) -> Result<(), AgentError> {
        self.send_main_raw("resume").into_unit()?;
        self.refresh_status();
        Ok(())
    }

    fn export_logs(&self, path: &str, ui_text: &str) -> Result<(u64, usize), AgentError> {
        let req = serde_json::json!({ "path": path, "ui": ui_text });
        self.send_main_raw(&format!("logs-export {req}"))
            .into_typed(|d| {
                Ok((
                    d.get("bytes").and_then(|v| v.as_u64()).ok_or(())?,
                    d.get("logFiles").and_then(|v| v.as_u64()).ok_or(())? as usize,
                ))
            })
    }

    fn lock(&self) -> Result<(), AgentError> {
        self.send_main_raw("lock").into_unit()?;
        self.set_locked(true);
        self.refresh_status();
        Ok(())
    }

    fn unlock(&self, secret: Option<&str>) -> Result<DateTime<Utc>, AgentError> {
        let _topmost = secret
            .is_none_or(str::is_empty)
            .then(|| self.before_hello());
        let line = match secret {
            Some(p) if !p.is_empty() => format!("unlock {p}"),
            _ => "unlock".to_string(),
        };
        let raw = self.send_main_raw(&line);
        if !raw.ok && raw.error.as_deref() == Some(AgentErrors::HELLO_MISSING) {
            self.state.write().unwrap().password_fallback = true;
        }
        let reply: c::UnlockReply =
            raw.into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))?;
        if !reply.unlocked {
            return Err(AgentError::from_wire(
                AgentErrorKind::Server,
                Some(AgentErrors::UNLOCK_CANCELLED),
            ));
        }
        self.state.write().unwrap().password_fallback = false;
        self.set_locked(false);
        let last = self.state.read().unwrap().last_presence;
        if last == Some("background") {
            let _ = self.send_main_raw("presence background");
        }
        self.refresh_status();
        Ok(reply.until.unwrap_or_else(Utc::now))
    }

    fn confirm_presence(&self, secret: Option<&str>) -> Result<(), AgentError> {
        self.confirm_presence_until(secret, &CancelToken::none())
    }

    // PRIVACY: the check has its own connection; when the dialog is closed the connection ends, so the agent closes the Windows prompt and counts no presence.
    fn confirm_presence_until(&self, secret: Option<&str>, ct: &CancelToken) -> Result<(), AgentError> {
        let _topmost = secret
            .is_none_or(str::is_empty)
            .then(|| self.before_hello());
        let mut line = String::from("confirm-presence");
        if let Some(p) = secret.filter(|p| !p.is_empty()) {
            line.push(' ');
            line.push_str(p);
        }
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let run = self.new_run_client();
        let r = run.send(&line, &source.token());
        if !source.token().is_cancelled() {
            self.on_classified(r.kind, run.server_pid());
        }
        run.close();
        r.into_unit()
    }

    fn ui_presence(&self, presence: &'static str) {
        self.state.write().unwrap().last_presence = Some(presence);
        if self.send_main_raw(&format!("presence {presence}")).ok && presence == "background" {
            self.refresh_status();
        }
    }

    fn consent(&self) -> Result<(), AgentError> {
        self.send_main_raw("consent").into_unit()?;
        let _ = self.refresh_settings();
        self.refresh_status();
        Ok(())
    }

    fn panic_flush(&self) -> Result<(), AgentError> {
        self.send_main_raw("panic").into_unit()?;
        self.refresh_status();
        Ok(())
    }

    fn search(&self, query: &ui::SearchQuery) -> Result<ui::SearchResponse, AgentError> {
        let ct = self.ct();
        let line = convert::build_search_line(query);
        let r = self.one_shot_client.send(&line, &ct);
        let pid = self.one_shot_client.server_pid();
        let pid = if pid > 0 { pid } else { self.main_client.server_pid() };
        self.on_classified(r.kind, pid);
        r.into_typed(|d| {
            let resp: c::SearchResponse = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_search_response(resp))
        })
    }

    fn get_capture(&self, id: &str) -> Result<ui::CaptureDetail, AgentError> {
        let line = format!("get {id}");
        self.send_media_raw(&line).into_typed(|d| {
            let det: c::CaptureDetail = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_capture_detail(det))
        })
    }

    fn thumb(&self, id: &str, width: i32) -> Result<Option<Vec<u8>>, AgentError> {
        let line = format!("thumb {id} {}", width.clamp(64, 1280));
        let t = self
            .send_media_raw(&line)
            .into_typed(convert::parse_thumb_data)?;
        Ok(Some(t.bytes))
    }

    fn capture_info(&self, id: &str) -> Result<Option<c::CaptureInfo>, AgentError> {
        let line = format!("info {id}");
        self.send_media_raw(&line).into_typed(|d| {
            let info: c::CaptureInfo = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(Some(info))
        })
    }

    fn keyframe(&self, id: &str) -> Result<Option<Vec<u8>>, AgentError> {
        let line = format!("keyframe {id}");
        let t = self
            .send_media_raw(&line)
            .into_typed(convert::parse_thumb_data)?;
        Ok(Some(t.bytes))
    }

    fn timeline_days(&self, starts: &[DateTime<Utc>]) -> Result<Vec<i64>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).timeline_days(starts, &ct).inspect_err(|e| {
            self.on_classified(e.kind, self.main_client.server_pid());
        })
    }

    fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<ui::CaptureMeta>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .timeline(from, to, Some(limit), &ct)
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })
    }

    fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
    ) -> Result<ui::FacetsReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .facets(from, to, &ct)
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })
    }

    fn history(&self) -> Result<Vec<ui::HistoryEntry>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .history(&ct)
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })
    }

    fn embed_words(&self, text: &str) -> Result<br_contracts::EmbedWordsReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.one_shot_client).embed_words(text, &ct)
    }

    fn history_add(&self, q: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).history_add(q, &ct)
    }

    fn history_delete(&self, q: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).history_delete(q, &ct)
    }

    fn history_clear(&self) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).history_clear(&ct)
    }

    fn purge_preview(&self, scope: ui::PurgeScope) -> Result<ui::PurgeConfirmReply, AgentError> {
        let ct = self.ct();
        let api = WireAgentApi::new(&*self.main_client);
        match scope {
            ui::PurgeScope::Id(id) => api.purge_id(&id, &ct),
            ui::PurgeScope::App(app) => api.purge_app(&app, &ct),
            ui::PurgeScope::Site(site) => api.purge_site(&site, &ct),
            ui::PurgeScope::Range { from, to } => api.purge_range(from, to, &ct),
            ui::PurgeScope::Last(secs) => {
                let to = Utc::now();
                let from = to - chrono::Duration::seconds(i64::from(secs));
                api.purge_range(from, to, &ct)
            }
            ui::PurgeScope::All => api.purge_all(&ct),
        }
    }

    fn purge_confirm(&self, token: &str) -> Result<usize, AgentError> {
        let ct = self.ct();
        let n = WireAgentApi::new(&*self.main_client).purge_confirm(token, &ct)?;
        self.refresh_status();
        Ok(n)
    }

    fn export_preview(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
    ) -> Result<ui::ExportResult, AgentError> {
        let req = c::ExportRequest {
            from,
            to,
            path: String::new(),
            app: app.map(String::from),
            jpeg,
            dry_run: true,
        };
        WireAgentApi::new(&*self.main_client).export(&req, &self.ct())
    }

    fn export_captures_to(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        jpeg: bool,
        path: &str,
        ct: &CancelToken,
    ) -> Result<ui::ExportResult, AgentError> {
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let ct = source.token();
        let req = c::ExportRequest {
            from,
            to,
            path: path.to_string(),
            app: app.map(String::from),
            jpeg,
            dry_run: false,
        };
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).export(&req, &ct);
        run.close();
        res
    }

    fn purge_all(
        &self,
        secret: Option<&str>,
        _wipe_locked: bool,
    ) -> Result<ui::PurgeAllResult, AgentError> {
        let ct = self.ct();
        let _topmost = secret
            .is_none_or(str::is_empty)
            .then(|| self.before_hello());
        let u_line = match secret {
            Some(p) if !p.is_empty() => format!("unlock {p}"),
            _ => "unlock".to_string(),
        };
        let u_raw = self.send_main_raw(&u_line);
        let no_hello_no_password = !u_raw.ok
            && secret.is_none_or(str::is_empty)
            && AgentErrors::is_no_unlock_method(u_raw.error.as_deref());
        if !u_raw.ok && !no_hello_no_password {
            return Err(AgentError::from_wire(u_raw.kind, u_raw.error.as_deref()));
        }

        let api = WireAgentApi::new(&*self.main_client);
        let p = if no_hello_no_password {
            api.purge_all_typed(&ct)?
        } else {
            api.purge_all(&ct)?
        };
        let res = WireAgentApi::new(&*self.main_client).purge_confirm_result(&p.confirm, &ct)?;
        self.state.write().unwrap().password_fallback = false;
        self.refresh_status();
        self.refresh_password_status();
        Ok(res)
    }

    fn describe_preview(&self, id: &str) -> Result<ui::DescribePreview, AgentError> {
        let ct = self.ct();
        let session = self.new_run_client();
        let res = WireAgentApi::new(&session).describe_preview(id, &ct);
        match res {
            Ok(preview) => {
                let mut guard = self.describe_session.lock().unwrap();
                if self.state.read().unwrap().status.locked {
                    drop(guard);
                    session.close();
                    return Err(AgentError::locked());
                }
                if let Some((_, old)) = guard.replace((preview.token.clone(), session)) {
                    old.close();
                }
                Ok(preview)
            }
            Err(e) => {
                session.close();
                self.on_classified(e.kind, self.main_client.server_pid());
                Err(e)
            }
        }
    }

    fn describe_cancel(&self, token: &str) {
        let session = {
            let mut guard = self.describe_session.lock().unwrap();
            match guard.as_ref() {
                Some((tok, _)) if tok == token => guard.take(),
                _ => None,
            }
        };
        if let Some((_, c)) = session {
            c.close();
        }
    }

    fn describe_send(&self, token: &str) -> Result<ui::DescribeResult, AgentError> {
        let ct = self.ct();
        let session = {
            let mut guard = self.describe_session.lock().unwrap();
            match guard.take() {
                Some((tok, c)) if tok == token => Some(c),
                Some((_, old)) => {
                    old.close();
                    None
                }
                None => None,
            }
        };
        let Some(client) = session else {
            return Err(AgentError::from_wire(
                AgentErrorKind::Server,
                Some(AgentErrors::INVALID_TOKEN),
            ));
        };
        let res = WireAgentApi::new(&client).describe_send(token, &ct);
        client.close();
        res
    }

    fn replays(&self) -> Result<Vec<ui::ReplayClip>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .replay_list(&ct)
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })
    }

    fn save_replay(&self) -> Result<ui::ReplayClip, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.one_shot_client).replay_save(&ct)
    }

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).replay_delete(id, &ct)
    }

    fn replay_part(&self, id: &str, offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        self.send_media_raw(&format!("replay read {id} {offset}"))
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    fn replay_export(&self, id: &str, path: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).replay_export(id, path, &ct);
        run.close();
        res
    }

    fn replay_export_ct(&self, id: &str, path: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let ct = source.token();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).replay_export(id, path, &ct);
        run.close();
        res
    }

    fn bench_run_ct(&self, ct: &CancelToken) -> Result<ui::BenchReport, AgentError> {
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let ct = source.token();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).bench_full(&ct);
        run.close();
        res
    }

    fn audit(&self, limit: usize) -> Result<Vec<ui::AuditEntry>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .audit(Some(limit), &ct)
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })
    }

    fn bench_last(&self) -> Result<Option<ui::BenchReport>, AgentError> {
        WireAgentApi::new(&*self.main_client).bench_last(&self.ct())
    }

    fn bench_run(&self) -> Result<ui::BenchReport, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).bench_full(&ct);
        run.close();
        res
    }

    fn bench_cancel(&self) {
        let ct = self.ct();
        let _ = WireAgentApi::new(&*self.main_client).bench_cancel(&ct);
    }

    fn bench_remember(&self, undo: serde_json::Value) -> Result<(), AgentError> {
        WireAgentApi::new(&*self.main_client).bench_remember(&undo, &self.ct())
    }

    fn bench_undo(&self) -> Result<(), AgentError> {
        WireAgentApi::new(&*self.main_client)
            .bench_undo(&self.ct())
            .inspect_err(|e| {
                self.on_classified(e.kind, self.main_client.server_pid());
            })?;
        let _ = self.refresh_settings();
        Ok(())
    }

    fn chats(&self) -> Result<Vec<ui::ChatSummary>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_list(&ct)
    }

    fn chat_detail(&self, id: &str) -> Result<ui::ChatDetail, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_get(id, &ct)
    }

    fn chat_send(&self, chat_id: Option<&str>, text: &str) -> Result<ui::ChatDetail, AgentError> {
        let ct = self.ct();
        self.chat_send_stream(chat_id, text, &|_| {}, &ct)
    }

    fn chat_send_stream(
        &self,
        chat_id: Option<&str>,
        text: &str,
        on_event: &(dyn Fn(c::ChatEvent) + Send + Sync),
        ct: &CancelToken,
    ) -> Result<ui::ChatDetail, AgentError> {
        let line = convert::chat_send_line(chat_id, text);
        run_chat_stream_helper(self, &line, Some(text), chat_id, on_event, ct)
    }

    fn chat_approve_stream(
        &self,
        token: &str,
        remove: &[String],
        on_event: &(dyn Fn(c::ChatEvent) + Send + Sync),
        ct: &CancelToken,
    ) -> Result<ui::ChatDetail, AgentError> {
        let line = convert::chat_approve_line(token, remove);
        run_chat_stream_helper(self, &line, None, None, on_event, ct)
    }

    fn chat_deny_stream(
        &self,
        token: &str,
        on_event: &(dyn Fn(c::ChatEvent) + Send + Sync),
        ct: &CancelToken,
    ) -> Result<ui::ChatDetail, AgentError> {
        let line = convert::chat_deny_line(token);
        run_chat_stream_helper(self, &line, None, None, on_event, ct)
    }

    fn chat_rename(&self, id: &str, title: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_rename(id, title, &ct)
    }

    fn chat_bypass(&self, id: Option<&str>, on: bool) -> Result<String, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_bypass(id, on, &ct)
    }

    fn chat_delete(&self, id: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_delete(id, &ct)
    }

    fn chat_clear(&self) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).chat_clear(&ct)
    }

    fn password_status(&self) -> ui::PasswordStatus {
        self.state.read().unwrap().password_status.clone()
    }

    fn password_status_now(&self) -> ui::PasswordStatus {
        self.refresh_password_status();
        self.password_status()
    }

    fn password_set(&self, current: Option<&str>, next: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).password_set(current, next, &ct)?;
        self.refresh_password_status();
        Ok(())
    }

    fn password_setup(&self, next: &str) -> Result<bool, AgentError> {
        let ct = self.ct();
        let reply = WireAgentApi::new(&*self.main_client).password_setup(next, &ct)?;
        self.refresh_password_status();
        let _ = self.refresh_settings();
        Ok(self.after_password_unlock(reply.unlocked))
    }

    fn password_reset(&self, code: Option<&str>, next: &str) -> Result<bool, AgentError> {
        let _topmost = code.is_none().then(|| self.before_hello());
        let ct = self.ct();
        let reply = WireAgentApi::new(&*self.main_client).password_reset(code, next, &ct)?;
        self.refresh_password_status();
        let _ = self.refresh_settings();
        Ok(self.after_password_unlock(reply.unlocked))
    }

    fn password_clear(&self, current: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).password_clear(current, &ct)?;
        self.refresh_password_status();
        let _ = self.refresh_settings();
        Ok(())
    }

    fn verify_passphrase(&self, pass: &str, key_protection: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).verify_passphrase(pass, key_protection, &ct)
    }

    fn recovery_status(&self) -> ui::RecoveryStatus {
        self.recovery_status_checked().unwrap_or_default()
    }

    fn recovery_status_checked(&self) -> Option<ui::RecoveryStatus> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).recovery_status(&ct).ok()
    }

    fn recovery_create(&self) -> Result<String, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).recovery_create(&ct)
    }

    fn recovery_remove(&self) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).recovery_remove(&ct)
    }

    fn recovery_unlock(&self, code: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).recovery_unlock(code, &ct)?;
        self.refresh_status();
        Ok(())
    }

    fn passphrase_rescue(&self, pass: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).passphrase_rescue(pass, &ct)?;
        self.refresh_status();
        Ok(())
    }

    fn mcp_approvals(&self) -> Result<Vec<ui::McpStandingApproval>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).mcp_approvals("mcp-approvals", &ct)
    }

    fn mcp_approval_remove(&self, client: &str) -> Result<Vec<ui::McpStandingApproval>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .mcp_approvals(&format!("mcp-approvals remove {client}"), &ct)
    }

    fn mcp_temporary(&self) -> Result<Vec<ui::McpTemporaryApproval>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client)
            .read_as("mcp-approvals", &ct)
            .map(|v: McpTemporaryList| v.temporary)
    }

    fn mcp_approval_end(&self, id: &str) -> Result<(), AgentError> {
        self.access_unit(&format!("mcp-approvals end {id}"))
    }

    fn bypass_state(&self) -> Result<c::bypass::BypassState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).read_as("bypass", &ct)
    }

    fn bypass_on(&self, features: &[c::bypass::BypassFeature], minutes: i64, long_confirmed: bool) -> Result<(), AgentError> {
        self.access_unit(&bypass_on_line(features, minutes, long_confirmed))
    }

    fn bypass_off(&self, features: &[c::bypass::BypassFeature]) -> Result<(), AgentError> {
        self.access_unit(&if features.is_empty() {
            "bypass off all".to_string()
        } else {
            format!("bypass off {}", c::bypass::bypass_ids(features))
        })
    }

    fn bypass_end(&self, program: &str) -> Result<(), AgentError> {
        self.access_unit(&format!("bypass end {program}"))
    }

    fn program_ask(&self, id: &str) -> Result<c::bypass::ProgramAsk, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).read_as(&format!("program-ask {id}"), &ct)
    }

    fn program_ask_answer(&self, id: &str, allow: bool) -> Result<(), AgentError> {
        self.access_unit(&format!("program-ask {id} {}", if allow { "allow" } else { "block" }))
    }

    fn read_access(&self) -> Result<ui::ReadAccessState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).read_as("read-access", &ct)
    }

    fn read_access_resume(&self) -> Result<ui::ReadAccessState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).read_as("read-access resume", &ct)
    }

    fn read_access_change(&self, change: ui::ReadAccessChange, id: &str) -> Result<ui::ReadAccessState, AgentError> {
        let ct = self.ct();
        let line = format!("read-access {} {}", change.verb(), super::convert::one_line(id));
        let res = WireAgentApi::new(&*self.main_client).read_as(&line, &ct);
        let _ = self.refresh_settings();
        self.refresh_status();
        res
    }

    fn pauses(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<br_contracts::PauseSpan>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).pauses(from, to, &ct)
    }

    fn backup(&self, call: &crate::mock::BackupCall) -> Result<br_contracts::backup::BackupStatus, AgentError> {
        let ct = self.ct();
        if matches!(call, crate::mock::BackupCall::Status | crate::mock::BackupCall::Cancel) {
            return WireAgentApi::new(&*self.main_client).backup(&call.line(), &ct);
        }
        let run = self.new_run_client();
        WireAgentApi::new(&run).backup(&call.line(), &ct)
    }

    fn backup_read(&self, path: &str, password: &str) -> Result<br_contracts::backup::BackupInfo, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let args = serde_json::json!({ "path": path, "password": password });
        WireAgentApi::new(&run).backup_read(&format!("backup read {args}"), &ct)
    }

    fn os_integrity_state(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).os_integrity("os-integrity", &ct)
    }

    fn os_integrity_run(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).os_integrity("os-integrity run", &ct);
        run.close();
        self.refresh_status();
        res
    }

    fn os_integrity_ignore(
        &self,
        check: &str,
        fingerprint: &str,
        ignore: bool,
    ) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let ct = self.ct();
        let verb = if ignore { "ignore" } else { "unignore" };
        let res = WireAgentApi::new(&*self.main_client)
            .os_integrity(&format!("os-integrity {verb} {check} {fingerprint}"), &ct);
        self.refresh_status();
        res
    }

    fn os_integrity_ignore_all(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let ct = self.ct();
        let res =
            WireAgentApi::new(&*self.main_client).os_integrity("os-integrity ignore-all", &ct);
        self.refresh_status();
        res
    }

    fn gate_list(&self) -> Result<ui::GateListReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_list(&ct)
    }

    fn gate_get(&self) -> Result<String, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_toml("get", &ct)
    }

    fn gate_export(&self) -> Result<String, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_toml("export", &ct)
    }

    fn gate_set(&self, toml: &str, base: Option<&str>) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_write("set", toml, base, &ct)
    }

    fn gate_run(&self, rule: &str, dry: bool) -> Result<u64, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_run(rule, dry, &ct)
    }

    fn gate_enable(&self, rule: &str, on: bool) -> Result<(), AgentError> {
        let ct = self.ct();
        let sub = if on { "enable" } else { "disable" };
        let line = format!("gate {sub} {}", gate_rule_wire(rule));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_while_locked(&self, rule: &str, on: bool) -> Result<(), AgentError> {
        let ct = self.ct();
        let sub = if on { "run-locked" } else { "hold-locked" };
        let line = format!("gate {sub} {}", gate_rule_wire(rule));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_history(&self, rule: &str) -> Result<Vec<ui::GateRunRecord>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_history(rule, &ct)
    }

    fn gate_rejected(&self) -> Result<ui::GateRejectedReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_rejected(&ct)
    }

    fn gate_accept_rejected(&self, name: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let line = format!("gate accept-rejected {}", super::convert::one_line(name));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_discard_rejected(&self, name: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let line = format!("gate discard-rejected {}", super::convert::one_line(name));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_edit_begin(&self) -> Result<ui::GateEditBeginReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_edit_begin(&ct)
    }

    fn gate_edit_apply(&self, nonce: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let line = format!("gate edit-apply {}", super::convert::one_line(nonce));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_edit_cancel(&self, nonce: &str) -> Result<(), AgentError> {
        let ct = self.ct();
        let line = format!("gate edit-cancel {}", super::convert::one_line(nonce));
        WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct)
    }

    fn gate_callers(&self) -> Result<ui::GateCallersReply, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).gate_callers(&ct)
    }

    fn gate_caller_answer(&self, id: &str, answer: ui::GateCallerAnswer) -> Result<(), AgentError> {
        let ct = self.ct();
        let line = format!("gate caller {} {}", super::convert::one_line(id), answer.verb());
        let res = WireAgentApi::new(&*self.main_client).gate_unit(&line, &ct);
        if res.is_ok() && matches!(answer, ui::GateCallerAnswer::Allow | ui::GateCallerAnswer::Never) {
            let _ = self.refresh_settings();
        }
        res
    }

    fn retry_amd(&self) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).retry_amd(&ct)
    }

    fn model_measurements(&self) -> Result<br_contracts::ModelMeasurements, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).model_measurements(&ct)
    }

    fn check_hardware_again(&self) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).check_hardware_again(&ct)
    }

    fn notice_dismiss(&self, code: &str) {
        let ct = self.ct();
        let _ = WireAgentApi::new(&*self.main_client).notice_dismiss(code, &ct);
        self.refresh_status();
    }

    fn capture_recheck(&self) -> Result<br_contracts::CaptureRecheck, AgentError> {
        let ct = self.ct();
        let res = WireAgentApi::new(&*self.main_client).capture_recheck(&ct);
        self.refresh_status();
        res
    }

    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        let ct = self.ct();
        let res = WireAgentApi::new(&*self.main_client).ocr_retry(&ct);
        self.refresh_status();
        res
    }

    fn reindex_start(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let ct = self.ct();
        let res = WireAgentApi::new(&*self.main_client).reindex_start(&ct);
        self.refresh_status();
        res
    }

    fn embedding_switch_estimate(
        &self,
        family: &str,
    ) -> Result<Option<br_contracts::EmbeddingSwitchEstimate>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).embedding_switch_estimate(family, &ct).map(Some)
    }

    fn reindex_stop(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let ct = self.ct();

        let res = WireAgentApi::new(&*self.main_client).reindex_stop(&ct);
        self.refresh_status();
        res
    }

    fn ai_status(&self) -> ui::AiStatus {
        self.state.read().unwrap().ai_status.clone()
    }

    fn ai_set_key(&self, key: &str) -> Result<ui::AiStatus, AgentError> {
        let ct = self.ct();
        let st = WireAgentApi::new(&*self.main_client).ai_set_key(key, &ct)?;
        self.state.write().unwrap().ai_status = st.clone();
        Ok(st)
    }

    fn integration_secrets(&self) -> Result<Vec<String>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).integration_secrets(&ct)
    }

    fn set_integration_secret(&self, name: &str, value: &str) -> Result<Vec<String>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).set_integration_secret(name, value, &ct)
    }

    fn local_api_state(&self) -> Result<ui::LocalApiState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).local_api_state(&ct)
    }

    fn local_api_new_token(&self) -> Result<ui::LocalApiState, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).local_api_new_token(&ct)
    }

    fn clear_integration_secret(&self, name: &str) -> Result<Vec<String>, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).clear_integration_secret(name, &ct)
    }

    fn ai_probe(&self, target: &str, key: Option<&str>) -> Result<ui::LocalAiProbe, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).ai_probe(target, key, &ct);
        run.close();
        if res.is_ok() {
            let _ = self.refresh_settings();
        }
        res
    }

    fn ai_detect(&self) -> Result<Vec<ui::LocalAiFound>, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).ai_detect(&ct);
        run.close();
        if res.is_ok() {
            let _ = self.refresh_settings();
        }
        res
    }

    fn ai_ruleassist_preview(&self, req: &serde_json::Value) -> Result<ui::RuleAssistPreview, AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).ai_ruleassist_preview(req, &ct)
    }

    fn ai_ruleassist_send(&self, req: &serde_json::Value, ct: &CancelToken) -> Result<ui::RuleAssistAnswer, AgentError> {
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let ct = source.token();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).ai_ruleassist_send(req, &ct);
        run.close();
        res
    }

    fn ai_ruleassist_result(&self, name: &str, accepted: bool) -> Result<(), AgentError> {
        let ct = self.ct();
        WireAgentApi::new(&*self.main_client).ai_ruleassist_result(name, accepted, &ct)
    }

    fn ai_clear_key(&self) -> Result<ui::AiStatus, AgentError> {
        let ct = self.ct();
        let st = WireAgentApi::new(&*self.main_client).ai_clear_key(&ct)?;
        self.state.write().unwrap().ai_status = st.clone();
        Ok(st)
    }

    fn models_list(&self) -> ui::ModelsList {
        self.state.read().unwrap().models_list.clone()
    }

    fn models_remove(&self, id: &str) -> Result<ui::ModelsList, AgentError> {
        let line = format!("models remove {}", crate::agent::convert::one_line(id));
        let m = self.send_main_raw(&line).into_typed(convert::read_models_list)?;
        self.state.write().unwrap().models_list = m.clone();
        Ok(m)
    }

    fn models_cancel(&self) -> Result<ui::ModelsList, AgentError> {
        let m = self.send_main_raw("models cancel").into_typed(convert::read_models_list)?;
        self.state.write().unwrap().models_list = m.clone();
        Ok(m)
    }

    fn models_download(&self, target: &str) -> Result<ui::ModelsList, AgentError> {
        let ct = self.ct();
        self.models_download_stream(target, &|_| {}, &ct)
    }

    fn models_download_stream(
        &self,
        target: &str,
        on_progress: &(dyn Fn(c::ModelsProgress) + Send + Sync),
        ct: &CancelToken,
    ) -> Result<ui::ModelsList, AgentError> {
        let source = br_core::CancelSource::linked2(&self.ct(), ct);
        let ct = source.token();
        let run = self.new_run_client();
        let mut last_err: Option<String> = None;
        let mut final_phase: Option<String> = None;
        let res = models_download_stream(&run, target, &ct, |p| {
            if matches!(
                p.phase.as_str(),
                "done" | "cancelled" | "offline" | "failed"
            ) {
                final_phase = Some(p.phase.clone());
                last_err = p.error.clone();
            }
            on_progress(p);
        });
        run.close();
        self.refresh_models_list();
        res?;
        match final_phase.as_deref() {
            Some("done") | None => {
                if br_contracts::nsfw::level_after_download(target).1.is_some() {
                    let _ = self.refresh_settings();
                }
                Ok(self.models_list())
            }
            Some("cancelled") => Err(AgentError::server(
                crate::i18n::tr("Download cancelled. Partial files were kept so you can resume later."),
            )),
            Some("offline") => Err(AgentError::server(
                crate::i18n::tr("Could not reach Hugging Face. Check your internet connection."),
            )),
            Some(_) => Err(AgentError::server(
                last_err.unwrap_or_else(|| crate::i18n::tr("Download failed.").to_string()),
            )),
        }
    }

    fn update_status(&self) -> ui::UpdateStatus {
        self.state.read().unwrap().update_status.clone()
    }

    fn update_check(&self) -> Result<ui::UpdateStatus, AgentError> {
        let ct = self.ct();
        let run = self.new_run_client();
        let res = WireAgentApi::new(&run).update_check(&ct);
        run.close();
        if let Ok(ref st) = res {
            self.state.write().unwrap().update_status = st.clone();
        }
        res
    }

    fn update_download_and_apply(
        &self,
        on_progress: &(dyn Fn(c::UpdateProgress) + Send + Sync),
        ct: &CancelToken,
    ) -> Result<ui::UpdateStatus, AgentError> {
        let current = self.update_status();
        let already_downloaded = current.available
            && current.state != "applying"
            && current
                .latest_version
                .as_deref()
                .is_some_and(|v| !v.is_empty() && current.downloaded_version.as_deref() == Some(v));

        if !already_downloaded {
            let source = br_core::CancelSource::linked2(&self.ct(), ct);
            let ct = source.token();
            let run = self.new_run_client();
            let mut last_err: Option<String> = None;
            let mut final_phase: Option<String> = None;
            let res = update_download_stream(&run, &ct, |p| {
                if matches!(
                    p.phase.as_str(),
                    "done" | "cancelled" | "offline" | "failed"
                ) {
                    final_phase = Some(p.phase.clone());
                    last_err = p.error.clone();
                }
                on_progress(p);
            });
            run.close();
            res?;
            match final_phase.as_deref() {
                Some("done") | None => {}
                Some("cancelled") => {
                    return Err(AgentError::server(crate::i18n::tr("Download cancelled.")));
                }
                Some("offline") => {
                    return Err(AgentError::server(
                        crate::i18n::tr("Could not reach GitHub. Check your internet connection."),
                    ));
                }
                Some(_) => {
                    return Err(AgentError::server(
                        last_err.unwrap_or_else(|| crate::i18n::tr("Download failed.").to_string()),
                    ));
                }
            }
        }

        let apply_ct = self.ct();
        let st = WireAgentApi::new(&*self.main_client).update_apply(&apply_ct)?;
        self.state.write().unwrap().update_status = st.clone();
        Ok(st)
    }
}

fn run_chat_stream_helper(
    agent: &PipeAgent,
    line: &str,
    user_text: Option<&str>,
    fallback_chat_id: Option<&str>,
    on_event: &(dyn Fn(c::ChatEvent) + Send + Sync),
    ct: &CancelToken,
) -> Result<ui::ChatDetail, AgentError> {
    let source = br_core::CancelSource::linked2(&agent.ct(), ct);
    let ct = &source.token();
    let run = agent.new_run_client();
    let mut chat_id = fallback_chat_id.map(str::to_string);
    let mut assistant_text = String::new();
    let mut sources: Vec<ui::ChatSource> = Vec::new();
    let mut stream_err: Option<String> = None;
    let mut approval_token: Option<String> = None;

    let res = chat_stream(&run, line, ct, |ev| {
        if let Some(id) = &ev.chat_id {
            chat_id = Some(id.clone());
        }
        match ev.event_type.as_str() {
            "text" => {
                if let Some(t) = &ev.text {
                    assistant_text.push_str(t);
                }
            }
            "sources" => {
                if let Some(srcs) = &ev.sources {
                    sources.extend(srcs.iter().cloned().map(convert::to_ui_chat_source));
                }
            }
            "done" => {
                if let Some(u) = &ev.usage {
                    agent.state.write().unwrap().ai_status.usage =
                        Some(convert::to_ui_ai_usage(u.clone()));
                }
            }
            "approval" => {
                approval_token = ev.token.clone();
            }
            "error" => {
                stream_err = ev.text.clone();
            }
            _ => {}
        }
        on_event(ev);
    });
    run.close();
    res?;

    if let Some(err) = stream_err {
        return Err(AgentError::server(err));
    }
    if approval_token.is_some() {
        return Ok(ui::ChatDetail {
            chat: ui::ChatSummary {
                id: chat_id.unwrap_or_default(),
                title: String::new(),
                created: Utc::now(),
                updated: Utc::now(),
                messages: 0,
            },
            messages: Vec::new(),
            approved: false,
            shared: None,
            bypass: false,
        });
    }

    if let Some(ref cid) = chat_id
        && let Ok(detail) = agent.chat_detail(cid)
    {
        return Ok(detail);
    }

    let now = Utc::now();
    let mut messages = Vec::new();
    if let Some(ut) = user_text {
        messages.push(ui::ChatMessage {
            seq: 1,
            ts: now,
            role: "user".to_string(),
            text: ut.to_string(),
            sources: Vec::new(),
            work: Default::default(),
        });
    }
    messages.push(ui::ChatMessage {
        seq: 2,
        ts: now,
        role: "assistant".to_string(),
        text: assistant_text,
        sources,
        work: Default::default(),
    });
    Ok(ui::ChatDetail {
        chat: ui::ChatSummary {
            id: chat_id.unwrap_or_default(),
            title: user_text.unwrap_or(crate::i18n::tr("Chat")).chars().take(48).collect(),
            created: now,
            updated: now,
            messages: messages.len(),
        },
        messages,
        approved: true,
        shared: None,
        bypass: false,
    })
}
