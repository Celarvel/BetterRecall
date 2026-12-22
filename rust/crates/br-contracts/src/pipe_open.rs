// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Opens a BetterRecall pipe as a client: waits for a busy or missing server and never lets the server act as this user.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING, SECURITY_ANONYMOUS,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::core::{Error, PCWSTR};

use crate::layout::PipeNames;

pub fn open_pipe(name: &str, timeout: Duration, cancelled: impl Fn() -> bool) -> Result<HANDLE, Error> {
    let path = format!(r"\\.\pipe\{}", PipeNames::base(name));
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled() {
            return Err(ERROR_CANCELLED.into());
        }
        // SAFETY: wide is NUL-terminated UTF-16 and the flags restrict pipe impersonation to SECURITY_ANONYMOUS.
        let e = match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                None,
            )
        } {
            Ok(h) => return Ok(h),
            Err(e) => e,
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(e);
        }
        if e.code() == ERROR_PIPE_BUSY.to_hresult() {
            let ms = left.as_millis().clamp(1, (u32::MAX - 1) as u128) as u32;
            // SAFETY: wide is a valid NUL-terminated UTF-16 named pipe path.
            let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), ms) };
        } else if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
            std::thread::sleep(Duration::from_millis(20).min(left));
        } else {
            return Err(e);
        }
    }
}
