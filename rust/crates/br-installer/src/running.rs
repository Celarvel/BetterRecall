// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Closing a running BetterRecall instance for a specific data folder and install folder.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, InstallLayout, PipeNames, full_path};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_TIMEOUT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcessId, OpenEventW, OpenMutexW, OpenProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, TerminateProcess,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::InstallError;
use crate::ctx::{Ctx, to_wide_nul};
use crate::log::log_line;

const AGENT_QUIT_WAIT: Duration = Duration::from_secs(10);
const UI_QUIT_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const TERMINATE_WAIT_MS: u32 = 3000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub session: u32,
    pub image: Option<PathBuf>,
}

pub fn pick_processes_to_end(
    procs: &[ProcInfo],
    agent_pid: Option<u32>,
    install_dir: &Path,
    session: u32,
) -> Vec<u32> {
    let dir_prefix = normalized_dir_prefix(install_dir);

    let tree: Option<HashSet<u32>> = agent_pid.map(|root| {
        let mut set = HashSet::new();
        set.insert(root);
        loop {
            let mut added = false;
            for p in procs {
                if p.session == session && set.contains(&p.parent_pid) && set.insert(p.pid) {
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        set
    });

    procs
        .iter()
        .filter(|p| {
            if p.session != session {
                return false;
            }
            if let Some(ref set) = tree
                && !set.contains(&p.pid)
            {
                return false;
            }
            p.image
                .as_deref()
                .is_some_and(|img| path_is_under_prefix(img, &dir_prefix))
        })
        .map(|p| p.pid)
        .collect()
}

pub fn pick_ui_processes(procs: &[ProcInfo], install_dir: &Path, session: u32) -> Vec<u32> {
    let ui_exe = install_dir.join(InstallLayout::UI_EXE);
    let want = normalized_file(&ui_exe);
    procs
        .iter()
        .filter(|p| p.session == session)
        .filter(|p| {
            p.image
                .as_deref()
                .is_some_and(|img| normalized_file(img).eq_ignore_ascii_case(&want))
        })
        .map(|p| p.pid)
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Closed {
    pub agent: bool,
    pub ui_visible: bool,
}

pub fn close_running(ctx: &Ctx) -> Result<bool, InstallError> {
    close_running_report(ctx).map(|c| c.agent)
}

pub fn close_running_report(ctx: &Ctx) -> Result<Closed, InstallError> {
    let agent_pid = read_agent_pid(&ctx.home);
    // SAFETY: GetCurrentProcessId takes no arguments and returns the calling process ID.
    let my_pid = unsafe { GetCurrentProcessId() };
    let my_session = process_session_id(my_pid).unwrap_or(0);

    let ui_pids: Vec<u32> = pick_ui_processes(&snapshot_processes(), &ctx.install_dir, my_session)
        .into_iter()
        .filter(|&pid| pid != my_pid && !br_contracts::process_args::is_side_window(pid))
        .collect();
    let ui_visible = ui_pids.iter().any(|&pid| has_visible_window(pid));
    // SAFETY: OpenProcess takes plain integer flags and a pid, returning an owned handle wrapped in OwnedHandle.
    let ui_handles: Vec<OwnedHandle> = ui_pids
        .iter()
        .filter_map(|&pid| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok())
        .map(OwnedHandle)
        .collect();

    let agent_quit = PipeNames::agent_quit_event_for(&ctx.home);
    let agent_was_running = signal_named_event(&agent_quit);
    if agent_was_running {
        log_line(&ctx.home, "signaled agent quit event");
        let agent_mutex = PipeNames::agent_mutex_for(&ctx.home);
        wait_until_gone(AGENT_QUIT_WAIT, || named_mutex_exists(&agent_mutex));
    }

    let ui_quit = PipeNames::ui_quit_event_for(&ctx.home);
    if signal_named_event(&ui_quit) {
        log_line(&ctx.home, "signaled UI quit event");
        if ui_handles.is_empty() {
            wait_until_gone(UI_QUIT_WAIT, || named_event_exists(&ui_quit));
        } else {
            let all_exited = wait_all_exited(&ui_handles, UI_QUIT_WAIT);
            log_line(
                &ctx.home,
                if all_exited {
                    "UI exited"
                } else {
                    "UI did not exit in time"
                },
            );
        }
    }

    let procs = snapshot_processes();
    let mut targets = pick_processes_to_end(&procs, agent_pid, &ctx.install_dir, my_session);
    for pid in pick_ui_processes(&procs, &ctx.install_dir, my_session) {
        if !targets.contains(&pid) {
            targets.push(pid);
        }
    }

    for pid in targets {
        if pid == my_pid {
            continue;
        }
        terminate_pid(pid, &ctx.home);
    }

    Ok(Closed {
        agent: agent_was_running,
        ui_visible,
    })
}

pub(crate) fn end_all_in(dir: &Path, home: &Path) {
    // SAFETY: GetCurrentProcessId takes no arguments and returns the calling process ID.
    let my_pid = unsafe { GetCurrentProcessId() };
    let my_session = process_session_id(my_pid).unwrap_or(0);
    for pid in pick_processes_to_end(&snapshot_processes(), None, dir, my_session) {
        if pid != my_pid {
            terminate_pid(pid, home);
        }
    }
}

fn wait_all_exited(handles: &[OwnedHandle], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    for h in handles {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: h.0 is a valid owned process handle opened with PROCESS_SYNCHRONIZE.
        if unsafe { WaitForSingleObject(h.0, ms) } == WAIT_TIMEOUT {
            return false;
        }
    }
    true
}

fn has_visible_window(pid: u32) -> bool {
    struct Search {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam points to the stack-allocated Search in has_visible_window, live and exclusively accessed for the synchronous EnumWindows call.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut owner = 0u32;
        // SAFETY: hwnd is a top-level window handle passed by EnumWindows and owner is a valid out-pointer.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
        }
        // SAFETY: hwnd is a valid window handle passed by EnumWindows.
        if owner == search.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: false };
    // SAFETY: EnumWindows invokes each synchronously on this thread while search stays alive on the stack.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

fn normalized_file(path: &Path) -> String {
    let full = full_path(path).unwrap_or_else(|_| path.to_path_buf());
    full.to_string_lossy().replace('/', "\\")
}

pub fn running_images() -> Vec<PathBuf> {
    snapshot_processes().into_iter().filter_map(|p| p.image).collect()
}

pub fn any_image_under(images: &[PathBuf], dir: &Path) -> bool {
    let prefix = normalized_dir_prefix(dir);
    images.iter().any(|img| path_is_under_prefix(img, &prefix))
}

pub fn agent_running(ctx: &Ctx) -> bool {
    named_mutex_exists(&PipeNames::agent_mutex_for(&ctx.home))
}

pub(crate) fn normalized_dir_prefix(dir: &Path) -> String {
    let full = full_path(dir).unwrap_or_else(|_| dir.to_path_buf());
    let s = full.to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    format!("{trimmed}\\")
}

pub(crate) fn path_is_under_prefix(path: &Path, dir_prefix: &str) -> bool {
    let full = full_path(path).unwrap_or_else(|_| path.to_path_buf());
    let s = full.to_string_lossy().replace('/', "\\");
    s.len() > dir_prefix.len()
        && s.is_char_boundary(dir_prefix.len())
        && s[..dir_prefix.len()].eq_ignore_ascii_case(dir_prefix)
}

fn read_agent_pid(home: &Path) -> Option<u32> {
    let text = fs::read_to_string(DataPaths::agent_pid_file(home)).ok()?;
    text.trim().parse::<u32>().ok()
}

fn signal_named_event(name: &str) -> bool {
    let wide = to_wide_nul(name);
    // SAFETY: wide is a NUL-terminated UTF-16 event name alive across the call.
    let Ok(handle) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) })
    else {
        return false;
    };
    let _guard = OwnedHandle(handle);
    // SAFETY: handle is an open event handle with EVENT_MODIFY_STATE, kept alive by _guard.
    unsafe { SetEvent(handle) }.is_ok()
}

fn named_event_exists(name: &str) -> bool {
    let wide = to_wide_nul(name);
    // SAFETY: wide is a NUL-terminated UTF-16 event name alive across the call.
    unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(wide.as_ptr())) }
        .map(OwnedHandle)
        .is_ok()
}

fn named_mutex_exists(name: &str) -> bool {
    let wide = to_wide_nul(name);
    // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive across the call.
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(wide.as_ptr())) }
        .map(OwnedHandle)
        .is_ok()
}

fn wait_until_gone<F: Fn() -> bool>(timeout: Duration, still_present: F) {
    let deadline = Instant::now() + timeout;
    while still_present() {
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn process_session_id(pid: u32) -> Option<u32> {
    let mut session = 0u32;
    // SAFETY: session is a valid stack out-pointer for ProcessIdToSessionId.
    unsafe { ProcessIdToSessionId(pid, &mut session) }
        .ok()
        .map(|()| session)
}

fn snapshot_processes() -> Vec<ProcInfo> {
    // SAFETY: TH32CS_SNAPPROCESS with pid 0 takes no pointers and returns an owned snapshot handle.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let _guard = OwnedHandle(snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut out = Vec::new();
    // SAFETY: snap is an open snapshot handle under _guard and entry.dwSize matches sizeof(PROCESSENTRY32W).
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return out;
    }
    loop {
        let pid = entry.th32ProcessID;
        let parent_pid = entry.th32ParentProcessID;
        if let Some(session) = process_session_id(pid) {
            let image = query_process_image(pid);
            out.push(ProcInfo {
                pid,
                parent_pid,
                session,
                image,
            });
        }
        // SAFETY: snap is an open snapshot handle under _guard and entry is initialized with dwSize.
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
    out
}

fn query_process_image(pid: u32) -> Option<PathBuf> {
    // SAFETY: OpenProcess takes plain integer flags and a pid, returning an owned handle closed by _guard.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = OwnedHandle(handle);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: handle is open with PROCESS_QUERY_LIMITED_INFORMATION and buf has len writable UTF-16 units.
    unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .ok()?;
    Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

fn terminate_pid(pid: u32, home: &Path) {
    // SAFETY: OpenProcess takes plain integer flags and a pid, returning an owned handle closed by _guard.
    let Ok(handle) =
        (unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) })
    else {
        return;
    };
    let _guard = OwnedHandle(handle);
    log_line(home, &format!("terminating remaining process pid={pid}"));
    // SAFETY: handle is an open process handle with PROCESS_TERMINATE under _guard.
    let ended = unsafe { TerminateProcess(handle, 1) };
    // SAFETY: handle was also opened with PROCESS_SYNCHRONIZE and remains alive under _guard. A process that is ending already refuses TerminateProcess, so the wait does not depend on its result.
    if unsafe { WaitForSingleObject(handle, TERMINATE_WAIT_MS) } == WAIT_TIMEOUT {
        log_line(home, &format!("process pid={pid} is still there: {ended:?}"));
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is an owned Win32 handle checked non-invalid above and closed once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}
