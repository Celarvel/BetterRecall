// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall Agent host (stage A4: CLI args, single-instance mutex, message window, tray,
//! hotkeys, hardware probe, governance, memory isolation, worker supervision, embedding scheduler,
//! guardrails, and seams for A5/A6).
#![allow(clippy::missing_safety_doc)]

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondInstanceAction {
    ShowLauncher,
    ExitSilent,
}

pub fn second_instance_action(args: &[String]) -> SecondInstanceAction {
    if args.is_empty() {
        SecondInstanceAction::ShowLauncher
    } else {
        SecondInstanceAction::ExitSilent
    }
}

struct OwnedMutex(HANDLE);

struct MtaCookie(#[allow(dead_code)] CO_MTA_USAGE_COOKIE);

// SAFETY: `CO_MTA_USAGE_COOKIE` is an opaque process-wide COM MTA token kept in a static OnceLock and never dereferenced or released.
unsafe impl Send for MtaCookie {}
// SAFETY: `MtaCookie` is immutable and never accessed after initialization.
unsafe impl Sync for MtaCookie {}

static AGENT_MTA_COOKIE: OnceLock<Option<MtaCookie>> = OnceLock::new();

pub fn keep_process_mta_alive() -> bool {
    AGENT_MTA_COOKIE
        // SAFETY: CoIncrementMTAUsage has no pointer preconditions and keeps the process MTA alive for WinRT/COM callers.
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
            // SAFETY: `self.0` is a valid Win32 mutex handle owned exclusively by this `OwnedMutex`.
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub const SETUP_WAIT_MAX: Duration = Duration::from_secs(7 * 60);

pub fn setup_running(home: &Path) -> bool {
    let name = to_wide_z(&PipeNames::setup_mutex_for(home));
    // SAFETY: `name` is a NUL-terminated UTF-16 mutex name.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
        Ok(h) => {
            // SAFETY: `h` is an owned handle just returned by OpenMutexW.
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupGate {
    Start,
    WaitThenStart,
    Exit,
}

pub fn setup_gate(from_setup: bool, setup_running: bool) -> SetupGate {
    match (setup_running, from_setup) {
        (false, _) => SetupGate::Start,
        (true, true) => SetupGate::WaitThenStart,
        (true, false) => SetupGate::Exit,
    }
}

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
            "--show-ui" => host::agent_host::SHOW_UI_AT_START.store(true, std::sync::atomic::Ordering::Release),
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
            flag if flag == InstallLayout::FROM_SETUP_FLAG => {
                from_setup = true;
                host::agent_host::mark_started_by_setup();
            }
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

    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));
    let early_keys = crate::host::early_keys::EarlyKeys::start(&home);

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
    // SAFETY: `mutex_w` is a NUL-terminated UTF-16 mutex name with default security attributes.
    let handle = match unsafe { CreateMutexW(None, true, PCWSTR(mutex_w.as_ptr())) } {
        Ok(h) => h,
        Err(_) => return 1,
    };
    // SAFETY: GetLastError reads thread-local error state set immediately by the preceding CreateMutexW call.
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        // SAFETY: `handle` is an owned Win32 handle not wrapped in `OwnedMutex`.
        unsafe {
            let _ = CloseHandle(handle);
        }
        if second_instance_action(args) == SecondInstanceAction::ShowLauncher {
            let _ = UiLauncher::show_launcher(&install_dir, &home);
        }
        return 0;
    }
    let _mutex_guard = OwnedMutex(handle);

    let _ = fs::create_dir_all(&home);
    let pid_file = DataPaths::agent_pid_file(&home);
    let pid_str = std::process::id().to_string();
    let _ = fs::write(&pid_file, &pid_str);

    AgentLog::init(DataPaths::logs_dir(&home), "info");
    AgentLog::info(&format!("agent start, pid {pid_str}"));
    keep_process_mta_alive();

    let mut finished = br_core::backup::restore::apply_at_start(&home, None);
    while let Err(e) = finished {
        AgentLog::error_err("restore: not finished", &e.to_string());
        finished = match ask_about_restore() {
            Some(true) => br_core::backup::restore::apply_at_start(&home, None),
            Some(false) => br_core::backup::restore::give_up(&home, None),
            None => {
                AgentLog::flush();
                cleanup_pid_file(&pid_file, &pid_str);
                return 5;
            }
        };
    }
    let restart_dir = install_dir.clone();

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
    host.set_early_keys(early_keys);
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

    let sw = Instant::now();
    let (host_bg, core_bg) = (host.clone(), core.clone());
    host.wind_down(move || {
        let host = host_bg.clone();
        crate::host::agent_host::run_bounded("shutdown", Duration::from_secs(10), move || host.shutdown());
        let core = core_bg.clone();
        crate::host::agent_host::run_bounded("core shutdown", Duration::from_secs(10), move || core.shutdown());
    });
    AgentLog::info(&format!("agent stopped in {} ms", sw.elapsed().as_millis()));
    AgentLog::flush();

    cleanup_pid_file(&pid_file, &pid_str);
    if host.restart_asked() {
        drop(_mutex_guard);
        let exe = br_contracts::InstallLayout::full(&restart_dir, br_contracts::InstallLayout::AGENT_EXE);
        let mut next = std::process::Command::new(&exe);
        if !autostart {
            next.arg("--no-autostart");
        }
        if let Err(e) = next.arg("--show-ui").spawn() {
            AgentLog::error_err("restart after a restore", &e.to_string());
            AgentLog::flush();
        }
    }
    0
}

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

// PRIVACY: nothing records while this question is open, and it says so; without it the user would only see that the app does not start.
fn ask_about_restore() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDNO, IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNOCANCEL, MessageBoxW,
    };
    use windows::core::w;
    // SAFETY: both texts are NUL-terminated static UTF-16 literals and no owner window is given.
    let answer = unsafe {
        MessageBoxW(
            None,
            w!("BetterRecall could not finish the restore, because a file is in use, damaged or cannot be reached. Your history is not lost. BetterRecall is not running now, and nothing is recorded.\n\nYes: try again. Close other programs first.\nNo: do not try again. BetterRecall starts with the history that is complete.\nCancel: decide at the next start."),
            w!("BetterRecall"),
            MB_YESNOCANCEL | MB_ICONWARNING | MB_SETFOREGROUND,
        )
    };
    match answer {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

fn cleanup_pid_file(pid_file: &Path, own_pid: &str) {
    if let Ok(text) = fs::read_to_string(pid_file)
        && text.trim() == own_pid
    {
        let _ = fs::remove_file(pid_file);
    }
}
