// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Access to the backup file on a drive or network folder that may stop answering at any time.

use std::cell::RefCell;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::Threading::{GetCurrentThreadId, OpenThread, THREAD_TERMINATE};

#[derive(Default)]
pub struct TargetIo {
    now: Mutex<Option<(u32, Instant)>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<TargetIo>>> = const { RefCell::new(None) };
}

pub struct Entered;

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.with(|c| c.borrow_mut().take());
    }
}

impl TargetIo {
    pub fn enter(self: &Arc<Self>) -> Entered {
        CURRENT.with(|c| *c.borrow_mut() = Some(self.clone()));
        Entered
    }

    pub fn waiting(&self) -> Option<Duration> {
        self.now.lock().unwrap_or_else(|e| e.into_inner()).map(|(_, since)| since.elapsed())
    }

    // LOCK: held during the call, so the thread cannot leave the access to the target and start a write to the store that would then be cancelled.
    pub fn cancel(&self) {
        let now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let Some((thread, _)) = *now else {
            return;
        };
        // SAFETY: the thread id is that of a live thread, because it cannot leave `at_target` while `now` is locked; the handle is closed once.
        unsafe {
            if let Ok(h) = OpenThread(THREAD_TERMINATE, false, thread) {
                let _ = CancelSynchronousIo(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

struct Leaving(Arc<TargetIo>);

impl Drop for Leaving {
    fn drop(&mut self) {
        *self.0.now.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub fn at_target<T>(f: impl FnOnce() -> T) -> T {
    let Some(io) = CURRENT.with(|c| c.borrow().clone()) else {
        return f();
    };
    // SAFETY: GetCurrentThreadId has no preconditions.
    *io.now.lock().unwrap_or_else(|e| e.into_inner()) = Some((unsafe { GetCurrentThreadId() }, Instant::now()));
    let _leaving = Leaving(io);
    f()
}

pub struct TargetFile(File);

impl From<File> for TargetFile {
    fn from(f: File) -> Self {
        Self(f)
    }
}

impl TargetFile {
    pub fn metadata(&self) -> io::Result<Metadata> {
        at_target(|| self.0.metadata())
    }

    pub fn sync_all(&self) -> io::Result<()> {
        at_target(|| self.0.sync_all())
    }
}

impl Read for TargetFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        at_target(|| self.0.read(buf))
    }
}

impl Write for TargetFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        at_target(|| self.0.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for TargetFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        at_target(|| self.0.seek(to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::CreatePipe;

    #[test]
    fn a_target_that_does_not_answer_can_be_left() {
        let _why = br_testwhy::why!("F4: a network folder that hung kept the backup thread, and quit waited for it; the blocked access is cancelled from outside");
        let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
        // SAFETY: both handles are writable and become owned files once.
        let (read, write) = unsafe {
            CreatePipe(&mut r, &mut w, None, 0).unwrap();
            (File::from_raw_handle(r.0), File::from_raw_handle(w.0))
        };
        let io = Arc::new(TargetIo::default());
        let blocked = io.clone();
        let t = std::thread::spawn(move || {
            let _in = blocked.enter();
            TargetFile::from(read).read_exact(&mut [0u8; 1])
        });
        while io.waiting().is_none_or(|d| d < Duration::from_millis(200)) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!t.is_finished());
        let from = Instant::now();
        while !t.is_finished() && from.elapsed() < Duration::from_secs(10) {
            io.cancel();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(from.elapsed() < Duration::from_secs(2), "{:?}", from.elapsed());
        assert!(t.join().unwrap().is_err());
        assert!(io.waiting().is_none());
        drop(write);
    }
}
