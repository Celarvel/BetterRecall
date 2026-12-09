// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall Agent host (stage A4: CLI args, single-instance mutex, message window, tray,
//! hotkeys, hardware probe, governance, memory isolation, worker supervision, embedding scheduler,
//! guardrails, and seams for A5/A6).

pub mod audio;
pub mod capture;
pub mod codecs;
pub mod guardrails;
pub mod host;
pub mod native;
pub mod privacy;
pub mod replay;
pub mod scheduling;
pub mod seams;
pub mod security;
pub mod thumbs;
pub mod util;
pub mod worker;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{
    CoreHostOptions, DataPaths, InstallLayout, PipeNames, full_path, to_pretty_json_string,
};
use br_core::{AgentControl, CancelToken, CoreHost};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Com::{CO_MTA_USAGE_COOKIE, CoIncrementMTAUsage};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::core::PCWSTR;

use crate::host::{
    AgentHost, AgentOptions, CaptureLoadRun, DevSelfTest, Diagnostics, KeyframeBudgetRun,
    StartupRegistration, UiLauncher,
};
use crate::native::to_wide_z;
use crate::util::AgentLog;

/// B1: action taken when a second agent instance sees the single-instance mutex already held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondInstanceAction {
    ShowLauncher,
    ExitSilent,
}

/// B1: only a bare launch (Start menu shortcut, no CLI arguments) opens the search launcher.
pub fn second_instance_action(args: &[String]) -> SecondInstanceAction {
    if args.is_empty() {
        SecondInstanceAction::ShowLauncher
    } else {
        SecondInstanceAction::ExitSilent
    }
}

struct OwnedMutex(HANDLE);

struct MtaCookie(#[allow(dead_code)] CO_MTA_USAGE_COOKIE);

// SAFETY: CO_MTA_USAGE_COOKIE is an opaque process-wide handle never dereferenced or decremented.
unsafe impl Send for MtaCookie {}
unsafe impl Sync for MtaCookie {}

static AGENT_MTA_COOKIE: OnceLock<Option<MtaCookie>> = OnceLock::new();

/// Keeps the process-wide COM/WinRT MTA alive for the agent's lifetime so WinRT activation
/// factories (such as Windows Hello `UserConsentVerifier` invoked on short-lived threads in
/// `br-core`) are not invalidated when a worker thread exits.
pub fn keep_process_mta_alive() -> bool {
    AGENT_MTA_COOKIE
        .get_or_init(|| match unsafe { CoIncrementMTAUsage() } {
            Ok(cookie) => Some(MtaCookie(cookie)),
            Err(e) => {
                AgentLog::info(&format!(
                    "winrt: CoIncrementMTAUsage failed ({e}); continuing"
                ));
                None
            }
        })
        .is_some()
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Process entry point for `BetterRecall.Agent.exe` (`Program.cs`).
/// Longest an agent start waits for Setup: the stage 2 bench (5 min) plus closing and swapping.
pub const SETUP_WAIT_MAX: Duration = Duration::from_secs(7 * 60);

/// True while an installer holds `SETUP_MUTEX` for `home`.
pub fn setup_running(home: &Path) -> bool {
    let name = to_wide_z(&PipeNames::setup_mutex_for(home));
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => false,
    }
}

/// What an agent start does about a running Setup (sweep 9 review 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupGate {
    /// No Setup running: start normally.
    Start,
    /// Started by Setup (`--from-setup`) while it still holds its mutex: wait for the release.
    WaitThenStart,
    /// Any other start while Setup runs: exit at once. A hidden agent waiting minutes would keep
    /// the old install's exe mapped (outside the process tree Setup closes) and could block the
    /// folder swap; Setup starts the agent itself when it finishes.
    Exit,
}

pub fn setup_gate(from_setup: bool, setup_running: bool) -> SetupGate {
    match (setup_running, from_setup) {
        (false, _) => SetupGate::Start,
        (true, true) => SetupGate::WaitThenStart,
        (true, false) => SetupGate::Exit,
    }
}

/// Polls [`setup_running`] until it is false or `max` passed; returns whether it waited.
pub fn wait_for_setup(home: &Path, max: Duration) -> bool {
    if !setup_running(home) {
        return false;
    }
    let started = Instant::now();
    while setup_running(home) && started.elapsed() < max {
        thread::sleep(Duration::from_millis(250));
    }
    true
}

pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_with_args(&args)
}

pub fn run_with_args(args: &[String]) -> i32 {
    if let Some(first) = args.first() {
        match first.as_str() {
            "--selftest-replay" => return DevSelfTest::replay(args),
            "--selftest-keyframe" => return DevSelfTest::keyframe(args),
            "--selftest-bench" => return DevSelfTest::bench(args),
            "--selftest-codec" => return DevSelfTest::codec(args),
            "--selftest-keyframe-budget" => return KeyframeBudgetRun::run(args),
            "--selftest-capture-load" => return CaptureLoadRun::run(args),
            _ => {}
        }
    }

    let mut install_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut autostart = true;
    let mut exit_after_s: i32 = 0;
    let mut dev_replay_at: i32 = 0;
    let mut dev_export: Option<String> = None;
    let mut dev_bench: Option<String> = None;
    let mut allow_default_home = false;
    let mut from_setup = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--install-dir" if i + 1 < args.len() => {
                i += 1;
                install_dir = PathBuf::from(&args[i]);
            }
            "--no-autostart" => autostart = false,
            "--unregister" => {
                StartupRegistration::unregister();
                return 0;
            }
            "--console" => AgentLog::set_also_console(true),
            "--exit-after" if i + 1 < args.len() => {
                i += 1;
                match args[i].parse::<i32>() {
                    Ok(v) => exit_after_s = v,
                    Err(_) => {
                        eprintln!("Invalid --exit-after value.");
                        return 2;
                    }
                }
            }
            "--dev-replay-at" if i + 1 < args.len() => {
                i += 1;
                match args[i].parse::<i32>() {
                    Ok(v) => dev_replay_at = v,
                    Err(_) => {
                        eprintln!("Invalid --dev-replay-at value.");
                        return 2;
                    }
                }
            }
            "--dev-export" if i + 1 < args.len() => {
                i += 1;
                dev_export = Some(args[i].clone());
            }
            "--dev-bench" if i + 1 < args.len() => {
                i += 1;
                dev_bench = Some(args[i].clone());
            }
            flag if flag == InstallLayout::ALLOW_DEFAULT_HOME_FLAG => allow_default_home = true,
            flag if flag == InstallLayout::FROM_SETUP_FLAG => from_setup = true,
            _ => {}
        }
        i += 1;
    }

    install_dir = full_path(&install_dir).unwrap_or(install_dir);
    let trimmed = install_dir
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_string();
    install_dir = PathBuf::from(trimmed);

    let home = DataPaths::home();
    if InstallLayout::refuses_home(&install_dir, &home, allow_default_home) {
        eprintln!(
            "Dev build: set {} to a scratch folder (or pass {}).",
            DataPaths::HOME_ENV,
            InstallLayout::ALLOW_DEFAULT_HOME_FLAG
        );
        return 3;
    }

    // Move out of the install folder early (Start menu / legacy launchers may start us there)
    // so GPU or child-process work cannot drop driver files into the signed install tree.
    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));

    // Sweep 9 C2: while Setup holds its mutex for this data folder (closing the app, swapping
    // files, measuring the models with the worker), no agent runs beside it. Review 3: only
    // Setup's own start (`--from-setup`, right before it releases) waits; any other start (UI, MCP
    // host, Start menu, Run key) exits at once instead of sitting hidden on the old exe.
    match setup_gate(from_setup, setup_running(&home)) {
        SetupGate::Start => {}
        SetupGate::WaitThenStart => {
            wait_for_setup(&home, SETUP_WAIT_MAX);
        }
        SetupGate::Exit => {
            AgentLog::init(DataPaths::logs_dir(&home), "info");
            AgentLog::info(&format!(
                "agent start refused: Setup is running (exit {})",
                InstallLayout::SETUP_RUNNING_EXIT_CODE
            ));
            return InstallLayout::SETUP_RUNNING_EXIT_CODE;
        }
    }

    let mutex_name = PipeNames::agent_mutex_for(&home);
    let mutex_w = to_wide_z(&mutex_name);
    let handle = match unsafe { CreateMutexW(None, true, PCWSTR(mutex_w.as_ptr())) } {
        Ok(h) => h,
        Err(_) => return 1,
    };
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        unsafe {
            let _ = CloseHandle(handle);
        }
        // B1: a bare second launch (e.g. Start menu shortcut) shows the launcher instead of exiting silently.
        if second_instance_action(args) == SecondInstanceAction::ShowLauncher {
            let _ = UiLauncher::show_launcher(&install_dir, &home);
        }
        return 0; // single instance per data folder
    }
    let _mutex_guard = OwnedMutex(handle);

    let _ = fs::create_dir_all(&home);
    let pid_file = DataPaths::agent_pid_file(&home);
    let pid_str = std::process::id().to_string();
    let _ = fs::write(&pid_file, &pid_str);

    AgentLog::init(DataPaths::logs_dir(&home), "info");
    AgentLog::info(&format!("agent start, pid {pid_str}"));
    keep_process_mta_alive();

    let core = CoreHost::create(CoreHostOptions {
        home: home.clone(),
        install_dir: install_dir.clone(),
    });

    let host = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir,
            home,
            autostart,
        },
    );
    let pid_file_hook = pid_file.clone();
    let pid_str_hook = pid_str.clone();
    host.set_exit_hook(Box::new(move || {
        cleanup_pid_file(&pid_file_hook, &pid_str_hook);
    }));

    let exit_stop = Arc::new((Mutex::new(false), Condvar::new()));
    let exit_thread = if exit_after_s > 0 {
        let host_bg = host.clone();
        let stop_bg = exit_stop.clone();
        let secs = exit_after_s as u64;
        thread::Builder::new()
            .name("BetterRecall.ExitAfter".to_string())
            .spawn(move || {
                let (lock, cv) = &*stop_bg;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *g {
                    return;
                }
                let (g2, _) = cv
                    .wait_timeout(g, Duration::from_secs(secs))
                    .unwrap_or_else(|e| e.into_inner());
                if !*g2 {
                    Diagnostics::dump_and_quit(&host_bg);
                }
            })
            .ok()
    } else {
        None
    };

    let dev_thread = if dev_replay_at > 0 {
        let host_bg = host.clone();
        let stop_bg = exit_stop.clone();
        let secs = dev_replay_at as u64;
        thread::Builder::new()
            .name("BetterRecall.DevReplay".to_string())
            .spawn(move || {
                let (lock, cv) = &*stop_bg;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *g {
                    return;
                }
                let (g2, _) = cv
                    .wait_timeout(g, Duration::from_secs(secs))
                    .unwrap_or_else(|e| e.into_inner());
                if !*g2 {
                    drop(g2);
                    dev_save_replay(&host_bg, dev_export.as_deref());
                }
            })
            .ok()
    } else if let Some(bench_path) = dev_bench {
        let host_bg = host.clone();
        let stop_bg = exit_stop.clone();
        thread::Builder::new()
            .name("BetterRecall.DevBench".to_string())
            .spawn(move || {
                let (lock, cv) = &*stop_bg;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *g {
                    return;
                }
                let (g2, _) = cv
                    .wait_timeout(g, Duration::from_secs(20))
                    .unwrap_or_else(|e| e.into_inner());
                if !*g2 {
                    drop(g2);
                    dev_bench_run(&host_bg, &bench_path);
                }
            })
            .ok()
    } else {
        None
    };

    if let Err(e) = host.run() {
        AgentLog::error_err("agent failed", &e);
    }

    {
        let (lock, cv) = &*exit_stop;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
    if let Some(h) = exit_thread {
        let _ = h.join();
    }
    if let Some(h) = dev_thread {
        let _ = h.join();
    }

    // Bounded like the C# agent (10 s each), so a stuck stop cannot keep the process alive after quit.
    let sw = Instant::now();
    let host_bg = host.clone();
    crate::host::agent_host::run_bounded("shutdown", Duration::from_secs(10), move || host_bg.shutdown());
    let core_bg = core.clone();
    crate::host::agent_host::run_bounded("core shutdown", Duration::from_secs(10), move || core_bg.shutdown());
    AgentLog::info(&format!("agent stopped in {} ms", sw.elapsed().as_millis()));
    AgentLog::flush();

    cleanup_pid_file(&pid_file, &pid_str);
    0
}

/// Dev run: save a replay through the real path (`BlobCipher`), then export it decrypted for checking.
fn dev_save_replay(host: &AgentHost, export_path: Option<&str>) {
    match host.save_replay(&CancelToken::none()) {
        Ok(clip) => {
            AgentLog::info(&format!(
                "dev replay {}: {} ms, {} bytes, encrypted {}",
                clip.id,
                clip.duration_ms,
                clip.bytes,
                if clip.encrypted { "True" } else { "False" }
            ));
            if let Some(exp) = export_path {
                match host.export_replay(&clip.id, Path::new(exp), &CancelToken::none()) {
                    Ok(()) => {
                        let listed_ms = host
                            .list_replays()
                            .into_iter()
                            .find(|c| c.id == clip.id)
                            .map(|c| c.duration_ms.to_string())
                            .unwrap_or_default();
                        AgentLog::info(&format!("dev export done; listed duration {listed_ms} ms"));
                    }
                    Err(e) => AgentLog::error_err("dev replay", &e.to_string()),
                }
            }
        }
        Err(e) => AgentLog::error_err("dev replay", &e.to_string()),
    }
}

fn dev_bench_run(host: &AgentHost, path: &str) {
    match host.bench_full(&CancelToken::none()) {
        Ok(report) => match to_pretty_json_string(&report) {
            Ok(json) => match fs::write(path, json) {
                Ok(()) => AgentLog::info(&format!(
                    "dev bench written to {path}: {} encoder results in {} ms",
                    report.encoders.len(),
                    report.took_ms
                )),
                Err(e) => AgentLog::error_err("dev bench", &e.to_string()),
            },
            Err(e) => AgentLog::error_err("dev bench", &e.to_string()),
        },
        Err(e) => AgentLog::error_err("dev bench", &e.to_string()),
    }
    host.request_quit();
}

fn cleanup_pid_file(pid_file: &Path, own_pid: &str) {
    if let Ok(text) = fs::read_to_string(pid_file)
        && text.trim() == own_pid
    {
        let _ = fs::remove_file(pid_file);
    }
}
