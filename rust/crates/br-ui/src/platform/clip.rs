// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the replay player plays: a file, or a saved replay that the agent decrypts piece by piece into memory.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use br_contracts::{REPLAY_PART_BYTES, ReplayPart};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, Ref, implement};
use zeroize::Zeroizing;

const PART: u64 = REPLAY_PART_BYTES as u64;
const PARTS_KEPT: usize = 12;

type ReadPart = Box<dyn Fn(u64) -> Result<ReplayPart, String> + Send + Sync>;

#[derive(Clone)]
pub enum Clip {
    File(PathBuf),
    Parts(Arc<Parts>),
}

impl Clip {
    pub fn parts(read: impl Fn(u64) -> Result<ReplayPart, String> + Send + Sync + 'static) -> Self {
        Self::Parts(Arc::new(Parts { read: Box::new(read), state: Mutex::default() }))
    }
}

#[derive(Default)]
struct PartsState {
    total: Option<u64>,
    kept: VecDeque<(u64, Zeroizing<Vec<u8>>)>,
    error: Option<String>,
}

pub struct Parts {
    read: ReadPart,
    state: Mutex<PartsState>,
}

impl Parts {
    fn state(&self) -> MutexGuard<'_, PartsState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // PRIVACY: only a few decrypted pieces stay in memory; they are wiped when newer ones replace them and when the player closes or lets go of the clip.
    pub fn forget(&self) {
        self.state().kept.clear();
    }

    pub fn take_error(&self) -> Option<String> {
        self.state().error.take()
    }

    fn fetch(&self, st: &mut PartsState, index: u64) -> Result<(), ()> {
        if let Some(i) = st.kept.iter().position(|(n, _)| *n == index) {
            if let Some(part) = st.kept.remove(i) {
                st.kept.push_back(part);
            }
            return Ok(());
        }
        let part = (self.read)(index * PART).map_err(|e| st.error = Some(e))?;
        let bytes = Zeroizing::new(part.bytes);
        let want = part.total.saturating_sub(index * PART).min(PART);
        if st.total.is_some_and(|t| t != part.total) || bytes.len() as u64 != want {
            st.error = Some(crate::i18n::tr("The replay could not be read.").to_string());
            return Err(());
        }
        st.total = Some(part.total);
        if st.kept.len() == PARTS_KEPT {
            st.kept.pop_front();
        }
        st.kept.push_back((index, bytes));
        Ok(())
    }

    fn total(&self) -> Result<u64, ()> {
        let mut st = self.state();
        if st.total.is_none() {
            self.fetch(&mut st, 0)?;
        }
        st.total.ok_or(())
    }

    fn read_at(&self, at: u64, out: &mut [u8]) -> Result<usize, ()> {
        let total = self.total()?;
        let mut done = 0;
        while done < out.len() && at + (done as u64) < total {
            let pos = at + done as u64;
            let mut st = self.state();
            self.fetch(&mut st, pos / PART)?;
            let (_, bytes) = st.kept.back().ok_or(())?;
            let from = (pos % PART) as usize;
            let n = (bytes.len() - from).min(out.len() - done);
            out[done..done + n].copy_from_slice(&bytes[from..from + n]);
            done += n;
        }
        Ok(done)
    }
}

#[implement(IStream)]
struct PartStream {
    parts: Arc<Parts>,
    pos: Mutex<u64>,
}

pub fn stream(parts: &Arc<Parts>) -> IStream {
    PartStream { parts: Arc::clone(parts), pos: Mutex::new(0) }.into()
}

#[allow(non_snake_case)]
impl ISequentialStream_Impl for PartStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        let mut pos = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 0;
        if cb > 0 && !pv.is_null() {
            // SAFETY: the caller gives cb writable bytes at pv for the length of this call.
            let out = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
            match self.parts.read_at(*pos, out) {
                Ok(read) => n = read,
                Err(()) => return E_FAIL,
            }
        }
        *pos += n as u64;
        if !pcbread.is_null() {
            // SAFETY: pcbread is a non-null out-pointer from the caller.
            unsafe { *pcbread = n as u32 };
        }
        S_OK
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

#[allow(non_snake_case)]
impl IStream_Impl for PartStream_Impl {
    fn Seek(&self, by: i64, origin: STREAM_SEEK, new: *mut u64) -> windows::core::Result<()> {
        let mut pos = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        let from = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *pos,
            STREAM_SEEK_END => self.parts.total().map_err(|()| E_FAIL)?,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *pos = from.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        if !new.is_null() {
            // SAFETY: new is a non-null out-pointer from the caller.
            unsafe { *new = *pos };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        let total = self.parts.total().map_err(|()| E_FAIL)?;
        if out.is_null() {
            return Err(E_FAIL.into());
        }
        // SAFETY: out is a non-null out-pointer to one STATSTG from the caller.
        unsafe { out.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: total, ..Default::default() }) };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let pos = *self.pos.lock().unwrap_or_else(|e| e.into_inner());
        Ok(PartStream { parts: Arc::clone(&self.parts), pos: Mutex::new(pos) }.into())
    }
}
