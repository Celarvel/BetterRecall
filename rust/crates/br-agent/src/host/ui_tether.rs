// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ties the resident UI to the agent so a quit or End Task on either one ends both; a crashed UI is started again once.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use br_contracts::PipeNames;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    SetEvent, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::native::to_wide_z;
use crate::util::AgentLog;
use crate::worker::kill_on_close_job::KillOnCloseJob;

pub const UI_QUIT_WAIT: Duration = Duration::from_secs(3);

pub fn ui_exit_ends_agent(tracked: &AtomicU32, exited_pid: u32) -> bool {
    exited_pid != 0
        && tracked
            .compare_exchange(exited_pid, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

pub const UI_HEALTHY_AFTER_MS: i64 = 10 * 60 * 1000;

const EXIT_RUST_PANIC: u32 = 101;
const EXIT_CTRL_C: u32 = 0xC000_013A;
const EXIT_DLL_INIT_FAILED: u32 = 0xC000_0142;
const EXIT_DLL_INIT_FAILED_LOGOFF: u32 = 0xC000_026B;

pub fn ui_crashed(code: u32) -> bool {
    match code {
        EXIT_RUST_PANIC => true,
        EXIT_CTRL_C | EXIT_DLL_INIT_FAILED | EXIT_DLL_INIT_FAILED_LOGOFF => false,
        _ => code >= 0xC000_0000,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEndAction {
    Quit,
    Restart,
}

pub fn ui_end_action(
    code: u32,
    leaving: bool,
    restarted_at: Option<i64>,
    now: i64,
) -> UiEndAction {
    let again = restarted_at.is_some_and(|at| now.saturating_sub(at) < UI_HEALTHY_AFTER_MS);
    if leaving || again || !ui_crashed(code) {
        UiEndAction::Quit
    } else {
        UiEndAction::Restart
    }
}

pub const UI_CONNECT_WAIT: Duration = Duration::from_secs(60);
const CONNECT_TICK: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartedUi {
    Connected,
    Ended(u32),
    Hung,
}

pub fn wait_for_restarted_ui(
    child: &mut Child,
    limit: Duration,
    still_waits: &dyn Fn() -> bool,
) -> RestartedUi {
    let mut left = limit;
    loop {
        if !still_waits() {
            return RestartedUi::Connected;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return RestartedUi::Ended(status.code().unwrap_or(0) as u32);
        }
        if left.is_zero() {
            return RestartedUi::Hung;
        }
        let tick = left.min(CONNECT_TICK);
        thread::sleep(tick);
        left -= tick;
    }
}

#[derive(Default)]
pub struct SideWindows(Mutex<Vec<Child>>);

impl SideWindows {
    pub fn start(&self, spawn: impl FnOnce() -> Option<Child>) -> bool {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        let child = spawn();
        let started = child.is_some();
        open.extend(child);
        started
    }

    pub fn holds(&self, pid: u32) -> bool {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let held = open.iter().any(|c| c.id() == pid);
        open.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        held
    }
}

pub struct UiTether {
    pid: Arc<AtomicU32>,
    job: Option<KillOnCloseJob>,
}

impl Default for UiTether {
    fn default() -> Self {
        Self::new()
    }
}

impl UiTether {
    pub fn new() -> Self {
        let job = KillOnCloseJob::try_create_with(JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK);
        if job.is_none() {
            AgentLog::warn("UI job object unavailable: the UI could outlive the agent");
        }
        Self {
            pid: Arc::new(AtomicU32::new(0)),
            job,
        }
    }

    pub fn end_with_agent(&self, child: &Child) -> bool {
        let Some(ref job) = self.job else {
            return false;
        };
        // SAFETY: the handle belongs to child, which outlives the call, and a spawned child's handle has full access.
        let ok = unsafe { job.assign(HANDLE(child.as_raw_handle())) };
        if !ok {
            AgentLog::warn("side window not in the job object: it could outlive the agent");
        }
        ok
    }

    pub fn tracked(&self) -> u32 {
        self.pid.load(Ordering::Acquire)
    }

    pub fn attach(&self, pid: u32, on_gone: impl FnOnce(u32, u32) + Send + 'static) -> bool {
        if pid == 0 || self.pid.load(Ordering::Acquire) == pid {
            return false;
        }
        let prev = self.pid.swap(pid, Ordering::AcqRel);
        if prev == pid {
            return false;
        }
        let access = PROCESS_SYNCHRONIZE
            | PROCESS_QUERY_LIMITED_INFORMATION
            | PROCESS_SET_QUOTA
            | PROCESS_TERMINATE;
        // SAFETY: OpenProcess takes plain scalar arguments; the owned handle moves to the wait thread below.
        let h = match unsafe { OpenProcess(access, false, pid) } {
            Ok(h) => h,
            Err(e) => {
                let _ = self
                    .pid
                    .compare_exchange(pid, prev, Ordering::AcqRel, Ordering::Acquire);
                AgentLog::warn_err("UI tether", &e.to_string());
                return false;
            }
        };
        if let Some(ref job) = self.job
            // SAFETY: h is a live process handle opened above with PROCESS_SET_QUOTA | PROCESS_TERMINATE.
            && !unsafe { job.assign(h) }
        {
            AgentLog::warn("UI not in the job object: it could outlive the agent");
        }
        let tracked = self.pid.clone();
        let raw = h.0 as isize;
        let spawned = thread::Builder::new()
            .name("BetterRecall.UiTether".to_string())
            .spawn(move || {
                let h = HANDLE(raw as *mut c_void);
                // SAFETY: h is the process handle owned by this thread and opened with SYNCHRONIZE.
                let wait = unsafe { WaitForSingleObject(h, INFINITE) };
                let mut code = 0u32;
                // SAFETY: h is still open and code is a valid out-pointer; h is closed once right after.
                unsafe {
                    let _ = GetExitCodeProcess(h, &mut code);
                    let _ = CloseHandle(h);
                }
                if wait == WAIT_OBJECT_0 && ui_exit_ends_agent(&tracked, pid) {
                    on_gone(pid, code);
                }
            });
        if spawned.is_err() {
            // SAFETY: the thread did not start, so h is still owned here and closed once.
            unsafe {
                let _ = CloseHandle(HANDLE(raw as *mut c_void));
            }
            AgentLog::warn("UI tether: wait thread did not start");
            return false;
        }
        AgentLog::info(&format!("UI pid {pid} tied to the agent"));
        true
    }

    pub fn release(&self) -> u32 {
        self.pid.swap(0, Ordering::AcqRel)
    }

    pub fn signal_ui_quit(home: &Path) -> bool {
        let name_w = to_wide_z(&PipeNames::ui_quit_event_for(home));
        // SAFETY: name_w is NUL-terminated UTF-16 alive for the call; the handle is closed once below.
        let Ok(ev) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name_w.as_ptr())) })
        else {
            return false;
        };
        // SAFETY: ev is a valid event handle opened with EVENT_MODIFY_STATE and closed once here.
        unsafe {
            let ok = SetEvent(ev).is_ok();
            let _ = CloseHandle(ev);
            ok
        }
    }

    pub fn wait_gone(pid: u32, timeout: Duration) -> bool {
        if pid == 0 {
            return true;
        }
        // SAFETY: OpenProcess takes plain scalar arguments; the handle is closed once below.
        let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
            return true;
        };
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: h is a live process handle opened with SYNCHRONIZE and closed once after the wait.
        unsafe {
            let gone = WaitForSingleObject(h, ms) == WAIT_OBJECT_0;
            let _ = CloseHandle(h);
            gone
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_ui_that_never_connects_is_given_up() {
        let _why = br_testwhy::why!("D-5 A5 a restarted window that hung before it connected kept the single-instance lock, so Open did nothing; after a limit it counts as a second crash");
        let run = |line: &str| {
            std::process::Command::new("cmd")
                .args(["/d", "/c", line])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let long = Duration::from_secs(30);
        assert_eq!(
            RestartedUi::Ended(101),
            wait_for_restarted_ui(&mut run("exit 101"), long, &|| true)
        );
        let mut hung = run("pause");
        let started = std::time::Instant::now();
        assert_eq!(RestartedUi::Connected, wait_for_restarted_ui(&mut hung, long, &|| false));
        assert_eq!(
            RestartedUi::Hung,
            wait_for_restarted_ui(&mut hung, Duration::from_millis(300), &|| started.elapsed() < long)
        );
        hung.kill().unwrap();
        hung.wait().unwrap();
    }

    #[test]
    fn a_crashed_ui_starts_again_once_and_a_quit_never() {
        let _why = br_testwhy::why!("D-5 a crash of the window ended the agent too, so capture stopped; the first crash starts the window again, a second one within ten minutes ends both, and a quit, End Task, Setup or sign-out is no crash");
        for crash in [101, 0xC000_0005, 0xC000_0409, 0xC000_00FD, 0xCFFF_FFFF] {
            assert_eq!(UiEndAction::Restart, ui_end_action(crash, false, None, 5));
            assert_eq!(UiEndAction::Quit, ui_end_action(crash, true, None, 5));
            assert_eq!(UiEndAction::Quit, ui_end_action(crash, false, Some(5), 6));
            assert_eq!(
                UiEndAction::Quit,
                ui_end_action(crash, false, Some(5), 4 + UI_HEALTHY_AFTER_MS)
            );
            assert_eq!(
                UiEndAction::Restart,
                ui_end_action(crash, false, Some(5), 5 + UI_HEALTHY_AFTER_MS)
            );
        }
        for ended in [0, 1, 3, 0x4001_0004, EXIT_CTRL_C, EXIT_DLL_INIT_FAILED, EXIT_DLL_INIT_FAILED_LOGOFF] {
            assert_eq!(UiEndAction::Quit, ui_end_action(ended, false, None, 5), "{ended:#x}");
        }
    }

    #[test]
    fn only_the_tracked_ui_ending_ends_the_agent() {
        let _why = br_testwhy::why!("3a75662: agent and UI lifetimes are tethered; only the currently tracked UI PID exiting may stop the agent, once");
        let tracked = AtomicU32::new(40);
        assert!(!ui_exit_ends_agent(&tracked, 41));
        assert!(!ui_exit_ends_agent(&tracked, 0));
        assert!(ui_exit_ends_agent(&tracked, 40));
        assert!(!ui_exit_ends_agent(&tracked, 40));
    }

    #[test]
    fn a_small_question_window_is_not_the_main_window() {
        let _why = br_testwhy::why!("0.8.0 Optiplex 04:08: closing the 'asked 5 times in a minute' window ended BetterRecall, because the agent tied itself to it like to the main window; windows the agent starts as side windows are known by their process");
        let side = SideWindows::default();
        let mut pid = 0;
        assert!(side.start(|| {
            let child = std::process::Command::new("cmd")
                .args(["/d", "/c", "ping -n 3 127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .ok();
            pid = child.as_ref().map_or(0, Child::id);
            child
        }));
        assert!(side.holds(pid), "the open side window is known");
        assert!(!side.holds(pid + 1), "any other process may be the main window");
        for _ in 0..200 {
            if !side.holds(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(!side.holds(pid), "a closed side window is forgotten");
        assert!(!side.start(|| None));
    }

    #[test]
    fn a_small_question_window_ends_with_its_agent() {
        let _why = br_testwhy::why!("review of 0934aa90: a question window left over from an earlier agent could be tied to the next agent as its main window and end it; it now ends with the agent that opened it");
        let tether = UiTether::new();
        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(tether.end_with_agent(&child));
        assert_eq!(0, tether.tracked(), "it is not the main window");
        assert!(child.try_wait().unwrap().is_none(), "it runs as long as the agent does");
        drop(tether);
        for _ in 0..100 {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        panic!("the window outlived its agent");
    }

    #[test]
    fn a_released_ui_ending_leaves_the_agent_running() {
        let _why = br_testwhy::why!("3a75662: releasing a tracked UI PID must keep the agent running when that old UI process exits");
        let tracked = AtomicU32::new(40);
        tracked.swap(0, Ordering::AcqRel);
        assert!(!ui_exit_ends_agent(&tracked, 40));
    }
}
