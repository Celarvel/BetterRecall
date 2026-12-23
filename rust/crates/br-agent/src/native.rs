// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Win32 helpers shared across host, guardrails, scheduling, security, and worker modules.

use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSQuerySessionInformationW,
    WTSSessionInfoEx,
};
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetProcessTimes, GetThreadTimes,
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST,
};
use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW,
    SM_CMONITORS,
};
use windows::core::PWSTR;

pub fn attached_monitors() -> Vec<i32> {
    // SAFETY: GetSystemMetrics takes a plain integer index and has no pointer preconditions.
    (0..unsafe { GetSystemMetrics(SM_CMONITORS) }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub const fn from_win32(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

pub const MASK_EVERYTHING: Rect = Rect::new(i32::MIN / 4, i32::MIN / 4, i32::MAX / 4, i32::MAX / 4);

pub const WTS_ACTIVE: i32 = 0;
pub const WTS_SESSIONSTATE_LOCK: i32 = 0;
pub const WTS_SESSIONSTATE_UNLOCK: i32 = 1;

pub const WTS_CONSOLE_CONNECT: i32 = 1;
pub const WTS_CONSOLE_DISCONNECT: i32 = 2;
pub const WTS_REMOTE_CONNECT: i32 = 3;
pub const WTS_REMOTE_DISCONNECT: i32 = 4;
pub const WTS_SESSION_LOGON: i32 = 5;
pub const WTS_SESSION_LOGOFF: i32 = 6;
pub const WTS_SESSION_LOCK: i32 = 7;
pub const WTS_SESSION_UNLOCK: i32 = 8;

pub fn tick_count64() -> i64 {
    // SAFETY: GetTickCount64 takes no arguments and has no preconditions.
    unsafe { GetTickCount64() as i64 }
}

pub fn liveness_now_ms() -> i64 {
    let mut t = 0u64;
    // SAFETY: `t` is a valid stack out-pointer for QueryUnbiasedInterruptTime.
    unsafe {
        let _ = QueryUnbiasedInterruptTime(&mut t);
    }
    (t / 10_000) as i64
}

pub fn current_process_id() -> u32 {
    // SAFETY: GetCurrentProcessId takes no arguments and has no preconditions.
    unsafe { GetCurrentProcessId() }
}

pub fn qpc() -> i64 {
    let mut v = 0i64;
    // SAFETY: `v` is a valid stack out-pointer for QueryPerformanceCounter.
    unsafe {
        let _ = QueryPerformanceCounter(&mut v);
    }
    v
}

pub fn qpc_frequency() -> i64 {
    let mut f = 0i64;
    // SAFETY: `f` is a valid stack out-pointer for QueryPerformanceFrequency.
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    f.max(1)
}

pub fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn process_cpu_ms() -> f64 {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: GetCurrentProcess() returns a valid pseudo-handle and all four FILETIME out-pointers are valid on the stack.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok.is_ok() {
        (filetime_to_u64(kernel) + filetime_to_u64(user)) as f64 / 10_000.0
    } else {
        0.0
    }
}

pub fn process_cpu_ms_by_pid(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }
    // SAFETY: OpenProcess takes plain scalar arguments and returns an owned process handle on Ok.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and all out-pointers are valid on the stack.
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    // SAFETY: `handle` is owned by this function and closed once here.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_ok() {
        Some((filetime_to_u64(kernel) + filetime_to_u64(user)) as f64 / 10_000.0)
    } else {
        None
    }
}

pub fn process_memory_mb() -> (i64, i64) {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX` is a layout-compatible extension of `PROCESS_MEMORY_COUNTERS` with `cb` set to its full size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut pmc).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if ok.is_ok() {
        (
            (pmc.WorkingSetSize / 1_048_576) as i64,
            (pmc.PrivateUsage / 1_048_576) as i64,
        )
    } else {
        (0, 0)
    }
}

pub fn foreground_window() -> isize {
    // SAFETY: GetForegroundWindow takes no arguments and has no preconditions.
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn logical_processor_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

pub fn set_current_thread_below_normal() {
    // SAFETY: GetCurrentThread() returns the valid pseudo-handle for the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

pub fn set_current_thread_lowest() {
    // SAFETY: GetCurrentThread() returns the valid pseudo-handle for the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

pub fn current_thread_cpu_ms() -> f64 {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: GetCurrentThread() returns a valid pseudo-handle and all four FILETIME out-pointers are valid on the stack.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok.is_ok() {
        (filetime_to_u64(kernel) + filetime_to_u64(user)) as f64 / 10_000.0
    } else {
        0.0
    }
}

pub fn last_input_and_idle_ms() -> Option<(u32, u32)> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info.cbSize` is initialized to `size_of::<LASTINPUTINFO>()`.
    if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        // SAFETY: GetTickCount takes no arguments and has no preconditions.
        let now = unsafe { GetTickCount() };
        Some((info.dwTime, now.wrapping_sub(info.dwTime)))
    } else {
        None
    }
}

pub fn idle_milliseconds() -> i64 {
    last_input_and_idle_ms().map_or(0, |(_, idle)| idle as i64)
}

pub fn session_locked_now() -> Option<bool> {
    let mut buf = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: `buf` and `bytes` are valid stack out-pointers; WTS allocates `buf` on success.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
    };
    if ok.is_err() || buf.0.is_null() {
        return None;
    }
    // SAFETY: `buf.0` is a non-null WTS-allocated buffer of `bytes` bytes (at least 8-byte aligned); `bytes >= 20` covers `WTSINFOEXW` Level (0), SessionState (12), and SessionFlags (16).
    let result = unsafe {
        let ptr = buf.0.cast::<u8>();
        if (bytes as usize) < 20 || *(ptr.cast::<i32>()) != 1 {
            None
        } else {
            let state = *(ptr.add(12).cast::<i32>());
            let flags = *(ptr.add(16).cast::<i32>());
            session_locked(state, flags)
        }
    };
    // SAFETY: `buf.0` was allocated by WTSQuerySessionInformationW and is freed once here.
    unsafe {
        WTSFreeMemory(buf.0.cast::<c_void>());
    }
    result
}

pub fn session_locked(state: i32, flags: i32) -> Option<bool> {
    if state != WTS_ACTIVE {
        return Some(true);
    }
    match flags {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

pub fn get_window_text(hwnd: isize) -> String {
    let h = HWND(hwnd as *mut c_void);
    // SAFETY: GetWindowTextLengthW validates `h` internally.
    let len = unsafe { GetWindowTextLengthW(h) };
    if len <= 0 {
        return String::new();
    }
    let len = (len as usize).min(1024);
    let mut buf = vec![0u16; len + 1];
    // SAFETY: `buf` is a writable UTF-16 slice sized for `len + 1` code units.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        OsString::from_wide(&buf[..n as usize])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn get_class_name(hwnd: isize) -> String {
    let h = HWND(hwnd as *mut c_void);
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a writable 256-element UTF-16 slice and GetClassNameW validates `h`.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        OsString::from_wide(&buf[..n as usize])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn get_process_image_path_and_creation(pid: u32) -> Option<(String, Option<u64>)> {
    if pid == 0 {
        return None;
    }
    // SAFETY: OpenProcess takes plain scalar arguments and returns an owned handle on Ok.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `h` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and all out-pointers are valid on the stack.
    let creation_time = if unsafe {
        GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user)
    }
    .is_ok()
    {
        Some(filetime_to_u64(creation))
    } else {
        None
    };
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: `h` is open and `buf` is writable for `size` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size)
    };
    // SAFETY: `h` is owned by this function and closed once here.
    unsafe {
        let _ = CloseHandle(h);
    }
    if ok.is_ok() && size > 0 {
        Some((
            OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .into_owned(),
            creation_time,
        ))
    } else {
        None
    }
}

pub fn get_process_creation_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    // SAFETY: OpenProcess takes plain scalar arguments and returns an owned handle on Ok.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `h` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and all out-pointers are valid on the stack.
    let ok = unsafe { GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) };
    // SAFETY: `h` is owned by this function and closed once here.
    unsafe {
        let _ = CloseHandle(h);
    }
    ok.ok().map(|_| filetime_to_u64(creation))
}

pub fn get_process_image_path(pid: u32) -> Option<String> {
    get_process_image_path_and_creation(pid).map(|(p, _)| p)
}

pub fn is_cloaked(hwnd: isize) -> bool {
    let h = HWND(hwnd as *mut c_void);
    let mut cloaked: i32 = 0;
    // SAFETY: `cloaked` is a valid stack `i32` matching `size_of::<i32>()` for DWMWA_CLOAKED.
    let hr = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    hr.is_ok() && cloaked != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadCpu {
    pub tid: u32,
    pub name: String,
    pub cpu_100ns: u64,
}

pub fn own_thread_cpu() -> Vec<ThreadCpu> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{
        GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: GetCurrentProcessId has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: TH32CS_SNAPTHREAD snapshots all threads; pid 0 is ignored for thread snapshots.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is an owned snapshot handle and `entry.dwSize` is initialized to `size_of::<THREADENTRY32>()`.
    let mut more = unsafe { Thread32First(snap, &mut entry) }.is_ok();
    while more {
        if entry.th32OwnerProcessID == pid {
            let tid = entry.th32ThreadID;
            // SAFETY: OpenThread takes plain access flags and a thread id; the handle is closed below.
            if let Ok(h) = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid) } {
                let mut c = FILETIME::default();
                let mut e = FILETIME::default();
                let mut k = FILETIME::default();
                let mut u = FILETIME::default();
                // SAFETY: h is a live thread handle and all four FILETIME out-pointers are valid on the stack.
                let cpu = if unsafe { GetThreadTimes(h, &mut c, &mut e, &mut k, &mut u) }.is_ok() {
                    filetime_to_u64(k) + filetime_to_u64(u)
                } else {
                    0
                };
                // SAFETY: h is a live thread handle; the returned PWSTR is freed with LocalFree below.
                let name = match unsafe { GetThreadDescription(h) } {
                    Ok(p) if !p.is_null() => {
                        // SAFETY: p is a NUL-terminated UTF-16 string owned by us until LocalFree.
                        let n = unsafe { p.to_string() }.unwrap_or_default();
                        // SAFETY: p was allocated by GetThreadDescription via LocalAlloc and is freed once here.
                        unsafe {
                            let _ = LocalFree(Some(HLOCAL(p.0 as *mut c_void)));
                        }
                        n
                    }
                    _ => String::new(),
                };
                // SAFETY: h was returned by OpenThread and is closed once here.
                unsafe {
                    let _ = CloseHandle(h);
                }
                out.push(ThreadCpu { tid, name, cpu_100ns: cpu });
            }
        }
        // SAFETY: `snap` is live and `entry` was initialized by Thread32First/Thread32Next.
        more = unsafe { Thread32Next(snap, &mut entry) }.is_ok();
    }
    // SAFETY: snap was returned by CreateToolhelp32Snapshot and is closed once here.
    unsafe {
        let _ = CloseHandle(snap);
    }
    out
}

pub fn thread_cpu_log_line(
    prev: &[ThreadCpu],
    cur: &[ThreadCpu],
    wall_s: f64,
    top: usize,
) -> Option<String> {
    let mut by_name: std::collections::BTreeMap<String, (u64, usize)> = Default::default();
    let mut total = 0u64;
    for t in cur {
        let before = prev.iter().find(|p| p.tid == t.tid).map_or(0, |p| p.cpu_100ns);
        let d = t.cpu_100ns.saturating_sub(before);
        total += d;
        let key = if t.name.is_empty() { "unnamed".to_string() } else { t.name.clone() };
        let e = by_name.entry(key).or_default();
        e.0 += d;
        e.1 += 1;
    }
    if total == 0 || wall_s <= 0.0 {
        return None;
    }
    let mut rows: Vec<(String, u64, usize)> = by_name.into_iter().map(|(n, (d, c))| (n, d, c)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let pct = |d: u64| d as f64 / 10_000_000.0 / wall_s * 100.0;
    let mut parts: Vec<String> = rows
        .iter()
        .take(top)
        .map(|(n, d, c)| {
            if *c > 1 {
                format!("{n} x{c} {:.1}%", pct(*d))
            } else {
                format!("{n} {:.1}%", pct(*d))
            }
        })
        .collect();
    let rest: u64 = rows.iter().skip(top).map(|r| r.1).sum();
    if rest > 0 {
        parts.push(format!("other {:.1}%", pct(rest)));
    }
    Some(format!(
        "agent threads (10 min, % of one core): total {:.1}%; {}",
        pct(total),
        parts.join(", ")
    ))
}

pub fn list_processes() -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for_each_process(|e, name| out.push((e.th32ProcessID, name)));
    out
}

pub fn process_parents() -> HashMap<u32, (u32, String)> {
    let mut out = HashMap::new();
    for_each_process(|e, name| {
        out.insert(e.th32ProcessID, (e.th32ParentProcessID, name));
    });
    out
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, len: u32, used: *mut u32) -> i32;
}

pub fn list_pids_with_start() -> Option<Vec<(u32, i64)>> {
    const BASIC_PROCESS_INFORMATION: i32 = 252;
    const PROCESS_INFORMATION: i32 = 5;
    static BASIC_WORKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    // LOCK: the two classes give different start values, so once the first one has worked a failed read is no list, never a list of the other kind.
    if let Ok(list) = process_table(BASIC_PROCESS_INFORMATION, 1, 3) {
        BASIC_WORKS.store(true, std::sync::atomic::Ordering::Relaxed);
        return Some(list);
    }
    if BASIC_WORKS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    process_table(PROCESS_INFORMATION, 10, 4).ok()
}

fn process_table(class: i32, pid_at: usize, start_at: usize) -> Result<Vec<(u32, i64)>, i32> {
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    static LAST_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(64 * 1024);
    let mut buf = Vec::<u64>::new();
    for _ in 0..8 {
        buf.resize(LAST_LEN.load(std::sync::atomic::Ordering::Relaxed), 0);
        let mut used = 0u32;
        // SAFETY: `buf` is 8-byte aligned and writable for the length passed, `used` is a valid out-pointer.
        let status = unsafe {
            NtQuerySystemInformation(class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut used)
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            LAST_LEN.store((used as usize / 8).max(buf.len()) + 8 * 1024, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        if status < 0 {
            return Err(status);
        }
        let mut out = Vec::with_capacity(512);
        let mut at = 0usize;
        loop {
            let Some(entry) = buf.get(at..).filter(|e| e.len() > pid_at.max(start_at)) else {
                return Err(STATUS_INFO_LENGTH_MISMATCH);
            };
            out.push((entry[pid_at] as u32, entry[start_at] as i64));
            let next = (entry[0] & 0xFFFF_FFFF) as usize;
            if next == 0 {
                return Ok(out);
            }
            at += next / 8;
        }
    }
    Err(STATUS_INFO_LENGTH_MISMATCH)
}

fn for_each_process(mut visit: impl FnMut(&PROCESSENTRY32W, String)) {
    // SAFETY: TH32CS_SNAPPROCESS takes a valid process snapshot with pid 0 ignored.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is an owned snapshot handle and `entry.dwSize` is initialized to `size_of::<PROCESSENTRY32W>()`.
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..len])
                .to_string_lossy()
                .into_owned();
            visit(&entry, name);
            // SAFETY: `snap` is live and `entry` was initialized by Process32FirstW/Process32NextW.
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: `snap` is owned by this function and closed once here.
    unsafe {
        let _ = CloseHandle(snap);
    }
}

pub fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
