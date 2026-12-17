// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Client side of the line protocol with trust checks (`PipeClient.cs`).

use std::io;
use std::time::{Duration, Instant};

use br_contracts::{LineError, PipeNames};
use chrono::{DateTime, Utc};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING,
    SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, WaitNamedPipeW,
};
use windows::core::PCWSTR;

use crate::cancel::CancelToken;
use crate::ipc::pipe_stream::{PipeLineReader, PipeStream};
use crate::ipc::process_info::ProcessInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeConnectResult {
    Ok,
    NotRunning,
    NotTrusted,
}

pub struct PipeClient {
    stream: PipeStream,
    reader: PipeLineReader,
    server_pid: i32,
}

impl PipeClient {
    pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

    pub fn server_pid(&self) -> i32 {
        self.server_pid
    }

    pub fn server_listening(pipe_name: &str) -> bool {
        let base = PipeNames::base(pipe_name);
        let path = format!(r"\\.\pipe\{base}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // SAFETY: wide is a valid NUL-terminated UTF-16 named pipe path.
        if unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 1) }.as_bool() {
            return true;
        }
        let err = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        err != ERROR_FILE_NOT_FOUND.0
    }

    pub fn connect(
        pipe_name: &str,
        expected_server_image: &str,
        timeout_ms: u32,
        ct: &CancelToken,
    ) -> (PipeConnectResult, Option<Self>) {
        Self::connect_with_clock(pipe_name, expected_server_image, timeout_ms, Utc::now, ct)
    }

    pub fn connect_with_clock(
        pipe_name: &str,
        expected_server_image: &str,
        timeout_ms: u32,
        wall_clock: impl FnOnce() -> DateTime<Utc>,
        ct: &CancelToken,
    ) -> (PipeConnectResult, Option<Self>) {
        let base = PipeNames::base(pipe_name);
        let path = format!(r"\\.\pipe\{base}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let flags = FILE_FLAGS_AND_ATTRIBUTES(
            FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_ANONYMOUS.0,
        );
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);

        let handle = loop {
            if ct.is_cancelled() {
                return (PipeConnectResult::NotRunning, None);
            }
            // SAFETY: wide is NUL-terminated UTF-16 and flags restrict pipe impersonation to SECURITY_ANONYMOUS.
            match unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    flags,
                    None,
                )
            } {
                Ok(h) => break h,
                Err(e) => {
                    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                        return (PipeConnectResult::NotTrusted, None);
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return (PipeConnectResult::NotRunning, None);
                    }
                    if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                        let rem_ms = (deadline - now)
                            .as_millis()
                            .clamp(1, (u32::MAX - 1) as u128) as u32;
                        // SAFETY: wide is a valid NUL-terminated UTF-16 named pipe path.
                        let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), rem_ms) };
                    } else if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                        std::thread::sleep(Duration::from_millis(20).min(deadline - now));
                    } else {
                        return (PipeConnectResult::NotRunning, None);
                    }
                }
            }
        };

        // SAFETY: handle is a valid overlapped named pipe handle returned by CreateFileW and uniquely owned here.
        let Ok(stream) = (unsafe { PipeStream::from_raw_handle(handle) }) else {
            return (PipeConnectResult::NotRunning, None);
        };
        let connected_utc = ProcessInfo::start_bound(wall_clock());

        let mut pid = 0u32;
        let mut session = 0u32;
        // SAFETY: stream.raw_handle() is an open pipe handle and pid/session are valid stack out-pointers.
        let ok_ids = unsafe {
            GetNamedPipeServerProcessId(stream.raw_handle(), &mut pid).is_ok()
                && GetNamedPipeServerSessionId(stream.raw_handle(), &mut session).is_ok()
        };
        // PRIVACY: refuse the pipe unless the server is in our session and its executable matches the expected image.
        if !ok_ids
            || session != ProcessInfo::current_session()
            || ProcessInfo::session_of(pid as i32) != ProcessInfo::current_session()
            || !ProcessInfo::same_path(
                ProcessInfo::image_path_if_started_before(pid as i32, connected_utc)
                    .or_else(|| {
                        ProcessInfo::image_path_while(pid as i32, || !stream.peer_gone())
                    })
                    .as_deref(),
                Some(expected_server_image),
            )
        {
            return (PipeConnectResult::NotTrusted, None);
        }

        let reader = PipeLineReader::new(stream.clone(), 65_536);
        (
            PipeConnectResult::Ok,
            Some(Self {
                stream,
                reader,
                server_pid: pid as i32,
            }),
        )
    }

    pub fn connect_raw(pipe_name: &str, timeout_ms: u32) -> io::Result<PipeStream> {
        let base = PipeNames::base(pipe_name);
        let path = format!(r"\\.\pipe\{base}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let flags = FILE_FLAGS_AND_ATTRIBUTES(
            FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_ANONYMOUS.0,
        );
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        loop {
            // SAFETY: wide is NUL-terminated UTF-16 and flags restrict pipe impersonation to SECURITY_ANONYMOUS.
            match unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    flags,
                    None,
                )
            } {
                // SAFETY: h is a valid overlapped named pipe handle returned by CreateFileW and uniquely owned here.
                Ok(h) => return unsafe { PipeStream::from_raw_handle(h) },
                Err(e) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(crate::win32::win32_to_io(e));
                    }
                    if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                        let rem_ms = (deadline - now)
                            .as_millis()
                            .clamp(1, (u32::MAX - 1) as u128) as u32;
                        // SAFETY: wide is a valid NUL-terminated UTF-16 named pipe path.
                        let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), rem_ms) };
                    } else if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                        std::thread::sleep(Duration::from_millis(20).min(deadline - now));
                    } else {
                        return Err(crate::win32::win32_to_io(e));
                    }
                }
            }
        }
    }

    pub fn write_line(&mut self, line: &str, ct: &CancelToken) -> Result<(), LineError> {
        use zeroize::Zeroize;
        let mut clean = line.replace(['\r', '\n'], " ");
        let res = self.stream.write_line(&clean, None, ct);
        // PRIVACY: zeroize the outbound command buffer because requests can contain unlock passphrases or API keys.
        clean.zeroize();
        res.map_err(LineError::Io)
    }

    pub fn request(&mut self, line: &str, ct: &CancelToken) -> Result<Option<String>, LineError> {
        self.write_line(line, ct)?;
        self.read_line(ct)
    }

    pub fn request_timeout(
        &mut self,
        line: &str,
        timeout: Duration,
        ct: &CancelToken,
    ) -> Result<Option<String>, LineError> {
        let clean = line.replace(['\r', '\n'], " ");
        self.stream.write_line(&clean, Some(timeout), ct)?;
        self.reader.read_line(Self::MAX_RESPONSE_BYTES, Some(timeout), ct)
    }

    pub fn read_line(&mut self, ct: &CancelToken) -> Result<Option<String>, LineError> {
        self.reader.read_line(Self::MAX_RESPONSE_BYTES, None, ct)
    }

    pub fn read_line_timeout(
        &mut self,
        timeout: Duration,
        ct: &CancelToken,
    ) -> Result<Option<String>, LineError> {
        self.reader.read_line(Self::MAX_RESPONSE_BYTES, Some(timeout), ct)
    }

    pub fn close(&self) {
        self.stream.close();
    }
}
