// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Process helpers by pid (`ProcessTree.cs`), plus the named quit event and mutex the tests use.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use br_contracts::PipeNames;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows::core::PCWSTR;

#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_name: String,
}

fn snapshot() -> Vec<ProcEntry> {
    let mut list = Vec::new();
    // SAFETY: TH32CS_SNAPPROCESS with pid 0 takes no pointers and returns a new owned snapshot handle.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return list;
    };
    let mut pe = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: snap is a valid Toolhelp snapshot handle and pe.dwSize matches sizeof(PROCESSENTRY32W).
    if unsafe { Process32FirstW(snap, &mut pe) }.is_ok() {
        loop {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            list.push(ProcEntry {
                pid: pe.th32ProcessID,
                parent_pid: pe.th32ParentProcessID,
                exe_name: String::from_utf16_lossy(&pe.szExeFile[..len]),
            });
            // SAFETY: snap is a valid Toolhelp snapshot handle and pe is initialized with dwSize.
            if unsafe { Process32NextW(snap, &mut pe) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: snap is an owned snapshot handle from CreateToolhelp32Snapshot and is not used again.
    unsafe {
        let _ = CloseHandle(snap);
    }
    list
}

pub fn direct_children(parent_pid: u32) -> Vec<ProcEntry> {
    snapshot().into_iter().filter(|e| e.parent_pid == parent_pid).collect()
}

pub fn descendant_pids(root_pid: u32) -> Vec<u32> {
    let mut by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for e in snapshot() {
        by_parent.entry(e.parent_pid).or_default().push(e.pid);
    }
    let mut result = Vec::new();
    let mut seen = HashSet::from([root_pid]);
    let mut queue = VecDeque::from([root_pid]);
    while let Some(cur) = queue.pop_front() {
        for &k in by_parent.get(&cur).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(k) {
                result.push(k);
                queue.push_back(k);
            }
        }
    }
    result
}

pub fn wait_for_exit_by_pid(pid: u32, timeout_ms: u32) -> bool {
    // SAFETY: OpenProcess takes plain integer flags and a pid and returns a new owned handle on success.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return true;
    };
    // SAFETY: h is a valid process handle opened with PROCESS_SYNCHRONIZE above.
    let exited = unsafe { WaitForSingleObject(h, timeout_ms) } == WAIT_OBJECT_0;
    // SAFETY: h is an owned process handle from OpenProcess and is not used after closing.
    unsafe {
        let _ = CloseHandle(h);
    }
    exited
}

pub fn is_alive(pid: u32) -> bool {
    !wait_for_exit_by_pid(pid, 0)
}

pub fn kill_pid(pid: u32) {
    // SAFETY: OpenProcess takes plain integer flags and a pid and returns a new owned handle on success.
    if let Ok(h) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
        // SAFETY: h is an owned process handle opened with PROCESS_TERMINATE and closed once here.
        unsafe {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn signal_quit_event(home: &Path) -> bool {
    let name = wide(&PipeNames::agent_quit_event_for(home));
    // SAFETY: name is a NUL-terminated UTF-16 event name alive for the duration of the call.
    let Ok(h) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) }) else {
        return false;
    };
    // SAFETY: h is a valid event handle opened with EVENT_MODIFY_STATE above.
    let ok = unsafe { SetEvent(h) }.is_ok();
    // SAFETY: h is an owned event handle from OpenEventW and is not used after closing.
    unsafe {
        let _ = CloseHandle(h);
    }
    ok
}

pub struct NamedMutex {
    handle: HANDLE,
    pub created_new: bool,
}

impl NamedMutex {
    pub fn create(name: &str) -> Self {
        let w = wide(name);
        // SAFETY: w is a NUL-terminated UTF-16 mutex name alive for the duration of the call.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) }.expect("create named mutex");
        // SAFETY: GetLastError reads thread-local Win32 error state set by CreateMutexW immediately above.
        let created_new = unsafe { GetLastError() } != ERROR_ALREADY_EXISTS;
        Self { handle, created_new }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        // SAFETY: self.handle is an owned mutex handle from CreateMutexW, closed once on drop.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
