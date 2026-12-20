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
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{
    DuplicateTokenEx, GetLengthSid, PSID, SID_AND_ATTRIBUTES, SecurityImpersonation,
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
    CreateProcessW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION,
    ResumeThread, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR, w};

use super::model::{
    DEFAULT_ACTION_TIMEOUT_MS, HttpMethod, MAX_ACTION_TIMEOUT_MS, extract_http_host, is_local_host,
};

const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_HTTP_BODY_BYTES: u64 = 60 * 1024;
const JOB_MEMORY_LIMIT_BYTES: usize = 1024 * 1024 * 1024;
const JOB_ACTIVE_PROCESS_LIMIT: u32 = 16;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const SE_GROUP_INTEGRITY: u32 = 0x0000_0020;

#[derive(Debug, Clone)]
pub struct GateConfig {
    pub write_folders: Vec<PathBuf>,
    pub allow_hosts: Vec<String>,
    pub data_home: PathBuf,
    pub protect_system: bool,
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

pub(crate) fn run_program_outbound(
    exe_path: &str,
    args: &[String],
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
    let low_token = if low_integrity {
        Some(low_integrity_token()?)
    } else {
        None
    };

    let job = match create_restricted_job() {
        Ok(j) => j,
        Err(e) => {
            if let Some(t) = low_token {
                close_handle(t);
            }
            return Err(e);
        }
    };
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let flags = CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    let created = match low_token {
        // SAFETY: token is a primary Low-integrity copy of this process's own token; app_w, cmd_w and env_w are NUL-terminated UTF-16 buffers alive across the call; bInheritHandles is false and si.cb is initialized.
        Some(token) => unsafe {
            let r = CreateProcessAsUserW(
                Some(token),
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                Some(env_w.as_ptr().cast::<c_void>()),
                PCWSTR::null(),
                &si,
                &mut pi,
            );
            close_handle(token);
            r
        },
        // SAFETY: app_w, cmd_w, and env_w are NUL-terminated UTF-16 buffers alive across CreateProcessW; bInheritHandles is false and si.cb is initialized.
        None => unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                Some(env_w.as_ptr().cast::<c_void>()),
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        },
    };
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
            if code == 0 {
                return Ok(json!({ "exitCode": 0 }));
            }
            return Err(format!("exit code {code}"));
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
    if text.len() > MAX_WRITE_BYTES {
        return Err(format!("write exceeds {} byte limit", MAX_WRITE_BYTES));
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
    file.write_all(text.as_bytes())
        .map_err(|e| format!("failed to write file: {e}"))?;
    Ok(json!({ "bytes": text.len() }))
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
    let proxy = if is_local_host(&host) {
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
                .build(),
        )
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let resp = match method {
        HttpMethod::Get => agent.get(url).call(),
        HttpMethod::Post => {
            let payload = body.unwrap_or("");
            agent.post(url).send(payload.as_bytes())
        }
    }
    .map_err(|e| match e {
        ureq::Error::Timeout(_) => "timed out".to_string(),
        _ => "http error".to_string(),
    })?;

    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    let status = resp.status().as_u16();
    let mut reader = resp.into_body().into_reader().take(MAX_HTTP_BODY_BYTES);
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes);
    let body_text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(json!({
        "status": status,
        "body": body_text,
    }))
}
