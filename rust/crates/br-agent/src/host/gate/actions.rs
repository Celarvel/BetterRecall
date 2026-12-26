// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Outbound action execution (PowerShell, programs in Job objects, file writes, HTTP, rate limit).

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree, SetHandleInformation,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{
    DuplicateTokenEx, GetLengthSid, PSID, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES, SecurityImpersonation,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, TokenPrimary,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR, w};

use super::model::{
    DEFAULT_ACTION_TIMEOUT_MS, HttpMethod, MAX_ACTION_TIMEOUT_MS, MAX_PROGRAM_OUTPUT, MAX_PROGRAM_STDIN,
    extract_http_host, is_local_host,
};

const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_HTTP_BODY_BYTES: u64 = 60 * 1024;
const HTTP_RESULT_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "location",
    "etag",
    "last-modified",
    "retry-after",
];
const JOB_MEMORY_LIMIT_BYTES: usize = 1024 * 1024 * 1024;
const JOB_ACTIVE_PROCESS_LIMIT: u32 = 16;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const SE_GROUP_INTEGRITY: u32 = 0x0000_0020;

#[derive(Debug, Clone)]
pub struct GateConfig {
    pub write_folders: Vec<PathBuf>,
    pub allow_hosts: Vec<String>,
    pub http_out: bool,
    pub webhooks_out: bool,
    pub home_assistant: bool,
    pub home_assistant_url: String,
    pub data_home: PathBuf,
    pub protect_system: bool,
    pub screenshots_out: bool,
}

pub(crate) struct RateLimiter {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(actions_per_minute: u32) -> Self {
        let cap = f64::from(actions_per_minute.max(1));
        Self {
            capacity: cap,
            tokens: cap,
            refill_per_sec: cap / 60.0,
            last: Instant::now(),
        }
    }

    pub fn set_limit(&mut self, actions_per_minute: u32) {
        self.refill();
        let cap = f64::from(actions_per_minute.max(1));
        self.capacity = cap;
        self.refill_per_sec = cap / 60.0;
        if self.tokens > self.capacity {
            self.tokens = self.capacity;
        }
    }

    pub fn try_take(&mut self) -> bool {
        self.refill();
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
    }
}

pub(crate) fn run_powershell(
    file: Option<&str>,
    command: Option<&str>,
    args: &[String],
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    let data_home = cfg.data_home.as_path();
    let low_integrity = cfg.protect_system;
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let exe = sys_root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut full_args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
    ];
    let mut temp_script: Option<PathBuf> = None;
    if let Some(f) = file {
        full_args.push("-File".to_string());
        full_args.push(f.to_string());
    } else if let Some(c) = command {
        let dir = data_home.join("gate").join("run");
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create script folder: {e}"))?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("cmd-{}-{nonce}.ps1", std::process::id()));
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(c.as_bytes());
        std::fs::write(&path, bytes).map_err(|e| format!("cannot write script: {e}"))?;
        full_args.push("-File".to_string());
        full_args.push(path.to_string_lossy().into_owned());
        temp_script = Some(path);
    } else {
        return Err("powershell requires file or command".to_string());
    }
    full_args.extend(args.iter().cloned());
    let result = run_program_outbound(
        &exe.to_string_lossy(),
        &full_args,
        &ProgramIo::default(),
        timeout_ms,
        low_integrity,
        cancel,
        shutdown,
    );
    if let Some(path) = temp_script {
        let _ = std::fs::remove_file(path);
    }
    result
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProgramIo {
    pub capture: bool,
    pub stdin: Option<String>,
    pub detach: bool,
}

const MAX_OUTPUT_JSON_DEPTH: usize = 16;

#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
// SAFETY: a kernel handle value is process-wide; ownership moves to exactly one thread, which closes it.
unsafe impl Send for SendHandle {}

struct ChildStdio {
    child_in: HANDLE,
    child_out: HANDLE,
    child_err: HANDLE,
    stdin_w: Option<std::fs::File>,
    stdout_r: Option<std::fs::File>,
    stderr_r: Option<std::fs::File>,
}

impl ChildStdio {
    fn none() -> Self {
        Self {
            child_in: HANDLE::default(),
            child_out: HANDLE::default(),
            child_err: HANDLE::default(),
            stdin_w: None,
            stdout_r: None,
            stderr_r: None,
        }
    }

    fn wanted(io: &ProgramIo) -> bool {
        io.capture || io.stdin.is_some()
    }

    fn build(io: &ProgramIo) -> Result<Self, String> {
        let mut s = Self::none();
        if io.stdin.is_some() {
            let (child, parent) = make_pipe(true).inspect_err(|_| s.close_child())?;
            s.child_in = child;
            s.stdin_w = Some(parent);
        }
        if io.capture {
            let (child, parent) = make_pipe(false).inspect_err(|_| s.close_child())?;
            s.child_out = child;
            s.stdout_r = Some(parent);
            let (child, parent) = make_pipe(false).inspect_err(|_| s.close_child())?;
            s.child_err = child;
            s.stderr_r = Some(parent);
        }
        Ok(s)
    }

    fn child_handles(&self) -> Vec<HANDLE> {
        [self.child_in, self.child_out, self.child_err]
            .into_iter()
            .filter(|h| !h.is_invalid())
            .collect()
    }

    fn close_child(&mut self) {
        for h in [&mut self.child_in, &mut self.child_out, &mut self.child_err] {
            if !h.is_invalid() {
                close_handle(*h);
                *h = HANDLE::default();
            }
        }
    }
}

fn make_pipe(child_reads: bool) -> Result<(HANDLE, std::fs::File), String> {
    use std::os::windows::io::FromRawHandle;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let mut r = HANDLE::default();
    let mut w = HANDLE::default();
    // SAFETY: r and w are valid out-pointers; sa lives across the call.
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 0) }.map_err(|e| format!("CreatePipe failed: {e}"))?;
    let (child, parent) = if child_reads { (r, w) } else { (w, r) };
    // SAFETY: parent is a valid pipe handle just created; clearing inherit keeps it out of the child.
    if let Err(e) = unsafe { SetHandleInformation(parent, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) } {
        close_handle(child);
        close_handle(parent);
        return Err(format!("SetHandleInformation failed: {e}"));
    }
    // SAFETY: parent is an owned pipe handle; the File takes sole ownership and closes it on drop.
    let file = unsafe { std::fs::File::from_raw_handle(parent.0) };
    Ok((child, file))
}

fn spawn_reader(f: Option<std::fs::File>) -> Option<std::thread::JoinHandle<(Vec<u8>, bool)>> {
    let mut f = f?;
    std::thread::Builder::new()
        .name("gate-program-out".into())
        .spawn(move || {
            let mut kept = Vec::new();
            let mut cut = false;
            let mut buf = [0u8; 8192];
            loop {
                match f.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let room = MAX_PROGRAM_OUTPUT.saturating_sub(kept.len());
                        if n > room {
                            cut = true;
                        }
                        kept.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
            }
            (kept, cut)
        })
        .ok()
}

fn spawn_writer(f: Option<std::fs::File>, text: Option<String>) {
    let (Some(mut f), Some(text)) = (f, text) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("gate-program-in".into())
        .spawn(move || {
            let _ = f.write_all(text.as_bytes());
        });
}

fn output_text(r: Option<std::thread::JoinHandle<(Vec<u8>, bool)>>) -> (String, bool) {
    let Some((bytes, cut)) = r.and_then(|h| h.join().ok()) else {
        return (String::new(), false);
    };
    let mut s = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        s.push_str("\n[output cut at 60 KB]");
    }
    (s, cut)
}

fn json_depth_ok(v: &Value, depth: usize) -> bool {
    if depth > MAX_OUTPUT_JSON_DEPTH {
        return false;
    }
    match v {
        Value::Array(a) => a.iter().all(|x| json_depth_ok(x, depth + 1)),
        Value::Object(o) => o.values().all(|x| json_depth_ok(x, depth + 1)),
        _ => true,
    }
}

pub(crate) fn parse_untrusted_json(text: &str) -> Value {
    match serde_json::from_str::<Value>(text.trim()) {
        Ok(v) if json_depth_ok(&v, 1) => v,
        _ => Value::Null,
    }
}

struct AttrList(Vec<usize>);

impl AttrList {
    fn with_handles(handles: &[HANDLE]) -> Result<Self, String> {
        let mut size = 0usize;
        // SAFETY: size query with a null list; the call fails with ERROR_INSUFFICIENT_BUFFER and fills size.
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(std::mem::size_of::<usize>()) + 1];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        // SAFETY: buf is pointer-aligned and at least size bytes.
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }
            .map_err(|e| format!("InitializeProcThreadAttributeList failed: {e}"))?;
        let me = Self(buf);
        // SAFETY: list was initialized above; handles outlives CreateProcess because the caller keeps it alive.
        unsafe {
            UpdateProcThreadAttribute(
                me.list(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                std::mem::size_of_val(handles),
                None,
                None,
            )
        }
        .map_err(|e| format!("UpdateProcThreadAttribute failed: {e}"))?;
        Ok(me)
    }

    fn list(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_ptr() as *mut c_void)
    }
}

impl Drop for AttrList {
    fn drop(&mut self) {
        // SAFETY: the list was initialized in with_handles and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

fn watch_detached(job: HANDLE, process: HANDLE, timeout: Duration, shutdown: Arc<AtomicBool>) {
    let (job_s, process_s) = (SendHandle(job), SendHandle(process));
    let spawned = std::thread::Builder::new()
        .name("gate-program-detached".into())
        .spawn(move || {
            let (job, process) = (job_s, process_s);
            let started = Instant::now();
            while started.elapsed() < timeout && !shutdown.load(Ordering::Acquire) {
                // SAFETY: process.0 is a live process handle owned by this thread.
                if unsafe { WaitForSingleObject(process.0, 200) } != WAIT_TIMEOUT {
                    break;
                }
            }
            close_handle(process.0);
            close_handle(job.0);
        });
    if spawned.is_err() {
        close_handle(process);
        close_handle(job);
    }
}

pub(crate) fn run_program_outbound(
    exe_path: &str,
    args: &[String],
    io: &ProgramIo,
    timeout_ms: Option<u64>,
    low_integrity: bool,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    if !Path::new(exe_path).is_absolute() {
        return Err("program path must be absolute".to_string());
    }
    if super::model::is_batch_file(exe_path) {
        return Err(super::model::ERR_BATCH_PROGRAM.to_string());
    }
    if io.capture && io.detach {
        return Err("program: capture needs wait = true".to_string());
    }
    if io.stdin.as_ref().is_some_and(|s| s.len() > MAX_PROGRAM_STDIN) {
        return Err("stdin is longer than 60 KB".to_string());
    }
    let timeout = Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(1_000, MAX_ACTION_TIMEOUT_MS),
    );
    let app_w = to_wide_z(exe_path);
    let mut cmdline = quote_win_arg(exe_path);
    for a in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_win_arg(a));
    }
    let mut cmd_w = to_wide_z(&cmdline);
    let env_w = build_filtered_env_block(low_integrity);

    let mut stdio = if ChildStdio::wanted(io) {
        ChildStdio::build(io)?
    } else {
        ChildStdio::none()
    };
    let inherit = stdio.child_handles();
    let attrs = if inherit.is_empty() {
        None
    } else {
        match AttrList::with_handles(&inherit) {
            Ok(a) => Some(a),
            Err(e) => {
                stdio.close_child();
                return Err(e);
            }
        }
    };

    let low_token = if low_integrity {
        match low_integrity_token() {
            Ok(t) => Some(t),
            Err(e) => {
                stdio.close_child();
                return Err(e);
            }
        }
    } else {
        None
    };

    let job = match create_restricted_job() {
        Ok(j) => j,
        Err(e) => {
            if let Some(t) = low_token {
                close_handle(t);
            }
            stdio.close_child();
            return Err(e);
        }
    };
    let mut si = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        },
        lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST::default(),
    };
    let mut flags = CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;
    if let Some(a) = &attrs {
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdio.child_in;
        si.StartupInfo.hStdOutput = stdio.child_out;
        si.StartupInfo.hStdError = stdio.child_err;
        si.lpAttributeList = a.list();
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }
    let inherit_handles = attrs.is_some();
    let mut pi = PROCESS_INFORMATION::default();

    let created = match low_token {
        // SAFETY: token is a primary Low-integrity copy of this process's own token; app_w, cmd_w and env_w are NUL-terminated UTF-16 buffers alive across the call; inheritance is limited to the attribute handle list, which lives across the call; si.cb matches the struct passed.
        Some(token) => unsafe {
            let r = CreateProcessAsUserW(
                Some(token),
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                inherit_handles,
                flags,
                Some(env_w.as_ptr().cast::<c_void>()),
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            );
            close_handle(token);
            r
        },
        // SAFETY: app_w, cmd_w, and env_w are NUL-terminated UTF-16 buffers alive across CreateProcessW; inheritance is limited to the attribute handle list, which lives across the call; si.cb matches the struct passed.
        None => unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                inherit_handles,
                flags,
                Some(env_w.as_ptr().cast::<c_void>()),
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            )
        },
    };
    drop(attrs);
    stdio.close_child();
    if let Err(e) = created {
        close_handle(job);
        return Err(format!("CreateProcessW failed: {e}"));
    }

    // SAFETY: job and pi.hProcess are valid owned handles; process is suspended and assigned before resuming.
    let assigned = unsafe { AssignProcessToJobObject(job, pi.hProcess) };
    if let Err(e) = assigned {
        // SAFETY: pi.hProcess and pi.hThread are valid handles from CreateProcessW; terminate and close on failure.
        unsafe {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        close_handle(job);
        return Err(format!("AssignProcessToJobObject failed: {e}"));
    }

    // SAFETY: pi.hThread is a valid suspended thread handle from CreateProcessW, closed right after resume.
    unsafe {
        let _ = ResumeThread(pi.hThread);
        let _ = CloseHandle(pi.hThread);
    }

    spawn_writer(stdio.stdin_w.take(), io.stdin.clone());
    let out_reader = spawn_reader(stdio.stdout_r.take());
    let err_reader = spawn_reader(stdio.stderr_r.take());

    if io.detach {
        let pid = pi.dwProcessId;
        watch_detached(job, pi.hProcess, timeout, Arc::clone(shutdown));
        return Ok(json!({ "pid": pid }));
    }

    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            close_handle(job);
            close_handle(pi.hProcess);
            return Err("cancelled".to_string());
        }
        if started.elapsed() >= timeout {
            close_handle(job);
            close_handle(pi.hProcess);
            return Err(format!("process timed out after {}ms", timeout.as_millis()));
        }
        let rem = timeout.saturating_sub(started.elapsed());
        let step_ms = rem.min(Duration::from_millis(100)).as_millis() as u32;
        // SAFETY: pi.hProcess is a live process handle owned by this function.
        let wait = unsafe { WaitForSingleObject(pi.hProcess, step_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut code = 0u32;
            // SAFETY: pi.hProcess is valid and code is a valid writable u32; both handles are closed immediately after.
            let got = unsafe { GetExitCodeProcess(pi.hProcess, &mut code) };
            close_handle(pi.hProcess);
            close_handle(job);
            if let Err(e) = got {
                return Err(format!("GetExitCodeProcess failed: {e}"));
            }
            if code != 0 {
                return Err(format!("exit code {code}"));
            }
            if !io.capture {
                return Ok(json!({ "exitCode": 0 }));
            }
            let (stdout, out_cut) = output_text(out_reader);
            let (stderr, _) = output_text(err_reader);
            let parsed = if out_cut { Value::Null } else { parse_untrusted_json(&stdout) };
            return Ok(json!({ "exitCode": 0, "stdout": stdout, "stderr": stderr, "json": parsed }));
        } else if wait != WAIT_TIMEOUT {
            close_handle(job);
            close_handle(pi.hProcess);
            return Err("WaitForSingleObject failed".to_string());
        }
    }
}

fn low_integrity_token() -> Result<HANDLE, String> {
    let mut own = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle; own receives an owned token handle closed below.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut own,
        )
    }
    .map_err(|e| format!("OpenProcessToken failed: {e}"))?;
    let mut dup = HANDLE::default();
    // SAFETY: own is a valid token handle with TOKEN_DUPLICATE; dup receives an owned primary token.
    let duped = unsafe {
        DuplicateTokenEx(
            own,
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup,
        )
    };
    close_handle(own);
    duped.map_err(|e| format!("DuplicateTokenEx failed: {e}"))?;
    let mut sid = PSID::default();
    // SAFETY: the literal is a NUL-terminated SID string; sid receives a LocalAlloc'd SID freed below.
    if let Err(e) = unsafe { ConvertStringSidToSidW(w!("S-1-16-4096"), &mut sid) } {
        close_handle(dup);
        return Err(format!("ConvertStringSidToSidW failed: {e}"));
    }
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    // SAFETY: sid is a valid SID from ConvertStringSidToSidW.
    let size = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + unsafe { GetLengthSid(sid) };
    // SAFETY: dup is a primary token opened with TOKEN_ADJUST_DEFAULT; label points to a TOKEN_MANDATORY_LABEL whose SID stays alive until LocalFree below.
    let set = unsafe {
        SetTokenInformation(
            dup,
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast::<c_void>(),
            size,
        )
    };
    // SAFETY: sid was allocated by ConvertStringSidToSidW with LocalAlloc and is not used after this.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid.0)));
    }
    if let Err(e) = set {
        close_handle(dup);
        return Err(format!("SetTokenInformation failed: {e}"));
    }
    Ok(dup)
}

fn create_restricted_job() -> Result<HANDLE, String> {
    // SAFETY: CreateJobObjectW with None security attributes and None name creates an anonymous owned job handle.
    let job = unsafe { CreateJobObjectW(None, None) }
        .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
    let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
            LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            ActiveProcessLimit: JOB_ACTIVE_PROCESS_LIMIT,
            ..Default::default()
        },
        JobMemoryLimit: JOB_MEMORY_LIMIT_BYTES,
        ..Default::default()
    };
    // SAFETY: job is a valid job handle and info is an initialized JOBOBJECT_EXTENDED_LIMIT_INFORMATION with exact byte size.
    let res = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if let Err(e) = res {
        close_handle(job);
        return Err(format!("SetInformationJobObject failed: {e}"));
    }
    Ok(job)
}

fn close_handle(h: HANDLE) {
    if !h.is_invalid() && !h.0.is_null() {
        // SAFETY: h is a valid owned Win32 handle not yet closed.
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn build_filtered_env_block(low_integrity: bool) -> Vec<u16> {
    let low_temp = if low_integrity {
        std::env::var_os("USERPROFILE").map(|p| {
            PathBuf::from(p)
                .join("AppData")
                .join("LocalLow")
                .join("Temp")
                .to_string_lossy()
                .into_owned()
        })
    } else {
        None
    };
    let mut entries: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let ks = k.to_string_lossy().into_owned();
            let upper = ks.to_ascii_uppercase();
            if upper.starts_with("BETTERRECALL") || upper.starts_with("BR_") {
                return None;
            }
            if let Some(t) = &low_temp
                && (upper == "TEMP" || upper == "TMP")
            {
                return Some((ks, t.clone()));
            }
            Some((ks, v.to_string_lossy().into_owned()))
        })
        .collect();
    entries.sort_by_key(|a| a.0.to_ascii_lowercase());
    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'"')) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

pub(crate) fn run_write_file(
    path_str: &str,
    text: &str,
    append: bool,
    cfg: &GateConfig,
) -> Result<Value, String> {
    run_write_bytes(path_str, text.as_bytes(), append, cfg, MAX_WRITE_BYTES)
}

pub(crate) fn run_write_bytes(
    path_str: &str,
    data: &[u8],
    append: bool,
    cfg: &GateConfig,
    max_bytes: usize,
) -> Result<Value, String> {
    if data.len() > max_bytes {
        return Err(format!("write exceeds {max_bytes} byte limit"));
    }
    if cfg.write_folders.is_empty() {
        return Err("no write folders configured".to_string());
    }
    let target = PathBuf::from(path_str);
    if !target.is_absolute() {
        return Err("write path must be absolute".to_string());
    }
    let Some(file_name) = target.file_name() else {
        return Err("write path must include a file name".to_string());
    };
    let Some(parent) = target.parent() else {
        return Err("write path has no parent directory".to_string());
    };

    if !parent.exists() {
        let parent_norm = normalize_path_key(parent);
        let is_write_folder = cfg
            .write_folders
            .iter()
            .any(|wf| normalize_path_key(wf) == parent_norm);
        if is_write_folder {
            check_no_reparse_in_existing_ancestors(parent)?;
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create write folder: {e}"))?;
        } else {
            return Err("parent directory does not exist".to_string());
        }
    }

    check_no_reparse_components(parent)?;
    let canon_parent =
        std::fs::canonicalize(parent).map_err(|e| format!("cannot canonicalise parent: {e}"))?;
    check_no_reparse_components(&canon_parent)?;

    let mut allowed = false;
    for wf in &cfg.write_folders {
        if !wf.exists() {
            continue;
        }
        if check_no_reparse_components(wf).is_err() {
            continue;
        }
        if let Ok(canon_wf) = std::fs::canonicalize(wf)
            && path_starts_with_ci(&canon_parent, &canon_wf)
        {
            allowed = true;
            break;
        }
    }
    if !allowed {
        return Err("write path is outside allowed write folders".to_string());
    }

    let final_path = canon_parent.join(file_name);
    if cfg.protect_system
        && let Some(reason) = super::protect::ProtectScan::write_path(&final_path, &cfg.data_home)
    {
        return Err(format!("blocked by Recall Gate protection: it {reason}"));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&final_path)
        && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err("refusing to write through a reparse point".to_string());
    }

    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    let mut file = opts
        .open(&final_path)
        .map_err(|e| format!("failed to open file: {e}"))?;
    file.write_all(data)
        .map_err(|e| format!("failed to write file: {e}"))?;
    Ok(json!({ "bytes": data.len() }))
}

fn check_no_reparse_in_existing_ancestors(path: &Path) -> Result<(), String> {
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp);
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&acc)
            && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err("reparse point in path is not allowed".to_string());
        }
    }
    Ok(())
}

fn check_no_reparse_components(path: &Path) -> Result<(), String> {
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp);
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&acc)
            .map_err(|e| format!("cannot inspect path component: {e}"))?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err("reparse point in path is not allowed".to_string());
        }
    }
    Ok(())
}

fn normalize_path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.trim_end_matches('\\').to_ascii_lowercase()
}

fn path_starts_with_ci(path: &Path, base: &Path) -> bool {
    let p = normalize_path_key(path);
    let b = normalize_path_key(base);
    if p == b {
        return true;
    }
    p.starts_with(&b) && p.as_bytes().get(b.len()) == Some(&b'\\')
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_http(
    url: &str,
    method: HttpMethod,
    body: Option<&str>,
    headers: &[(String, String)],
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    run_http_bytes(url, method, body.map(str::as_bytes), headers, timeout_ms, cfg, deadline, cancel, shutdown)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_http_bytes(
    url: &str,
    method: HttpMethod,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    let Some(host) = extract_http_host(url) else {
        return Err("invalid http url".to_string());
    };
    let host_ok = is_local_host(&host)
        || cfg
            .allow_hosts
            .iter()
            .any(|h| h.trim().eq_ignore_ascii_case(&host));
    if !host_ok {
        return Err("host not allowed".to_string());
    }
    if !is_local_host(&host) {
        if !cfg.http_out {
            return Err(super::integrations::HTTP_OFF.to_string());
        }
        check_https_rule(url, &host)?;
    }
    match http_send_bytes(url, &host, method, body, headers, timeout_ms, deadline, cancel, shutdown)? {
        (_, Some(broke)) => Err(broke),
        (result, None) => Ok(result),
    }
}

pub(crate) fn check_https_rule(url: &str, host: &str) -> Result<(), String> {
    let https = url.trim_start().get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !https && !is_local_host(host) && !super::model::is_private_network_host(host) {
        return Err("internet hosts need https".to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn http_send(
    url: &str,
    host: &str,
    method: HttpMethod,
    body: Option<&str>,
    headers: &[(String, String)],
    timeout_ms: Option<u64>,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    http_send_bytes(url, host, method, body.map(str::as_bytes), headers, timeout_ms, deadline, cancel, shutdown).map(|(r, _)| r)
}

#[allow(clippy::too_many_arguments)]
fn http_send_bytes(
    url: &str,
    host: &str,
    method: HttpMethod,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout_ms: Option<u64>,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<(Value, Option<String>), String> {
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    let step_timeout = Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(1_000, MAX_ACTION_TIMEOUT_MS),
    );
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err("timed out".to_string());
    }
    let timeout = step_timeout.min(rem);
    let proxy = if is_local_host(host) {
        None
    } else {
        ureq::Proxy::try_from_env()
    };
    let config = ureq::Agent::config_builder()
        .proxy(proxy)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let payload: &[u8] = body.unwrap_or(&[]);
    macro_rules! with_headers {
        ($rb:expr) => {{
            let mut rb = $rb;
            for (k, v) in headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            rb
        }};
    }
    let resp = match method {
        HttpMethod::Get => with_headers!(agent.get(url)).call(),
        HttpMethod::Delete => with_headers!(agent.delete(url)).call(),
        HttpMethod::Post => with_headers!(agent.post(url)).send(payload),
        HttpMethod::Put => with_headers!(agent.put(url)).send(payload),
        HttpMethod::Patch => with_headers!(agent.patch(url)).send(payload),
    }
    .map_err(|e| match e {
        ureq::Error::Timeout(_) => "timed out".to_string(),
        _ => "http error".to_string(),
    })?;

    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    let status = resp.status().as_u16();
    let mut picked = serde_json::Map::new();
    for name in HTTP_RESULT_HEADERS {
        if let Some(v) = resp.headers().get(*name).and_then(|v| v.to_str().ok()) {
            picked.insert((*name).to_string(), Value::String(v.chars().take(1024).collect()));
        }
    }
    let mut reader = resp.into_body().into_reader().take(MAX_HTTP_BODY_BYTES);
    let mut bytes = Vec::new();
    let broke = reader.read_to_end(&mut bytes).err().map(|e| {
        if e.get_ref().is_some_and(|e| matches!(e.downcast_ref(), Some(ureq::Error::Timeout(_)))) {
            "timed out".to_string()
        } else {
            format!("http response broke off after {} bytes", bytes.len())
        }
    });
    let mut more = [0u8; 1];
    let cut = broke.is_none() && reader.into_inner().read(&mut more).is_ok_and(|n| n > 0);
    let mut body_text = String::from_utf8_lossy(&bytes).into_owned();
    let parsed = if cut || broke.is_some() { Value::Null } else { parse_untrusted_json(&body_text) };
    if cut {
        body_text.push_str("\n[body cut at 60 KB]");
    }
    if broke.is_some() {
        body_text.push_str("\n[response broke off]");
    }
    let result = json!({
        "status": status,
        "headers": Value::Object(picked),
        "body": body_text,
        "json": parsed,
    });
    Ok((result, broke))
}

#[cfg(test)]
mod program_io_tests {
    use super::*;

    fn sys32(exe: &str) -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        format!(r"{root}\System32\{exe}")
    }

    fn flags() -> (Arc<AtomicBool>, Arc<AtomicBool>) {
        (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)))
    }

    #[test]
    fn program_capture_stdin_and_json_reach_the_result() {
        let _why = br_testwhy::why!("0.7.0 s17: program capture/stdin/wait verified by hand 2026-12-21; stdout, stdin round trip, json parse and detach pid must keep working");
        let (c, s) = flags();
        let io = ProgramIo { capture: true, stdin: Some("hello gate\r\n".to_string()), detach: false };
        let r = run_program_outbound(&sys32("findstr.exe"), &["gate".to_string()], &io, Some(10_000), false, &c, &s).unwrap();
        assert!(r["stdout"].as_str().unwrap().contains("hello gate"), "{r}");

        let ps = sys32(r"WindowsPowerShell\v1.0\powershell.exe");
        let io = ProgramIo { capture: true, stdin: None, detach: false };
        let args = ["-NoProfile".to_string(), "-Command".to_string(), "Write-Output '{\"a\":1}'".to_string()];
        let r = run_program_outbound(&ps, &args, &io, Some(30_000), false, &c, &s).unwrap();
        assert_eq!(r["json"]["a"], 1, "{r}");

        let io = ProgramIo { capture: false, stdin: None, detach: true };
        let t = Instant::now();
        let r = run_program_outbound(&sys32("PING.EXE"), &["-n".into(), "4".into(), "127.0.0.1".into()], &io, Some(10_000), false, &c, &s).unwrap();
        assert!(r["pid"].as_u64().unwrap() > 0 && t.elapsed() < Duration::from_secs(2), "{r}");

        let r = run_program_outbound(r"C:\x\run.CMD", &[], &ProgramIo::default(), None, false, &c, &s);
        assert_eq!(r.unwrap_err(), super::super::model::ERR_BATCH_PROGRAM);
    }

    #[test]
    fn a_response_that_breaks_off_is_an_error() {
        let _why = br_testwhy::why!("s20 A16: the http step reported success with a shortened body when the connection dropped or timed out while the body was read; the step now fails, and a webhook that was answered stays delivered");
        let (c, s) = flags();
        let cfg = GateConfig {
            write_folders: Vec::new(),
            allow_hosts: Vec::new(),
            http_out: false,
            webhooks_out: false,
            home_assistant: false,
            home_assistant_url: String::new(),
            data_home: PathBuf::new(),
            protect_system: false,
            screenshots_out: false,
        };
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", server.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            for hold_ms in [0u64, 0, 2_500] {
                let (mut conn, _) = server.accept().unwrap();
                let mut buf = [0u8; 4096];
                let mut asked = Vec::new();
                while !asked.ends_with(if asked.starts_with(b"POST") { b"\r\n\r\n{}" } else { &b"\r\n\r\n"[..] }) {
                    match conn.read(&mut buf) {
                        Ok(n) if n > 0 => asked.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{\"a\":1}");
                let _ = conn.flush();
                std::thread::sleep(Duration::from_millis(hold_ms));
            }
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let get = |ms| run_http(&url, HttpMethod::Get, None, &[], Some(ms), &cfg, deadline, &c, &s);
        assert_eq!(get(10_000).unwrap_err(), "http response broke off after 7 bytes");
        let hook = http_send(&url, "127.0.0.1", HttpMethod::Post, Some("{}"), &[], Some(10_000), deadline, &c, &s).unwrap();
        assert!(hook["status"] == 200 && hook["json"].is_null(), "{hook}");
        assert!(hook["body"].as_str().unwrap().ends_with("[response broke off]"), "{hook}");
        assert_eq!(get(1_000).unwrap_err(), "timed out");
        t.join().unwrap();
    }

    #[test]
    fn untrusted_json_deeper_than_16_is_dropped() {
        let _why = br_testwhy::why!("0.7.0 s17: outside output depth cap 16 verified 2026-12-21; deeper JSON must become null");
        let deep = format!("{}1{}", "[".repeat(20), "]".repeat(20));
        assert!(parse_untrusted_json(&deep).is_null());
        assert_eq!(parse_untrusted_json(" {\"x\":[1]} ")["x"][0], 1);
    }
}
