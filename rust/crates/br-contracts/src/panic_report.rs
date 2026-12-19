// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Crash reporting to the process log: panics, unhandled exceptions (C++ throw module and type) and C runtime abort() calls, with short location, redacted message and module+offset stack.

use std::any::Any;
use std::panic::PanicHookInfo;
use std::sync::OnceLock;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, RtlCaptureStackBackTrace,
    SetUnhandledExceptionFilter,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::core::PCWSTR;

pub const MAX_MESSAGE_CHARS: usize = 300;
pub const MAX_STACK_FRAMES: usize = 48;

const SIGABRT: i32 = 22;

const CPP_EXCEPTION: u32 = 0xE06D_7363;
const CPP_MAGIC: usize = 0x1993_0520;
const ACCESS_VIOLATION: u32 = 0xC000_0005;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

static WRITER: OnceLock<fn(&str)> = OnceLock::new();
static PREVIOUS_FILTER: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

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
    // SAFETY: on_unhandled matches LPTOP_LEVEL_EXCEPTION_FILTER; the previous filter is kept and called after logging.
    let previous = unsafe { SetUnhandledExceptionFilter(Some(on_unhandled)) };
    let _ = PREVIOUS_FILTER.set(previous);
}

unsafe extern "system" fn on_unhandled(info: *const EXCEPTION_POINTERS) -> i32 {
    if let Some(write) = WRITER.get() {
        // SAFETY: the system passes valid EXCEPTION_POINTERS to a top-level filter; null is checked.
        let record = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) };
        if let Some(r) = record {
            let n = (r.NumberParameters as usize).min(r.ExceptionInformation.len());
            let thread = std::thread::current();
            write(&format!(
                "unhandled exception {} on thread '{}' | stack: {}",
                exception_text(r.ExceptionCode.0 as u32, r.ExceptionAddress as usize, &r.ExceptionInformation[..n]),
                thread.name().unwrap_or("unnamed"),
                stack(0)
            ));
        }
    }
    match PREVIOUS_FILTER.get().copied().flatten() {
        // SAFETY: `previous` is the filter that was installed before ours and is called with the same argument.
        Some(previous) => unsafe { previous(info) },
        None => EXCEPTION_CONTINUE_SEARCH,
    }
}

pub fn exception_text(code: u32, address: usize, params: &[usize]) -> String {
    let mut out = format!("0x{code:08X} at {}", frame_text(address));
    if code == CPP_EXCEPTION && params.len() >= 4 && params[0] == CPP_MAGIC {
        let image = params[3];
        out.push_str(&format!(" | C++ throw from {}", module_name(image).unwrap_or_else(|| format!("0x{image:x}"))));
        if let Some(t) = cpp_type_name(image, params[2]) {
            out.push_str(&format!(" type {t}"));
        }
    } else if code == ACCESS_VIOLATION && params.len() >= 2 {
        let kind = match params[0] {
            0 => "read",
            1 => "write",
            8 => "execute",
            _ => "access",
        };
        out.push_str(&format!(" | {kind} of 0x{:x}", params[1]));
    }
    out
}

fn module_name(image: usize) -> Option<String> {
    let text = frame_text(image);
    text.strip_suffix("+0x0").map(str::to_string)
}

fn image_size(base: usize) -> Option<usize> {
    module_name(base)?;
    // SAFETY: `base` is the start of a loaded module (checked above), so its DOS and PE headers are mapped.
    unsafe {
        let pe = base + (*((base + 0x3C) as *const u32)) as usize;
        if *(pe as *const u32) != 0x0000_4550 {
            return None;
        }
        Some(*((pe + 0x50) as *const u32) as usize)
    }
}

fn cpp_type_name(image: usize, throw_info: usize) -> Option<String> {
    let size = image_size(image)?;
    let inside = |rva: i32, len: usize| -> Option<usize> {
        let rva = usize::try_from(rva).ok()?;
        (rva > 0 && rva + len <= size).then_some(image + rva)
    };
    if throw_info < image || throw_info + 16 > image + size {
        return None;
    }
    // SAFETY: every address read below is checked to lie inside the loaded image of `size` bytes.
    unsafe {
        let types = inside(*((throw_info + 12) as *const i32), 8)?;
        if *(types as *const i32) < 1 {
            return None;
        }
        let first = inside(*((types + 4) as *const i32), 8)?;
        let descriptor = inside(*((first + 4) as *const i32), 17)?;
        let name = descriptor + 16;
        let mut bytes = Vec::new();
        while bytes.len() < 128 && name + bytes.len() < image + size {
            let b = *((name + bytes.len()) as *const u8);
            if b == 0 {
                break;
            }
            if !b.is_ascii_graphic() {
                return None;
            }
            bytes.push(b);
        }
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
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

fn code_name(text: &str) -> bool {
    let named = matches!(text, "Ok" | "Err" | "Some" | "None")
        || text.contains("::")
        || text.ends_with("()");
    named
        && text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '<' | '>' | '(' | ')'))
}

pub fn redact(message: &str) -> String {
    let chars: Vec<char> = message.chars().collect();
    let mut out = String::with_capacity(message.len().min(MAX_MESSAGE_CHARS + 3));
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '`' {
            let mut close = None;
            let mut j = i + 1;
            while j < chars.len() {
                if c == '"' && chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == c {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if c == '"'
                && close.is_some()
                && close != chars[i + 1..].iter().position(|&x| x == '"').map(|p| p + i + 1)
            {
                close = chars.iter().rposition(|&x| x == '"');
            }
            let inner: String = chars[i + 1..close.unwrap_or(chars.len())].iter().collect();
            out.push(c);
            if c == '`' && close.is_some() && code_name(&inner) {
                out.push_str(&inner);
            } else {
                out.push_str("...");
            }
            out.push(c);
            i = close.map_or(chars.len(), |p| p + 1);
            continue;
        }
        if c == '\'' && chars.get(i + 2) == Some(&'\'') {
            out.push_str("'...'");
            i += 3;
            continue;
        }
        out.push(if c.is_control() { ' ' } else { c });
        i += 1;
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
