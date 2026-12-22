// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate `pipe` action: one message to another program's named pipe in this session, optional reply, optional server pin.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use br_core::PipeStream;
use br_core::cancel::{CancelSource, CancelToken};
use serde_json::{Value, json};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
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

fn open_pipe(
    name: &str,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
    cancel_msg: &dyn Fn() -> String,
) -> Result<PipeStream, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let flags = FILE_FLAGS_AND_ATTRIBUTES(
        FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0,
    );
    loop {
        if stop() {
            return Err(cancel_msg());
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
            Ok(h) => {
                // SAFETY: h is a fresh overlapped pipe handle that only the returned stream owns.
                return unsafe { PipeStream::from_raw_handle(h) }
                    .map_err(|_| "pipe event failed".to_string());
            }
            Err(e) => {
                if stop() {
                    return Err(cancel_msg());
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err("pipe not available".to_string());
                }
                if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                    let ms = (deadline - now).as_millis().clamp(1, 100) as u32;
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

fn io_error(e: &std::io::Error, what: &str) -> String {
    if e.kind() == std::io::ErrorKind::TimedOut {
        "timed out".to_string()
    } else {
        what.to_string()
    }
}

fn exchange(
    pipe: &PipeStream,
    send: &[u8],
    read: bool,
    deadline: Instant,
    stop: &(dyn Fn() -> bool + Sync),
    cancel_msg: &dyn Fn() -> String,
) -> Result<Option<(Vec<u8>, bool)>, String> {
    let cancel = CancelSource::new();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let watch = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if stop() {
                    cancel.cancel();
                    break;
                }
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        let ct = cancel.token();
        let r = write_message(pipe, send, deadline, &ct).and_then(|()| {
            read.then(|| read_reply(pipe, deadline, &ct, stop, cancel_msg)).transpose()
        });
        done.store(true, Ordering::Release);
        watch.thread().unpark();
        r.map_err(|e| if ct.is_cancelled() { cancel_msg() } else { e })
    })
}

fn write_message(
    pipe: &PipeStream,
    data: &[u8],
    deadline: Instant,
    ct: &CancelToken,
) -> Result<(), String> {
    for chunk in data.chunks(64 * 1024) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out".to_string());
        }
        pipe.write_all(chunk, Some(left), ct)
            .map_err(|e| io_error(&e, "pipe write failed"))?;
    }
    Ok(())
}

fn read_reply(
    pipe: &PipeStream,
    deadline: Instant,
    ct: &CancelToken,
    stop: &dyn Fn() -> bool,
    cancel_msg: &dyn Fn() -> String,
) -> Result<(Vec<u8>, bool), String> {
    let mut out = Vec::new();
    let mut last_data: Option<Instant> = None;
    loop {
        if stop() {
            return Err(cancel_msg());
        }
        let mut avail = 0u32;
        // SAFETY: pipe keeps its handle open; only the available count is read.
        let peek = unsafe { PeekNamedPipe(pipe.raw_handle(), None, 0, None, Some(&mut avail), None) };
        if peek.is_err() {
            break;
        }
        if avail > 0 {
            let mut buf = vec![0u8; (avail as usize).min(64 * 1024)];
            let left = deadline.saturating_duration_since(Instant::now());
            let n = pipe
                .read(&mut buf, Some(left), ct)
                .map_err(|e| io_error(&e, "pipe read failed"))?;
            if n == 0 {
                break;
            }
            let room = MAX_PROGRAM_OUTPUT.saturating_sub(out.len());
            out.extend_from_slice(&buf[..n.min(room)]);
            if n > room {
                return Ok((out, true));
            }
            last_data = Some(Instant::now());
            continue;
        }
        if let Some(t) = last_data {
            if t.elapsed() >= Duration::from_millis(REPLY_QUIET_MS) || Instant::now() >= deadline {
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
    run_pipe_bytes(name, send.as_bytes(), MAX_PIPE_SEND, read, pin, timeout_ms, None, cancel, shutdown)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_pipe_bytes(
    name: &str,
    send: &[u8],
    max_send: usize,
    read: bool,
    pin: Option<&PipePin>,
    timeout_ms: Option<u64>,
    shot_epoch: Option<u64>,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if let Some(e) = pipe_name_error(name) {
        return Err(e.to_string());
    }
    if send.len() > max_send {
        return Err("pipe message is too large".to_string());
    }
    let shot_invalid = || shot_epoch.is_some_and(|ep| ep != super::shots::epoch() || super::shots::locked());
    let stop = || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) || shot_invalid();
    let cancel_msg = || {
        if shot_invalid() {
            super::shots::ERR_SHOT_CANCELLED.to_string()
        } else {
            "cancelled".to_string()
        }
    };
    if stop() {
        return Err(cancel_msg());
    }
    let timeout = Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(1_000, MAX_ACTION_TIMEOUT_MS),
    );
    let deadline = Instant::now() + timeout;
    let pipe = open_pipe(name, deadline, &stop, &cancel_msg)?;
    let h = pipe.raw_handle();
    let (mut pid, mut session) = (0u32, 0u32);
    // SAFETY: h is the live pipe handle owned by pipe; pid and session are valid out-pointers.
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
    let Some((bytes, cut)) = exchange(&pipe, send, read, deadline, &stop, &cancel_msg)? else {
        return Ok(json!({ "sent": send.len() }));
    };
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

    #[test]
    fn a_program_that_does_not_read_cannot_hold_the_action_j13() {
        let _why = br_testwhy::why!("0.8.0 J13: the pipe action uses core's PipeStream; cancel, lock and the time limit must still end a write that the other program never reads");
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
        let name = format!(r"\\.\pipe\br-gate-deaf-{}", std::process::id());
        let wide = windows::core::HSTRING::from(name.as_str());
        // SAFETY: wide is a valid NUL-terminated UTF-16 pipe path; the handle is owned by the stream below.
        let server = unsafe {
            CreateNamedPipeW(&wide, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, None)
        };
        assert!(!server.is_invalid());
        // SAFETY: server was just created with FILE_FLAG_OVERLAPPED and is uniquely owned here.
        let _server = unsafe { PipeStream::from_raw_handle(server) }.unwrap();
        let start = Instant::now();
        let pipe = open_pipe(&name, start + Duration::from_secs(5), &|| false, &String::new).unwrap();
        let data = vec![b'x'; 1 << 20];
        let msg = || "cancelled".to_string();

        let t = Instant::now();
        let stop = || t.elapsed() > Duration::from_millis(300);
        let r = exchange(&pipe, &data, true, t + Duration::from_secs(60), &stop, &msg);
        assert_eq!(r, Err("cancelled".to_string()));
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());

        let r = exchange(&pipe, &data, true, Instant::now() + Duration::from_millis(300), &|| false, &msg);
        assert_eq!(r, Err("timed out".to_string()));
    }
}
