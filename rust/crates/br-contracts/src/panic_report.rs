// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Crash reporting to the process log: panics and C runtime abort() calls, with short location, redacted message and module+offset stack.

use std::any::Any;
use std::panic::PanicHookInfo;
use std::sync::OnceLock;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::core::PCWSTR;

pub const MAX_MESSAGE_CHARS: usize = 300;
pub const MAX_STACK_FRAMES: usize = 48;

const SIGABRT: i32 = 22;

static WRITER: OnceLock<fn(&str)> = OnceLock::new();

unsafe extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

pub fn install(writer: fn(&str)) {
    if WRITER.set(writer).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(write) = WRITER.get() {
            write(&format!("{} | stack: {}", describe(info), stack(2)));
        }
        previous(info);
    }));
    // SAFETY: on_abort is an extern "C" fn(i32) as the CRT expects; abort() runs it on the calling thread before it fails fast.
    unsafe {
        signal(SIGABRT, on_abort as extern "C" fn(i32) as usize);
    }
}

extern "C" fn on_abort(_sig: i32) {
    if let Some(write) = WRITER.get() {
        let thread = std::thread::current();
        write(&format!(
            "abort() called on thread '{}' | stack: {}",
            thread.name().unwrap_or("unnamed"),
            stack(1)
        ));
    }
}

pub fn describe(info: &PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let location = info.location().map_or_else(
        || "unknown location".to_string(),
        |l| format!("{}:{}:{}", short_path(l.file()), l.line(), l.column()),
    );
    line(thread.name(), &location, info.payload())
}

pub fn line(thread: Option<&str>, location: &str, payload: &(dyn Any + Send)) -> String {
    format!(
        "panic on thread '{}' at {location}: {}",
        thread.unwrap_or("unnamed"),
        payload_text(payload)
    )
}

pub fn payload_text(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        redact(s)
    } else if let Some(s) = payload.downcast_ref::<String>() {
        redact(s)
    } else {
        "(no text)".to_string()
    }
}

pub fn redact(message: &str) -> String {
    let mut out = String::with_capacity(message.len().min(MAX_MESSAGE_CHARS + 3));
    let mut quoted = false;
    for c in message.chars() {
        if c == '"' {
            if !quoted {
                out.push_str("\"...");
            } else {
                out.push('"');
            }
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    if quoted {
        out.push('"');
    }
    if out.chars().count() > MAX_MESSAGE_CHARS {
        out = out.chars().take(MAX_MESSAGE_CHARS).collect();
        out.push_str("...");
    }
    out
}

pub fn short_path(file: &str) -> String {
    let parts: Vec<&str> = file.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    match parts.iter().rposition(|p| *p == "src") {
        Some(i) if i > 0 => parts[i - 1..].join("/"),
        _ => parts.last().copied().unwrap_or(file).to_string(),
    }
}

pub fn stack(skip: u32) -> String {
    let mut frames = [std::ptr::null_mut(); MAX_STACK_FRAMES];
    // SAFETY: `frames` is a writable buffer of MAX_STACK_FRAMES pointers; no hash out-pointer is requested.
    let n = unsafe { RtlCaptureStackBackTrace(skip + 1, &mut frames, None) } as usize;
    let mut parts: Vec<String> = Vec::with_capacity(n);
    for &ip in &frames[..n] {
        parts.push(frame_text(ip as usize));
    }
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(" ")
    }
}

fn frame_text(ip: usize) -> String {
    let mut module = HMODULE::default();
    // SAFETY: FROM_ADDRESS treats the name argument as an address inside a loaded module; UNCHANGED_REFCOUNT takes no reference to release.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(ip as *const u16),
            &mut module,
        )
    }
    .is_ok();
    if !found {
        return format!("0x{ip:x}");
    }
    let mut buf = [0u16; 260];
    // SAFETY: `module` was returned by GetModuleHandleExW above and `buf` is a writable UTF-16 buffer.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
    let name = path.rsplit(['\\', '/']).next().unwrap_or("?");
    format!("{name}+0x{:x}", ip.wrapping_sub(module.0 as usize))
}
