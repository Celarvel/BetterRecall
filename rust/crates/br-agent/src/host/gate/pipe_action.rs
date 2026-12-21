// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate `pipe` action: one message to another program's named pipe in this session, optional reply, optional server pin.

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, PeekNamedPipe, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::core::PCWSTR;

use super::actions::parse_untrusted_json;
use super::model::{DEFAULT_ACTION_TIMEOUT_MS, MAX_ACTION_TIMEOUT_MS, MAX_PROGRAM_OUTPUT};

pub const MAX_PIPE_SEND: usize = 60 * 1024;
const REPLY_QUIET_MS: u64 = 150;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipePin {
    Signer(String),
    Sha256(String),
}

pub fn pipe_base(name: &str) -> Option<&str> {
    let prefix = r"\\.\pipe\";
    if name.len() <= prefix.len() || !name.is_char_boundary(prefix.len()) {
        return None;
    }
    if !name[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let base = &name[prefix.len()..];
    let ok = base.len() <= 200 && !base.contains(['\\', '/']) && !base.chars().any(char::is_control);
    ok.then_some(base)
}

pub fn pipe_name_error(name: &str) -> Option<&'static str> {
    match pipe_base(name) {
        None => Some(r"pipe.name must look like \\.\pipe\name (local pipes only)"),
        Some(b) if b.to_ascii_lowercase().starts_with("betterrecall") => {
            Some("pipe can't talk to BetterRecall's own pipes; use ipc")
        }
        Some(_) => None,
    }
}

fn current_session() -> Option<u32> {
    let mut s = 0u32;
    // SAFETY: s is a valid out-pointer for the current process id lookup.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut s) }.ok()?;
    Some(s)
}

fn pin_matches(pin: &PipePin, pid: u32) -> bool {
    let Some(path) = crate::native::get_process_image_path(pid) else {
        return false;
    };
    let path = std::path::Path::new(&path);
    match pin {
        PipePin::Sha256(want) => crate::host::mcp_approval::file_sha256(path)
            .is_some_and(|h| h.eq_ignore_ascii_case(want.trim())),
        PipePin::Signer(want) => crate::host::mcp_approval::signer_of(path)
            .is_some_and(|s| s.eq_ignore_ascii_case(want.trim())),
    }
}

fn open_pipe(name: &str, deadline: Instant, cancel: &AtomicBool) -> Result<File, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let flags = FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        // PRIVACY: SECURITY_IDENTIFICATION keeps the pipe server from acting as this user.
        // SAFETY: wide is a NUL-terminated UTF-16 pipe path alive across the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        match opened {
            // SAFETY: h is an owned pipe handle; the File takes sole ownership.
            Ok(h) => return Ok(unsafe { File::from_raw_handle(h.0) }),
            Err(e) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err("pipe not available".to_string());
                }
                if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                    let ms = (deadline - now).as_millis().clamp(1, 5_000) as u32;
                    // SAFETY: wide is a valid NUL-terminated UTF-16 pipe path.
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), ms) };
                } else if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                    std::thread::sleep(Duration::from_millis(50).min(deadline - now));
                } else {
                    return Err("pipe not available".to_string());
                }
            }
        }
    }
}

fn read_reply(f: &mut File, deadline: Instant, cancel: &AtomicBool) -> Result<(Vec<u8>, bool), String> {
    use std::os::windows::io::AsRawHandle;
    let h = HANDLE(f.as_raw_handle());
    let mut out = Vec::new();
    let mut last_data: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        let mut avail = 0u32;
        // SAFETY: h is the live pipe handle owned by f; only the available count is read.
        let peek = unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut avail), None) };
        if peek.is_err() {
            break;
        }
        if avail > 0 {
            let mut buf = vec![0u8; (avail as usize).min(64 * 1024)];
            let n = f.read(&mut buf).map_err(|_| "pipe read failed".to_string())?;
            let room = MAX_PROGRAM_OUTPUT.saturating_sub(out.len());
            out.extend_from_slice(&buf[..n.min(room)]);
            if n > room {
                return Ok((out, true));
            }
            last_data = Some(Instant::now());
            continue;
        }
        if let Some(t) = last_data {
            if t.elapsed() >= Duration::from_millis(REPLY_QUIET_MS) {
                break;
            }
        } else if Instant::now() >= deadline {
            return Err("no reply before timeout".to_string());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok((out, false))
}

pub(crate) fn run_pipe(
    name: &str,
    send: &str,
    read: bool,
    pin: Option<&PipePin>,
    timeout_ms: Option<u64>,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if send.len() > MAX_PIPE_SEND {
        return Err("pipe.send is longer than 60 KB".to_string());
    }
    run_pipe_bytes(name, send.as_bytes(), MAX_PIPE_SEND, read, pin, timeout_ms, cancel, shutdown)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_pipe_bytes(
    name: &str,
    send: &[u8],
    max_send: usize,
    read: bool,
    pin: Option<&PipePin>,
    timeout_ms: Option<u64>,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if let Some(e) = pipe_name_error(name) {
        return Err(e.to_string());
    }
    if send.len() > max_send {
        return Err("pipe message is too large".to_string());
    }
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return Err("cancelled".to_string());
    }
    let timeout = Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(1_000, MAX_ACTION_TIMEOUT_MS),
    );
    let deadline = Instant::now() + timeout;
    let stop = || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire);
    let mut f = open_pipe(name, deadline, cancel)?;
    use std::os::windows::io::AsRawHandle;
    let h = HANDLE(f.as_raw_handle());
    let (mut pid, mut session) = (0u32, 0u32);
    // SAFETY: h is the live pipe handle owned by f; pid and session are valid out-pointers.
    let ids = unsafe {
        GetNamedPipeServerProcessId(h, &mut pid).is_ok() && GetNamedPipeServerSessionId(h, &mut session).is_ok()
    };
    if !ids || Some(session) != current_session() {
        return Err("pipe server is not in this session".to_string());
    }
    if pid == std::process::id() {
        return Err("pipe can't talk to BetterRecall's own pipes; use ipc".to_string());
    }
    if let Some(p) = pin
        && !pin_matches(p, pid)
    {
        return Err("pipe server does not match the pinned program".to_string());
    }
    f.write_all(send).map_err(|_| "pipe write failed".to_string())?;
    let _ = f.flush();
    if !read {
        return Ok(json!({ "sent": send.len() }));
    }
    let (bytes, cut) = read_reply(&mut f, deadline, cancel.as_ref())
        .map_err(|e| if stop() { "cancelled".to_string() } else { e })?;
    let mut reply = String::from_utf8_lossy(&bytes).into_owned();
    let parsed = if cut { Value::Null } else { parse_untrusted_json(&reply) };
    if cut {
        reply.push_str("\n[reply cut at 60 KB]");
    }
    Ok(json!({ "sent": send.len(), "reply": reply, "json": parsed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_round_trip_and_own_pipes_refused() {
        let _why = br_testwhy::why!("0.7.0 s17: pipe action verified 2026-12-21 against a PowerShell pipe server; send + reply + json must keep working, BetterRecall pipe names refused");
        let name = format!(r"\\.\pipe\br-gate-test-{}", std::process::id());
        let short = name.trim_start_matches(r"\\.\pipe\").to_string();
        let script = format!(
            "$s = New-Object System.IO.Pipes.NamedPipeServerStream('{short}', 'InOut'); $s.WaitForConnection(); \
             $b = New-Object byte[] 4096; $n = $s.Read($b, 0, 4096); $t = [Text.Encoding]::UTF8.GetString($b, 0, $n); \
             $r = [Text.Encoding]::UTF8.GetBytes('{{\"echo\":\"' + $t + '\"}}'); $s.Write($r, 0, $r.Length); $s.Flush(); \
             Start-Sleep -Milliseconds 500; $s.Dispose()"
        );
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let mut child = std::process::Command::new(format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .spawn()
            .unwrap();
        let (c, s) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let r = run_pipe(&name, "hi", true, None, Some(30_000), &c, &s);
        if r.is_err() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let r = r.unwrap();
        assert_eq!(r["json"]["echo"], "hi", "{r}");

        assert!(pipe_name_error(r"\\.\pipe\BetterRecall.ui.x").is_some());
        assert!(pipe_name_error(r"\\server\pipe\x").is_some());
        assert!(pipe_name_error(r"\\.\pipe\other").is_none());
    }
}
