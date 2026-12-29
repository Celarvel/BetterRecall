// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Composition root and `br_core::AgentControl` implementation (`AgentHost.cs`).

mod amd;
mod audio;
mod checking;
mod control;
mod gate_link;
mod measuring;
mod moving;
mod model_fetch;
mod model_files;
mod model_updates;
mod notices;
mod panic;
mod replay;
mod status;
mod stop;
mod updates;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::bypass::{BypassFeature, UNTIL_OFF, bypass_ids};
use br_core::program_bypass::{AskKind, ProgramId};
use br_core::backup::service::BackupEvent;
use br_core::bypass::Bypass;
use br_contracts::{
    AgentStatus, AudioState, BenchReport, BenchResult, CaptureDrops, CaptureMeta, DataPaths,
    Hotkey, HotkeySettings, InstallLayout, ModelsList, ModelsProgress, OsIntegrityState, PerfMode,
    PAUSE_HISTORY_NEWER, PipeNames, PrivacySettings, PurgeNotice, PurgeScope, QueueState, ReplayClip,
    ReplayTextStatus, Settings, StorageSettings, StoreStats, UpdateOffer, UpdateProgress, UpdateStatus,
};
use br_contracts::notifications::{Notification, NotifyDecision};
use br_core::{
    AgentControl, AgentError, CancelSource, CancelToken, CoreHost, EncryptedStore,
    HelloVerifyResult, KeyVault, ListenerGuard, SettingsStore, StoreError, Thumbnailer,
};
use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;
use zeroize::Zeroize;

use crate::audio::audio_devices::{
    DEVICE_LIST_UNAVAILABLE, DeviceSource, RenderDevices, device_log_due, render_devices,
};
use crate::audio::{
    AudioStore, LoopbackHub, NO_AUDIO_DEVICE, SessionMeter, Transcriber, TranscriptSource,
};
use crate::capture::{
    CaptureService, CaptureServiceOptions, ImageCodec, ImageCodecDecoder, KeyframePipeline,
    KeyframeStore, MonitorSelection, WorkerKeyframeReader,
};
use crate::guardrails::GuardrailService;
use crate::host::agent_state::{PauseController, ReadGate, UiPresence, UiRelock};
use crate::host::bench::{AgentBenchTarget, BenchError, BenchRunner};
use crate::host::diagnostics::Diagnostics;
use crate::host::hardware_probe::HardwareProbe;
use crate::host::lang::Lang;
use crate::host::message_window::{MenuStateSnapshot, MessageWindow, TrayCommand};
use crate::host::os_integrity::OsIntegrityService;
use crate::host::panic_press::{PanicPresses, PressAction};
use crate::host::retention_clock::{RETENTION_CLOCK_META_KEY, RetentionClock};
use crate::host::shell::{StartupRegistration, UiLauncher};
use crate::host::storage_guard::{StorageGuard, StorageStore};
use crate::host::update::{
    AUTO_INITIAL_DELAY, AUTO_WAKE_INTERVAL, AutoStep, AutoStepOutcome, URGENT_WAKE_INTERVAL, UpdateManager,
    UpdateTestConfig, UrgentInstall,
};
use crate::native::{
    WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK, session_locked_now, tick_count64, to_wide_z,
};
use crate::privacy::{AgentDescribeRedactor, RedactionMasks};
use crate::replay::{ReplayLibrary, ReplaySampler};
use crate::scheduling::{
    EmbeddingScheduler, EmbeddingStore, Governance, ReindexRunner, ReindexStore,
    SystemProbe, UserNotificationState,
};
use crate::seams::{CaptureSubsystem, KeyframeDropCounts, KeyframeSubsystem};
use crate::security::MemoryIsolation;
use crate::thumbs::{AgentThumbnailer, KeyframeBlobStore};
use crate::util::{AgentLog, RetryBackoff};
use crate::worker::{
    ProcessWorkerLauncher, QueryEmbedderImpl, VcRuntime, WorkerClient, WorkerError,
    WorkerSettingsDiff, WorkerSupervisor,
};

const HK_SEARCH: i32 = 1;
const HK_PAUSE: i32 = 2;
const HK_REPLAY: i32 = 3;
const HK_PANIC: i32 = 4;
const HK_TIMELINE: i32 = 5;
const HK_HOME: i32 = 6;
const HK_LOCK: i32 = 7;
const TEXT_INDEX_STEP: Duration = Duration::from_secs(10);

const EDITION_SET_TARGET: &str = crate::host::metered::EDITION;
const HEAD_UPDATE_TARGET: &str = "embeddinggemma-2:head";

static STARTED_BY_SETUP: AtomicBool = AtomicBool::new(false);

pub fn mark_started_by_setup() {
    STARTED_BY_SETUP.store(true, Ordering::Release);
}

fn version_triple(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

pub static SHOW_UI_AT_START: AtomicBool = AtomicBool::new(false);
const BACKUP_FALLBACK: &str = "backup-failed";
const RESTORED_RULES: &str = "restored-rules";
const RECOVERY_CHANGED: &str = "recovery-code";
const RESTORE_UNREAD: &str = "restore-unread";
const NO_PASSWORD: &str = "no-unlock-password";

pub fn ui_due_at_start(
    start_minimized: bool,
    consented: bool,
    from_setup: bool,
    is_own_update: bool,
    onboarded: &str,
    current: &str,
) -> bool {
    if from_setup && is_own_update && consented {
        return false;
    }
    if !start_minimized || !consented {
        return true;
    }
    from_setup
        && match (version_triple(onboarded), version_triple(current)) {
            (Some(done), Some(cur)) => done < cur,
            (None, Some(_)) => true,
            _ => false,
        }
}

// PRIVACY: BetterRecall opens no connection on its own before consent and the first-run pages are done. A copy that never saw those pages waits one day of run time, so it still gets security updates.
pub fn first_run_done(consented: bool, onboarded: &str, run_time: Duration) -> bool {
    consented && (!onboarded.is_empty() || run_time >= Duration::from_secs(24 * 60 * 60))
}

// PRIVACY: Captures exist only after consent, so the oldest one also shows how long this copy is in use; a PC that is shut down every night gets its updates too.
pub fn time_in_use(run_time: Duration, oldest: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    oldest
        .and_then(|t| (now - t).to_std().ok())
        .map_or(run_time, |d| d.max(run_time))
}

#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub install_dir: PathBuf,
    pub home: PathBuf,
    pub autostart: bool,
}

type StatusListener = Arc<dyn Fn(&AgentStatus) + Send + Sync>;
type CaptureListener = Arc<dyn Fn(&CaptureMeta) + Send + Sync>;
type GateEventListener = Arc<dyn Fn(&str) + Send + Sync>;
type PanicListener = Arc<dyn Fn() + Send + Sync>;
type RestartHook = Arc<dyn Fn(&str) + Send + Sync>;

struct QuitEventWatcher {
    stop_event: HANDLE,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: stop_event is an owned Win32 event handle not bound to a thread and closed only after joining thread in stop().
unsafe impl Send for QuitEventWatcher {}

impl QuitEventWatcher {
    fn start(home: &Path, on_quit: impl FnOnce() + Send + 'static) -> Option<Self> {
        let name = PipeNames::agent_quit_event_for(home);
        let name_w = to_wide_z(&name);
        // SAFETY: name_w is NUL-terminated UTF-16 alive for the call; ownership of quit_ev transfers to the watcher thread below.
        let quit_ev = unsafe { CreateEventW(None, false, false, PCWSTR(name_w.as_ptr())) }.ok()?;
        // SAFETY: Creates an anonymous manual-reset Win32 event handle owned by QuitEventWatcher and closed in stop().
        let stop_ev = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let q_raw = quit_ev.0 as isize;
        let s_raw = stop_ev.0 as isize;
        let thread = thread::Builder::new()
            .name("BetterRecall.QuitEvent".to_string())
            .spawn(move || {
                let handles = [
                    HANDLE(q_raw as *mut std::ffi::c_void),
                    HANDLE(s_raw as *mut std::ffi::c_void),
                ];
                // SAFETY: Both handles are valid open Win32 events; stop() joins this thread before closing stop_ev.
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                // SAFETY: handles[0] (quit_ev) is owned exclusively by this thread and closed once after the wait ends.
                unsafe {
                    let _ = CloseHandle(handles[0]);
                }
                if wait == WAIT_OBJECT_0 {
                    AgentLog::info("quit event set");
                    on_quit();
                }
            })
            .ok()?;
        Some(Self {
            stop_event: stop_ev,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        if !self.stop_event.is_invalid() && !self.stop_event.0.is_null() {
            // SAFETY: self.stop_event is a valid non-null owned Win32 event handle checked above.
            unsafe {
                let _ = SetEvent(self.stop_event);
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
            // SAFETY: The watcher thread has joined so self.stop_event is no longer waited on and is closed once here.
            unsafe {
                let _ = CloseHandle(self.stop_event);
            }
            self.stop_event = HANDLE::default();
        }
    }
}

impl Drop for QuitEventWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

struct StopWritersState {
    started: bool,
    done: bool,
}

struct AudioSourcesState {
    system_audio: Option<Arc<TranscriptSource>>,
    mic_audio: Option<Arc<TranscriptSource>>,
    system_retry: RetryBackoff,
    mic_retry: RetryBackoff,
    system_no_device: bool,
    mic_no_device: bool,
    device_list_note_logged: bool,
    finishing: Vec<Arc<TranscriptSource>>,
}

impl AudioSourcesState {
    // PRIVACY: a source that was switched off is stopped and wiped even when a pause already closed its stream and queued speech is left.
    fn take_unwanted(&mut self, want_system: bool, want_mic: bool) -> Vec<Arc<TranscriptSource>> {
        let mut out = Vec::new();
        if !want_system {
            out.extend(self.system_audio.take());
            self.system_retry.succeeded();
            self.system_no_device = false;
        }
        if !want_mic {
            out.extend(self.mic_audio.take());
            self.mic_retry.succeeded();
            self.mic_no_device = false;
        }
        let (keep, off): (Vec<_>, Vec<_>) = std::mem::take(&mut self.finishing)
            .into_iter()
            .partition(|s| if s.source() == "mic" { want_mic } else { want_system });
        self.finishing = keep;
        out.extend(off);
        out
    }
}

struct AutoUpdateHandle {
    stop: Arc<(Mutex<bool>, Condvar)>,
    cts: CancelSource,
    thread: Option<JoinHandle<()>>,
}

impl AutoUpdateHandle {
    fn stop(&mut self) {
        self.cts.cancel();
        {
            let (lock, cv) = &*self.stop;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            *s = true;
            cv.notify_all();
        }
        if let Some(h) = self.thread.take()
            && h.thread().id() != thread::current().id()
            && !crate::util::join_within(h, Duration::from_secs(2))
        {
            AgentLog::warn("auto-update thread still busy; shutdown continues");
        }
    }
}

fn first_time_for<T>(done: &mut Weak<T>, now: &Arc<T>) -> bool {
    let first = !std::ptr::eq(done.as_ptr(), Arc::as_ptr(now));
    if first {
        *done = Arc::downgrade(now);
    }
    first
}
pub const CONNECT_UNLOCKED_CHECKS: u32 = 3;
pub const CONNECT_MIN_MS: i64 = 2_000;

pub const QUIT_LOOP_LIMIT_MS: i64 = 15_000;

pub const fn quit_watchdog_due(requested_at_ms: i64, loop_ended: bool, now_ms: i64) -> bool {
    requested_at_ms > 0 && !loop_ended && now_ms - requested_at_ms >= QUIT_LOOP_LIMIT_MS
}

#[derive(Default)]
struct ReindexPushState {
    last_done: i64,
    last_eta: Option<i64>,
    last_push_ms: i64,
}

pub fn capture_drops_of(
    counts: KeyframeDropCounts,
    nsfw: i64,
    since: DateTime<Utc>,
) -> Option<CaptureDrops> {
    if counts.unchecked <= 0
        && counts.ocr_timeouts <= 0
        && nsfw <= 0
        && counts.worker_busy <= 0
        && counts.superseded <= 0
    {
        return None;
    }
    Some(CaptureDrops {
        unchecked: counts.unchecked,
        ocr_timeouts: counts.ocr_timeouts,
        nsfw,
        worker_busy: counts.worker_busy,
        superseded: counts.superseded,
        guard: BTreeMap::new(),
        since,
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropLogSnapshot {
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub nsfw: i64,
    pub worker_busy: i64,
    pub superseded: i64,
    pub held_total: i64,
    pub hold_recovered: i64,
    pub replay_text_behind_secs: i64,
    pub near_duplicates: i64,
}

pub fn capture_drops_log_line(prev: &DropLogSnapshot, cur: &DropLogSnapshot) -> Option<String> {
    let a = cur.unchecked.saturating_sub(prev.unchecked);
    let b = cur.ocr_timeouts.saturating_sub(prev.ocr_timeouts);
    let c = cur.nsfw.saturating_sub(prev.nsfw);
    let d = cur.worker_busy.saturating_sub(prev.worker_busy);
    let e = cur.superseded.saturating_sub(prev.superseded);
    let f = cur.held_total.saturating_sub(prev.held_total);
    let g = cur.hold_recovered.saturating_sub(prev.hold_recovered);
    let h = cur
        .replay_text_behind_secs
        .saturating_sub(prev.replay_text_behind_secs);
    let n = cur.near_duplicates.saturating_sub(prev.near_duplicates);
    if a == 0 && b == 0 && c == 0 && d == 0 && e == 0 && f == 0 && g == 0 && h == 0 && n == 0 {
        return None;
    }
    Some(format!(
        "capture drops (10 min): unchecked {a}, ocr timeouts {b}, nsfw {c}, worker busy {d}, superseded {e}, held {f}/recovered {g}, replay_text_behind {h} s, near-duplicates while indexing is behind {n}"
    ))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BacklogLogSnapshot {
    pub keeps: crate::capture::change_map::KeepReasonCounts,
    pub index: crate::scheduling::embedding_scheduler::IndexBacklogCounts,
}

pub fn index_backlog_log_line(
    prev: &BacklogLogSnapshot,
    cur: &BacklogLogSnapshot,
    behind_now: bool,
) -> Option<String> {
    let k = cur.keeps.since(&prev.keeps);
    let takes = cur.index.takes.saturating_sub(prev.index.takes);
    let behind = cur.index.takes_behind.saturating_sub(prev.index.takes_behind);
    let text = cur.index.near_dup_text.saturating_sub(prev.index.near_dup_text);
    if k == Default::default() && takes == 0 && text == 0 {
        return None;
    }
    Some(format!(
        "index backlog (10 min): behind now {}, takes behind {behind}/{takes}, kept first {} switch {} trigger {} change {} hash {} force {}, kept under the near-duplicate change limit {}, near-duplicate screens embedded by text {text}",
        if behind_now { "yes" } else { "no" },
        k.first,
        k.switch,
        k.trigger,
        k.change,
        k.hash,
        k.force,
        k.low_change,
    ))
}

pub struct AgentHost {
    core: Arc<CoreHost>,
    restart_asked: AtomicBool,
    opt: AgentOptions,
    gate: Arc<ReadGate>,
    pause: Arc<PauseController>,
    supervisor: Arc<WorkerSupervisor>,
    worker: Arc<WorkerClient>,
    redactions: Arc<RedactionMasks>,
    thumbs: Arc<AgentThumbnailer>,
    capture: Mutex<Option<Arc<CaptureService>>>,
    keyframes: Mutex<Option<Arc<KeyframePipeline>>>,
    replays: Mutex<Arc<ReplayLibrary>>,
    sampler: Arc<ReplaySampler>,
    loopback: Arc<LoopbackHub>,
    transcriber: Mutex<Option<Arc<Transcriber>>>,
    audio_sources: Mutex<AudioSourcesState>,
    session_meter: Mutex<Weak<SessionMeter>>,
    audio_models_ok: AtomicBool,
    audio_models_checked_at: AtomicI64,
    audio_sync: Mutex<()>,
    audio_paused_at: AtomicI64,
    save_lock: Mutex<()>,
    bench_lock: Mutex<()>,
    bench_cancels: Mutex<Vec<std::sync::Weak<CancelSource>>>,
    last_bench: Arc<Mutex<Option<BenchReport>>>,
    cts: CancelSource,
    window: Mutex<Option<Arc<MessageWindow>>>,
    hello_owner: Mutex<Option<(isize, i32)>>,
    last_ui_pid: AtomicU32,
    side_windows: crate::host::ui_tether::SideWindows,
    ui_tether: crate::host::ui_tether::UiTether,
    ui_restarted_at: Mutex<Option<i64>>,
    ui_restart_pid: AtomicU32,
    resource_monitor: Mutex<(
        crate::host::diag_log::ResourceMonitor,
        Option<(u64, std::time::Instant)>,
    )>,
    usage_prev: Mutex<Option<br_contracts::usage::UsageSample>>,
    quit_watcher: Mutex<Option<QuitEventWatcher>>,
    laptop_power: crate::host::laptop_power::LaptopPower,
    gpu_yield: Arc<crate::host::gpu_yield::GpuYield>,
    measuring: Option<measuring::Measuring>,
    started_off_cards: Arc<AtomicBool>,
    guard: Mutex<Option<Arc<GuardrailService>>>,
    scheduler: Mutex<Option<Arc<EmbeddingScheduler>>>,
    reindex: Mutex<Option<Arc<ReindexRunner>>>,
    probe: Mutex<Option<Arc<Mutex<SystemProbe>>>>,
    storage: Mutex<Option<Arc<StorageGuard>>>,
    storage_gate: Mutex<()>,
    session_locked: AtomicBool,
    connect_checks_left: AtomicU32,
    session_locks: AtomicU32,
    maintaining: Mutex<()>,
    connected_at_ms: AtomicI64,
    capture_started: AtomicBool,
    early_isolation_done: AtomicBool,
    late_isolation_due: AtomicBool,
    late_isolation_done: AtomicBool,
    retention_skip_logged: AtomicBool,
    retention_clock: Mutex<RetentionClock>,
    created_at: std::time::Instant,
    model_fetches_started: AtomicBool,
    models_to_finish: Mutex<Option<br_fetch::ModelPlan>>,
    hotkeys_failed: Mutex<Option<Vec<String>>>,
    key_lost_detail: Mutex<Option<String>>,
    // LOCK: held during the whole store-open step list so two threads never run it together; taken before every other lock.
    store_open_done: Mutex<Weak<EncryptedStore>>,
    privacy_guard_notice: Mutex<Option<(bool, Vec<String>)>>,
    bypass_notice_shown: AtomicBool,
    update_notice: Mutex<UpdateNotice>,
    held_ticks: AtomicU32,
    is_update_step: AtomicBool,
    bypass_balloon: AtomicBool,
    names_ignore_over: AtomicBool,
    setup_lowered: AtomicBool,
    last_tpm_health_check: Mutex<Option<DateTime<Utc>>>,
    os_integrity: Arc<OsIntegrityService>,
    mcp_identity: crate::host::mcp_approval::McpIdentity,
    mcp_prompter: crate::host::mcp_approval::McpPrompter,
    mcp_paused_by: Mutex<String>,
    owed_purges: Mutex<Vec<(i64, i64)>>,
    screens_unread: AtomicBool,
    owed_images: Mutex<HashMap<(i64, i64), (u32, i64)>>,
    holds: crate::host::hold_file::HoldFile,
    last_status_key: Mutex<String>,
    last_reindex_push: Mutex<ReindexPushState>,
    stats_cache: Mutex<Option<(StoreStats, i64)>>,
    index_queue_long: AtomicBool,
    settings_snapshot: Mutex<Settings>,
    replay_blackouts: AtomicU64,
    replay_blackouts_open: AtomicU32,
    stored_snapshot: Mutex<Settings>,
    status_listeners: Arc<Mutex<Vec<(u64, StatusListener)>>>,
    capture_listeners: Arc<Mutex<Vec<(u64, CaptureListener)>>>,
    gate_event_listeners: Arc<Mutex<Vec<(u64, GateEventListener)>>>,
    panic_listeners: Arc<Mutex<Vec<(u64, PanicListener)>>>,
    panic_presses: Arc<Mutex<PanicPresses>>,
    panic_lock_no: AtomicU64,
    next_listener_id: AtomicU64,
    timer_stop: Arc<(Mutex<bool>, Condvar)>,
    timers: Mutex<Vec<JoinHandle<()>>>,
    stop_writers: Mutex<StopWritersState>,
    stop_writers_cv: Condvar,
    on_stop_pipes_for_test: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    end_session_writer_budget_ms_for_test: AtomicU64,
    models_downloading: Arc<AtomicBool>,
    agent_download: Mutex<Option<(br_contracts::AgentDownload, Arc<CancelSource>)>>,
    ocr_choice_gate: Mutex<()>,
    ocr_drop_balloon: Mutex<(bool, Option<Instant>)>,
    fallback_gen_seen: AtomicU64,
    capture_stall_balloon: Mutex<(bool, Option<Instant>)>,
    gate_stays_on_due: AtomicBool,
    notify_held: AtomicU32,
    security_notice: Mutex<Option<(String, u64)>>,
    is_capture_stored: AtomicBool,
    broken_ticks: AtomicU32,
    ocr_auto_fetch_tried: Mutex<HashSet<Vec<String>>>,
    ocr_auto_fetch_failed: Mutex<Option<OcrFetchFailed>>,
    edition_fetches: Mutex<Vec<&'static str>>,
    edition_fetch_cancelled: Mutex<Option<&'static str>>,
    filter_choice_seq: AtomicU64,
    filter_download_cancelled: AtomicBool,
    filter_sync_missed: AtomicBool,
    filter_fetch_seq: AtomicU64,
    filter_fetch_running: AtomicBool,
    update_downloading: Arc<AtomicBool>,
    updater: Arc<UpdateManager>,
    auto_update_thread: Mutex<Option<AutoUpdateHandle>>,
    catalog_for_test: Mutex<Option<br_fetch::Catalog>>,
    on_worker_restart_for_test: Mutex<Option<RestartHook>>,
    settings_guard: Mutex<Option<ListenerGuard>>,
    gate_rt: Mutex<Option<Arc<crate::host::gate_host::GateRuntime>>>,
    gate_guards: Mutex<Vec<ListenerGuard>>,
    gate_flags: Mutex<(bool, bool)>,
    purged_guard: Mutex<Option<ListenerGuard>>,
    dev_mode_active: AtomicBool,
    dev_guard_logged: AtomicBool,
    capture_drops_window: Mutex<(DateTime<Utc>, KeyframeDropCounts, i64)>,
    last_drops_log: Mutex<(Instant, DropLogSnapshot)>,
    last_backlog_log: Mutex<BacklogLogSnapshot>,
    last_thread_cpu: Mutex<(Instant, Vec<crate::native::ThreadCpu>)>,
    weak_self: Mutex<Weak<Self>>,
    quit_requested_at: AtomicI64,
    loop_ended: AtomicBool,
    early_keys: Mutex<Option<crate::host::early_keys::EarlyKeys>>,
    last_acts: Mutex<Vec<JoinHandle<()>>>,
    exit_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    last_perf_state: Mutex<PerfSnapshot>,
    power_hold: Mutex<(bool, Option<(bool, Instant)>)>,
    battery_level: Mutex<Option<u8>>,
}

type PerfSnapshot = (PerfMode, bool, Vec<(String, String, String)>);

impl AgentHost {
    fn no_windows_language(&self, s: &Settings) -> bool {
        s.ocr.engine == "windows" && self.keyframes().is_some_and(|k| k.windows_ocr_unusable())
    }

    pub const RING_SLACK_SECS: i64 = 60;

    pub fn new(core: Arc<CoreHost>, opt: AgentOptions) -> Arc<Self> {
        let initial_stored = core.settings().current();
        let ocr_dir = DataPaths::models_dir(&opt.home, &initial_stored).join("ocr");
        let (installed_ocr, installed_ocr_precisions) = Self::scan_installed_ocr(&ocr_dir);
        let mut initial_ctx = core.settings().perf_context();
        initial_ctx.has_battery = HardwareProbe::probe_battery();
        initial_ctx.on_battery = initial_ctx.has_battery && SystemProbe::on_battery();
        initial_ctx.installed_ocr = installed_ocr;
        initial_ctx.installed_ocr_precisions = installed_ocr_precisions;
        core.settings().set_perf_context(initial_ctx.clone());
        let initial_settings = core.settings().effective_of(&initial_stored);
        let initial_perf_mode =
            br_contracts::performance::active_mode(&initial_stored.performance, &initial_ctx);
        let initial_on_bat = initial_ctx.has_battery && initial_ctx.on_battery;
        let initial_perf_sources: Vec<(String, String, String)> =
            br_contracts::performance::sources(&initial_stored, &initial_settings, &initial_ctx)
                .into_iter()
                .map(|(k, v, s)| (k, v, s.diag_label()))
                .collect();
        let worker_exe = InstallLayout::full(&opt.install_dir, InstallLayout::WORKER_EXE);
        VcRuntime::set_worker_dir(worker_exe.parent().map(PathBuf::from));

        let settings_store = core.settings().clone();
        let settings_for_eco = settings_store.clone();
        let settings_for_json = settings_store.clone();
        let gpu_yield = Arc::new(crate::host::gpu_yield::GpuYield::new(&opt.install_dir));
        let gpu_yield_for_json = gpu_yield.clone();
        let last_bench = Arc::new(Mutex::new(core.load_bench_report()));
        let last_bench_for_json = last_bench.clone();
        let core_for_json = core.clone();
        let started_off_cards = Arc::new(AtomicBool::new(false));
        let off_cards_for_json = started_off_cards.clone();
        let placed = Arc::new(std::sync::OnceLock::<Arc<crate::worker::placement_book::PlacementBook>>::new());
        let placed_for_json = placed.clone();
        let launcher = Arc::new(ProcessWorkerLauncher::new(
            worker_exe,
            move || settings_for_eco.effective().budget.worker_eco_qos,
            Some(Arc::new(move || {
                let bench = Self::cached_bench(&last_bench_for_json, &core_for_json);
                let s = settings_for_json.effective();
                let has_places = placed_for_json.get().is_some_and(|p| {
                    let wanted = p.wanted().models;
                    p.is_enabled() && measuring::set_by_hand(&s).iter().all(|m| wanted.contains_key(m))
                });
                let off_cards = gpu_yield_for_json.active() && !has_places;
                off_cards_for_json.store(off_cards, Ordering::Release);
                Self::worker_json(
                    &s,
                    bench.as_ref(),
                    off_cards,
                )
            })),
        ));
        let measuring = br_contracts::placement::auto_placement_on()
            .then(|| measuring::Measuring::new(&opt.home, launcher.clone()));
        let settings_for_idle = settings_store.clone();
        let supervisor = WorkerSupervisor::new(launcher, opt.home.clone(), move || {
            settings_for_idle.effective().inference.idle_exit_s
        });
        let _ = placed.set(supervisor.placement().clone());
        let worker = Arc::new(WorkerClient::new(supervisor.clone()));
        let core_for_thumbs = core.clone();
        let settings_for_thumbs = settings_store.clone();
        let thumbs = Arc::new(AgentThumbnailer::new(
            Arc::new(move || {
                core_for_thumbs
                    .store()
                    .map(|st| st as Arc<dyn KeyframeBlobStore>)
            }),
            Arc::new(move || settings_for_thumbs.effective()),
        ));

        let gate = Arc::new(ReadGate::new());
        let settings_for_replays = settings_store.clone();
        let replays = Arc::new(ReplayLibrary::new(
            opt.home.clone(),
            Arc::new(move || settings_for_replays.effective()),
            Some(core.blobs().clone() as Arc<dyn crate::replay::ReplayBlobCipher>),
        ));
        let core_for_purging = core.clone();
        replays.set_purging_all(Some(Arc::new(move || core_for_purging.purging_all())));
        let gate_for_replays = gate.clone();
        let settings_for_locked = settings_store.clone();
        replays.set_locked(Some(Arc::new(move || {
            let require =
                br_contracts::developer::effective_require_unlock(&settings_for_locked.current());
            !gate_for_replays.is_open_for_rules(require)
        })));

        let models_downloading = Arc::new(AtomicBool::new(false));
        let update_downloading = Arc::new(AtomicBool::new(false));
        let updater = Arc::new(
            UpdateManager::new(
                opt.home.clone(),
                update_downloading.clone(),
                models_downloading.clone(),
            )
            .with_install_dir(opt.install_dir.clone())
            .with_models_dir({
                let (settings, home) = (settings_store.clone(), opt.home.clone());
                Arc::new(move || DataPaths::models_dir(&home, &settings.current()))
            }),
        );
        let os_integrity = Arc::new(OsIntegrityService::windows(&opt.home));
        let mcp_identity = crate::host::mcp_approval::McpIdentity::new(
            br_contracts::DataPaths::mcp_relay(&opt.home),
        );

        let pause = Arc::new(PauseController::new());
        let holds = crate::host::hold_file::HoldFile::new(&opt.home);
        let kept = holds.restore(&gate, &pause, Utc::now());

        let host = Arc::new(Self {
            core,
            restart_asked: AtomicBool::new(false),
            opt,
            gate,
            pause,
            supervisor,
            worker,
            redactions: Arc::new(RedactionMasks::new()),
            thumbs,
            capture: Mutex::new(None),
            keyframes: Mutex::new(None),
            replays: Mutex::new(replays),
            sampler: Arc::new(ReplaySampler::new()),
            loopback: Arc::new(LoopbackHub::new()),
            transcriber: Mutex::new(None),
            audio_models_ok: AtomicBool::new(true),
            audio_models_checked_at: AtomicI64::new(i64::MIN),
            audio_sources: Mutex::new(AudioSourcesState {
                system_audio: None,
                mic_audio: None,
                system_retry: RetryBackoff::new(2000, 120_000),
                mic_retry: RetryBackoff::new(2000, 120_000),
                system_no_device: false,
                mic_no_device: false,
                device_list_note_logged: false,
                finishing: Vec::new(),
            }),
            session_meter: Mutex::new(Weak::new()),
            audio_sync: Mutex::new(()),
            audio_paused_at: AtomicI64::new(0),
            save_lock: Mutex::new(()),
            bench_lock: Mutex::new(()),
            bench_cancels: Mutex::new(Vec::new()),
            last_bench,
            cts: CancelSource::new(),
            window: Mutex::new(None),
            hello_owner: Mutex::new(None),
            last_ui_pid: AtomicU32::new(0),
            side_windows: crate::host::ui_tether::SideWindows::default(),
            ui_tether: crate::host::ui_tether::UiTether::new(),
            ui_restarted_at: Mutex::new(None),
            ui_restart_pid: AtomicU32::new(0),
            resource_monitor: Mutex::new(Default::default()),
            usage_prev: Mutex::new(None),
            laptop_power: crate::host::laptop_power::LaptopPower::new(),
            gpu_yield,
            measuring,
            started_off_cards,
            quit_watcher: Mutex::new(None),
            guard: Mutex::new(None),
            scheduler: Mutex::new(None),
            reindex: Mutex::new(None),
            probe: Mutex::new(None),
            storage: Mutex::new(None),
            storage_gate: Mutex::new(()),
            session_locked: AtomicBool::new(false),
            connect_checks_left: AtomicU32::new(0),
            session_locks: AtomicU32::new(0),
            maintaining: Mutex::new(()),
            connected_at_ms: AtomicI64::new(0),
            capture_started: AtomicBool::new(false),
            early_isolation_done: AtomicBool::new(false),
            late_isolation_due: AtomicBool::new(false),
            late_isolation_done: AtomicBool::new(false),
            retention_skip_logged: AtomicBool::new(false),
            retention_clock: Mutex::new(RetentionClock::default()),
            created_at: std::time::Instant::now(),
            model_fetches_started: AtomicBool::new(false),
            models_to_finish: Mutex::new(None),
            hotkeys_failed: Mutex::new(None),
            key_lost_detail: Mutex::new(None),
            store_open_done: Mutex::new(Weak::new()),
            privacy_guard_notice: Mutex::new(None),
            bypass_notice_shown: AtomicBool::new(false),
            update_notice: Mutex::new(UpdateNotice::default()),
            held_ticks: AtomicU32::new(0),
            is_update_step: AtomicBool::new(false),
            bypass_balloon: AtomicBool::new(false),
            names_ignore_over: AtomicBool::new(false),
            setup_lowered: AtomicBool::new(false),
            last_tpm_health_check: Mutex::new(None),
            os_integrity,
            mcp_identity,
            mcp_prompter: crate::host::mcp_approval::McpPrompter::default(),
            mcp_paused_by: Mutex::new(kept.paused_by),
            owed_purges: Mutex::new(kept.owed_purges),
            screens_unread: AtomicBool::new(kept.screens_unread),
            owed_images: Mutex::new(HashMap::new()),
            holds,
            last_status_key: Mutex::new(String::new()),
            last_reindex_push: Mutex::new(ReindexPushState::default()),
            stats_cache: Mutex::new(None),
            index_queue_long: AtomicBool::new(false),
            settings_snapshot: Mutex::new(initial_settings),
            replay_blackouts: AtomicU64::new(0),
            replay_blackouts_open: AtomicU32::new(0),
            stored_snapshot: Mutex::new(initial_stored),
            status_listeners: Arc::new(Mutex::new(Vec::new())),
            capture_listeners: Arc::new(Mutex::new(Vec::new())),
            gate_event_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_presses: Arc::new(Mutex::new(PanicPresses::default())),
            panic_lock_no: AtomicU64::new(0),
            next_listener_id: AtomicU64::new(1),
            timer_stop: Arc::new((Mutex::new(false), Condvar::new())),
            timers: Mutex::new(Vec::new()),
            stop_writers: Mutex::new(StopWritersState {
                started: false,
                done: false,
            }),
            stop_writers_cv: Condvar::new(),
            on_stop_pipes_for_test: Mutex::new(None),
            end_session_writer_budget_ms_for_test: AtomicU64::new(2500),
            models_downloading,
            agent_download: Mutex::new(None),
            ocr_choice_gate: Mutex::new(()),
            ocr_drop_balloon: Mutex::new((false, None)),
            fallback_gen_seen: AtomicU64::new(0),
            capture_stall_balloon: Mutex::new((false, None)),
            gate_stays_on_due: AtomicBool::new(false),
            notify_held: AtomicU32::new(0),
            security_notice: Mutex::new(None),
            is_capture_stored: AtomicBool::new(false),
            broken_ticks: AtomicU32::new(0),
            ocr_auto_fetch_tried: Mutex::new(HashSet::new()),
            ocr_auto_fetch_failed: Mutex::new(None),
            edition_fetches: Mutex::new(Vec::new()),
            edition_fetch_cancelled: Mutex::new(None),
            filter_choice_seq: AtomicU64::new(0),
            filter_download_cancelled: AtomicBool::new(false),
            filter_sync_missed: AtomicBool::new(false),
            filter_fetch_seq: AtomicU64::new(0),
            filter_fetch_running: AtomicBool::new(false),
            update_downloading,
            updater,
            auto_update_thread: Mutex::new(None),
            catalog_for_test: Mutex::new(None),
            on_worker_restart_for_test: Mutex::new(None),
            settings_guard: Mutex::new(None),
            gate_rt: Mutex::new(None),
            gate_guards: Mutex::new(Vec::new()),
            gate_flags: Mutex::new((false, false)),
            purged_guard: Mutex::new(None),
            dev_mode_active: AtomicBool::new(false),
            dev_guard_logged: AtomicBool::new(false),
            capture_drops_window: Mutex::new((Utc::now(), KeyframeDropCounts::default(), 0)),
            last_drops_log: Mutex::new((Instant::now(), DropLogSnapshot::default())),
            last_backlog_log: Mutex::new(BacklogLogSnapshot::default()),
            last_thread_cpu: Mutex::new((Instant::now(), crate::native::own_thread_cpu())),
            weak_self: Mutex::new(Weak::new()),
            quit_requested_at: AtomicI64::new(0),
            loop_ended: AtomicBool::new(false),
            early_keys: Mutex::new(None),
            last_acts: Mutex::new(Vec::new()),
            exit_hook: Mutex::new(None),
            last_perf_state: Mutex::new((
                initial_perf_mode,
                initial_on_bat,
                initial_perf_sources,
            )),
            power_hold: Mutex::new((initial_on_bat, None)),
            battery_level: Mutex::new(None),
        });
        host.prepare_places();
        *host.weak_self.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&host);
        host
    }

    fn hello_hwnd(&self) -> isize {
        let own = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|w| w.handle())
            .unwrap_or(0);
        let ui = *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner());
        pick_hello_owner(ui, |h| window_pid(h).filter(|_| window_shown(h)), own)
    }

    fn settings(&self) -> Settings {
        self.settings_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn store(&self) -> Option<Arc<EncryptedStore>> {
        self.core.store()
    }

    fn save_holds(&self) {
        self.holds.save(&self.gate, &self.pause, || crate::host::hold_file::HoldExtra {
            paused_by: if self.pause.has("mcp") {
                self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone()
            } else {
                String::new()
            },
            owed_purges: self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            screens_unread: self.screens_unread.load(Ordering::Acquire),
        });
    }

    fn sync_screens_unread(&self) {
        let Some(kf) = self.keyframes() else {
            return;
        };
        let unread = CaptureService::text_masks_needed(&self.settings()) && !kf.hidden_monitors().is_empty();
        if self.screens_unread.swap(unread, Ordering::AcqRel) != unread {
            self.save_holds();
        }
    }

    // PRIVACY: the last run ended before the screens were read for a new redaction, so they start black as they were.
    fn hide_unread_screens(&self, kf: &KeyframePipeline) {
        if self.screens_unread.load(Ordering::Acquire) && CaptureService::text_masks_needed(&self.settings()) {
            kf.hide_until_read();
        }
    }

    pub fn held_by_user(&self) -> bool {
        self.gate.is_user_locked()
            || ["panic", "user", "ipc", "mcp"].iter().any(|r| self.pause.has(r))
    }

    pub fn supervisor(&self) -> &Arc<WorkerSupervisor> {
        &self.supervisor
    }

    pub fn scheduler(&self) -> Option<Arc<EmbeddingScheduler>> {
        self.scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn reindex(&self) -> Option<Arc<ReindexRunner>> {
        self.reindex
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn guard(&self) -> Option<Arc<GuardrailService>> {
        self.guard.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn thumbs(&self) -> &Arc<AgentThumbnailer> {
        &self.thumbs
    }

    pub fn capture(&self) -> Option<Arc<CaptureService>> {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn keyframes(&self) -> Option<Arc<KeyframePipeline>> {
        self.keyframes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn capture_diagnostics(&self) -> Option<String> {
        self.capture().and_then(|c| c.diagnostics())
    }

    pub fn keyframe_diagnostics(&self) -> Option<String> {
        self.keyframes().and_then(|k| k.diagnostics())
    }

    fn on_capture_stored(&self, meta: CaptureMeta) {
        self.is_capture_stored.store(true, Ordering::Release);
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(sc) = self.scheduler() {
            sc.signal_fresh();
        }
        let listeners: Vec<CaptureListener> = self
            .capture_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&meta))).is_err() {
                AgentLog::warn("CaptureStored handler panicked");
            }
        }
    }

    pub fn set_exit_hook(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self
            .exit_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn request_quit_with_source(&self, source: &str) {
        AgentLog::info(&format!("quit requested ({source})"));
        let win = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ref w) = win {
            let now = tick_count64().max(1);
            if self
                .quit_requested_at
                .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
                && !self.loop_ended.load(Ordering::Acquire)
            {
                let weak = self
                    .weak_self
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.QuitWatchdog".to_string())
                    .spawn(move || {
                        loop {
                            thread::sleep(Duration::from_millis(250));
                            let Some(h) = weak.upgrade() else { return };
                            let ended = h.loop_ended.load(Ordering::Acquire);
                            if ended {
                                return;
                            }
                            let req_at = h.quit_requested_at.load(Ordering::Acquire);
                            if quit_watchdog_due(req_at, ended, tick_count64()) {
                                AgentLog::error(
                                    "quit: message loop did not end within 15 s; forcing shutdown",
                                );
                                let h_sd = h.clone();
                                run_bounded("shutdown", Duration::from_secs(10), move || {
                                    h_sd.shutdown();
                                });
                                let core_sd = h.core.clone();
                                run_bounded("core shutdown", Duration::from_secs(10), move || {
                                    core_sd.shutdown();
                                });
                                h.finish_last_acts();
                                AgentLog::flush();
                                if let Some(hook) = h
                                    .exit_hook
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .take()
                                {
                                    hook();
                                }
                                std::process::exit(0);
                            }
                        }
                    });
            }
            w.quit();
        }
    }

    pub fn request_quit(&self) {
        self.request_quit_with_source("unknown");
    }

    pub fn handle_display_change(&self) {
        if let Some(c) = self.capture() {
            c.request_rebuild("display change");
        }
    }

    pub fn set_capture_started_for_test(&self, started: bool) {
        self.capture_started.store(started, Ordering::Release);
    }

    pub fn pause_controller(&self) -> &Arc<PauseController> {
        &self.pause
    }

    pub fn replays(&self) -> Arc<ReplayLibrary> {
        self.replays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_replays_for_test(&self, lib: Arc<ReplayLibrary>) {
        *self.replays.lock().unwrap_or_else(|e| e.into_inner()) = lib;
    }

    pub fn set_system_audio_for_test(&self, src: Option<Arc<TranscriptSource>>) {
        self.audio_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .system_audio = src;
    }

    pub fn run(self: &Arc<Self>) -> Result<(), String> {
        let s = self.settings();
        AgentLog::set_level(&s.log.level);
        if br_contracts::developer::active(&s) {
            self.dev_mode_active.store(true, Ordering::Release);
            AgentLog::warn(
                "developer mode is on: security, privacy and integrity are not guaranteed",
            );
            if !br_contracts::developer::taint_file_exists(&self.opt.home)
                && let Err(e) = br_contracts::developer::record_taint(
                    &self.opt.home,
                    &Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                )
            {
                AgentLog::warn_err("developer-mode-used write failed", &e.to_string());
            }
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
        }
        if br_contracts::developer::ignored_stored_fake(&s, br_integrity::is_release_build()) {
            AgentLog::warn(
                "inference.fake=true ignored in release build (turn on Developer Mode to use fake inference)",
            );
        }
        if StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home) {
            use br_contracts::{
                edition::{SETUP_EDITION_VALUE, SETUP_MODELS_LATER_VALUE}, languages::SETUP_LANGUAGE_VALUE, settings::SETUP_THEME_VALUE,
            };
            if let Some(edition) = StartupRegistration::read_setup_value(SETUP_EDITION_VALUE)
                && self.apply_setup_edition(&edition.to_ascii_lowercase())
            {
                StartupRegistration::clear_setup_value(SETUP_EDITION_VALUE);
            }
            if let Some(later) = StartupRegistration::read_setup_value(SETUP_MODELS_LATER_VALUE)
                && self.apply_setup_models_later(later == "1")
            {
                StartupRegistration::clear_setup_value(SETUP_MODELS_LATER_VALUE);
            }
            if let Some(code) = StartupRegistration::read_setup_value(SETUP_LANGUAGE_VALUE)
                && self.apply_setup_language(&code)
            {
                StartupRegistration::clear_setup_value(SETUP_LANGUAGE_VALUE);
            }
            if let Some(theme) = StartupRegistration::read_setup_value(SETUP_THEME_VALUE)
                && self.apply_setup_theme(&theme)
            {
                StartupRegistration::clear_setup_value(SETUP_THEME_VALUE);
            }
        }
        if self.settle_update_models() {
            self.finish_model_updates();
        }
        self.prune_stale_models();
        crate::worker::compiled_copies::trim(
            &DataPaths::compiled_cache(&self.opt.home),
            br_contracts::Edition::parse(&s.inference.edition) == br_contracts::Edition::Lite,
        );
        if s.security.memory_isolation && !self.early_isolation_done.swap(true, Ordering::AcqRel) {
            MemoryIsolation::apply_early(&self.opt.install_dir);
        }
        if self.settings().budget.agent_eco_qos {
            // SAFETY: GetCurrentProcess returns the current-process pseudo-handle with rights to set power throttling on self.
            unsafe {
                Governance::apply_eco_qos(GetCurrentProcess(), false);
            }
        }

        let window = MessageWindow::new()?;
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(window.clone());

        let me_quit = Arc::downgrade(self);
        if let Some(watcher) = QuitEventWatcher::start(&self.opt.home, move || {
            if let Some(h) = me_quit.upgrade() {
                h.request_quit_with_source("event");
            }
        }) {
            *self.quit_watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
        }

        {
            let me = Arc::downgrade(self);
            window.set_on_hotkey(Arc::new(move |name| {
                if let Some(h) = me.upgrade() {
                    h.on_hotkey(name);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_command(Arc::new(move |cmd| {
                if let Some(h) = me.upgrade() {
                    h.on_tray_command(cmd);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            let install_dir = self.opt.install_dir.clone();
            window.set_on_balloon_clicked(Arc::new(move |page| {
                if let Some(ask) = page.strip_prefix(PROGRAM_ASK_CLICK) {
                    if let Some(h) = me.upgrade() {
                        h.side_windows.start(|| {
                            let child = UiLauncher::spawn(&install_dir, &["--program-ask", ask])?;
                            h.ui_tether.end_with_agent(&child);
                            Some(child)
                        });
                    }
                    return;
                }
                UiLauncher::start(&install_dir, &["--page", page, InstallLayout::UI_SHOW_FLAG]);
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_session_changed(Arc::new(move |code| {
                if let Some(h) = me.upgrade() {
                    h.on_session_changed(code);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_display_changed(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.handle_display_change();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_end_session(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.on_end_session();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_power_changed(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.power_mode_tick();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_menu_state(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    let stored = h.core.settings().current();
                    let ctx = h.core.settings().perf_context();
                    let active = br_contracts::performance::active_mode(&stored.performance, &ctx);
                    MenuStateSnapshot {
                        status: h.status_line(),
                        paused: h.pause.paused_by_request(),
                        replay_on: h.capture().is_some_and(|c| c.replay_active()),
                        perf_mode: active.as_str().to_string(),
                        on_battery: ctx.on_battery,
                        has_battery: ctx.has_battery,
                        bypass: bypass_line(&h.bypass_ends(), Local::now()),
                        panic: h.tray_panic_text(),
                    }
                } else {
                    MenuStateSnapshot {
                        status: "BetterRecall".to_string(),
                        paused: false,
                        replay_on: false,
                        perf_mode: "normal".to_string(),
                        on_battery: false,
                        has_battery: false,
                        bypass: None,
                        panic: "Panic: lock and pause".to_string(),
                    }
                }
            }));
        }

        window.show_tray("BetterRecall");
        let early = self.early_keys.lock().unwrap_or_else(|e| e.into_inner()).take();
        let pressed = early.map(|k| k.stop()).unwrap_or_default();
        self.register_hotkeys();
        self.take_early_keys(&pressed);

        self.gate_init();
        {
            let me = Arc::downgrade(self);
            let guard = self.core.settings().on_changed_guarded(move |next| {
                if let Some(h) = me.upgrade() {
                    h.on_settings_changed(next.clone());
                }
            });
            *self
                .settings_guard
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(guard);
        }

        self.replays().delete_partials();
        self.updater.cleanup_on_start();

        let probe = Arc::new(Mutex::new(SystemProbe::new()));
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());

        let core_for_sched = self.core.clone();
        let me_for_sched_s = Arc::downgrade(self);
        let pause_for_sched = self.pause.clone();
        let gpu_yield_for_sched = self.gpu_yield.clone();
        let me_for_dim = Arc::downgrade(self);
        let probe_for_sched = probe.clone();
        let me_for_sched_gpu = Arc::downgrade(self);
        let scheduler = EmbeddingScheduler::with_decoder(
            Arc::new(move || {
                core_for_sched
                    .store()
                    .map(|st| st as Arc<dyn EmbeddingStore>)
            }),
            Arc::new(move || {
                me_for_sched_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            self.worker.clone(),
            Arc::new(move || {
                let s = me_for_sched_gpu.upgrade().map(|h| h.settings()).unwrap_or_default();
                probe_for_sched
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inputs(&s, || Self::own_gpu_pids(&me_for_sched_gpu))
            }),
            Arc::new(move || {
                gpu_yield_for_sched.pausing() || Self::embedding_paused(&pause_for_sched)
            }),
            Some(Arc::new(move || {
                me_for_dim
                    .upgrade()
                    .map(|h| h.settings().index.dim)
                    .unwrap_or(768)
            })),
            Arc::new(ImageCodecDecoder),
        );
        *self.scheduler.lock().unwrap_or_else(|e| e.into_inner()) = Some(scheduler.clone());

        let core_for_rx = self.core.clone();
        let me_for_rx_s = Arc::downgrade(self);
        let probe_for_rx = probe.clone();
        let me_for_rx_gpu = Arc::downgrade(self);
        let pause_for_rx = self.pause.clone();
        let gpu_yield_for_rx = self.gpu_yield.clone();
        let sched_for_rx = Arc::downgrade(&scheduler);
        let me_for_rx_prog = Arc::downgrade(self);
        let reindex = ReindexRunner::new(
            Arc::new(move || {
                core_for_rx
                    .store()
                    .map(|st| st as Arc<dyn ReindexStore>)
            }),
            Arc::new(move || {
                me_for_rx_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Some(Arc::new(WorkerKeyframeReader::new(self.worker.clone()))),
            Arc::new(ImageCodecDecoder),
            Arc::new(move || {
                let s = me_for_rx_gpu.upgrade().map(|h| h.settings()).unwrap_or_default();
                probe_for_rx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inputs(&s, || Self::own_gpu_pids(&me_for_rx_gpu))
            }),
            Arc::new(move || {
                gpu_yield_for_rx.pausing() || Self::reindex_paused(&pause_for_rx)
            }),
            Arc::new(move || {
                if let Some(sc) = sched_for_rx.upgrade() {
                    sc.signal();
                }
            }),
            Arc::new(move || {
                if let Some(h) = me_for_rx_prog.upgrade() {
                    h.raise_status(false);
                }
            }),
        );
        {
            let rx_weak = Arc::downgrade(&reindex);
            let lid = self.supervisor.on_hello_received(Arc::new(move |h| {
                if let Some(rx) = rx_weak.upgrade() {
                    rx.on_hello(h);
                }
            }));
            reindex.set_hello_listener_id(lid);
            let me = Arc::downgrade(self);
            self.supervisor.on_hello_received(Arc::new(move |h| {
                let Some(me) = me.upgrade() else { return };
                match h.nsfw_head {
                    Some(false) => me.filter_model_lacking(),
                    Some(true) => me.filter_model_spare(),
                    None => {}
                }
            }));
            let me = Arc::downgrade(self);
            self.supervisor.set_on_filter_missing(Arc::new(move || {
                if let Some(me) = me.upgrade() {
                    me.filter_model_lacking();
                }
            }));
            if let Some(h) = self.supervisor.hello() {
                reindex.on_hello(&h);
            }
        }
        {
            let thumbs = self.thumbs.clone();
            let sched = Arc::downgrade(&scheduler);
            reindex.set_on_picture(
                Arc::new(move |id: &str| {
                    if let Some(sc) = sched.upgrade() {
                        let _ = sc.remove(&HashSet::from([id.to_string()]));
                    }
                }),
                Arc::new(move || thumbs.clear_cache()),
            );
        }
        {
            let rx_weak = Arc::downgrade(&reindex);
            scheduler.set_on_space_ensured(Arc::new(move || {
                if let Some(rx) = rx_weak.upgrade() {
                    rx.on_space_changed();
                }
            }));
            let me = Arc::downgrade(self);
            scheduler.set_on_job_done(Arc::new(move |id: &str| {
                if let Some(rt) = me.upgrade().and_then(|h| h.gate_rt()) {
                    rt.capture_checked(id);
                }
            }));
        }
        *self.reindex.lock().unwrap_or_else(|e| e.into_inner()) = Some(reindex.clone());

        let core_for_kf = self.core.clone();
        let me_for_kf_s = Arc::downgrade(self);
        let me_for_kf_stored = Arc::downgrade(self);
        let pipeline = KeyframePipeline::new(
            Arc::new(move || core_for_kf.store().map(|st| st as Arc<dyn KeyframeStore>)),
            Arc::new(move || {
                me_for_kf_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Arc::new(move |meta| {
                if let Some(h) = me_for_kf_stored.upgrade() {
                    h.on_capture_stored(meta);
                }
            }),
            Some(Arc::new(WorkerKeyframeReader::new(self.worker.clone()))),
            Some(self.redactions.clone()),
            None,
        );
        pipeline.set_sampler(Some(self.sampler.clone()));
        pipeline.set_budget(&self.settings().budget);
        pipeline.set_ocr_installed(self.ocr_manifest_present(&self.core.settings().current()));
        self.hide_unread_screens(&pipeline);
        *self.keyframes.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipeline.clone());

        let core_for_tr = self.core.clone();
        let me_for_tr_s = Arc::downgrade(self);
        let me_for_tr_stored = Arc::downgrade(self);
        let transcriber = Arc::new(Transcriber::new(
            self.worker.clone(),
            Arc::new(move || core_for_tr.store().map(|st| st as Arc<dyn AudioStore>)),
            Arc::new(move || {
                me_for_tr_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Arc::new(move || {
                if let Some(h) = me_for_tr_stored.upgrade() {
                    *h.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if let Some(sc) = h.scheduler() {
                        sc.signal();
                    }
                }
            }),
        ));
        *self.transcriber.lock().unwrap_or_else(|e| e.into_inner()) = Some(transcriber);

        let me_for_desc_s = Arc::downgrade(self);
        let core_for_desc = self.core.clone();
        let pipe_for_desc = Arc::downgrade(&pipeline);
        let describe_redactor = Arc::new(AgentDescribeRedactor::new(
            Arc::new(WorkerKeyframeReader::new(self.worker.clone())),
            Arc::new(move || {
                me_for_desc_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Some(Arc::new(move || {
                core_for_desc
                    .store()
                    .map(|st| st as Arc<dyn KeyframeBlobStore>)
            })),
            Some(Arc::new(move || {
                pipe_for_desc
                    .upgrade()
                    .map(|p| p.ocr_wait())
                    .unwrap_or(KeyframePipeline::OCR_TIMEOUT)
            })),
        ));
        self.core.set_describe_redactor(Some(describe_redactor));

        let me_for_guard_s = Arc::downgrade(self);
        let me_for_guard_lock = Arc::downgrade(self);
        let me_for_guard_bounds = Arc::downgrade(self);
        let guard = GuardrailService::new(
            move || {
                me_for_guard_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            },
            move || {
                me_for_guard_lock
                    .upgrade()
                    .is_some_and(|h| h.session_locked.load(Ordering::Acquire))
            },
            move || {
                me_for_guard_bounds
                    .upgrade()
                    .and_then(|h| h.capture())
                    .map(|c| c.monitor_bounds())
                    .unwrap_or_default()
            },
            &self.opt.install_dir,
        );
        {
            let me = Arc::downgrade(self);
            guard.on_foreground_changed(Arc::new(move |_| {
                if let Some(h) = me.upgrade()
                    && let Some(c) = h.capture()
                {
                    c.on_foreground_changed();
                }
            }));
        }
        if let Some(rt) = self.gate_rt() {
            let rt = Arc::downgrade(&rt);
            let me = Arc::downgrade(self);
            let g_weak = Arc::downgrade(&guard);
            guard.on_foreground_changed(Arc::new(move |info| {
                if let (Some(rt), Some(w), Some(h), Some(g)) = (rt.upgrade(), info, me.upgrade(), g_weak.upgrade()) {
                    rt.event(crate::host::gate::GateEvent::AppSwitch {
                        app: w.process_name().to_string(),
                        title: crate::host::gate_host::app_switch_title(&g.current(2_000), w, &h.settings().privacy),
                    });
                }
            }));
        }
        {
            let g_weak = Arc::downgrade(&guard);
            window.set_on_foreground_changed(Arc::new(move || {
                if let Some(g) = g_weak.upgrade() {
                    g.on_foreground_event();
                }
            }));
            let g_weak = Arc::downgrade(&guard);
            window.set_on_window_shown(Arc::new(move |hwnd| {
                if let Some(g) = g_weak.upgrade() {
                    g.on_window_shown(hwnd);
                }
            }));
        }
        *self.guard.lock().unwrap_or_else(|e| e.into_inner()) = Some(guard.clone());

        {
            let me = Arc::downgrade(self);
            let pg = self.core.on_purged(move |n| {
                if let Some(h) = me.upgrade() {
                    h.on_purged(n);
                }
            });
            *self.purged_guard.lock().unwrap_or_else(|e| e.into_inner()) = Some(pg);
        }

        {
            let me = Arc::downgrade(self);
            self.core.backup().set_rules_off(super::gate::model::all_rules_off);
            self.core.backup().set_listener(move |e| {
                if let Some(h) = me.upgrade() {
                    h.on_backup(&e);
                }
            });
            self.note_restored();
        }

        let embedder = Arc::new(QueryEmbedderImpl::new(self.worker.clone()));
        self.core
            .start_pipes(self.clone(), embedder, self.thumbs.clone());

        if !s.capture.consented {
            self.pause.set("consent", None);
        }
        self.pause.set("keylocked", None);

        {
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.OpenStore".to_string())
                .spawn(move || me.open_store_loop());
        }

        {
            let me = Arc::downgrade(self);
            self.pause.on_changed(move || {
                if let Some(h) = me.upgrade()
                    && let Some(c) = h.capture()
                {
                    c.apply_settings();
                }
            });
        }
        {
            let me = Arc::downgrade(self);
            self.pause.on_changed(move || {
                if let Some(h) = me.upgrade() {
                    let was_paused = h.audio_paused_at.load(Ordering::Acquire) != 0;
                    if !h.audio_pause(tick_count64()).0 && was_paused {
                        h.sync_audio_sources_async();
                    }
                }
            });
        }
        self.pause.on_expired(|r| {
            if r == "user" || r == "ipc" {
                AgentLog::info(&format!("resumed ({r} pause ended)"));
            }
        });

        if session_locked_now() == Some(true) {
            AgentLog::info("session is locked at start");
            self.on_session_changed(WTS_SESSION_LOCK);
        }

        guard.start();
        scheduler.start();
        reindex.start_thread();

        let core_for_storage = self.core.clone();
        let me_for_storage_s = Arc::downgrade(self);
        let home_for_storage = self.opt.home.clone();
        let storage = Arc::new(StorageGuard::new(
            move || {
                core_for_storage
                    .store()
                    .map(|st| st as Arc<dyn StorageStore>)
            },
            move || {
                me_for_storage_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            },
            move || StorageGuard::free_bytes_of(&home_for_storage),
        ));
        *self.storage.lock().unwrap_or_else(|e| e.into_inner()) = Some(storage);

        self.spawn_periodic_timers();
        self.sync_auto_updater();

        if self.opt.autostart
            && StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home)
            && let Err(e) = StartupRegistration::register(&self.opt.install_dir)
        {
            AgentLog::warn_err("startup registration", &e);
        }
        if s.capture.consented {
            self.start_capture();
        }
        if ui_due_at_start(
            s.ui.start_minimized,
            s.capture.consented,
            STARTED_BY_SETUP.load(Ordering::Acquire),
            self.updater.is_own_update(),
            &s.ui.onboarded,
            env!("CARGO_PKG_VERSION"),
        ) || SHOW_UI_AT_START.load(Ordering::Acquire)
        {
            UiLauncher::start(&self.opt.install_dir, &InstallLayout::UI_SHOW_HOME);
        }

        {
            let stop_pair = self.timer_stop.clone();
            if let Ok(h) = thread::Builder::new()
                .name("BetterRecall.DiagMark".to_string())
                .spawn(move || {
                    let (lock, cv) = &*stop_pair;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g2, _) = cv
                        .wait_timeout(g, Duration::from_secs(15))
                        .unwrap_or_else(|e| e.into_inner());
                    if !*g2 {
                        Diagnostics::mark();
                    }
                })
            {
                self.timers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(h);
            }
        }

        AgentLog::info("agent running");
        window.pump();
        self.loop_ended.store(true, Ordering::Release);
        AgentLog::info("message loop ended");
        Ok(())
    }

    pub fn set_early_keys(&self, keys: Option<crate::host::early_keys::EarlyKeys>) {
        *self.early_keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    #[doc(hidden)]
    pub fn take_early_keys(self: &Arc<Self>, pressed: &[&str]) {
        for name in pressed {
            match *name {
                "pause" => self.pause(None, "user"),
                // PRIVACY: this press can be minutes old and its message was never seen, so it locks but does not count as the first of two presses that delete.
                "panic" => {
                    self.hold_now("panic");
                    let me = self.clone();
                    self.run_act(move || {
                        me.panic_lock();
                        me.panic_notify("BetterRecall is locked and capture is paused.");
                    });
                }
                key => self.on_hotkey(key),
            }
        }
    }

    // PRIVACY: the panic, lock and pause keys and the tray work until the last moment of this process: the loop of the window runs on while everything else stops, and what they set is on disk before the process ends.
    pub fn wind_down(self: &Arc<Self>, work: impl Fn() + Send + Sync + 'static) {
        let Some(window) = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            work();
            self.finish_last_acts();
            return;
        };
        self.loop_ended.store(true, Ordering::Release);
        window.keep_keys_only();
        let (work, over) = (Arc::new(work), Arc::new(AtomicBool::new(false)));
        let end = LoopEnd { over: over.clone(), window: window.clone() };
        let (work_bg, me) = (work.clone(), self.clone());
        let spawned = thread::Builder::new().name("BetterRecall.WindDown".to_string()).spawn(move || {
            let _end = end;
            work_bg();
            me.finish_last_acts();
            me.end_if_the_loop_hangs();
        });
        if let Err(e) = spawned {
            AgentLog::warn_err("wind down", &e.to_string());
            work();
            self.finish_last_acts();
        } else {
            while !over.load(Ordering::Acquire) {
                window.pump();
            }
        }
        self.window.lock().unwrap_or_else(|e| e.into_inner()).take();
        window.dispose();
        self.finish_last_acts();
    }

    // LOCK: the watchdog of a quit ends with the first loop, so a key or a menu that blocks the window thread now must not keep the process alive.
    fn end_if_the_loop_hangs(self: &Arc<Self>) {
        let (Some(window), me) = (self.window.lock().unwrap_or_else(|e| e.into_inner()).clone(), Arc::downgrade(self)) else {
            return;
        };
        let _ = thread::Builder::new().name("BetterRecall.LastWatch".to_string()).spawn(move || {
            thread::sleep(Duration::from_secs(10));
            if window.handle() == 0 {
                return;
            }
            AgentLog::error("quit: the window did not end; the process ends now");
            if let Some(h) = me.upgrade() {
                h.finish_last_acts();
            }
            AgentLog::flush();
            if let Some(hook) = me.upgrade().and_then(|h| h.exit_hook.lock().unwrap_or_else(|e| e.into_inner()).take()) {
                hook();
            }
            std::process::exit(0);
        });
    }

    fn quitting(&self) -> bool {
        self.quit_requested_at.load(Ordering::Acquire) != 0 || self.loop_ended.load(Ordering::Acquire)
    }

    fn finish_last_acts(&self) {
        let acts: Vec<_> = self.last_acts.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        if !acts.is_empty() {
            run_bounded("last keys", Duration::from_secs(5), move || {
                for a in acts {
                    let _ = a.join();
                }
            });
        }
    }

    #[doc(hidden)]
    pub fn set_window_for_test(&self, window: Arc<MessageWindow>) {
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(window);
    }

    fn spawn_periodic_timers(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.NerChoiceAtStart".to_string())
            .spawn(move || me.ensure_ner_choice());
        let mut list = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        list.push(self.spawn_timer(
            "BetterRecall.StatusTimer",
            Duration::from_secs(1),
            Duration::from_secs(1),
            |h| h.status_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.GpuYieldTimer",
            Duration::from_secs(5),
            Duration::from_secs(5),
            |h| h.gpu_yield_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.MaintenanceTimer",
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            |h| h.maintenance(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.BackupTimer",
            Duration::from_secs(60),
            Duration::from_secs(60),
            |h| h.backup_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.OsIntegrityTimer",
            Duration::from_secs(20),
            Duration::from_secs(3600),
            |h| h.os_integrity_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.StorageTimer",
            Duration::from_secs(5),
            Duration::from_secs(30),
            |h| {
                h.retry_owed_purges();
                h.tell_months_set_aside();
                h.storage_check();
                h.text_index_step();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.DiagTimer",
            Duration::from_secs(10),
            Duration::from_secs(60),
            |h| {
                h.diag_tick();
                h.retry_failed_hotkeys();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.OcrAutoFetchTimer",
            Duration::from_secs(5),
            Duration::from_secs(15),
            |h| {
                if h.is_first_run_done() {
                    h.start_model_fetches();
                    h.maybe_auto_fetch_ocr();
                }
                h.check_ocr_drop_balloon();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.UsageTimer",
            Duration::from_secs(60),
            Duration::from_secs(60),
            |h| h.usage_tick(),
        ));
        if self.measuring.is_some() {
            list.push(self.spawn_timer(
                "BetterRecall.MeasureTimer",
                crate::worker::measure::LOOK_EVERY,
                crate::worker::measure::LOOK_EVERY,
                |h| h.measure_tick(),
            ));
        }
    }

    fn is_first_run_done(&self) -> bool {
        let s = self.settings();
        let mut used = self.created_at.elapsed();
        if s.capture.consented && s.ui.onboarded.is_empty() {
            used = time_in_use(used, self.store_stats().oldest, Utc::now());
        }
        first_run_done(s.capture.consented, &s.ui.onboarded, used)
    }

    fn start_model_fetches(self: &Arc<Self>) {
        if self.model_fetches_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let rest = self.models_to_finish.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(plan) = rest {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("update-models".into())
                .spawn(move || {
                    if me.finish_update_models(plan) {
                        me.start_other_model_fetches();
                    }
                });
            return;
        }
        self.start_other_model_fetches();
    }

    fn start_other_model_fetches(self: &Arc<Self>) {
        if self.cts.token().is_cancelled() {
            return;
        }
        if let Some(target) = self.edition_download_target() {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("edition-models".into())
                .spawn(move || me.download_edition_set(target));
        }
        {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("ocr-scripts".into())
                .spawn(move || {
                    if me.cts.token().wait_timeout(Duration::from_secs(90)) {
                        return;
                    }
                    me.fetch_missing_ocr_scripts();
                });
        }
        {
            self.start_filter_fetch();
        }
    }

    fn usage_tick(self: &Arc<Self>) {
        if br_core::Log::level() != br_core::LogLevel::Debug {
            return;
        }
        let cur = br_contracts::usage::sample_process(std::process::id());
        let private_mb = cur.private_mb;
        let mut prev = self.usage_prev.lock().unwrap_or_else(|e| e.into_inner());
        AgentLog::debug(&br_contracts::usage::format_process_usage(
            "agent",
            &cur,
            prev.as_ref(),
        ));
        *prev = Some(cur);
        drop(prev);

        let thumbs_bytes = self.thumbs.cache().bytes();
        let thumbs_cap_mb = self.core.settings().current().keyframes.thumb_cache_mb;
        let (index_rows, index_bytes) = self
            .store()
            .map_or((0, 0), |s| (s.index().count(), s.index().memory_bytes()));
        let (sched_q, sched_bytes) = self
            .scheduler()
            .map_or((0, 0), |sc| (sc.queued(), sc.queued_bytes()));
        let cap_ref = self.capture.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ring_committed = cap_ref.as_ref().map_or(0, |c| c.replay_ring_bytes());
        let audio_ring = cap_ref.as_ref().map_or(0, |c| c.audio_ring_bytes());
        AgentLog::debug(&format!(
            "agent mem parts: thumbs={thumbs_bytes} (cap {thumbs_cap_mb}) index_rows={index_rows} index_bytes={index_bytes} sched_queue={sched_q}/{sched_bytes} ring_committed={ring_committed} audio_ring={audio_ring} heap_private={private_mb}"
        ));
    }

    fn own_gpu_pids(me: &Weak<Self>) -> Vec<u32> {
        let mut own = vec![std::process::id()];
        if let Some(pid) = me.upgrade().and_then(|h| h.memory_report_worker_pid()) {
            own.push(pid);
        }
        own
    }

    pub(crate) fn memory_report_worker_pid(&self) -> Option<u32> {
        self.supervisor
            .is_running()
            .then(|| self.supervisor.pid())
            .filter(|&p| p != 0)
    }

    fn is_side_window(&self, pid: u32) -> bool {
        self.side_windows.holds(pid) || br_contracts::process_args::is_side_window(pid)
    }

    pub(crate) fn memory_report_ui_pids(&self) -> Vec<u32> {
        let ui = *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner());
        let owner = ui
            .filter(|&(h, p)| p > 0 && window_pid(h) == Some(p as u32))
            .map(|(_, p)| p as u32)
            .filter(|&p| !self.is_side_window(p));
        let last = self.last_ui_pid.load(Ordering::Acquire);
        owner
            .or_else(|| (last != 0 && is_ui_process(last)).then_some(last))
            .into_iter()
            .collect()
    }

    fn diag_tick(self: &Arc<Self>) {
        use crate::host::diag_log;
        let limits = diag_log::ResourceLimits::from_settings(&self.settings());
        let mem = diag_log::memory_report(
            self.memory_report_worker_pid(),
            &self.memory_report_ui_pids(),
        );
        if let Some(m) = &self.measuring {
            m.note_memory(mem.worker);
        }
        let (first, lines, mem_line) = {
            let mut g = self
                .resource_monitor
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let first = g.1.is_none();
            let r = diag_log::sample(&self.opt.home, &mut g.1, &mem);
            let now = std::time::Instant::now();
            let lines = if first {
                Vec::new()
            } else {
                g.0.check(r, limits, now)
            };
            (first, lines, g.0.memory_line(&mem, now))
        };
        for l in lines {
            AgentLog::warn(&l);
        }
        if let Some(l) = mem_line {
            AgentLog::info(&l);
        }
        let drops_line = {
            let counts = self
                .keyframes()
                .map(|k| k.drop_counts())
                .unwrap_or_default();
            let nsfw = self.scheduler().map_or(0, |sc| sc.dropped() as i64);
            let behind_secs = self
                .capture()
                .map_or(0, |c| c.replay_text_behind_secs());
            let cur = DropLogSnapshot {
                unchecked: counts.unchecked,
                ocr_timeouts: counts.ocr_timeouts,
                nsfw,
                worker_busy: counts.worker_busy,
                superseded: counts.superseded,
                held_total: counts.held_total,
                hold_recovered: counts.hold_recovered,
                replay_text_behind_secs: behind_secs,
                near_duplicates: self.keyframes().map_or(0, |k| k.skipped_behind()),
            };
            let mut st = self
                .last_drops_log
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.0.elapsed() >= Duration::from_secs(600) {
                let line = capture_drops_log_line(&st.1, &cur);
                *st = (Instant::now(), cur);
                let bcur = BacklogLogSnapshot {
                    keeps: self.keyframes().map(|k| k.keep_reasons()).unwrap_or_default(),
                    index: self.scheduler().map(|sc| sc.backlog_counts()).unwrap_or_default(),
                };
                let mut bprev = self
                    .last_backlog_log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let bline = index_backlog_log_line(
                    &bprev,
                    &bcur,
                    crate::scheduling::embedding_scheduler::index_behind(),
                );
                *bprev = bcur;
                drop(bprev);
                let tcur = crate::native::own_thread_cpu();
                let mut tprev = self
                    .last_thread_cpu
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let tline = crate::native::thread_cpu_log_line(
                    &tprev.1,
                    &tcur,
                    tprev.0.elapsed().as_secs_f64(),
                    10,
                );
                *tprev = (Instant::now(), tcur);
                (line, bline, tline)
            } else {
                (None, None, None)
            }
        };
        if let Some(l) = drops_line.0 {
            AgentLog::info(&l);
        }
        if let Some(l) = drops_line.1 {
            AgentLog::info(&l);
        }
        if let Some(l) = drops_line.2 {
            AgentLog::info(&l);
        }
        if first {
            AgentLog::info(&diag_log::system_line(
                &self.opt.home,
                br_core::ipc::command_processor::CommandProcessor::APP_VERSION,
            ));
            for l in diag_log::config_lines(&self.settings()) {
                AgentLog::info(&l);
            }
        }
    }

    fn os_integrity_tick(self: &Arc<Self>) {
        if !self.settings().security.os_integrity {
            return;
        }
        if self.os_integrity.run_if_due() {
            self.raise_status(true);
        }
    }

    fn spawn_timer(
        self: &Arc<Self>,
        name: &str,
        initial: Duration,
        period: Duration,
        tick: fn(&Arc<Self>),
    ) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let stop_pair = self.timer_stop.clone();
        let timer_name = name.to_string();
        thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let mut wait = initial;
                loop {
                    let (lock, cv) = &*stop_pair;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g2, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if *g2 {
                        return;
                    }
                    drop(g2);
                    let Some(h) = weak.upgrade() else { return };
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        tick(&h);
                    }));
                    if let Err(e) = res {
                        let msg = if let Some(s) = e.downcast_ref::<&str>() {
                            *s
                        } else if let Some(s) = e.downcast_ref::<String>() {
                            s.as_str()
                        } else {
                            "unknown panic"
                        };
                        AgentLog::warn(&format!("timer {timer_name} panicked: {msg}"));
                    }
                    wait = period;
                }
            })
            .expect("spawn timer thread")
    }

    #[doc(hidden)]
    pub fn spawn_timer_for_test(
        self: &Arc<Self>,
        name: &str,
        initial: Duration,
        period: Duration,
        tick: fn(&Arc<Self>),
    ) -> JoinHandle<()> {
        self.spawn_timer(name, initial, period, tick)
    }

    fn open_store_loop(self: &Arc<Self>) {
        let ct = self.cts.token();
        loop {
            if ct.is_cancelled() {
                return;
            }
            let sw = Instant::now();
            match self.core.open_store(&ct) {
                Ok(()) => {
                    AgentLog::info(&format!(
                        "store open in {} ms ({})",
                        sw.elapsed().as_millis(),
                        self.core.keys().protection()
                    ));
                    self.on_store_open();
                    return;
                }
                Err(StoreError::Cancelled) => return,
                Err(StoreError::KeyLost(msg)) => {
                    AgentLog::error_err("store open failed", &msg);
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    self.pause.set("keylost", None);
                    self.pause.clear("keylocked");
                    self.raise_status(true);
                    return;
                }
                // PRIVACY: nothing is tried again and nothing is touched; the history waits for a newer app or for "Delete everything".
                Err(e @ StoreError::NewerIndex { history, .. }) => {
                    AgentLog::error_err("store open failed", &e.to_string());
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = history.is_none().then(|| br_contracts::HISTORY_UNREADABLE.to_string());
                    self.pause.set(PAUSE_HISTORY_NEWER, None);
                    self.pause.clear("keylocked");
                    self.pause.clear("storeerror");
                    self.raise_status(true);
                    return;
                }
                Err(e) => {
                    AgentLog::error_err("store open failed", &e.to_string());
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = match e {
                        StoreError::NoSpace(mb) => Some(format!("no-space:{mb}")),
                        _ => None,
                    };
                    self.pause.set("storeerror", None);
                    self.pause.clear("keylocked");
                    self.raise_status(true);
                    let (lock, cv) = &*self.timer_stop;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g || ct.is_cancelled() {
                        return;
                    }
                    let _ = cv.wait_timeout(g, Duration::from_secs(30));
                }
            }
        }
    }

    fn on_store_open(&self) {
        let mut done = self.store_open_done.lock().unwrap_or_else(|e| e.into_inner());
        self.store_open_steps(&mut done);
        if let Some(m) = &self.measuring {
            self.redo_doubtful_work(m);
        }
    }

    fn store_open_steps(&self, done: &mut Weak<EncryptedStore>) -> bool {
        let first = self.store().is_none_or(|store| first_time_for(done, &store));
        if first {
            self.reconcile_settings_guard();
        }
        self.pause.clear("keylocked");
        self.pause.clear("storeerror");
        self.pause.clear("keylost");
        self.pause.clear(PAUSE_HISTORY_NEWER);
        *self
            .key_lost_detail
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if !first {
            self.raise_status(true);
            return false;
        }
        let _ = self.core.keys().check_tpm_health();
        if !self.pause.has("mcp")
            && let Some(st) = self.core.store()
            && let Err(e) = st.end_pause_spans(Utc::now())
        {
            AgentLog::warn_err("ending stale pause spans", &e.to_string());
        }
        self.queue_vectorless_screens_in_full();
        *self
            .last_tpm_health_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
        let worker = self.worker.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.Prewarm".to_string())
            .spawn(move || {
                let _ = worker.prewarm(&CancelToken::none());
            });
        self.gate_start();
        self.maintenance_beside();
        if let Some(sc) = self.scheduler() {
            sc.signal();
        }
        self.raise_status(true);
        true
    }

    fn start_capture(self: &Arc<Self>) {
        if self.capture_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = self.settings();
        let lock_mem = s.security.memory_isolation;
        if lock_mem {
            self.raise_working_set_floor(&s);
        }
        if let Some(guard) = self.guard() {
            let me_pg = Arc::downgrade(self);
            guard.set_probes_paused(move || {
                me_pg.upgrade().is_none_or(|h| {
                    Self::guard_probes_paused(&h.settings(), &h.pause, h.store().is_some())
                })
            });
            let me_s = Arc::downgrade(self);
            let me_kf = Arc::downgrade(self);
            let me_rp = Arc::downgrade(self);
            let pause_samples = self.pause.clone();
            let me_pc = Arc::downgrade(self);
            let me_sm = Arc::downgrade(self);
            let cap = CaptureService::with_options(
                Arc::new(move || me_s.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(move || {
                    me_kf.upgrade().is_none_or(|h| {
                        let st = h.settings();
                        h.pause.keyframes_paused()
                            || h.store().is_none()
                            || !st.capture.enabled
                            || !st.capture.consented
                    })
                }),
                Arc::new(move || {
                    me_rp.upgrade().is_none_or(|h| {
                        let st = h.settings();
                        Self::should_pause_replay(
                            &h.pause,
                            st.replay.during_fullscreen,
                            h.store().is_some(),
                            st.capture.consented,
                        )
                    })
                }),
                guard,
                self.keyframes(),
                Some(self.redactions.clone()),
                CaptureServiceOptions {
                    lock_memory: lock_mem,
                    samples_paused: Some(Arc::new(move || pause_samples.continuous_paused(true))),
                    perf_context: Some(Arc::new(move || {
                        me_pc.upgrade().map(|h| h.core.settings().perf_context()).unwrap_or_default()
                    })),
                    monitor_selection_file: Some(self.opt.home.join(MonitorSelection::FILE_NAME)),
                    loopback: Some(self.loopback.clone()),
                    session_meter: Some(Arc::new(move || {
                        me_sm.upgrade().map(|h| h.shared_session_meter())
                    })),
                },
            );
            *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap.clone());
            cap.start();
        }
        ImageCodec::preload();
        self.sync_audio_sources_async();

        let me = Arc::downgrade(self);
        let stop_pair = self.timer_stop.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.LateIsolation".to_string())
            .spawn(move || {
                let (lock, cv) = &*stop_pair;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *g {
                    return;
                }
                let (g2, _) = cv
                    .wait_timeout(g, Duration::from_secs(8))
                    .unwrap_or_else(|e| e.into_inner());
                if *g2 {
                    return;
                }
                drop(g2);
                let Some(h) = me.upgrade() else { return };
                h.late_isolation_due.store(true, Ordering::Release);
                h.apply_late_isolation();
            });
    }

    fn raise_working_set_floor(&self, s: &Settings) {
        let outputs = if s.replay.enabled && s.replay.layout.eq_ignore_ascii_case("perMonitor") {
            crate::capture::gpu_devices::GpuDevices::outputs().len() as i32
        } else {
            1
        };
        MemoryIsolation::reserve_replay(crate::replay::ReplayEngine::reserve_bytes(
            s,
            outputs,
            &self.core.settings().perf_context(),
        ));
    }

    fn apply_late_isolation(&self) {
        if !self.late_isolation_due.load(Ordering::Acquire)
            || !self.settings().security.memory_isolation
            || self.late_isolation_done.swap(true, Ordering::AcqRel)
        {
            return;
        }
        if let Err(e) = EncryptedStore::warm_native_callbacks() {
            AgentLog::warn_err("sqlite callback warm-up", &e.to_string());
        }
        let acg = std::env::var("BETTERRECALL_NO_ACG").as_deref() != Ok("1");
        MemoryIsolation::apply_late(acg);
    }

    fn turn_on_memory_isolation(&self, s: &Settings) {
        if !self.early_isolation_done.swap(true, Ordering::AcqRel) {
            MemoryIsolation::apply_early(&self.opt.install_dir);
        }
        let capture = self.capture.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cap) = capture {
            self.raise_working_set_floor(s);
            cap.set_lock_memory(true);
        }
        self.apply_late_isolation();
    }

    // PRIVACY: while on_settings_changed listens it alone replaces the snapshot, because it compares the old one with the new one to see that a redaction was turned on.
    fn snapshot_without_listener(&self) {
        let listening = self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !listening {
            *self
                .settings_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.core.settings().effective();
        }
    }

    fn read_screens_again(&self) {
        if let Some(kf) = self.keyframes() {
            kf.mark_all_unchecked();
        }
        if let Some(c) = self.capture() {
            c.retry_all();
        }
    }

    fn retry_failed_hotkeys(self: &Arc<Self>) {
        let win = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let failed = self.hotkeys_failed.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if let (true, Some(win)) = (failed, win) {
            let (me, win_cb) = (Arc::downgrade(self), win.clone());
            win.invoke(move || {
                if let Some(h) = me.upgrade() {
                    h.register_hotkeys_with(true, &mut |id, name, hk| {
                        win_cb.register_hotkey(id, name, hk, false)
                    });
                }
            });
        }
    }

    fn register_hotkeys(&self) {
        let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        for id in [HK_SEARCH, HK_PAUSE, HK_REPLAY, HK_PANIC, HK_TIMELINE, HK_HOME, HK_LOCK] {
            win.unregister_hotkey(id);
        }
        self.register_hotkeys_with(false, &mut |id, name, hk| win.register_hotkey(id, name, hk, true));
    }

    #[doc(hidden)]
    pub fn register_hotkeys_with(
        &self,
        only_failed: bool,
        register: &mut dyn FnMut(i32, &str, Hotkey) -> bool,
    ) {
        let before = self.hotkeys_failed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let s = self.settings();
        let h = &s.hotkeys;
        let all = [
            (HK_SEARCH, "search", h.search.as_str()),
            (HK_PAUSE, "pause", h.pause.as_str()),
            (HK_REPLAY, "replay", h.replay.as_str()),
            (HK_PANIC, "panic", h.panic.as_str()),
            (HK_TIMELINE, "timeline", h.timeline.as_str()),
            (HK_HOME, "home", h.home.as_str()),
            (HK_LOCK, "lock", h.lock.as_str()),
        ];
        let mut failed = Vec::new();
        for (id, name, text) in all {
            let was_failed = before.as_ref().is_some_and(|b| b.iter().any(|n| n == name));
            if text.trim().is_empty() || (only_failed && !was_failed) {
                continue;
            }
            let Some(hk) = Hotkey::parse(text) else {
                if !only_failed {
                    AgentLog::warn(&format!("hotkey {name} invalid"));
                }
                failed.push(name.to_string());
                continue;
            };
            if !register(id, name, hk) {
                failed.push(name.to_string());
            } else if only_failed {
                AgentLog::info(&format!("hotkey {name} registered now"));
            }
        }
        *self
            .hotkeys_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = if failed.is_empty() {
            None
        } else {
            Some(failed)
        };
    }

    fn on_settings_changed(self: &Arc<Self>, s: Settings) {
        super::fallbacks::local_ai_settings(&s.ai);
        if let Some(g) = self.gate_rt() {
            g.set_enabled(s.gate.enabled);
            g.settings_changed(&s);
        }
        let stored = s;
        let ctx = self.core.settings().perf_context();
        let s = self.core.settings().effective_of(&stored);
        let bench = self.current_bench();
        let (old, stricter) = {
            let mut snap = self
                .settings_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let stricter = Self::replay_got_stricter(&snap, &s);
            // LOCK: counted before the snapshot is released, so a save that reads the new settings also sees that the old video is not black yet.
            if stricter {
                self.replay_blackouts_open.fetch_add(1, Ordering::SeqCst);
            }
            (std::mem::replace(&mut *snap, s.clone()), stricter)
        };
        // PRIVACY: the worker has the filter's strength from its start, so its restart is asked for before anything else reads the new settings; a check that starts now waits for the new worker.
        if let Some(key) = WorkerSettingsDiff::changed_with_bench(&old, &s, bench.as_ref()) {
            self.supervisor.request_restart_drain(key);
        }
        if self.measuring.is_some() {
            let keys = WorkerSettingsDiff::all_changed(&old, &s, bench.as_ref());
            self.supervisor.placement().forget_after_change(&keys);
            self.hardware_settings_changed(&old, &s);
        }
        if stricter {
            // PRIVACY: samples and video recorded before the change lack the redaction that is on now, so neither the history nor a replay saved later may show them (B20-N5, D-15).
            if s.privacy.redact_passwords && !old.privacy.redact_passwords {
                // PRIVACY: the last scan did not look for password fields. As after a change of the window in front, that window is black in the replay and no screenshot is taken until a newer scan is done.
                if let Some(g) = self.guard() {
                    g.on_foreground_event();
                }
                if let Some(c) = self.capture() {
                    c.drop_screenshots_in_flight();
                }
            }
            self.sampler.clear();
            if let Some(kf) = self.keyframes() {
                kf.hide_until_read();
            }
            self.read_screens_again();
            if let Some(c) = self.capture() {
                c.black_out_replay();
                c.read_soon();
            }
            self.replay_blackouts.fetch_add(1, Ordering::SeqCst);
            self.replay_blackouts_open.fetch_sub(1, Ordering::SeqCst);
            self.sync_screens_unread();
        }
        let old_stored = {
            let mut snap = self
                .stored_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *snap, stored.clone())
        };
        if old.capture.consented && !s.capture.consented {
            self.pause.set("consent", None);
        }
        AgentLog::set_level(&s.log.level);
        for l in crate::host::diag_log::config_changes(&old, &s) {
            AgentLog::info(&l);
        }
        if s.security.memory_isolation && !old.security.memory_isolation {
            self.turn_on_memory_isolation(&s);
        }
        let active_mode = br_contracts::performance::active_mode(&stored.performance, &ctx);
        let on_bat = ctx.has_battery && ctx.on_battery;
        let next_sources: Vec<(String, String, String)> =
            br_contracts::performance::sources(&stored, &s, &ctx)
                .into_iter()
                .map(|(k, v, src)| (k, v, src.diag_label()))
                .collect();
        {
            let mut prev = self
                .last_perf_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if prev.0 != active_mode || prev.1 != on_bat {
                AgentLog::info(&format!(
                    "performance: mode {} ({}), {} custom keys",
                    active_mode.as_str(),
                    if on_bat { "on battery" } else { "plugged in" },
                    stored.performance.custom.len()
                ));
            }
            for entry in &next_sources {
                if !prev.2.contains(entry) {
                    AgentLog::info(&format!(
                        "diag perf: {}={} ({})",
                        entry.0, entry.1, entry.2
                    ));
                }
            }
            *prev = (active_mode, on_bat, next_sources);
        }

        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let me = self.clone();
            let old_hk = old.hotkeys.clone();
            let old_consented = old.capture.consented;
            let old_monitors = old.capture.monitors.clone();
            let next = s.clone();
            win.invoke(move || {
                if !hotkeys_equal(&old_hk, &next.hotkeys) {
                    me.register_hotkeys();
                }
                let need_start_capture = next.capture.consented && !old_consented;
                if need_start_capture {
                    me.clear_consent_pause();
                }
                let monitors_changed = old_monitors != next.capture.monitors;
                if monitors_changed && let Some(c) = me.capture() {
                    c.request_rebuild("monitors setting");
                }
                if need_start_capture || !monitors_changed {
                    let me_apply = me.clone();
                    let _ = thread::Builder::new()
                        .name("BetterRecall.CaptureApply".to_string())
                        .spawn(move || {
                            if need_start_capture {
                                me_apply.start_capture();
                            }
                            if !monitors_changed && let Some(c) = me_apply.capture() {
                                c.apply_settings();
                            }
                        });
                }
                me.sync_audio_sources_async();
                me.raise_status(true);
            });
        }

        self.sync_dev_mode_active(&s, true);

        if s.security.os_integrity != old.security.os_integrity {
            if s.security.os_integrity {
                let me = self.clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.OsIntegrity".to_string())
                    .spawn(move || {
                        me.os_integrity.run(OsIntegrityService::MANUAL_BUDGET);
                        me.raise_status(true);
                    });
            } else {
                self.raise_status(true);
            }
        }
        if !storage_equal(&old.storage, &s.storage) {
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.StorageCheck".to_string())
                .spawn(move || me.storage_check());
        }
        // PRIVACY: the restart is requested first, so a grab taken after this mark waits for the new worker and the old engine cannot mark it as checked.
        if Self::text_reader_changed(&old, &s) {
            self.read_screens_again();
        }
        if (old.inference.fake != s.inference.fake || old.developer.mode != s.developer.mode)
            && let Some(rx) = self.reindex()
        {
            rx.on_space_changed();
        }
        if s.budget.agent_eco_qos != old.budget.agent_eco_qos {
            // SAFETY: GetCurrentProcess returns the current-process pseudo-handle with rights to set power throttling on self.
            unsafe {
                Governance::set_process_eco_qos(GetCurrentProcess(), s.budget.agent_eco_qos);
            }
        }
        if let Some(kf) = self.keyframes() {
            kf.set_budget(&s.budget);
        }
        if hiding_turned_on(&old_stored.privacy, &stored.privacy) {
            self.names_ignore_over.store(true, Ordering::Release);
        }
        if old_stored.ocr.model != stored.ocr.model
            || old_stored.ocr.precision != stored.ocr.precision
            || old_stored.ocr.device != stored.ocr.device
            || old_stored.inference.device != stored.inference.device
            || old_stored.inference.edition != stored.inference.edition
            || old_stored.inference.embedding_precision != stored.inference.embedding_precision
            || old_stored.inference.embedding_model != stored.inference.embedding_model
            || old_stored.inference.ner_precision != stored.inference.ner_precision
        {
            let edition_changed = old_stored.inference.edition != stored.inference.edition;
            if edition_changed {
                *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.forget_models_later();
            }
            let ocr_by_user = edition_changed
                || old_stored.ocr.model != stored.ocr.model
                || old_stored.ocr.precision != stored.ocr.precision
                || old_stored.ocr.device != stored.ocr.device
                || old_stored.inference.device != stored.inference.device;
            let set_by_user = edition_changed
                || old_stored.inference.embedding_precision != stored.inference.embedding_precision
                || old_stored.inference.embedding_model != stored.inference.embedding_model
                || old_stored.inference.ner_precision != stored.inference.ner_precision;
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.OcrChoice".to_string())
                .spawn(move || me.apply_model_choice(ocr_by_user, set_by_user));
        }
        if old.inference.model_dir != s.inference.model_dir {
            self.refresh_ocr_installed();
            let (me, old_dir) = (self.clone(), DataPaths::models_dir(&self.opt.home, &old));
            let _ = thread::Builder::new()
                .name("BetterRecall.OldModels".to_string())
                .spawn(move || me.leave_models_dir(&old_dir));
        }
        if old.update.auto != s.update.auto {
            self.sync_auto_updater();
        }
        let choice = br_contracts::nsfw::filter_state;
        let filter_changed = choice(&old.privacy) != choice(&s.privacy);
        if filter_changed {
            self.filter_choice_seq.fetch_add(1, Ordering::AcqRel);
        }
        let wanted = br_contracts::nsfw::filter_model_wanted(&s);
        let was_wanted = br_contracts::nsfw::filter_model_wanted(&old);
        if filter_changed || wanted != was_wanted {
            self.filter_download_cancelled.store(false, Ordering::Release);
            self.sync_filter_selection(true);
        }
        self.record_settings_needs(&s);
        if (wanted && !was_wanted) || (s.privacy.nsfw_filter && !old.privacy.nsfw_filter) {
            self.start_filter_fetch();
        }
    }

    // PRIVACY: Runs later on the window thread, so consent may be off again by then.
    #[doc(hidden)]
    pub fn clear_consent_pause(&self) {
        if self.core.settings().current().capture.consented {
            self.pause.clear("consent");
        }
    }

    fn storage_floor_detail(&self) -> Option<&'static str> {
        if !self.pause.has("storage") {
            return None;
        }
        self.storage.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|g| g.floor_detail())
    }

    fn backup_tick(&self) {
        let backup = self.core.backup();
        backup.watch();
        backup.look_at_folder();
        backup.delete_expired_restore();
        self.note_restored();
        match backup.automatic_failed() {
            Some(Some(text)) => super::fallbacks::set(BACKUP_FALLBACK, &text, None, 1),
            Some(None) => super::fallbacks::clear(BACKUP_FALLBACK),
            None => {}
        }
        if self.created_at.elapsed() < Duration::from_secs(5 * 60) {
            return;
        }
        if HardwareProbe::battery_saver() {
            backup.cancel_automatic();
        } else {
            if let Ok(_pass) = self.core.enter_work() {
                backup.run_if_due();
            }
        }
    }

    // PRIVACY: said as long as every rule of the backup is still off, so nobody relies on a rule that does not run.
    fn note_restored(&self) {
        let home = self.core.home();
        let state = br_core::backup::restore::state(home);
        // PRIVACY: the notes about a restore were unreadable. Whether this is the right history is for the user to see first.
        if state.as_ref().is_some_and(|s| s.unread) {
            self.pause.set("restore", None);
            super::fallbacks::set(RESTORE_UNREAD, "notes about a restore unreadable", None, 1);
        } else {
            self.pause.clear("restore");
            super::fallbacks::clear(RESTORE_UNREAD);
        }
        let state = state
            .filter(|s| !matches!(s.phase, br_contracts::backup::RestorePhase::Ready | br_contracts::backup::RestorePhase::Failed));
        match state.as_ref().filter(|s| s.no_password && !DataPaths::unlock_password_file(home).exists()) {
            Some(s) => super::fallbacks::set(NO_PASSWORD, if s.password_was_asked { "asked" } else { "" }, None, 1),
            None => super::fallbacks::clear(NO_PASSWORD),
        }
        use br_contracts::backup::RecoveryCode;
        match state.as_ref().map(|s| br_core::backup::restore::recovery_to_tell(home, s)).unwrap_or_default() {
            RecoveryCode::Same => super::fallbacks::clear(RECOVERY_CHANGED),
            RecoveryCode::Other => super::fallbacks::set(RECOVERY_CHANGED, "", None, 1),
            RecoveryCode::Gone => super::fallbacks::set(RECOVERY_CHANGED, "gone", None, 1),
        }
        let waiting = state
            .is_some_and(|s| s.rules_off)
            && std::fs::read_to_string(DataPaths::gate_rules_file(home))
                .is_ok_and(|t| t.contains("[[rule]]") && super::gate::model::all_rules_off(&t).is_some_and(|off| off == t));
        if waiting {
            super::fallbacks::set(RESTORED_RULES, "restored rules are off", None, 1);
        } else {
            super::fallbacks::clear(RESTORED_RULES);
        }
    }

    fn on_backup(&self, e: &BackupEvent) {
        match e {
            BackupEvent::Done { .. } => super::fallbacks::clear(BACKUP_FALLBACK),
            BackupEvent::RestoreReady => AgentControl::restart(self),
            BackupEvent::Noted => self.note_restored(),
            BackupEvent::Failed { automatic: true, first: true, text } => {
                super::fallbacks::set(BACKUP_FALLBACK, text, None, 1);
            }
            _ => {}
        }
        self.raise_status(true);
    }

    pub fn restart_asked(&self) -> bool {
        self.restart_asked.load(Ordering::Acquire)
    }

    // PRIVACY: at the size limit old captures are deleted every half minute, which would end every backup. They wait for it as long as the drive keeps the free space the user asked for.
    fn space_can_wait(&self) -> bool {
        self.store().filter(|s| s.snapshot_running()).and_then(|s| s.get_storage_use().ok()).is_some_and(|u| {
            let disk = StorageGuard::free_bytes_of(self.core.home());
            !StorageGuard::low_disk(&self.settings().storage, disk, u, 0) && disk.is_none_or(|d| d > 1 << 29)
        })
    }

    fn storage_check(&self) {
        if self.space_can_wait() {
            return;
        }
        // PRIVACY: the log that grew during a backup takes free space too; it is given back before old captures are deleted for space.
        if let Some(s) = self.store()
            && s.snapshot_running()
        {
            s.let_go_of_snapshot();
        }
        let Some(_gate) = crate::util::try_lock_recover(&self.storage_gate, "storage_gate") else {
            return;
        };
        let Some(sg) = self
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        if self.store().is_none()
            || (!self.core.settle_limits() && self.core.settings().load_error().is_none())
        {
            return;
        }
        let d = sg.check();
        if d.deleted > 0 {
            *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
            AgentLog::info(&format!(
                "storage: {} captures deleted to make room",
                d.deleted
            ));
        }
        if d.pause && !self.pause.has("storage") {
            self.pause.set("storage", None);
            AgentLog::warn(&format!("capture paused: storage ({})", d.why));
        } else if !d.pause && self.pause.has("storage") {
            self.pause.clear("storage");
            AgentLog::info("capture resumed: storage back within limits");
        }
        if d.notify {
            let body = d.note(&self.settings().storage);
            self.notify(Notification::CapturePaused, "BetterRecall paused", &body, Some("settings:storage"));
        }
        self.raise_status(false);
    }

    fn on_tray_command(self: &Arc<Self>, cmd: TrayCommand) {
        if self.quitting() {
            match cmd {
                TrayCommand::Pause15 => self.set_pause_while_quitting(true, Some(15)),
                TrayCommand::Pause60 => self.set_pause_while_quitting(true, Some(60)),
                TrayCommand::PauseUntilResume => self.set_pause_while_quitting(true, None),
                TrayCommand::Resume => self.set_pause_while_quitting(false, None),
                TrayCommand::Panic => self.panic_off_loop("Choose Panic".to_string(), true),
                _ => {}
            }
            return;
        }
        match cmd {
            TrayCommand::Search => self.on_hotkey("search"),
            TrayCommand::Pause15 => self.pause(Some(Duration::from_secs(15 * 60)), "user"),
            TrayCommand::Pause60 => self.pause(Some(Duration::from_secs(60 * 60)), "user"),
            TrayCommand::PauseUntilResume => self.pause(None, "user"),
            TrayCommand::Resume => self.resume("user"),
            TrayCommand::SaveReplay => self.save_replay_from_hotkey(),
            TrayCommand::Panic => self.panic_off_loop("Choose Panic".to_string(), true),
            TrayCommand::Settings => {
                UiLauncher::start(&self.opt.install_dir, &["--settings"]);
            }
            TrayCommand::Quit => self.request_quit_with_source("tray"),
            TrayCommand::Status => {}
            TrayCommand::AskAgain => self.ask_again(),
            other => {
                if let Some(mode) = other.perf_mode() {
                    let ctx = self.core.settings().perf_context();
                    let field = if ctx.has_battery && ctx.on_battery {
                        "batteryMode"
                    } else {
                        "mode"
                    };
                    let patch = serde_json::json!({
                        "performance": {
                            field: mode.as_str(),
                        }
                    });
                    if let Some(err) = self.core.settings().try_update(&patch) {
                        AgentLog::warn(&format!("tray performance mode update failed: {err}"));
                    }
                }
            }
        }
    }

    // PRIVACY: A console or remote connection can end on the Windows lock screen, so only an unlock event, or CONNECT_UNLOCKED_CHECKS unlocked readings in a row and CONNECT_MIN_MS since the connection, end the lock pause. An unknown state is no unlock.
    pub fn check_lock_after_connect(&self, locked: Option<bool>, now_ms: i64) {
        let locks = self.session_locks.load(Ordering::SeqCst);
        let left = self.connect_checks_left.load(Ordering::Acquire);
        if left == 0 {
            return;
        }
        let connected = self.connected_at_ms.load(Ordering::Acquire);
        match locked {
            None => {}
            Some(true) => self
                .connect_checks_left
                .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release),
            Some(false) if left > 1 => {
                self.connect_checks_left.store(left - 1, Ordering::Release);
            }
            Some(false) if now_ms.saturating_sub(connected) < CONNECT_MIN_MS => {}
            Some(false) => self.session_changed(WTS_SESSION_UNLOCK, Some(locks)),
        }
    }

    // PRIVACY: an unlock that was only inferred is taken back when Windows locked at the same moment.
    fn end_lock(&self, locks_seen: Option<u32>, pause_on_lock: bool) {
        self.connect_checks_left.store(0, Ordering::SeqCst);
        self.session_locked.store(false, Ordering::SeqCst);
        self.pause.clear("lock");
        if locks_seen.is_some_and(|n| n != self.session_locks.load(Ordering::SeqCst)) {
            self.session_locked.store(true, Ordering::SeqCst);
            if pause_on_lock {
                self.pause.set("lock", None);
            }
        }
    }

    pub fn lock_before_prompt(&self) -> Option<u32> {
        self.session_locked
            .load(Ordering::Acquire)
            .then(|| self.session_locks.load(Ordering::SeqCst))
    }

    // PRIVACY: Windows shows its sign-in prompt for an app only on an unlocked desktop. After a remote connection without an unlock event a passed prompt ends the lock pause, but not when a new lock came while it was open, and not while Windows sends no lock events at all.
    pub fn end_stale_lock(&self, before: Option<u32>) {
        let events = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|w| w.session_events_on());
        if before.is_some() && events && self.lock_before_prompt() == before {
            AgentLog::info("session is unlocked: the sign-in prompt was passed");
            self.session_changed(WTS_SESSION_UNLOCK, before);
        }
    }

    // PRIVACY: While Windows sends no lock events, the lock state is read once a second instead.
    pub fn match_lock_state(&self, locked: Option<bool>, now_ms: i64) {
        if self.session_locked.load(Ordering::Acquire) {
            if self.connect_checks_left.load(Ordering::Acquire) == 0 {
                self.connect_checks_left
                    .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release);
            }
            self.check_lock_after_connect(locked, now_ms);
        } else if locked == Some(true) {
            self.on_session_changed(WTS_SESSION_LOCK);
        }
    }

    pub fn on_session_changed(&self, code: i32) {
        self.session_changed(code, None);
    }

    fn session_changed(&self, code: i32, locks_seen: Option<u32>) {
        let s = self.settings();
        let connect = matches!(code, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT);
        match code {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                self.connect_checks_left.store(0, Ordering::SeqCst);
                // LOCK: counted before the pause is set; end_lock looks at the count after it cleared the pause, so one of the two always leaves it set. No mutex, because the listeners of the pause run inside set and clear.
                self.session_locks.fetch_add(1, Ordering::SeqCst);
                self.session_locked.store(true, Ordering::SeqCst);
                if s.privacy.pause_on_lock {
                    self.pause.set("lock", None);
                }
                self.flush_audio();
                if s.security.lock_on_session_lock {
                    if let Some(g) = self.gate_rt() {
                        g.cancel_shots();
                    }
                    self.gate.close();
                    self.gate_lock_now();
                    self.thumbs.clear_cache();
                }
                self.sampler.clear();
            }
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                if connect && self.session_locked.load(Ordering::Acquire) {
                    self.connected_at_ms
                        .store(tick_count64(), Ordering::Release);
                    self.connect_checks_left
                        .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release);
                } else {
                    self.end_lock(locks_seen, s.privacy.pause_on_lock);
                }
                if let Some(c) = self.capture() {
                    if code == WTS_SESSION_UNLOCK {
                        c.retry_duplication_now();
                    } else {
                        c.request_rebuild("session connect");
                    }
                }
                let keys = self.core.keys().clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.HelloReprobe".to_string())
                    .spawn(move || {
                        let _ = keys.reprobe_hello();
                    });
            }
            _ => {}
        }
        if let Some(g) = self.guard() {
            g.refresh();
        }
        self.raise_status(true);
    }

    pub fn reaches_ring(
        n: &PurgeNotice,
        now: DateTime<Utc>,
        replay_seconds: i32,
        oldest_ring: Option<DateTime<Utc>>,
        oldest_sample: Option<DateTime<Utc>>,
    ) -> bool {
        if !n.by_user() {
            return false;
        }
        if n.reason == "all" || matches!(n.scope.as_deref(), Some("app" | "site")) {
            return true;
        }
        let span = replay_seconds.clamp(15, 600) as i64 + Self::RING_SLACK_SECS;
        let mut edge = now - ChronoDuration::seconds(span);
        if let Some(t) = oldest_ring {
            edge = edge.min(t);
        }
        if let Some(t) = oldest_sample {
            edge = edge.min(t);
        }
        n.to.is_some_and(|to| to >= edge) || n.newest.is_some_and(|newest| newest >= edge)
    }

    // PRIVACY: Clear thumbnails, pending embeddings, and (when the purge reaches the replay window) replay rings, samples, audio, and in-flight saves so purged data leaves RAM.
    pub fn on_purged(&self, n: &PurgeNotice) {
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.thumbs.clear_cache();
        crate::host::gate_signals::clear();
        if n.reason == "all" {
            if let Some(sc) = self.scheduler() {
                sc.clear();
            }
            if let Some(rx) = self.reindex() {
                rx.on_space_changed();
            }
            self.replays().on_purge_all();
            self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.screens_unread.store(false, Ordering::Release);
            self.owed_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.save_holds();
            if let Some(g) = self.gate_rt() {
                g.on_purge_all();
            }
            if self.settings().security.key_protection == KeyVault::MODE_PASSPHRASE {
                self.pause.set("keylocked", None);
            }
            self.raise_status(true);
        } else {
            if let Some(g) = self.gate_rt() {
                g.on_purged(n);
            }
            if let Some(sc) = self.scheduler() {
                let ids: HashSet<String> = n.ids.iter().cloned().collect();
                let _ = sc.remove(&ids);
            }
        }
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let now = Utc::now();
        let replay_seconds = self.settings().replay.seconds;
        let oldest_ring = self.capture().and_then(|c| c.oldest_replay_time(now));
        let oldest_sample = self.sampler.oldest_time();
        if Self::reaches_ring(n, now, replay_seconds, oldest_ring, oldest_sample) {
            if let Some(c) = self.capture() {
                c.forget_recent();
            }
            self.sampler.clear();
            self.clear_audio();
            self.replays().discard_saves_in_flight();
            AgentLog::info(&format!(
                "purge ({}) reached the replay window: replay ring, samples and pending audio cleared",
                n.reason
            ));
        } else {
            self.sampler.trim(replay_seconds);
        }
    }

    fn cached_bench(cache: &Mutex<Option<BenchReport>>, core: &CoreHost) -> Option<BenchReport> {
        if let Some(rep) = cache.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Some(rep);
        }
        let loaded = core.load_bench_report()?;
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded.clone());
        Some(loaded)
    }

    fn current_bench(&self) -> Option<BenchReport> {
        Self::cached_bench(&self.last_bench, &self.core)
    }

    pub fn resolved_image_tokens(&self) -> (i32, i32) {
        let s = self.settings();
        let bench = self.current_bench();
        (
            s.inference.image_tokens,
            br_core::Recommender::resolve_image_tokens(&s, bench.as_ref()),
        )
    }

    fn apply_bench_report(&self, report: BenchReport) {
        let s = self.settings();
        let prev = self.current_bench();
        let old_tokens = br_core::Recommender::resolve_image_tokens(&s, prev.as_ref());
        let new_tokens = br_core::Recommender::resolve_image_tokens(&s, Some(&report));
        *self.last_bench.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
        if old_tokens != new_tokens {
            AgentLog::info(&format!(
                "inference.imageTokens: {}",
                br_contracts::format_image_tokens(s.inference.image_tokens, new_tokens)
            ));
            self.supervisor.request_restart("inference.imageTokens");
        }
    }

    fn worker_json(s: &Settings, bench: Option<&BenchReport>, yielding: bool) -> String {
        if yielding {
            let mut y = s.clone();
            br_contracts::gpu_yield::worker_settings_while_yielding(&mut y);
            WorkerSettingsDiff::json_with_bench(&y, bench)
        } else {
            WorkerSettingsDiff::json_with_bench(s, bench)
        }
    }

    fn gpu_yield_tick(&self) {
        self.gpu_yield_tick_inner(false);
    }

    fn gpu_yield_tick_inner(&self, sync_stop: bool) {
        let s = self.settings();
        let fullscreen = crate::scheduling::fullscreen::foreground_fullscreen_pid();
        let change = self.gpu_yield.tick(&s, Utc::now(), fullscreen);
        if let Some(m) = self.measuring.as_ref().filter(|_| self.gpu_yield.active()) {
            self.leave_used_cards(m, sync_stop);
        }
        let Some(c) = change else {
            return;
        };
        AgentLog::info(&self.gpu_yield.describe(c, &s));
        let bench = self.current_bench();
        if let Some(m) = &self.measuring {
            if !c.active {
                self.back_to_cards(m);
            }
        } else if Self::worker_json(&s, bench.as_ref(), true)
            != Self::worker_json(&s, bench.as_ref(), false)
        {
            if c.active {
                if sync_stop {
                    self.supervisor.restart_now("gpu-yield");
                } else {
                    self.supervisor.request_restart_now("gpu-yield");
                }
            } else {
                self.supervisor.request_restart("gpu-yield");
            }
        }
        if !c.active
            && let Some(sc) = self.scheduler()
        {
            sc.signal();
        }
        self.raise_status(false);
    }

    pub fn request_gpu(&self, seconds: Option<u64>, by: &str) {
        match seconds {
            Some(sec) => self.gpu_yield.request(
                Utc::now() + ChronoDuration::seconds(sec.min(crate::host::gpu_yield::GpuYield::MAX_REQUEST_S) as i64),
                by,
            ),
            None => self.gpu_yield.release(),
        }
        self.gpu_yield_tick_inner(seconds.is_some());
        if seconds.is_some() && self.gpu_yield.active() && self.measuring.is_none() {
            let s = self.settings();
            let bench = self.current_bench();
            if Self::worker_json(&s, bench.as_ref(), true)
                != Self::worker_json(&s, bench.as_ref(), false)
                && (self.supervisor.restart_pending() || !self.supervisor.is_running())
            {
                self.supervisor.restart_now("gpu-yield");
            }
        }
    }

    pub fn power_mode_tick(self: &Arc<Self>) {
        let has_battery = HardwareProbe::probe_battery();
        let raw_on_battery = has_battery && SystemProbe::on_battery();
        self.power_mode_tick_at(has_battery, raw_on_battery, Instant::now());
    }

    pub fn note_battery_level(last: &mut Option<u8>, percent: Option<u8>) -> Option<u8> {
        let before = *last;
        *last = percent.or(before);
        before
    }

    pub fn power_event(on_battery: bool, switched: bool, before: Option<u8>, percent: Option<u8>) -> Option<crate::host::gate::GateEvent> {
        let fell = matches!((before, percent), (Some(b), Some(p)) if p < b);
        (switched || fell).then_some(crate::host::gate::GateEvent::Power { on_battery, percent: percent.or(before), before, switched })
    }

    pub fn power_mode_tick_at(self: &Arc<Self>, has_battery: bool, raw_on_battery: bool, now: Instant) {
        const POWER_SWITCH_HOLD: Duration = Duration::from_secs(30);
        let applied_on_battery = {
            let mut hold = self
                .power_hold
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let cur = hold.0;
            if raw_on_battery == cur {
                hold.1 = None;
                cur
            } else {
                match hold.1 {
                    Some((pending, since)) if pending == raw_on_battery => {
                        if now.duration_since(since) >= POWER_SWITCH_HOLD {
                            hold.0 = raw_on_battery;
                            hold.1 = None;
                            raw_on_battery
                        } else {
                            cur
                        }
                    }
                    _ => {
                        hold.1 = Some((raw_on_battery, now));
                        cur
                    }
                }
            }
        };
        let mut ctx = self.core.settings().perf_context();
        ctx.has_battery = has_battery;
        ctx.on_battery = has_battery && applied_on_battery;
        let switched = self.core.settings().set_perf_context(ctx.clone());
        let percent = has_battery.then(HardwareProbe::battery_percent).flatten();
        let before = Self::note_battery_level(&mut self.battery_level.lock().unwrap_or_else(|e| e.into_inner()), percent);
        if let Some(e) = Self::power_event(ctx.has_battery && ctx.on_battery, switched, before, percent)
            && let Some(g) = self.gate_rt()
        {
            g.event(e);
        }
        if switched {
            let mode = br_contracts::performance::active_mode(
                &self.core.settings().current().performance,
                &ctx,
            );
            AgentLog::info(&format!(
                "power: {} -> mode {}",
                if ctx.has_battery && ctx.on_battery {
                    "battery"
                } else {
                    "plugged in"
                },
                mode.as_str()
            ));
            self.reapply_settings();
        }
    }

    // LOCK: Goes through the settings store's ordered notifier, so an older copy cannot replace a newer one in on_settings_changed.
    fn reapply_settings(self: &Arc<Self>) {
        let listening = self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if listening {
            self.core.settings().renotify();
        } else {
            self.on_settings_changed(self.core.settings().current());
        }
    }

    fn laptop_power_tick(&self, s: &Settings) {
        let (plan, t) = self
            .laptop_power
            .tick(s, self.core.settings().perf_context().on_battery);
        if let Some(m) = &self.measuring {
            m.set_power(plan);
        }
        if t.restart_worker {
            self.supervisor.request_restart("power");
        }
    }

    fn status_tick(self: &Arc<Self>) {
        if self.core.settings().retry_failed_read() {
            self.reconcile_settings_guard();
            self.core.settings().renotify();
        }
        self.sync_screens_unread();
        self.power_mode_tick();
        let s = self.settings();
        self.laptop_power_tick(&s);
        let n = SystemProbe::notification();
        if Governance::pause_keyframes(n, &s.capture) {
            if !self.pause.has("fullscreen") {
                self.pause.set("fullscreen", None);
            }
        } else {
            self.pause.clear("fullscreen");
        }
        let cap_started = self.capture_started.load(Ordering::Acquire);
        if cap_started && self.audio_needs_sync_now(&s) {
            self.sync_audio_sources();
        }
        self.drop_finished_audio();
        let _ = self.loopback.check_health(tick_count64());
        let now_ms = tick_count64();
        let mut dropping_changed = false;
        for src in self.open_audio_sources() {
            dropping_changed |= src.update_dropping_at(now_ms).is_some();
        }
        if dropping_changed {
            self.raise_status(true);
        }

        let store_open = self.store().is_some();
        Self::sync_key_lock_pause(&self.pause, store_open, self.core.keys().needs_passphrase());
        if (self.pause.has("keylost")
            || self.pause.has("storeerror")
            || self.pause.has(PAUSE_HISTORY_NEWER)
            || self.pause.has("keylocked"))
            && store_open
            && let Some(mut done) =
                crate::util::try_lock_recover(&self.store_open_done, "store_open_done")
            && self.store_open_steps(&mut done)
        {
            AgentLog::info("store open, found by the status check");
        }
        self.gate_tick(&s, store_open);
        self.bypass_tick();
        self.names_ignore_tick();
        let offer = self.updater.offer(s.update.auto);
        self.urgent_tick();
        self.update_notice_tick(offer.as_ref());
        self.raise_status(false);
        let check_lock = self.connect_checks_left.load(Ordering::Acquire) != 0;
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            if !win.session_events_on() {
                let (me, win_cb) = (Arc::downgrade(self), win.clone());
                win.invoke(move || {
                    win_cb.register_session_events();
                    if let Some(h) = me.upgrade() {
                        h.match_lock_state(session_locked_now(), tick_count64());
                    }
                });
            } else if check_lock {
                let me = Arc::downgrade(self);
                win.invoke(move || {
                    if let Some(h) = me.upgrade() {
                        h.check_lock_after_connect(session_locked_now(), tick_count64());
                    }
                });
            }
            let tip = self.status_tip();
            let win_cb = win.clone();
            win.invoke(move || {
                win_cb.set_update_dot(offer.is_some());
                if let Some(tip) = tip {
                    win_cb.update_tip(&tip);
                }
            });
        }
    }

    fn update_notice_tick(&self, offer: Option<&UpdateOffer>) {
        let page = balloon_click_page_for(Notification::UpdateAvailable);
        self.update_notice_tick_with(offer, &Self::fullscreen_now, &|title, body| self.say_balloon(title, body, page));
    }

    #[doc(hidden)]
    pub fn update_notice_tick_with(
        &self,
        offer: Option<&UpdateOffer>,
        fullscreen: &dyn Fn() -> bool,
        show: &dyn Fn(&str, &str) -> bool,
    ) {
        let version = offer.map(|o| o.version.clone());
        let is_due = {
            let mut st = self.update_notice.lock().unwrap_or_else(|e| e.into_inner());
            let is_same = st.seen == version;
            st.seen = version;
            is_same && !st.is_told
        };
        let Some(offer) = offer.filter(|o| is_due && o.urgent.is_none() && !self.updater.is_loading() && self.is_first_run_done()) else {
            return;
        };
        let told = self.told(Notification::UpdateAvailable, fullscreen, &|| {
            show("Update available", &format!("BetterRecall {} is available. Click to open the update page.", offer.version))
        });
        if told {
            self.update_notice.lock().unwrap_or_else(|e| e.into_inner()).is_told = true;
        }
    }

    fn told(&self, kind: Notification, fullscreen: &dyn Fn() -> bool, show: &dyn Fn() -> bool) -> bool {
        let ns = self.settings().notifications;
        match br_contracts::notifications::decide_for(&ns, kind, ns.quiet_fullscreen && ns.is_on(kind) && fullscreen()) {
            NotifyDecision::Muted => {
                AgentLog::info(&format!("notification muted: {}", kind.id()));
                true
            }
            NotifyDecision::Held => false,
            NotifyDecision::Show => {
                let is_shown = show();
                if is_shown {
                    self.update_notice.lock().unwrap_or_else(|e| e.into_inner()).is_told = true;
                }
                is_shown
            }
        }
    }

    // PRIVACY: what ran out says so once; the suggestion never turns anything on, it only opens the page for the features that asked.
    fn bypass_tick(&self) {
        let store = self.store();
        let tick = Bypass::tick(self.core.settings(), store.as_deref());
        if !tick.timed_out.is_empty() {
            self.audit_agent(&format!("bypass ended time {}", bypass_ids(&tick.timed_out)));
            let names: Vec<&str> = tick.timed_out.iter().map(|f| f.label()).collect();
            self.notify(
                Notification::Privacy,
                "BetterRecall asks again",
                &format!("The time without asking is over: {}.", names.join(", ")),
                Some("settings:security"),
            );
            self.bypass_balloon.store(true, Ordering::Release);
            self.raise_status(true);
        }
        let on = !self.core.settings().bypass().active().is_empty();
        if self.settings().ui.bypass_notice && !self.bypass_notice_shown.swap(true, Ordering::AcqRel) && !on {
            self.notify(Notification::Privacy, "Bypass permissions was turned off", BYPASS_NOTICE_TEXT, Some("settings:security"));
            self.bypass_balloon.store(true, Ordering::Release);
        }
        if on && tick.timed_out.is_empty() && self.bypass_balloon.swap(false, Ordering::AcqRel) {
            self.take_balloon_back();
        }
        if !tick.programs_ended.is_empty() {
            self.audit_agent(&format!("bypass ended time program ({})", tick.programs_ended.join(", ")));
            self.raise_status(true);
        }
        let can_allow = || {
            self.core.keys().hello_available() || br_core::crypto::UnlockPassword::new(&self.opt.home).is_set()
        };
        for ask in tick.asks.into_iter().filter(|_| can_allow()) {
            self.notify(
                Notification::BypassHint,
                "BetterRecall",
                &format!(
                    "{} asked {} times in a minute. Block it, or allow only this program for {} minutes?",
                    ask.name, ask.count, ask.minutes
                ),
                Some(&format!("{PROGRAM_ASK_CLICK}{}", ask.id)),
            );
        }
    }

    // PRIVACY: "Ignore" holds for one outage. It ends when the detector has worked or when hiding names or addresses is switched on again.
    fn names_ignore_tick(&self) {
        let worked = self.keyframes().is_some_and(|k| k.take_entities_worked());
        if !self.names_ignore_over.swap(false, Ordering::AcqRel) && !worked {
            return;
        }
        let Some(left) = br_contracts::notices::without(&self.settings().ui.notices_hidden, br_contracts::notices::NAMES_READABLE) else {
            return;
        };
        if let Some(err) = self.core.settings().try_update(&serde_json::json!({ "ui": { "noticesHidden": left } })) {
            AgentLog::warn(&format!("notice about readable names not reset, tried again: {err}"));
            self.names_ignore_over.store(true, Ordering::Release);
        }
    }

    fn bypass_ends(&self) -> Vec<BypassEnd> {
        let bypass = self.core.settings().bypass();
        let features = bypass.active().into_iter().filter_map(|b| {
            BypassFeature::parse(&b.feature).map(|f| (f.label().to_string(), b.until))
        });
        features.chain(bypass.programs().into_iter().map(|p| (p.name, Some(p.until)))).collect()
    }

    fn ask_again(&self) {
        let bypass = self.core.settings().bypass();
        if bypass.active().is_empty() && bypass.programs().is_empty() {
            return;
        }
        bypass.end_all();
        if let Err(e) = self.core.settings().end_bypass(&BypassFeature::ALL, self.store().as_deref()) {
            AgentLog::warn_err("bypass: end not saved, tried again", &e);
        }
        self.audit_agent("bypass off tray");
        self.raise_status(true);
    }

    pub fn retention_allowed(settings: Option<&SettingsStore>, skip_logged: &mut bool) -> bool {
        let ok = settings.is_none_or(|s| s.load_error().is_none());
        if !ok && !*skip_logged {
            AgentLog::warn(
                "maintenance: settings.json is unreadable; retention and thinning skipped until it is reset or fixed",
            );
        } else if ok && *skip_logged {
            AgentLog::info(
                "maintenance: settings.json readable again; retention and thinning resume",
            );
        }
        *skip_logged = !ok;
        ok
    }

    fn release_key_revoked(&self) -> bool {
        br_integrity::startup_key_revoked() || self.updater.installed_key_revoked()
    }

    pub fn capture_state(
        started: bool,
        paused: bool,
        enabled: bool,
        stalled: bool,
    ) -> (bool, bool) {
        let running = started && !paused && enabled;
        (running && !stalled, running && stalled)
    }

    fn sync_dev_mode_active(&self, s: &Settings, from_settings_change: bool) {
        let now_active = br_contracts::developer::active(s);
        let was_active = self.dev_mode_active.swap(now_active, Ordering::AcqRel);
        if now_active == was_active {
            return;
        }
        let db = self.store();
        if now_active {
            AgentLog::warn(
                "developer mode is on: security, privacy and integrity are not guaranteed",
            );
            if let Err(e) = br_contracts::developer::record_taint(
                &self.opt.home,
                &Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ) {
                AgentLog::warn_err("developer-mode-used write failed", &e.to_string());
            }
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
            if !from_settings_change {
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "developer mode on".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for developer mode on failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "developer mode on",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
            }
        } else {
            if !from_settings_change || !br_contracts::developer::machine_flag_present() {
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "developer mode off".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for developer mode off failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "developer mode off",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
            }
            self.reconcile_settings_guard();
        }
        let toast = if now_active {
            "Developer Mode is on. Security, privacy and integrity are not guaranteed."
        } else {
            "Developer Mode is off."
        };
        self.notify(Notification::DeveloperMode, "BetterRecall", toast, Some("settings:about"));
        self.raise_status(true);
    }

    // PRIVACY: Reconcile privacy settings against the HMAC-protected guard file and restore out-of-app weakenings unless Developer Mode is active.
    fn reconcile_settings_guard(&self) {
        if br_contracts::developer::active(&self.settings()) {
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
            br_core::SettingsGuard::settle_bypass(
                &self.opt.home,
                self.core.keys(),
                self.core.settings(),
                self.store().as_deref(),
            );
            return;
        }
        use br_core::{GuardCheckOutcome, SettingsGuard};
        if self.setup_lowered.swap(false, Ordering::AcqRel) {
            self.notify(
                Notification::Privacy,
                "BetterRecall privacy changed",
                "BetterRecall Lite was chosen in Setup. Lite does not remove names and addresses from captured text.",
                Some("settings:redaction"),
            );
        }
        let db = self.store();
        match SettingsGuard::check_and_reconcile(
            &self.opt.home,
            self.core.keys(),
            self.core.settings(),
            db.as_deref(),
        ) {
            GuardCheckOutcome::Restored {
                keys,
                guard_tampered,
                ..
            } => {
                self.snapshot_without_listener();
                let keys_str = keys.join(", ");
                *self
                    .privacy_guard_notice
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some((guard_tampered, keys.iter().map(|k| (*k).to_string()).collect()));
                if let Some(ref st) = db {
                    if guard_tampered
                        && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                            ts: Utc::now(),
                            pipe: "agent".to_string(),
                            client_pid: std::process::id() as i32,
                            client_image: String::new(),
                            verb: "settings guard tampered".to_string(),
                            result_count: 1,
                            query_sha256: String::new(),
                        })
                    {
                        AgentLog::warn_err(
                            "audit append for guard tamper failed",
                            &e.to_string(),
                        );
                    }
                    if let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: format!("settings restored {keys_str}"),
                        result_count: keys.len() as i32,
                        query_sha256: String::new(),
                    }) {
                        AgentLog::warn_err(
                            "audit append for settings restore failed",
                            &e.to_string(),
                        );
                    }
                }
                if guard_tampered
                    && let Err(e) = br_core::privacy_log::append(
                        &self.opt.home,
                        Utc::now(),
                        "settings_guard_tampered",
                        &keys,
                    )
                {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "settings_restored",
                    &keys,
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                let names = br_contracts::guarded_key_names(&keys);
                let toast_body = if guard_tampered {
                    format!(
                        "BetterRecall's privacy record was changed outside the app. Restored: {names}"
                    )
                } else {
                    format!(
                        "Privacy settings were changed outside BetterRecall and were restored: {names}"
                    )
                };
                self.notify_privacy("BetterRecall privacy restored", &toast_body);
                AgentLog::warn(&format!(
                    "settings restored from guard (tampered={guard_tampered}): {keys_str}"
                ));
            }
            GuardCheckOutcome::GuardTampered | GuardCheckOutcome::BadMac => {
                *self
                    .privacy_guard_notice
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((true, Vec::new()));
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "settings guard tampered".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for guard tamper failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "settings_guard_tampered",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                self.notify_privacy(
                    "BetterRecall privacy record changed",
                    "BetterRecall's privacy record was changed outside the app.",
                );
                AgentLog::warn("settings guard tampered outside the app");
            }
            GuardCheckOutcome::FirstUseWritten => {
                AgentLog::info("settings-guard.json created (first use)");
            }
            GuardCheckOutcome::UpdatedStronger => {
                AgentLog::info("settings-guard.json updated to keep stronger privacy settings");
            }
            GuardCheckOutcome::Unchanged | GuardCheckOutcome::Skipped(_) => {}
        }
    }

    fn open_audio_sources(&self) -> Vec<Arc<TranscriptSource>> {
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        st.system_audio.iter().chain(st.mic_audio.iter()).cloned().collect()
    }

    pub fn set_on_stop_pipes_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .on_stop_pipes_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    pub fn set_end_session_writer_budget_for_test(&self, budget: Duration) {
        self.end_session_writer_budget_ms_for_test
            .store(budget.as_millis().max(1) as u64, Ordering::Release);
    }

    pub fn set_catalog_for_test(&self, catalog: Option<br_fetch::Catalog>) {
        *self
            .catalog_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = catalog;
    }

    pub fn set_on_worker_restart_for_test(&self, hook: Option<RestartHook>) {
        *self
            .on_worker_restart_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[doc(hidden)]
    pub fn update_downloading_for_test(&self) -> bool {
        self.update_downloading.load(Ordering::Acquire)
    }

    pub fn set_update_test_config(&self, cfg: Option<UpdateTestConfig>) {
        self.updater.set_test_config(cfg);
    }

    pub fn updater(&self) -> &Arc<UpdateManager> {
        &self.updater
    }

    fn bench_cancel_source(&self) -> Arc<CancelSource> {
        let local = Arc::new(CancelSource::new());
        let mut list = self
            .bench_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(&local));
        local
    }

    pub fn on_end_session_for_test(self: &Arc<Self>) {
        self.on_end_session();
    }

    pub fn shutdown(&self) {
        self.gate_guards.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let gate = self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(g) = gate {
            g.stop();
        }
        let ui_pid = self.ui_tether.release();
        let ui_signalled = crate::host::ui_tether::UiTether::signal_ui_quit(&self.opt.home);
        if let Some(mut w) = self
            .quit_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            w.stop();
        }
        self.flush_held_transcripts();
        self.stop_auto_updater();
        self.stop_background_work();
        let timers: Vec<JoinHandle<()>> = self
            .timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for h in timers {
            if h.thread().id() != thread::current().id() {
                let _ = h.join();
            }
        }
        self.stop_session_writers();
        self.stop_audio();
        self.end_checks();
        self.supervisor.dispose();
        self.save_measurements();
        if let Some(g) = self.guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
            g.stop();
        }
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.thumbs.clear_cache();
        *self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.purged_guard.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if ui_signalled
            && !crate::host::ui_tether::UiTether::wait_gone(
                ui_pid,
                crate::host::ui_tether::UI_QUIT_WAIT,
            )
        {
            AgentLog::warn("UI still running after the quit signal; it ends with the agent");
        }
    }
}

fn storage_equal(a: &StorageSettings, b: &StorageSettings) -> bool {
    a.min_free_gb == b.min_free_gb && a.max_gb == b.max_gb && a.overwrite == b.overwrite
}

fn hotkeys_equal(a: &HotkeySettings, b: &HotkeySettings) -> bool {
    a.search == b.search
        && a.pause == b.pause
        && a.replay == b.replay
        && a.panic == b.panic
        && a.timeline == b.timeline
        && a.home == b.home
        && a.lock == b.lock
}

struct LoopEnd {
    over: Arc<AtomicBool>,
    window: Arc<MessageWindow>,
}

impl Drop for LoopEnd {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
        self.window.quit();
    }
}

pub(crate) fn run_bounded(name: &'static str, limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let spawned = thread::Builder::new()
        .name(format!("BetterRecall.Bounded.{name}"))
        .spawn(move || {
            f();
            let _ = tx.send(());
        });
    match spawned {
        Ok(_) => match rx.recv_timeout(limit) {
            Ok(()) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => AgentLog::warn(&format!(
                "{name} still running after {} ms",
                limit.as_millis()
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                AgentLog::warn(&format!("{name} failed"))
            }
        },
        Err(e) => AgentLog::warn_err(name, &e.to_string()),
    }
}

fn ui_relock(s: &br_contracts::Settings) -> UiRelock {
    UiRelock {
        foreground_min: s.security.foreground_relock_min,
        background_min: s.security.background_relock_min,
    }
}

fn window_pid(hwnd: isize) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: pid is a valid writable stack u32 and GetWindowThreadProcessId validates hwnd.
    let tid = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut std::ffi::c_void), Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some(pid)
}

fn window_shown(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let h = HWND(hwnd as *mut std::ffi::c_void);
    // SAFETY: Win32 visibility queries validate h and safely return false if the window has closed.
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
}

struct OcrFetchFailed {
    files: Vec<String>,
    failures: usize,
    again_at: i64,
}

const STOPPED_METERED: &str = "The connection became metered.";

const STOPPED_BY_USER: &str = "The download was cancelled.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentStop {
    None,
    Metered,
    User,
}

fn stopped_by_user(e: &AgentError) -> bool {
    matches!(e, AgentError::InvalidOperation(m) if m == STOPPED_BY_USER)
}

fn stopped_metered(e: &AgentError) -> bool {
    matches!(e, AgentError::InvalidOperation(m) if m == STOPPED_METERED)
}

fn is_ui_process(pid: u32) -> bool {
    crate::native::get_process_image_path_and_creation(pid).is_some_and(|(path, _)| {
        std::path::Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("BetterRecall.UI.exe"))
    })
}

pub fn pick_hello_owner(
    ui: Option<(isize, i32)>,
    ui_pid_of: impl Fn(isize) -> Option<u32>,
    own: isize,
) -> isize {
    match ui {
        Some((hwnd, pid)) if pid > 0 && ui_pid_of(hwnd) == Some(pid as u32) => hwnd,
        _ => own,
    }
}

pub fn ocr_failure_drops_keyframes(s: &Settings) -> bool {
    s.privacy.redact_passwords
        || s.privacy.redact_cards
        || s.privacy.redact_ids
        || s.privacy.redact_birth_dates
        || s.privacy.redact_emails
        || s.privacy.redact_phones
        || s.privacy.redact_names
        || s.privacy.redact_addresses
}

// PRIVACY: without the text recognition model screens are dropped while a text redaction is on (user decision 2026-12-23), so the user must see it.
pub fn ocr_missing_warning(not_installed: bool, s: &Settings) -> bool {
    not_installed && ocr_failure_drops_keyframes(s)
}

fn network_folder_key(s: &Settings) -> Option<&'static str> {
    let away = crate::host::gate::engine::on_network_drive;
    if s.gate.enabled && s.gate.write_folders.iter().any(|f| away(f)) {
        Some("gate.writeFolders")
    } else if s.replay.enabled && !s.replay.encrypt_exports && away(&s.replay.export_dir) {
        Some("replay.exportDir")
    } else {
        None
    }
}

fn replay_failed_note(e: &AgentError) -> &str {
    match e {
        AgentError::InvalidOperation(m) => m,
        _ => "Replay could not be saved.",
    }
}

fn replay_off_note(edition: &str) -> (&'static str, &'static str) {
    if br_contracts::Edition::parse(edition) == br_contracts::Edition::Lite {
        ("Instant replay is not in BetterRecall Lite.", "home")
    } else {
        ("Instant replay is off. You can turn it on in Settings.", "settings:replay")
    }
}

// PRIVACY: with text recognition switched off, screens are saved with readable private text, so the user must see it while a text redaction is on. No warning when every text redaction is off, because that is the user's choice.
pub fn ocr_off_warning(s: &Settings) -> bool {
    s.capture.consented
        && s.capture.enabled
        && !s.ocr.enabled
        && (s.keyframes.enabled || s.replay.enabled)
        && ocr_failure_drops_keyframes(s)
}

pub fn ocr_failure_warning_code(s: &Settings) -> &'static str {
    if ocr_failure_drops_keyframes(s) {
        "ocr-failing-dropping"
    } else {
        "ocr-failing"
    }
}

fn ocr_missing_code(no_windows_language: bool, drops: bool) -> &'static str {
    match (no_windows_language, drops) {
        (true, true) => "ocr-windows-language",
        (true, false) => "ocr-windows-language-saving",
        (false, true) => "ocr-missing",
        (false, false) => "ocr-missing-saving",
    }
}

fn caller_prompt_text(lang: Lang, display: &str, extra: &str) -> String {
    const BALLOON_UNITS: usize = 255;
    let text = |display: String| {
        let refused = lang.fill("{0} was refused. Open BetterRecall to allow it or not.", &[display]);
        if extra.is_empty() {
            refused
        } else {
            format!("{refused}{}{}", lang.gap(), lang.say(extra))
        }
    };
    let room = BALLOON_UNITS.saturating_sub(text(String::new()).encode_utf16().count());
    if display.encode_utf16().count() <= room {
        return text(display.to_string());
    }
    let half = room.saturating_sub(1) / 2;
    let take = |chars: &mut dyn Iterator<Item = char>| {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += c.len_utf16();
                used <= half
            })
            .collect::<String>()
    };
    let start = take(&mut display.chars());
    let end: String = take(&mut display.chars().rev()).chars().rev().collect();
    text(format!("{start}\u{2026}{end}"))
}

pub const OCR_DROP_BALLOON_REPEAT: Duration = Duration::from_secs(6 * 3600);

// PRIVACY: Task View itself covers the whole screen and so sets the full-screen pause; the replay still runs and is black, so only the other pauses keep the alert away.
pub fn surface_alert_wanted(enabled: bool, pause: &PauseController, stuck: bool) -> bool {
    enabled && stuck && !pause.continuous_paused(true)
}

pub fn is_balloon_quiet_state(state: UserNotificationState) -> bool {
    matches!(
        state,
        UserNotificationState::Busy
            | UserNotificationState::FullscreenD3D
            | UserNotificationState::Presentation
    )
}

fn security_update_text(version: &str, bytes: u64, done: bool) -> String {
    let what = if done { "was downloaded" } else { "is downloading" };
    format!(
        "BetterRecall {version} ({} MB) {what} on a metered connection, because the key that signed the installed version has been withdrawn.",
        bytes.div_ceil(1_000_000)
    )
}

fn hiding_turned_on(old: &br_contracts::PrivacySettings, new: &br_contracts::PrivacySettings) -> bool {
    (new.redact_names && !old.redact_names) || (new.redact_addresses && !old.redact_addresses)
}

const BYPASS_NOTICE_TEXT: &str = "Bypass permissions now has one switch for each feature, a time limit, and covers more questions. Turn it on again if you still want it.";

const PROGRAM_ASK_CLICK: &str = "program-ask:";

type BypassEnd = (String, Option<DateTime<Utc>>);

fn shot_target(dest: &crate::host::gate::shots::ShotDest) -> String {
    use crate::host::gate::shots::ShotDest;
    match dest {
        ShotDest::Http { host } => host.clone(),
        ShotDest::File { path } => path.clone(),
        ShotDest::Pipe { name } => name.clone(),
        ShotDest::Caller { display } => display.clone(),
    }
}

fn bypass_until(active: &[BypassEnd], now: DateTime<Local>) -> Option<String> {
    if active.is_empty() {
        return None;
    }
    let ends: Option<Vec<DateTime<Utc>>> = active.iter().map(|(_, until)| *until).collect();
    let Some(last) = ends.and_then(|e| e.into_iter().max()) else {
        return Some(format!("Without asking: {UNTIL_OFF}"));
    };
    let last = last.with_timezone(&Local);
    let how = if last.date_naive() == now.date_naive() { "%H:%M" } else { "%Y-%m-%d %H:%M" };
    Some(format!("Without asking until {}", last.format(how)))
}

fn bypass_line(active: &[BypassEnd], now: DateTime<Local>) -> Option<String> {
    let names: Vec<&str> = active.iter().map(|(name, _)| name.as_str()).collect();
    bypass_until(active, now).map(|until| format!("{until} ({})", names.join(", ")))
}

fn update_done_text(version: &str, recording: bool) -> String {
    if recording {
        format!("BetterRecall {version} is installed and recording.")
    } else {
        format!("BetterRecall {version} is installed. Recording is off or paused, as before.")
    }
}

fn update_failed_text(version: &str, running: &str) -> String {
    format!("BetterRecall {version} could not be installed. You still have {running}. Click to see why.")
}

fn update_not_recording_text(version: &str) -> String {
    format!("BetterRecall {version} is installed, but it saves no new screens. Click to see why.")
}

fn urgent_done_text(done: &UrgentInstall) -> String {
    format!("BetterRecall {} was installed because it repairs a critical problem. Reason: {}", done.version, done.reason)
}

const LATE_SETUP: Duration = Duration::from_secs(10 * 60);

fn urgent_failed_text(version: &str) -> String {
    format!(
        "BetterRecall {version} repairs a critical problem, but it could not be installed. Click to open the update page and install it yourself. BetterRecall now tries again only while you are away."
    )
}

#[derive(Default)]
struct UpdateNotice {
    is_told: bool,
    seen: Option<String>,
}

fn model_update_text(version: &str, app: u64, models: u64) -> String {
    format!(
        "BetterRecall {version} ({} MB) comes with new AI models ({} MB). They are downloading now, replace the old ones and are installed with the update.",
        app.div_ceil(1_000_000),
        models.div_ceil(1_000_000)
    )
}

pub fn balloon_click_page_for(kind: Notification) -> &'static str {
    match kind {
        Notification::ReplaySaved | Notification::ReplayFailed => "replays",
        Notification::RecallGate => "gate",
        Notification::SecurityUpdate
        | Notification::ModelUpdate
        | Notification::UpdateAvailable
        | Notification::UpdateInstalled
        | Notification::UpdateFailed => "settings:update",
        _ => "home",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrDropBalloonDecision {
    pub show: bool,
    pub next_was_failing: bool,
    pub next_last_shown: Option<Instant>,
}

pub fn ocr_drop_balloon_step(
    now: Instant,
    last_shown: Option<Instant>,
    currently_failing: bool,
    was_failing: bool,
) -> OcrDropBalloonDecision {
    if !currently_failing {
        return OcrDropBalloonDecision {
            show: false,
            next_was_failing: false,
            next_last_shown: None,
        };
    }
    let due = !was_failing
        || last_shown.is_none_or(|t| now.saturating_duration_since(t) >= OCR_DROP_BALLOON_REPEAT);
    if due {
        OcrDropBalloonDecision {
            show: true,
            next_was_failing: true,
            next_last_shown: Some(now),
        }
    } else {
        OcrDropBalloonDecision {
            show: false,
            next_was_failing: was_failing,
            next_last_shown: last_shown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureStallBalloonDecision {
    pub show: bool,
    pub next_was_shown: bool,
    pub next_stalled_since: Option<Instant>,
}

pub fn capture_stall_balloon_step(
    now: Instant,
    stalled_since: Option<Instant>,
    was_shown: bool,
    currently_stalled: bool,
) -> CaptureStallBalloonDecision {
    if !currently_stalled {
        return CaptureStallBalloonDecision {
            show: false,
            next_was_shown: false,
            next_stalled_since: None,
        };
    }
    let since = stalled_since.unwrap_or(now);
    let due = now.saturating_duration_since(since) >= Duration::from_secs(60);
    if due && !was_shown {
        CaptureStallBalloonDecision {
            show: true,
            next_was_shown: true,
            next_stalled_since: Some(since),
        }
    } else {
        CaptureStallBalloonDecision {
            show: false,
            next_was_shown: was_shown,
            next_stalled_since: Some(since),
        }
    }
}

// PRIVACY: decide which memory-isolation failures to alert on. Pure so the set/clear logic is tested.
// Each tuple is (fallback id, short log label, active). Active only while memory isolation is on and
// that step actually failed, so the banner clears when the step recovers or the setting is turned off.
pub fn isolation_alert_states(
    memory_isolation: bool,
    dacl_failed: bool,
    wer_failed: bool,
    ring_lock_failed: bool,
) -> [(&'static str, &'static str, bool); 3] {
    [
        ("isolation-process-dacl", "process memory is not locked down", memory_isolation && dacl_failed),
        ("isolation-wer", "crash reports are not opted out", memory_isolation && wer_failed),
        ("isolation-replay-lock", "replay video can be paged to disk", memory_isolation && ring_lock_failed),
    ]
}

#[cfg(test)]
mod isolation_alert_tests {
    use super::*;

    fn active(states: &[(&'static str, &'static str, bool); 3], id: &str) -> bool {
        states.iter().find(|(i, _, _)| *i == id).unwrap().2
    }

    #[test]
    fn isolation_alert_sets_and_clears() {
        let _why = br_testwhy::why!(
            "F1 review HIGH: the memory-isolation alert only set and never cleared, and the banner is closable:false, so it stayed until the agent restarted; it must clear when the step recovers, when replay is off (no ring), and when memory isolation is turned off"
        );
        assert!(active(&isolation_alert_states(true, true, false, false), "isolation-process-dacl"));
        assert!(active(&isolation_alert_states(true, false, true, false), "isolation-wer"));
        assert!(active(&isolation_alert_states(true, false, false, true), "isolation-replay-lock"));
        for s in isolation_alert_states(true, false, false, false) {
            assert!(!s.2, "{} must clear once the step recovers", s.0);
        }
        for s in isolation_alert_states(false, true, true, true) {
            assert!(!s.2, "{} must clear when memory isolation is off", s.0);
        }
    }
}

#[cfg(test)]
mod ocr_alert_tests {
    use super::*;

    fn settings_no_redact() -> Settings {
        let mut s = Settings::default();
        s.privacy.redact_passwords = false;
        s.privacy.redact_cards = false;
        s.privacy.redact_ids = false;
        s.privacy.redact_birth_dates = false;
        s.privacy.redact_emails = false;
        s.privacy.redact_phones = false;
        s.privacy.redact_names = false;
        s.privacy.redact_addresses = false;
        s
    }

    #[test]
    fn text_recognition_off_warns_only_while_private_text_is_saved_m7() {
        let _why = br_testwhy::why!("M7: with text recognition switched off, card numbers were saved readable and no page said so; a warning shows while capture is allowed and on and a text redaction is on, and not when the user turned every text redaction off");
        let mut s = settings_no_redact();
        s.privacy.redact_cards = true;
        s.capture.consented = true;
        assert!(!ocr_off_warning(&s), "text recognition is on");
        s.ocr.enabled = false;
        assert!(ocr_off_warning(&s));
        s.capture.enabled = false;
        assert!(!ocr_off_warning(&s), "capture is off");
        s.capture.enabled = true;
        s.capture.consented = false;
        assert!(!ocr_off_warning(&s), "no consent yet");
        s.capture.consented = true;
        s.keyframes.enabled = false;
        s.replay.enabled = false;
        assert!(!ocr_off_warning(&s), "no picture is saved");
        s.replay.enabled = true;
        assert!(ocr_off_warning(&s));
        s.privacy.redact_cards = false;
        assert!(!ocr_off_warning(&s), "redaction is off on purpose");
    }

    #[test]
    fn ocr_failure_dropping_vs_without_text_follows_redaction_flags() {
        let _why = br_testwhy::why!("documented: OCR failure raises ocr-failing-dropping when any text redaction flag is on and ocr-failing otherwise (6b6e002, agents.md 3.2)");
        let base = settings_no_redact();
        assert!(!ocr_failure_drops_keyframes(&base));
        assert_eq!(ocr_failure_warning_code(&base), "ocr-failing");

        assert!(!ocr_missing_warning(true, &base));

        let toggles: [fn(&mut Settings); 8] = [
            |s| s.privacy.redact_passwords = true,
            |s| s.privacy.redact_cards = true,
            |s| s.privacy.redact_ids = true,
            |s| s.privacy.redact_birth_dates = true,
            |s| s.privacy.redact_emails = true,
            |s| s.privacy.redact_phones = true,
            |s| s.privacy.redact_names = true,
            |s| s.privacy.redact_addresses = true,
        ];
        for toggle in toggles {
            let mut s = settings_no_redact();
            toggle(&mut s);
            assert!(ocr_failure_drops_keyframes(&s));
            assert_eq!(ocr_failure_warning_code(&s), "ocr-failing-dropping");
            assert!(ocr_missing_warning(true, &s) && !ocr_missing_warning(false, &s));
        }
    }

    #[test]
    fn a_missing_windows_text_language_has_its_own_warning() {
        let _why = br_testwhy::why!("V4 (B17): with Windows OCR chosen and no usable Windows language the banner said to download the model, which did not help and then dropped every screen; this case has its own code");
        assert_eq!("ocr-windows-language", ocr_missing_code(true, true));
        assert_eq!("ocr-missing", ocr_missing_code(false, true));
        assert_eq!("ocr-windows-language-saving", ocr_missing_code(true, false));
        assert_eq!("ocr-missing-saving", ocr_missing_code(false, false));
    }

    #[test]
    fn ocr_drop_balloon_edge_six_hour_repeat_and_reset() {
        let _why = br_testwhy::why!("documented: OCR drop tray balloon fires on edge, repeats every 6 hours, resets on recovery (6b6e002, agents.md 3.2); s23 2026-12-21: quiet moved to AgentHost::notify");
        let t0 = Instant::now();

        let t1 = t0 + Duration::from_secs(15);
        let d1 = ocr_drop_balloon_step(t1, None, true, false);
        assert!(d1.show);
        assert!(d1.next_was_failing);
        assert_eq!(d1.next_last_shown, Some(t1));

        let t2 = t1 + OCR_DROP_BALLOON_REPEAT - Duration::from_secs(1);
        let d2 = ocr_drop_balloon_step(t2, d1.next_last_shown, true, d1.next_was_failing);
        assert!(!d2.show);
        assert!(d2.next_was_failing);
        assert_eq!(d2.next_last_shown, Some(t1));

        let t4 = t1 + OCR_DROP_BALLOON_REPEAT;
        let d4 = ocr_drop_balloon_step(t4, d2.next_last_shown, true, d2.next_was_failing);
        assert!(d4.show);
        assert!(d4.next_was_failing);
        assert_eq!(d4.next_last_shown, Some(t4));

        let t5 = t4 + Duration::from_secs(30);
        let d5 = ocr_drop_balloon_step(t5, d4.next_last_shown, false, d4.next_was_failing);
        assert!(!d5.show);
        assert!(!d5.next_was_failing);
        assert_eq!(d5.next_last_shown, None);

        let t6 = t5 + Duration::from_secs(30);
        let d6 = ocr_drop_balloon_step(t6, d5.next_last_shown, true, d5.next_was_failing);
        assert!(d6.show);
        assert!(d6.next_was_failing);
        assert_eq!(d6.next_last_shown, Some(t6));
    }

    #[test]
    fn task_view_does_not_silence_its_own_alert() {
        let _why = br_testwhy::why!("hand check r2 replay-box: Task View open for 57 s with an excluded window gave no alert, because the full-screen Task View counts as a full-screen program and its pause switched the alert off; only other pauses may do that");
        use crate::scheduling::fullscreen::is_fullscreen;
        assert!(is_fullscreen("XamlExplorerHostIslandWindow", 0x9000_0000, true), "why the pause is set");
        let p = PauseController::new();
        assert!(surface_alert_wanted(true, &p, true));
        assert!(!surface_alert_wanted(true, &p, false));
        assert!(!surface_alert_wanted(false, &p, true));
        p.set("fullscreen", None);
        assert!(surface_alert_wanted(true, &p, true), "Task View is open");
        p.set("user", None);
        assert!(!surface_alert_wanted(true, &p, true), "paused by the user");
    }

    #[test]
    fn balloon_quiet_state_matches_fullscreen_and_dnd_states() {
        let _why = br_testwhy::why!("D5 fix: quiet-in-full-screen holds only for Busy, FullscreenD3D, and Presentation, not QuietTime");
        assert!(is_balloon_quiet_state(UserNotificationState::Busy));
        assert!(is_balloon_quiet_state(UserNotificationState::FullscreenD3D));
        assert!(is_balloon_quiet_state(UserNotificationState::Presentation));
        assert!(!is_balloon_quiet_state(UserNotificationState::QuietTime));
        assert!(!is_balloon_quiet_state(UserNotificationState::AcceptsNotifications));
        assert!(!is_balloon_quiet_state(UserNotificationState::NotPresent));
        assert!(!is_balloon_quiet_state(UserNotificationState::Unknown));
        assert!(!is_balloon_quiet_state(UserNotificationState::App));
    }
}

#[cfg(test)]
mod gate_lock_tests {
    use super::*;

    #[test]
    fn a_history_of_a_newer_version_stops_capture_until_everything_is_deleted() {
        let _why = br_testwhy::why!("D-53 e: an app with a lower index version than its history has to stop capture and indexing with its own state, keep lock and panic working, and start again after Delete everything");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("history-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"capture":{"consented":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = || br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let first = CoreHost::create_with_hello_probe(options(), false);
        first.open_store(&CancelToken::none()).unwrap();
        first.store().unwrap().set_meta(br_core::store::index_version::INDEX_VERSION_KEY, Some(&(br_contracts::embedding_models::INDEX_VERSION + 1).to_string())).unwrap();
        first.shutdown();
        drop(first);
        let db = br_contracts::DataPaths::store_db(&home);
        let before = std::fs::read(&db).unwrap();

        let core = CoreHost::create_with_hello_probe(options(), false);
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.open_store_loop();
        let st = host.get_status();
        assert_eq!((true, false, Some(PAUSE_HISTORY_NEWER)), (st.paused, st.capturing, st.pause_reason.as_deref()));
        assert!(AgentHost::embedding_paused(&host.pause) && host.pause.keyframes_paused() && host.store().is_none());
        assert!(host.status_line().contains("newer version"));
        AgentControl::resume(&*host, "user");
        assert!(host.pause.has(PAUSE_HISTORY_NEWER), "Resume does not end it");
        AgentControl::lock(&*host);
        host.panic_lock();
        host.status_tick();
        assert_eq!(before, std::fs::read(&db).unwrap());
        assert!(host.pause.has(PAUSE_HISTORY_NEWER) && host.store().is_none());

        core.purge_all(&CancelToken::none());
        host.status_tick();
        assert!(!host.pause.has(PAUSE_HISTORY_NEWER) && host.store().is_some());
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_history_whose_version_cannot_be_read_names_the_damage() {
        let _why = br_testwhy::why!("review of U2, 2: a history with neither a number nor a label that can be read told people to update, which never helps; it says that it is damaged and names a backup");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("history-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"capture":{"consented":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = || br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let first = CoreHost::create_with_hello_probe(options(), false);
        first.open_store(&CancelToken::none()).unwrap();
        let space = format!("{}\nindex-x\n768", br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0);
        first.store().unwrap().set_meta("space", Some(&space)).unwrap();
        first.shutdown();
        drop(first);

        let core = CoreHost::create_with_hello_probe(options(), false);
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.open_store_loop();
        let st = host.get_status();
        assert_eq!((Some(PAUSE_HISTORY_NEWER), Some(br_contracts::HISTORY_UNREADABLE)), (st.pause_reason.as_deref(), st.pause_detail.as_deref()));
        assert!(host.status_line().contains("Restore a backup"));
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rules_are_held_as_soon_as_betterrecall_locks() {
        let _why = br_testwhy::why!("s21 D17: Recall Gate learned of a lock or panic on the next status tick, so rules could still start for up to a second after it; lock and panic tell it at once");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("gate-lock-now-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"gate":{"enabled":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let core = CoreHost::create_with_hello_probe(options, false);
        core.open_store(&CancelToken::none()).unwrap();
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.gate_init();
        host.gate_start();
        let rt = host.gate_rt().unwrap();
        let toml = "version = 1\n[[rule]]\nname = \"a\"\noutside = true\nmax_running = 8\ntrigger = { manual = true }\nstep = []\n".to_string();
        rt.call(br_core::GateCall::Set { toml, base: None, presence_ok: true }, true).unwrap();
        let run = || {
            let source = br_core::GateSource::Outside;
            rt.call(br_core::GateCall::Run { rule: "a".to_string(), dry: false, source, payload: None, caller: None }, true).unwrap()
        };
        for lock in [|h: &AgentHost| AgentControl::lock(h), |h: &AgentHost| h.panic_lock()] {
            host.open_read_gate();
            host.gate_lock_now();
            assert!(run().contains("runId"));
            lock(&host);
            assert_eq!(run(), r#"{"held":true}"#);
        }
        rt.stop();
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod notify_gate_tests {
    #[test]
    fn every_windows_notification_goes_through_the_gate() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: MessageWindow::notify_raw is called only from AgentHost::show_balloon, so every sender passes notifications.muted and quietFullscreen with a Notification id");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src];
        let mut calls = Vec::new();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    let n = text.matches(".notify_raw(").count();
                    if n > 0 {
                        calls.push((p.file_name().unwrap().to_string_lossy().to_string(), n));
                    }
                }
            }
        }
        assert_eq!(vec![("agent_host.rs".to_string(), 1), ("notices.rs".to_string(), 1)], calls, "notify_raw must only be called from show_balloon, the other hit is this test");
    }
}

#[cfg(test)]
mod audio_switch_off_tests {
    use super::*;

    fn finished_with_speech(name: &str) -> Arc<TranscriptSource> {
        let src = TranscriptSource::new_detached(
            name,
            Arc::new(Settings::default),
            Arc::new(|| false),
            Arc::new(crate::guardrails::AudioVerdict::allowed),
            None,
        );
        src.enqueue_segment_for_test(crate::audio::SpeechSegment {
            samples: vec![0.25f32; 16_000],
            start_qpc_100ns: 7,
            duration_ms: 1000,
            app: String::new(),
        });
        src.finish();
        src
    }

    #[test]
    fn switching_a_source_off_wipes_speech_left_from_a_pause() {
        let _why = br_testwhy::why!("PRIVACY / K4 review: a pause moves open sources to the finishing list, and switching the microphone or system audio off then left their queued speech to be transcribed and stored; take_unwanted hands those sources to stop() too");
        let (system, mic) = (finished_with_speech("system"), finished_with_speech("mic"));
        let mut st = AudioSourcesState {
            system_audio: None,
            mic_audio: None,
            system_retry: RetryBackoff::new(1000, 60_000),
            mic_retry: RetryBackoff::new(1000, 60_000),
            system_no_device: false,
            mic_no_device: false,
            device_list_note_logged: false,
            finishing: vec![system.clone(), mic.clone()],
        };
        assert!(st.take_unwanted(true, true).is_empty());
        for s in st.take_unwanted(true, false) {
            s.stop();
        }
        let wait = Duration::from_millis(1);
        assert!(mic.recv_timeout(wait).is_err(), "microphone speech is wiped");
        assert_eq!(1, st.finishing.len());
        assert!(matches!(system.recv_timeout(wait), Ok(Some(_))), "system speech stays");
        assert_eq!(1, st.take_unwanted(false, true).len());
        assert!(st.finishing.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_open_steps_run_once_per_opened_store_a14() {
        let _why = br_testwhy::why!("0.8.0 A14 review: the recovery code, the open loop and the status check could each run the store-open steps for the same store; they run once per store instance and again for the new store after purge all");
        let mut done = Weak::new();
        let first = Arc::new(1);
        assert!(first_time_for(&mut done, &first));
        assert!(!first_time_for(&mut done, &first));
        drop(first);
        let reopened = Arc::new(1);
        assert!(first_time_for(&mut done, &reopened));
        assert!(!first_time_for(&mut done, &reopened));
    }
}

#[cfg(test)]
mod tray_text_tests {
    use super::*;

    #[test]
    fn a_replay_that_was_not_saved_names_the_reason_ui_6() {
        let _why = br_testwhy::why!("UI-6 (6d7c8c39): the save-replay shortcut said only 'Replay could not be saved.' when the agent knew the reason; the text of an InvalidOperation error is shown");
        let known = AgentError::InvalidOperation("Replay is not running.".to_string());
        assert_eq!("Replay is not running.", replay_failed_note(&known));
        assert_eq!("Replay could not be saved.", replay_failed_note(&AgentError::Other("os error 5".to_string())));
    }

    #[test]
    fn a_long_caller_path_keeps_the_warning_in_the_notification() {
        let _why = br_testwhy::why!("S21-B16: Windows cuts a notification at 255 characters, so a long program path cut off the warning that a script host should only be allowed once; the path is shortened in the middle instead");
        let extra = "This is a script host: allowing it trusts any program on your account that can start this script, so prefer Allow once.";
        let long = format!("C:\\{}\\python.exe running {}\\tool.py", "a".repeat(200), "\u{1F600}".repeat(90));
        let text = caller_prompt_text(Lang::of("en"), &long, extra);
        assert!(text.encode_utf16().count() <= 255);
        assert!(text.starts_with("C:\\aaa") && text.contains("tool.py was refused."));
        assert!(text.ends_with("Allow once is the better choice."));
        assert_eq!(
            "C:\\x.exe was refused. Open BetterRecall to decide if you want to allow it.",
            caller_prompt_text(Lang::of("en"), "C:\\x.exe", "")
        );
    }

    #[test]
    fn screens_are_read_again_when_another_engine_reads_text() {
        let _why = br_testwhy::why!("B20-N4: after ocr.engine or inference.laptopMode changed (P3: or ocr.device or ocr.languages, which decide in laptop mode whether Windows OCR reads), screens checked by the other engine still counted as checked, so what Windows OCR had missed stayed readable in replays; all screens are read again");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("b20-n4-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let pipe = KeyframePipeline::new(
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|_| {}),
            None,
            None,
            None,
        );
        pipe.track_monitors(&[0]);
        *host.keyframes.lock().unwrap() = Some(pipe.clone());
        let mut s = Settings::default();
        let changes: [fn(&mut Settings); 6] = [
            |s| s.ocr.engine = "windows".to_string(),
            |s| s.ocr.engine = "onnx".to_string(),
            |s| s.inference.laptop_mode = "npuElseWindowsOcr".to_string(),
            |s| s.ocr.device = "cpu".to_string(),
            |s| s.ocr.languages = "ja".to_string(),
            |s| s.inference.laptop_mode = "npuElseCpu".to_string(),
        ];
        host.on_settings_changed(s.clone());
        for change in changes {
            assert!(pipe.mark_checked_for_test(0));
            host.on_settings_changed(s.clone());
            assert!(!pipe.monitor_unchecked(0), "no change, no new read");
            change(&mut s);
            host.on_settings_changed(s.clone());
            assert!(pipe.monitor_unchecked(0));
        }
        pipe.stop();
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn samples_from_before_a_redaction_was_turned_on_are_left_out() {
        let _why = br_testwhy::why!("B20-N5: after a redaction was turned on, a replay saved later put search frames from the unprotected seconds into the history; turning one on clears the samples taken before");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("b20-n5-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_cards = true;
        s.privacy.redact_emails = false;
        host.on_settings_changed(s.clone());
        host.sampler.push_for_test(crate::replay::Sample {
            ts: Utc::now(),
            monitor: 0,
            app: "app".to_string(),
            title: String::new(),
            site: String::new(),
            width: 64,
            height: 32,
            bytes: vec![1, 2, 3],
            mime: "image/webp".to_string(),
            grabbed: None,
            masks_age_ms: Some(0),
        });
        host.on_settings_changed(s.clone());
        assert_eq!(1, host.sampler.count());
        s.privacy.redact_emails = true;
        host.on_settings_changed(s);
        assert_eq!(0, host.sampler.count());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    fn h264(key: bool, picture: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        if key {
            v.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x01, 0x28, 0x11, 0, 0, 0, 1, 0x68, 0x11, 0x12]);
        }
        v.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }]);
        v.extend_from_slice(picture);
        v
    }

    fn holds(data: &[u8], what: &[u8]) -> bool {
        data.windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn older_video_is_black_after_a_redaction_was_turned_on() {
        let _why = br_testwhy::why!("D-15 (P4): video recorded before a redaction was turned on stayed readable in every replay saved later, also in one that was being saved; the older video turns black, a running save starts again, and other changes leave the video alone");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_cards = true;
        s.privacy.redact_emails = false;
        s.privacy.redact_phones = false;
        s.replay.enabled = true;
        s.replay.seconds = 30;
        s.replay.encrypt_exports = false;
        core.settings().replace(s.clone()).unwrap();
        let host = AgentHost::new(
            core.clone(),
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let store = core.settings().clone();
        let guard = GuardrailService::new(
            move || store.current(),
            || false,
            Vec::new,
            &home,
        );
        let store = core.settings().clone();
        let capture = CaptureService::new(
            Arc::new(move || store.current()),
            Arc::new(|| true),
            Arc::new(|| true),
            guard,
            None,
            None,
            false,
        );
        let eng = crate::replay::ReplayEngine::new(
            Arc::new(crate::capture::GpuDeviceCache::new()),
            Arc::new(Vec::new),
            Arc::new(Vec::new),
        );
        let stream = Arc::new(
            crate::replay::VideoStream::new("0", 1 << 20, Duration::from_secs(30), false).unwrap(),
        );
        let now = crate::capture::OutputCapture::qpc_100ns(crate::native::qpc());
        let session = stream.begin_session(crate::replay::VideoCodec::H264, 640, 480, 10);
        let start = now - 100_000_000;
        stream.expect_black(start - 1_000_000);
        stream.on_packet(session, &h264(true, b"BLACK-PICTURE"), start - 1_000_000, true);
        for i in 0..100i64 {
            stream.on_packet(
                session,
                &h264(i % 10 == 0, b"SECRET-PICTURE"),
                start + i * 1_000_000,
                i % 10 == 0,
            );
        }
        eng.insert_stream_for_test(stream.clone(), true);
        capture.attach_engine_for_test(eng);
        host.set_capture_for_test(capture.clone());

        let clip = |host: &AgentHost| {
            let c = host.save_replay(&CancelToken::none()).unwrap();
            (c.duration_ms, std::fs::read(&c.path).unwrap())
        };
        let (long, before) = clip(&host);
        assert!(holds(&before, b"SECRET-PICTURE") && !holds(&before, b"BLACK-PICTURE"));

        s.ui.theme = "dark".to_string();
        host.on_settings_changed(s.clone());
        s.privacy.redact_cards = false;
        host.on_settings_changed(s.clone());
        assert_eq!(100, stream.ring().count(), "turning one off or another setting changes nothing");

        s.ocr.enabled = false;
        s.privacy.redact_passwords = false;
        let mut with_passwords = s.clone();
        with_passwords.privacy.redact_passwords = true;
        assert!(AgentHost::replay_got_stricter(&s, &with_passwords), "password fields need no text recognition");
        assert!(!AgentHost::replay_got_stricter(&with_passwords, &s));
        s.ocr.enabled = true;
        s.privacy.redact_passwords = true;

        s.privacy.redact_emails = true;
        core.settings().replace(s.clone()).unwrap();
        let saving = {
            let host = host.clone();
            thread::spawn(move || {
                let c = host.save_replay(&CancelToken::none()).unwrap();
                (c.duration_ms, std::fs::read(&c.path).unwrap())
            })
        };
        thread::sleep(Duration::from_millis(300));
        assert!(!saving.is_finished(), "no clip between the saved setting and the black video");
        host.on_settings_changed(s.clone());
        let (ms, black) = saving.join().unwrap();
        assert!(!holds(&black, b"SECRET-PICTURE") && holds(&black, b"BLACK-PICTURE"));
        assert_eq!(long, ms, "the clip keeps its length");

        let runs = std::cell::Cell::new(0);
        s.privacy.redact_phones = true;
        core.settings().replace(s.clone()).unwrap();
        host.settings_snapshot.lock().unwrap().privacy.redact_phones = true;
        let (_, id, path, _, _) = host
            .write_replay_clip(
                |out| {
                    runs.set(runs.get() + 1);
                    if runs.get() == 1 {
                        host.settings_snapshot.lock().unwrap().privacy.redact_phones = false;
                        host.on_settings_changed(s.clone());
                        out.write_all(b"SECRET-PICTURE").map_err(|e| e.to_string())?;
                    }
                    out.write_all(b"new").map_err(|e| e.to_string())?;
                    Ok(1)
                },
                &CancelToken::none(),
            )
            .unwrap();
        assert_eq!(2, runs.get(), "a save that runs during the change starts again");
        assert_eq!(b"new".to_vec(), std::fs::read(&path).unwrap());
        assert_eq!(1, host.list_replays().iter().filter(|c| c.id == id).count());
        assert_eq!(3, host.list_replays().len());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_status_says_when_the_drive_is_nearly_full() {
        let _why = br_testwhy::why!("Optiplex full drive 2026-12-24: with the free space check off a full drive dropped captures while Home said Capturing; the pause below 100 MB has its own detail in the status and its own tray text, and a change from one storage reason to the other is sent to the window (review)");
        struct NoStore;
        impl StorageStore for NoStore {
            fn get_storage_use(&self) -> br_contracts::StorageUse {
                br_contracts::StorageUse { file_bytes: 0, free_bytes: 0 }
            }
            fn delete_for_space(&self, _batch: i32) -> i32 {
                0
            }
        }
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("floor-status-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        host.pause.clear("consent");
        host.pause.set("storage", None);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = heard.clone();
        let _listener = host.on_status_changed(Arc::new(move |s: &AgentStatus| told.lock().unwrap().push(s.pause_detail.clone())));
        for (min_free_gb, overwrite, detail, line) in [
            (0, true, Some("drive-nearly-full"), "Paused: drive nearly full"),
            (1, true, Some("drive-nearly-full-overwrite"), "Paused: drive nearly full"),
            (1, false, None, "Paused: storage limit"),
        ] {
            let mut s = Settings::default();
            s.storage.min_free_gb = min_free_gb;
            s.storage.overwrite = overwrite;
            let guard = Arc::new(StorageGuard::new(|| Some(Arc::new(NoStore) as Arc<dyn StorageStore>), move || s.clone(), || Some(0)));
            assert!(guard.check().pause);
            *host.storage.lock().unwrap() = Some(guard);
            assert_eq!(detail, host.get_status().pause_detail.as_deref());
            assert_eq!(line, host.status_line());
            host.raise_status(false);
            assert_eq!(Some(&detail.map(str::to_string)), heard.lock().unwrap().last(), "the window hears of the new reason");
        }
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ignore_of_readable_names_ends_when_hiding_is_switched_on_again_d36() {
        let _why = br_testwhy::why!("D-36 (0.8.0) verified 2026-12-25: Ignore on the banner about readable names stays over ticks and other settings, and ends when hiding names or addresses is switched on again; other hidden notices stay hidden");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("names-ignore-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(core, AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        let set = |patch: serde_json::Value| {
            assert_eq!(None, host.core.settings().try_update(&patch));
            host.on_settings_changed(host.core.settings().current());
            host.names_ignore_tick();
            host.core.settings().current().ui.notices_hidden
        };
        assert_eq!("a,namesReadable", set(serde_json::json!({"ui": {"noticesHidden": "a,namesReadable"}})));
        assert_eq!("a,namesReadable", set(serde_json::json!({"privacy": {"redactNames": false}})));
        assert_eq!("a", set(serde_json::json!({"privacy": {"redactNames": true}})));
        drop(host);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_after_an_unlock_locks_and_deletes_nothing_m9() {
        let _why = br_testwhy::why!("M9 review: Panic, unlock and Panic again within 10 seconds deleted the last minutes, did not lock and let capture go on while the notification said Locked; an unlock ends the first press, and the press that deletes locks first");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let owed = || host.owed_purges.lock().unwrap().len();
        let locked = || host.gate.is_user_locked() && host.pause.has("panic");
        AgentControl::panic(&*host);
        AgentControl::open_read_gate(&*host);
        assert!(!locked());
        AgentControl::panic(&*host);
        assert!(locked() && owed() == 0, "a first press again");
        host.gate.release_user_lock();
        host.pause.clear("panic");
        AgentControl::panic(&*host);
        assert!(locked() && owed() == 1, "the press that deletes locks too");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_during_a_delete_still_locks_m9() {
        let _why = br_testwhy::why!("M9 review: a Panic press while the delete of an earlier one was running did nothing, so after an unlock BetterRecall stayed open; it locks and starts no second delete");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-during-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        {
            let mut p = host.panic_presses.lock().unwrap();
            p.press(Instant::now(), 5);
            assert_eq!(PressAction::Purge, p.press(Instant::now(), 5));
        }
        AgentControl::open_read_gate(&*host);
        AgentControl::panic(&*host);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        assert_eq!(0, host.owed_purges.lock().unwrap().len(), "no second delete");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_while_an_unlock_ends_keeps_its_pause_s24_a1() {
        let _why = br_testwhy::why!("sweep 24 A1: Panic pressed just as an unlock finished locked BetterRecall, but the unlock then cleared the pause of the panic key and recording went on; an unlock ends only a panic from before it");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let before = host.gate.locks();
        assert!(host.gate.open_since(before, 5, ui_relock(&host.settings())));
        host.panic_lock();
        host.end_panic(before);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        host.end_panic(host.gate.locks());
        assert!(!host.pause.has("panic"), "a later unlock ends it");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_recall_gate_note_is_kept_until_it_was_shown_b11() {
        let _why = br_testwhy::why!("B11 rest: the one-time note that Recall Gate stays on was lost when BetterRecall stopped before it, or when a full-screen app held it; it is due, also at the next start, until it was handed to Windows");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("gate-note-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"gate": {"enabled": true}, "notifications": {"quietFullscreen": true}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let notice = DataPaths::gate_stays_on_notice(&home);
        std::fs::write(&notice, b"").unwrap();
        host.gate_stays_on_due.store(true, Ordering::Release);
        let shown = std::cell::Cell::new(0);
        let show = |ok: bool| {
            let shown = &shown;
            move |_: &str, _: &str| {
                shown.set(shown.get() + 1);
                ok
            }
        };
        host.flush_gate_stays_on(&|| true, &show(true));
        assert!(notice.exists() && shown.get() == 0, "a full-screen app is open");
        host.flush_gate_stays_on(&|| false, &show(false));
        assert!(notice.exists() && shown.get() == 1, "no tray icon yet");
        host.flush_gate_stays_on(&|| false, &show(true));
        assert!(!notice.exists() && shown.get() == 2);
        host.flush_gate_stays_on(&|| false, &show(true));
        assert_eq!(2, shown.get(), "once");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn network_folders_are_reported_h1() {
        let _why = br_testwhy::why!("H1: rules and unencrypted replays could be saved to a network folder while the no-network guarantee read On; the agent names the setting that does it");
        let mut s = Settings::default();
        s.replay.enabled = true;
        s.gate.write_folders = vec![r"C:\Out".to_string(), r"\\server\share".to_string()];
        assert_eq!(None, network_folder_key(&s), "Recall Gate is off");
        s.gate.enabled = true;
        assert_eq!(Some("gate.writeFolders"), network_folder_key(&s));
        s.gate.write_folders.pop();
        s.replay.export_dir = r"\\server\share".to_string();
        s.replay.encrypt_exports = true;
        assert_eq!(None, network_folder_key(&s), "encrypted replays do not use this folder");
        s.replay.encrypt_exports = false;
        assert_eq!(Some("replay.exportDir"), network_folder_key(&s));
    }

    #[test]
    fn panic_from_the_tray_or_danger_zone_deletes_only_on_the_second_press_m9() {
        let _why = br_testwhy::why!("M9: one click on Panic in the tray or Danger zone deleted the last minutes at once, the key needs two presses; every way now shares the presses of the key, and the first one still locks at once");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-two-steps-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let owed = || host.owed_purges.lock().unwrap().len();
        assert_eq!("Panic: lock and pause", host.tray_panic_text());
        AgentControl::panic(&*host);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        assert_eq!(0, owed(), "nothing is deleted yet");
        assert_eq!("Panic: delete the last 5 min", host.tray_panic_text());
        AgentControl::panic(&*host);
        assert_eq!(1, owed(), "the delete waits for the store, which is closed here");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn screenshots_wait_for_the_first_look_for_password_fields() {
        let _why = br_testwhy::why!("D-15 follow-up: a screenshot asked for just before or after password redaction was turned on did not know where the password fields are and was stored readable; screenshots under way are dropped and new ones wait for a scan that began after the change");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-pw-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let guard = GuardrailService::new(Settings::default, || false, Vec::new, &home);
        let front = crate::guardrails::WindowInspector::foreground_root();
        guard.set_snapshot_for_test(crate::guardrails::GuardSnapshot {
            taken_at_ms: tick_count64() + 60_000,
            foreground: crate::guardrails::WindowInspector::describe(front),
            decision: crate::guardrails::GuardDecision::ALLOWED,
            is_closed_sentinel: false,
            ..crate::guardrails::GuardSnapshot::closed()
        });
        *host.guard.lock().unwrap() = Some(guard.clone());
        let capture = CaptureService::new(
            Arc::new(Settings::default),
            Arc::new(|| true),
            Arc::new(|| true),
            guard.clone(),
            None,
            None,
            false,
        );
        let output = Arc::new(crate::capture::OutputCapture::new(
            crate::capture::OutputInfo {
                index: 0,
                device_name: r"\\.\DISPLAY1".to_string(),
                adapter_luid: 1,
                vendor_id: 0x8086,
                adapter_name: "gpu".to_string(),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                monitor: 0,
                refresh_hz: 60,
            },
            capture.devices().clone(),
            Arc::new(|_| {}),
        ));
        capture.set_outputs_for_test(vec![output.clone()], false);
        host.set_capture_for_test(capture);
        let moved = || {
            guard.unscanned_foreground(&guard.current(2000)).is_some()
        };
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_passwords = false;
        s.privacy.redact_emails = false;
        host.on_settings_changed(s.clone());
        let ask = || output.set_pending_keyframe(Some(crate::capture::KeyframeRequest {
            ts: Utc::now(),
            app: String::new(),
            exe_path: String::new(),
            title: String::new(),
            context: String::new(),
            force: false,
            max_width: 640,
            dirty_min_percent: 0.0,
            site: String::new(),
            keyframe: true,
            replay_sample: false,
            trigger: false,
            secrets: None,
            bounds: crate::native::Rect::new(0, 0, 1920, 1080),
            mask_only: false,
            bench: false,
            foreground: true,
        }));
        ask();
        s.privacy.redact_emails = true;
        host.on_settings_changed(s.clone());
        assert!(output.pending_keyframe().is_some(), "another redaction does not need a look for password fields");
        assert!(front == 0 || !moved());
        s.privacy.redact_passwords = true;
        host.on_settings_changed(s.clone());
        assert!(output.pending_keyframe().is_none());
        assert!(front == 0 || moved(), "no new screenshot, and the front window is black in the replay");
        ask();
        s.ui.theme = "dark".to_string();
        host.on_settings_changed(s.clone());
        s.privacy.redact_passwords = false;
        host.on_settings_changed(s);
        assert!(output.pending_keyframe().is_some());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn settings_restored_during_a_change_are_seen_as_stricter() {
        let _why = br_testwhy::why!("D-15 B2: when Developer Mode went off, the restored privacy settings were written over the last known ones before their own notification came, so it saw no change and neither blacked out the older video nor cleared the samples nor read the screens again");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-b2-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(DataPaths::settings_file(&home), r#"{"security":{"keyProtection":"dpapi"}}"#).unwrap();
        let open = || {
            let core = CoreHost::create_with_hello_probe(
                br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
                false,
            );
            core.open_store(&CancelToken::none()).unwrap();
            core
        };
        let core = open();
        let mut s = core.settings().current();
        s.ocr.enabled = true;
        s.privacy.redact_emails = true;
        core.settings().replace(s.clone()).unwrap();
        br_core::SettingsGuard::check_and_reconcile(&home, core.keys(), core.settings(), core.store().as_deref());
        core.shutdown();
        drop(core);
        s.privacy.redact_emails = false;
        std::fs::write(DataPaths::settings_file(&home), serde_json::to_string(&s).unwrap()).unwrap();
        let core = open();
        let host = AgentHost::new(
            core.clone(),
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        assert!(!host.settings().privacy.redact_emails);

        let pipe = KeyframePipeline::new(
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|_| {}),
            None,
            None,
            None,
        );
        pipe.track_monitors(&[0]);
        *host.keyframes.lock().unwrap() = Some(pipe.clone());
        let me = Arc::downgrade(&host);
        let listener = core.settings().on_changed_guarded(move |next| {
            if let Some(h) = me.upgrade() {
                h.on_settings_changed(next.clone());
            }
        });
        *host.settings_guard.lock().unwrap() = Some(listener);
        host.reapply_settings();
        assert_eq!(0, host.replay_blackouts.load(Ordering::SeqCst));
        assert!(pipe.hidden_monitors().is_empty());

        host.dev_mode_active.store(true, Ordering::Release);
        host.reapply_settings();
        assert!(core.settings().current().privacy.redact_emails, "control: the guard restored it");
        assert!(host.settings().privacy.redact_emails);
        assert_eq!(1, host.replay_blackouts.load(Ordering::SeqCst));
        assert_eq!(vec![0], pipe.hidden_monitors());
        pipe.stop();
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    struct NoModel;

    impl crate::capture::keyframe_pipeline::KeyframeReader for NoModel {
        fn read(&self, _: &[u8], _: i32, _: i32, _: i32, _: bool, _: &CancelToken) -> Result<br_contracts::OcrResult, crate::worker::WorkerError> {
            Err(crate::worker::WorkerError::Reply("Model not installed: ocr.".to_string()))
        }
    }

    #[test]
    fn screens_still_to_be_read_for_a_new_redaction_stay_black_after_a_restart() {
        let _why = br_testwhy::why!("D-15 follow-up: when the agent restarted before the screens were read for a redaction that was just turned on, only the front window was black in the replay; holds.json keeps one flag until the last screen was read, and drops it when nothing can or needs to be read");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-wait-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(DataPaths::settings_file(&home), r#"{"security":{"keyProtection":"dpapi"}}"#).unwrap();
        let file = DataPaths::holds_file(&home);
        let start = || {
            let core = CoreHost::create_with_hello_probe(
                br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
                false,
            );
            core.open_store(&CancelToken::none()).unwrap();
            let host = AgentHost::new(
                core.clone(),
                AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
            );
            let (st, me) = (core.clone(), Arc::downgrade(&host));
            let pipe = KeyframePipeline::new(
                Arc::new(move || st.store().map(|s| s as Arc<dyn KeyframeStore>)),
                Arc::new(move || me.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(|_| {}),
                Some(Arc::new(NoModel)),
                Some(host.redactions.clone()),
                None,
            );
            host.hide_unread_screens(&pipe);
            pipe.track_monitors(&[0, 1]);
            *host.keyframes.lock().unwrap() = Some(pipe.clone());
            (core, host, pipe)
        };
        let stop = |(core, host, pipe): (Arc<CoreHost>, Arc<AgentHost>, Arc<KeyframePipeline>)| {
            pipe.stop();
            host.shutdown();
            core.shutdown();
        };
        let change = |host: &Arc<AgentHost>, core: &Arc<CoreHost>, f: &dyn Fn(&mut Settings)| {
            let mut s = core.settings().current();
            f(&mut s);
            core.settings().replace(s.clone()).unwrap();
            host.on_settings_changed(s);
        };

        let a = start();
        a.1.sync_screens_unread();
        assert!(a.2.hidden_monitors().is_empty() && !file.exists(), "nothing is black without a reason");
        change(&a.1, &a.0, &|s| {
            s.ocr.enabled = true;
            s.privacy.redact_emails = true;
        });
        assert_eq!(2, a.2.hidden_monitors().len());
        assert!(file.exists(), "kept at once, not with the next status check");
        stop(a);

        let b = start();
        assert_eq!(2, b.2.hidden_monitors().len(), "black again after the restart");
        assert!(!b.1.held_by_user());
        assert!(b.2.mark_checked_for_test(0));
        b.1.sync_screens_unread();
        assert!(file.exists(), "one screen is still to be read");
        assert!(b.2.mark_checked_for_test(1));
        b.1.sync_screens_unread();
        assert!(!file.exists());
        stop(b);

        let c = start();
        assert!(c.2.hidden_monitors().is_empty());
        change(&c.1, &c.0, &|s| s.privacy.redact_names = true);
        assert!(file.exists());
        change(&c.1, &c.0, &|s| s.ocr.enabled = false);
        stop(c);
        let d = start();
        assert!(d.2.hidden_monitors().is_empty(), "no redaction needs a read any more");
        d.1.sync_screens_unread();
        assert!(!file.exists());

        change(&d.1, &d.0, &|s| s.ocr.enabled = true);
        assert!(file.exists());
        change(&d.1, &d.0, &|s| s.privacy.require_text_recognition = false);
        stop(d);
        let e = start();
        assert_eq!(2, e.2.hidden_monitors().len(), "until it is known that there is no model");
        let req = crate::capture::output_capture::KeyframeRequest {
            ts: Utc::now(),
            app: "app".to_string(),
            exe_path: String::new(),
            title: String::new(),
            context: String::new(),
            force: true,
            max_width: 64,
            dirty_min_percent: 0.0,
            site: String::new(),
            keyframe: true,
            replay_sample: false,
            trigger: false,
            secrets: None,
            bounds: crate::native::Rect::new(0, 0, 64, 64),
            mask_only: false,
            bench: false,
            foreground: false,
        };
        e.2.post(crate::capture::output_capture::KeyframeGrab::alloc(0, req, 64, 64, 0));
        let end = Instant::now() + Duration::from_secs(20);
        while !e.2.hidden_monitors().is_empty() {
            assert!(Instant::now() < end, "black for good without a model");
            thread::sleep(Duration::from_millis(5));
        }
        e.1.sync_screens_unread();
        assert!(!file.exists());
        stop(e);

        let f = start();
        std::fs::create_dir_all(&file).unwrap();
        change(&f.1, &f.0, &|s| s.privacy.require_text_recognition = true);
        assert!(file.is_dir());
        assert_eq!(2, f.2.hidden_monitors().len(), "a flag that cannot be written stops nothing");
        assert!(!f.1.held_by_user());
        stop(f);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_tray_line_names_what_runs_without_asking_and_until_when() {
        let _why = br_testwhy::why!("0.8.0 bypass section 6: the tray shows the latest end of all switches, with the date when it is another day, and never a time while one of them has no end");
        let now = Local::now();
        let at = now.date_naive().and_hms_opt(12, 0, 0).unwrap().and_local_timezone(Local).unwrap();
        let on = |name: &str, until: Option<DateTime<Local>>| (name.to_string(), until.map(|u| u.with_timezone(&Utc)));
        assert_eq!(None, bypass_line(&[], at));
        let soon = at + ChronoDuration::minutes(5);
        let two = [on("Other programs", Some(soon)), on("Claude", Some(soon + ChronoDuration::minutes(5)))];
        assert_eq!(Some("Without asking until 12:10 (Other programs, Claude)".to_string()), bypass_line(&two, at));
        let next = at + ChronoDuration::days(1);
        let day = next.format("%Y-%m-%d 12:00");
        assert_eq!(Some(format!("Without asking until {day}")), bypass_until(&[on("x", Some(next))], at));
        let open = [on("x", Some(soon)), on("y", None)];
        assert_eq!(Some("Without asking: Until I turn it off".to_string()), bypass_until(&open, at));
    }

    #[test]
    fn the_press_again_hint_stays_in_the_tray_tip() {
        let _why = br_testwhy::why!("S21-B15: the status tick replaced the tray tip 'Press the key again to delete' within a second of the first panic press; it leaves the tip alone while the second press is awaited");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("s21-b15-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        assert!(host.status_tip().is_some());
        let now = Instant::now();
        host.panic_presses.lock().unwrap().press(now, 5);
        assert_eq!(None, host.status_tip());
        host.panic_presses.lock().unwrap().expire(now);
        assert!(host.status_tip().is_some());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }
}
