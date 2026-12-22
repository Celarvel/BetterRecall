// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Overlapped Win32 named-pipe handle wrapper with instant cancellation, timeouts, and buffered line reading.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use br_contracts::LineError;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_MORE_DATA,
    ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{ConnectNamedPipe, PeekNamedPipe};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};

use crate::cancel::CancelToken;
use crate::win32::win32_to_io;

struct EventHandle(HANDLE);

// SAFETY: Win32 event handles are kernel objects valid to transfer between threads.
unsafe impl Send for EventHandle {}
// SAFETY: SetEvent and wait calls on a Win32 event handle are thread-safe while EventHandle is alive.
unsafe impl Sync for EventHandle {}

impl EventHandle {
    fn new_manual() -> io::Result<Self> {
        // SAFETY: CreateEventW creates a new unnamed manual-reset event owned by EventHandle.
        let h = unsafe { CreateEventW(None, true, false, None) }.map_err(win32_to_io)?;
        Ok(Self(h))
    }

    fn signal(&self) {
        // SAFETY: self.0 is a live Win32 event handle owned by self.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: EventHandle exclusively owns self.0 and closes it once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct PipeInner {
    handle: HANDLE,
    closed: AtomicBool,
    close_event: EventHandle,
}

// SAFETY: Win32 named pipe handles are kernel objects valid to transfer between threads.
unsafe impl Send for PipeInner {}
// SAFETY: overlapped I/O, CancelIoEx, and PeekNamedPipe on a shared pipe handle are kernel-synchronized, and Drop closes the handle only when the last Arc drops.
unsafe impl Sync for PipeInner {}

impl Drop for PipeInner {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: PipeInner is behind Arc and Drop runs only after all clones and active I/O calls have finished.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[derive(Clone)]
pub struct PipeStream {
    inner: Arc<PipeInner>,
}

impl PipeStream {
    pub unsafe fn from_raw_handle(handle: HANDLE) -> io::Result<Self> {
        let close_event = EventHandle::new_manual().inspect_err(|_| {
            // SAFETY: the caller handed over the only owner of handle, and no stream exists to close it.
            unsafe {
                let _ = CloseHandle(handle);
            }
        })?;
        Ok(Self {
            inner: Arc::new(PipeInner {
                handle,
                closed: AtomicBool::new(false),
                close_event,
            }),
        })
    }

    pub fn raw_handle(&self) -> HANDLE {
        self.inner.handle
    }

    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub fn peer_gone(&self) -> bool {
        if self.is_closed() {
            return true;
        }
        let mut avail = 0u32;
        // SAFETY: self.inner.handle is kept open by self's Arc and avail is a valid stack out-pointer.
        let res = unsafe { PeekNamedPipe(self.inner.handle, None, 0, None, Some(&mut avail), None) };
        match res {
            Ok(()) => false,
            Err(e) => [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA]
                .iter()
                .any(|c| e.code() == c.to_hresult()),
        }
    }

    pub fn close(&self) {
        if !self.inner.closed.swap(true, Ordering::AcqRel) {
            self.inner.close_event.signal();
            // SAFETY: self.inner.handle stays open until the last Arc drops, so cancelling pending I/O is sound.
            unsafe {
                let _ = CancelIoEx(self.inner.handle, None);
            }
        }
    }

    pub fn wait_for_connection(&self, ct: &CancelToken) -> io::Result<()> {
        if self.is_closed() || ct.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let io_ev = EventHandle::new_manual()?;
        let cancel_ev = Arc::new(EventHandle::new_manual()?);
        let mut ov = OVERLAPPED {
            hEvent: io_ev.0,
            ..Default::default()
        };
        // SAFETY: self.inner.handle is open, ov and io_ev stay pinned on the stack until wait_overlapped completes or cancels the I/O.
        match unsafe { ConnectNamedPipe(self.inner.handle, Some(&mut ov)) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                self.wait_overlapped(&io_ev, cancel_ev, &ov, None, ct)
                    .map(|_| ())
            }
            Err(e) => Err(win32_to_io(e)),
        }
    }

    pub fn read(&self, buf: &mut [u8], timeout: Option<Duration>, ct: &CancelToken) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.is_closed() || ct.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let io_ev = EventHandle::new_manual()?;
        let cancel_ev = Arc::new(EventHandle::new_manual()?);
        let mut ov = OVERLAPPED {
            hEvent: io_ev.0,
            ..Default::default()
        };
        // SAFETY: self.inner.handle is open, and buf, ov, and io_ev remain alive until overlapped I/O completes or is cancelled.
        match unsafe { ReadFile(self.inner.handle, Some(buf), None, Some(&mut ov)) } {
            Ok(()) => self.finished_read(&ov),
            Err(e) if is_more_data(&e) => self.finished_read(&ov),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                match self.wait_overlapped(&io_ev, cancel_ev, &ov, timeout, ct) {
                    Ok(n) => Ok(n as usize),
                    Err(err) if is_eof_io(&err) => Ok(0),
                    Err(err) => Err(err),
                }
            }
            Err(e) if is_eof_win32(&e) => Ok(0),
            Err(e) => Err(win32_to_io(e)),
        }
    }

    fn finished_read(&self, ov: &OVERLAPPED) -> io::Result<usize> {
        let mut n = 0u32;
        // SAFETY: ReadFile already completed the overlapped I/O of ov on this live handle and n is a valid stack out-pointer.
        match unsafe { GetOverlappedResult(self.inner.handle, ov, &mut n, true) } {
            Ok(()) => Ok(n as usize),
            Err(e) if is_more_data(&e) => Ok(n as usize),
            Err(e) if is_eof_win32(&e) => Ok(0),
            Err(e) => Err(win32_to_io(e)),
        }
    }

    pub fn write_all(&self, mut buf: &[u8], timeout: Option<Duration>, ct: &CancelToken) -> io::Result<()> {
        while !buf.is_empty() {
            if self.is_closed() || ct.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let io_ev = EventHandle::new_manual()?;
            let cancel_ev = Arc::new(EventHandle::new_manual()?);
            let mut ov = OVERLAPPED {
                hEvent: io_ev.0,
                ..Default::default()
            };
            // SAFETY: self.inner.handle is open, and buf, ov, and io_ev remain alive until overlapped I/O completes or is cancelled.
            let written = match unsafe { WriteFile(self.inner.handle, Some(buf), None, Some(&mut ov)) } {
                Ok(()) => {
                    let mut n = 0u32;
                    // SAFETY: WriteFile initiated overlapped I/O using ov on this live handle and n is a valid stack out-pointer.
                    unsafe { GetOverlappedResult(self.inner.handle, &ov, &mut n, true) }
                        .map_err(win32_to_io)?;
                    n as usize
                }
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    self.wait_overlapped(&io_ev, cancel_ev, &ov, timeout, ct)? as usize
                }
                Err(e) => return Err(win32_to_io(e)),
            };
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "pipe write returned 0 bytes"));
            }
            buf = &buf[written..];
        }
        Ok(())
    }

    pub fn write_line(&self, line: &str, timeout: Option<Duration>, ct: &CancelToken) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        self.write_all(&bytes, timeout, ct)
    }

    fn wait_overlapped(
        &self,
        io_ev: &EventHandle,
        cancel_ev: Arc<EventHandle>,
        ov: &OVERLAPPED,
        timeout: Option<Duration>,
        ct: &CancelToken,
    ) -> io::Result<u32> {
        let cancel_ev_cb = cancel_ev.clone();
        let _reg = ct.on_cancel(move || cancel_ev_cb.signal());

        let handles = [io_ev.0, self.inner.close_event.0, cancel_ev.0];
        let wait_ms = match timeout {
            Some(d) => d.as_millis().min((u32::MAX - 1) as u128) as u32,
            None => INFINITE,
        };
        // SAFETY: all three handles in handles are live Win32 event handles owned for the duration of this wait.
        let wait = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut n = 0u32;
            // SAFETY: io_ev was signaled for ov on this live handle; waiting for completion ensures the kernel no longer touches ov or the caller's buffer.
            match unsafe { GetOverlappedResult(self.inner.handle, ov, &mut n, true) } {
                Ok(()) => Ok(n),
                Err(e) if is_more_data(&e) => Ok(n),
                Err(e) => Err(win32_to_io(e)),
            }
        } else {
            // SAFETY: self.inner.handle is open and ov points to the pending overlapped operation being cancelled.
            unsafe {
                let _ = CancelIoEx(self.inner.handle, Some(ov));
            }
            let mut n = 0u32;
            // SAFETY: waiting on GetOverlappedResult after CancelIoEx guarantees the kernel releases ov and the caller's buffer before this function returns.
            match unsafe { GetOverlappedResult(self.inner.handle, ov, &mut n, true) } {
                Ok(()) => Ok(n),
                Err(e) if is_more_data(&e) => Ok(n),
                Err(e) if e.code() == ERROR_OPERATION_ABORTED.to_hresult() => {
                    if wait == WAIT_TIMEOUT {
                        Err(io::Error::new(io::ErrorKind::TimedOut, "pipe operation timed out"))
                    } else {
                        Err(io::Error::new(io::ErrorKind::Interrupted, "pipe operation cancelled"))
                    }
                }
                Err(e) => Err(win32_to_io(e)),
            }
        }
    }
}

pub struct PipeLineReader {
    stream: PipeStream,
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl PipeLineReader {
    pub fn new(stream: PipeStream, capacity: usize) -> Self {
        Self {
            stream,
            buf: vec![0u8; capacity.max(1)],
            start: 0,
            end: 0,
        }
    }

    pub fn stream(&self) -> &PipeStream {
        &self.stream
    }

    pub fn read_line(
        &mut self,
        max_bytes: usize,
        timeout: Option<Duration>,
        ct: &CancelToken,
    ) -> Result<Option<String>, LineError> {
        self.read_line_with(|_| max_bytes, timeout, ct)
    }

    pub fn read_line_with(
        &mut self,
        max_bytes: impl Fn(&[u8]) -> usize,
        timeout: Option<Duration>,
        ct: &CancelToken,
    ) -> Result<Option<String>, LineError> {
        let mut acc = Vec::new();
        loop {
            if self.start == self.end {
                self.start = 0;
                match self.stream.read(&mut self.buf, timeout, ct) {
                    Ok(0) => {
                        self.end = 0;
                        return if acc.is_empty() {
                            Ok(None)
                        } else {
                            Ok(Some(decode_line(&acc)))
                        };
                    }
                    Ok(n) => self.end = n,
                    Err(e) => return Err(LineError::Io(e)),
                }
            }
            let slice = &self.buf[self.start..self.end];
            let nl = slice.iter().position(|&b| b == b'\n');
            let take = nl.unwrap_or(slice.len());
            acc.extend_from_slice(&slice[..take]);
            let max = max_bytes(&acc);
            if acc.len() > max {
                return Err(LineError::TooLong(max));
            }
            self.start += take;
            if nl.is_some() {
                self.start += 1;
                return Ok(Some(decode_line(&acc)));
            }
        }
    }
}

fn decode_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let trimmed = s.strip_prefix('\u{FEFF}').unwrap_or(&s);
    trimmed.replace('\r', "")
}

fn is_eof_win32(e: &windows::core::Error) -> bool {
    let c = e.code();
    c == ERROR_BROKEN_PIPE.to_hresult()
        || c == ERROR_PIPE_NOT_CONNECTED.to_hresult()
        || c == ERROR_HANDLE_EOF.to_hresult()
        || c == ERROR_NO_DATA.to_hresult()
}

fn is_more_data(e: &windows::core::Error) -> bool {
    e.code() == ERROR_MORE_DATA.to_hresult()
}

fn is_eof_io(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(109) | Some(232) | Some(233) | Some(38)
    )
}
