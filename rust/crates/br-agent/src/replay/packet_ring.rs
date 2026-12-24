// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Native-memory ring buffer for encoded video/audio packets.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock,
    VirtualUnlock,
};
use zeroize::Zeroize;

use crate::util::AgentLog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingPacket {
    pub offset: usize,
    pub length: usize,
    pub pts: i64,
    pub key: bool,
    pub format: i32,
    pub seq: u64,
}

struct RingInner {
    base: *mut u8,
    committed: usize,
    head: usize,
    packets: VecDeque<RingPacket>,
    next_seq: u64,
    pin_seq: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingMoved;

pub struct RingPin<'a> {
    ring: &'a PacketRing,
}

impl Drop for RingPin<'_> {
    fn drop(&mut self) {
        self.ring
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pin_seq = None;
    }
}

// SAFETY: base is an owned VirtualAlloc reservation freed only in Drop under PacketRing::inner, which serializes all access.
unsafe impl Send for RingInner {}

pub struct PacketRing {
    capacity: usize,
    window_ticks: i64,
    lock_memory: bool,
    lock_failed: AtomicBool,
    inner: Mutex<RingInner>,
}

impl PacketRing {
    const COMMIT_CHUNK: usize = 1 << 20;

    pub fn rounded_capacity(capacity_bytes: usize) -> usize {
        capacity_bytes
            .max(Self::COMMIT_CHUNK)
            .div_ceil(Self::COMMIT_CHUNK)
            * Self::COMMIT_CHUNK
    }

    fn ticks(window: Duration) -> i64 {
        (window.as_nanos() / 100) as i64
    }

    pub fn same_shape(&self, capacity_bytes: usize, window: Duration, lock_memory: bool) -> bool {
        self.capacity == Self::rounded_capacity(capacity_bytes)
            && self.window_ticks == Self::ticks(window)
            && self.lock_memory == lock_memory
    }

    pub fn same_window(&self, window: Duration, lock_memory: bool) -> bool {
        self.window_ticks == Self::ticks(window) && self.lock_memory == lock_memory
    }

    pub fn resized(&self, capacity_bytes: usize) -> Result<Self, String> {
        let window = Duration::from_nanos(self.window_ticks.max(0) as u64 * 100);
        let out = Self::new(capacity_bytes, window, self.lock_memory)?;
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut broken = false;
        for p in &g.packets {
            if broken && !p.key {
                continue;
            }
            // SAFETY: every live packet lies within the committed bytes of g.base, and the ring stays locked while it is read.
            let data = unsafe { std::slice::from_raw_parts(g.base.add(p.offset), p.length) };
            broken = !out.write(data, p.pts, p.key, p.format);
        }
        drop(g);
        Ok(out)
    }

    pub fn new(capacity_bytes: usize, window: Duration, lock_memory: bool) -> Result<Self, String> {
        let cap = Self::rounded_capacity(capacity_bytes);
        let window_ticks = Self::ticks(window);
        // SAFETY: Reserving virtual address space with address None takes no borrowed pointers; null return is checked below.
        let base = unsafe { VirtualAlloc(None, cap, MEM_RESERVE, PAGE_READWRITE) };
        if base.is_null() {
            // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
            let err = unsafe { GetLastError().0 };
            return Err(format!("PacketRing reserve of {cap} bytes failed ({err})."));
        }
        Ok(Self {
            capacity: cap,
            window_ticks,
            lock_memory,
            lock_failed: AtomicBool::new(false),
            inner: Mutex::new(RingInner {
                base: base.cast::<u8>(),
                committed: 0,
                head: 0,
                packets: VecDeque::new(),
                next_seq: 0,
                pin_seq: None,
            }),
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn committed_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .committed
    }

    pub fn lock_failed(&self) -> bool {
        self.lock_failed.load(Ordering::Acquire)
    }

    pub fn lock_memory(&self) -> bool {
        self.lock_memory
    }

    pub fn count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .packets
            .len()
    }

    pub fn live_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .packets
            .iter()
            .map(|p| p.length)
            .sum()
    }

    pub fn newest_pts(&self) -> Option<i64> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .packets
            .back()
            .map(|p| p.pts)
    }

    pub fn oldest_pts(&self) -> Option<i64> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .packets
            .front()
            .map(|p| p.pts)
    }

    pub fn write(&self, data: &[u8], pts: i64, key: bool, format: i32) -> bool {
        if data.is_empty() || data.len() > self.capacity {
            return false;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.write_locked(&mut g, data, pts, key, format)
    }

    fn write_locked(&self, g: &mut RingInner, data: &[u8], pts: i64, key: bool, format: i32) -> bool {
        if g.base.is_null() {
            return false;
        }
        self.evict_by_time(g, pts);
        let offset = loop {
            if let Some(off) = self.try_place(g, data.len()) {
                break off;
            }
            if g.packets.is_empty() {
                g.head = 0;
                continue;
            }
            g.packets.pop_front();
        };
        if !self.ensure_committed(g, offset + data.len()) {
            return false;
        }
        // SAFETY: ensure_committed verified offset + data.len() <= g.committed <= capacity, inner is locked, and data does not overlap g.base.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), g.base.add(offset), data.len());
        }
        g.head = offset + data.len();
        let seq = g.next_seq;
        g.next_seq += 1;
        g.packets.push_back(RingPacket {
            offset,
            length: data.len(),
            pts,
            key,
            format,
            seq,
        });
        true
    }

    fn try_place(&self, g: &mut RingInner, len: usize) -> Option<usize> {
        if g.packets.is_empty() {
            g.head = 0;
            return (len <= self.capacity).then_some(0);
        }
        let tail = g.packets.front().unwrap().offset;
        if g.head > tail {
            let live = g.head - tail;
            if tail >= len && tail >= live {
                return Some(0);
            }
            if self.capacity - g.head >= len {
                return Some(g.head);
            }
            if tail >= len {
                return Some(0);
            }
            return None;
        }
        if tail - g.head >= len {
            Some(g.head)
        } else {
            None
        }
    }

    fn evict_by_time(&self, g: &mut RingInner, newest_pts: i64) {
        if self.window_ticks <= 0 {
            return;
        }
        let cutoff = newest_pts.saturating_sub(self.window_ticks);
        if let Some(mut idx) = window_start(&g.packets, cutoff) {
            if let (Some(pin), Some(front)) = (g.pin_seq, g.packets.front()) {
                idx = idx.min(pin.saturating_sub(front.seq) as usize);
            }
            g.packets.drain(..idx);
        }
    }

    fn ensure_committed(&self, g: &mut RingInner, end: usize) -> bool {
        if end <= g.committed {
            return true;
        }
        let new_committed = self
            .capacity
            .min(end.div_ceil(Self::COMMIT_CHUNK) * Self::COMMIT_CHUNK);
        let size = new_committed - g.committed;
        // SAFETY: g.committed + size equals new_committed <= capacity, which lies within the reserved g.base region.
        let ptr = unsafe {
            VirtualAlloc(
                Some(g.base.add(g.committed).cast::<c_void>()),
                size,
                MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        if ptr.is_null() {
            AgentLog::warn("PacketRing commit failed.");
            return false;
        }
        // PRIVACY: Pin committed replay ring pages in RAM when lock_memory is enabled so encoded screen packets are not paged to disk.
        if self.lock_memory
            // SAFETY: g.base.add(g.committed) for size bytes was just committed above and stays valid until Drop unlocks it.
            && unsafe { VirtualLock(g.base.add(g.committed).cast::<c_void>(), size) }.is_err()
            && !self.lock_failed.swap(true, Ordering::AcqRel)
        {
            // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
            let err = unsafe { GetLastError().0 };
            // PRIVACY: logged once (guarded by the lock_failed latch), at error so it is visible at the default log level and matches the user alert.
            AgentLog::error(&format!(
                "replay ring VirtualLock failed ({err}): replay video can be paged to disk"
            ));
        }
        g.committed = new_committed;
        true
    }

    pub fn snapshot(&self, from_pts: i64) -> RingSnapshot {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() {
            return RingSnapshot::empty();
        }
        let Some(start) = window_start(&g.packets, from_pts) else {
            return RingSnapshot::empty();
        };
        let total: usize = g.packets.iter().skip(start).map(|p| p.length).sum();
        let count = g.packets.len() - start;
        let mut snap = RingSnapshot::new(total, count, self.lock_memory);
        let mut pos = 0usize;
        for p in g.packets.iter().skip(start) {
            // SAFETY: Every live packet lies within g.committed, snap.buf has total bytes equal to the sum of p.length, and the buffers do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    g.base.add(p.offset),
                    snap.buf.as_mut_ptr().add(pos),
                    p.length,
                );
            }
            snap.packets.push(RingPacket {
                offset: pos,
                length: p.length,
                pts: p.pts,
                key: p.key,
                format: p.format,
                seq: p.seq,
            });
            pos += p.length;
        }
        snap
    }

    pub fn index(&self, from_pts: i64) -> (Vec<RingPacket>, RingPin<'_>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let list: Vec<RingPacket> = if g.base.is_null() {
            Vec::new()
        } else {
            match window_start(&g.packets, from_pts) {
                Some(start) => g.packets.iter().skip(start).copied().collect(),
                None => Vec::new(),
            }
        };
        g.pin_seq = list.first().map(|p| p.seq);
        (list, RingPin { ring: self })
    }

    pub fn read_into(&self, pk: &[RingPacket], out: &mut LockedScratch) -> Result<(), RingMoved> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let total: usize = pk.iter().map(|p| p.length).sum();
        out.prepare(total);
        let Some(first) = pk.first() else {
            return Ok(());
        };
        let last = pk[pk.len() - 1];
        let present = !g.base.is_null()
            && g.packets.front().is_some_and(|f| f.seq <= first.seq)
            && g.packets.back().is_some_and(|b| b.seq >= last.seq);
        if !present {
            return Err(RingMoved);
        }
        let mut pos = 0usize;
        for p in pk {
            if p.offset + p.length > g.committed {
                return Err(RingMoved);
            }
            // SAFETY: p.offset + p.length <= g.committed was checked above, out.prepare(total) sized out.buf for all pk, and the buffers do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    g.base.add(p.offset),
                    out.buf.as_mut_ptr().add(pos),
                    p.length,
                );
            }
            pos += p.length;
        }
        Ok(())
    }

    pub fn advance_pin(&self, seq: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pin) = g.pin_seq
            && seq > pin
        {
            g.pin_seq = Some(seq);
        }
    }

    pub fn formats_in_use(&self) -> HashSet<i32> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.packets.iter().map(|p| p.format).collect()
    }

    // PRIVACY: Zeroize all committed replay ring memory on clear or panic so video packets cannot linger in RAM.
    pub fn clear(&self) {
        Self::wipe(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn wipe(g: &mut RingInner) {
        if !g.base.is_null() && g.committed > 0 {
            // SAFETY: g.base is non-null with g.committed writable committed bytes held exclusively under inner.
            unsafe {
                std::ptr::write_bytes(g.base, 0, g.committed);
            }
        }
        g.packets.clear();
        g.head = 0;
    }

    // PRIVACY: every recorded picture is wiped from memory; black key pictures at the old key times and at the end of each run keep the time line, and a format without a black picture is dropped.
    pub fn black_out(&self, black: &HashMap<i32, Vec<u8>>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let marks: Vec<(i64, i32)> = g
            .packets
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                p.key
                    || g.packets.get(i + 1).is_none_or(|n| {
                        n.format != p.format || n.pts - p.pts > PAUSE_GAP_TICKS
                    })
            })
            .map(|(_, p)| (p.pts, p.format))
            .collect();
        Self::wipe(&mut g);
        for (pts, format) in marks {
            if let Some(data) = black.get(&format).filter(|d| (1..=self.capacity).contains(&d.len())) {
                self.write_locked(&mut g, data, pts, true, format);
            }
        }
    }

    pub fn nonzero_span_for_test(&self) -> usize {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() || g.committed == 0 {
            return 0;
        }
        // SAFETY: g.base is non-null with g.committed committed initialized bytes and inner prevents concurrent writes.
        unsafe { std::slice::from_raw_parts(g.base, g.committed) }
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |i| i + 1)
    }

    pub fn committed_bytes_all_zero_for_test(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() || g.committed == 0 {
            return true;
        }
        // SAFETY: g.base is non-null with g.committed committed initialized bytes and inner prevents concurrent writes.
        unsafe { std::slice::from_raw_parts(g.base, g.committed) }
            .iter()
            .all(|&b| b == 0)
    }
}

impl Drop for PacketRing {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() {
            return;
        }
        if g.committed > 0 {
            // PRIVACY: Zeroize committed replay ring pages before unlocking and freeing the allocation.
            // SAFETY: g.base is non-null with g.committed writable committed bytes owned exclusively during Drop.
            unsafe {
                std::ptr::write_bytes(g.base, 0, g.committed);
                if self.lock_memory {
                    let _ = VirtualUnlock(g.base.cast::<c_void>(), g.committed);
                }
            }
        }
        // SAFETY: g.base was allocated by VirtualAlloc(MEM_RESERVE) and is released once here before being nulled.
        unsafe {
            let _ = VirtualFree(g.base.cast::<c_void>(), 0, MEM_RELEASE);
        }
        g.base = std::ptr::null_mut();
        g.packets.clear();
    }
}

pub struct RingSnapshot {
    packets: Vec<RingPacket>,
    buf: Vec<u8>,
    locked: bool,
    lock_failed: bool,
}

impl RingSnapshot {
    pub fn empty() -> Self {
        Self {
            packets: Vec::new(),
            buf: Vec::new(),
            locked: false,
            lock_failed: false,
        }
    }

    pub fn new(size: usize, count: usize, lock_memory: bool) -> Self {
        let buf = vec![0u8; size];
        let mut locked = false;
        let mut lock_failed = false;
        if lock_memory && size > 0 {
            // SAFETY: buf is a live heap allocation of size bytes and Drop unlocks it before buf is freed.
            if unsafe { VirtualLock(buf.as_ptr().cast::<c_void>(), size) }.is_ok() {
                locked = true;
            } else {
                lock_failed = true;
                // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
                let err = unsafe { GetLastError().0 };
                AgentLog::warn(&format!(
                    "replay snapshot VirtualLock failed ({err}): the clip being saved can be paged to disk"
                ));
            }
        }
        Self {
            packets: Vec::with_capacity(count),
            buf,
            locked,
            lock_failed,
        }
    }

    pub fn from_packets(items: &[(&[u8], i64, bool, i32)]) -> Self {
        let total: usize = items.iter().map(|(d, _, _, _)| d.len()).sum();
        let mut snap = Self::new(total, items.len(), false);
        let mut pos = 0usize;
        for &(data, pts, key, format) in items {
            snap.buf[pos..pos + data.len()].copy_from_slice(data);
            snap.packets.push(RingPacket {
                offset: pos,
                length: data.len(),
                pts,
                key,
                format,
                seq: snap.packets.len() as u64,
            });
            pos += data.len();
        }
        snap
    }

    pub fn lock_failed(&self) -> bool {
        self.lock_failed
    }

    pub fn packets(&self) -> &[RingPacket] {
        &self.packets
    }

    pub fn size(&self) -> usize {
        self.buf.len()
    }

    pub fn data(&self, p: RingPacket) -> &[u8] {
        &self.buf[p.offset..p.offset + p.length]
    }
}

impl Drop for RingSnapshot {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            let len = self.buf.len();
            let ptr = self.buf.as_ptr();
            // PRIVACY: Zeroize snapshot packet bytes before unlocking and freeing RAM.
            self.buf.zeroize();
            if self.locked {
                // SAFETY: ptr and len match the exact buf region locked in RingSnapshot::new and buf is still alive.
                unsafe {
                    let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
                }
            }
        }
    }
}

pub struct LockedScratch {
    buf: Vec<u8>,
    len: usize,
    lock_memory: bool,
    locked: bool,
}

impl LockedScratch {
    pub fn new(lock_memory: bool) -> Self {
        Self {
            buf: Vec::new(),
            len: 0,
            lock_memory,
            locked: false,
        }
    }

    pub fn prepare(&mut self, size: usize) {
        if size > self.buf.len() {
            self.release();
            let cap = size.next_power_of_two().max(1 << 20);
            self.buf = vec![0u8; cap];
            if self.lock_memory {
                // SAFETY: self.buf is a live heap allocation of cap bytes and release() unlocks it before freeing.
                if unsafe { VirtualLock(self.buf.as_ptr().cast::<c_void>(), cap) }.is_ok() {
                    self.locked = true;
                } else {
                    // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
                    let err = unsafe { GetLastError().0 };
                    AgentLog::warn(&format!(
                        "replay export VirtualLock failed ({err}): the clip being saved can be paged to disk"
                    ));
                }
            }
        }
        self.len = size;
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }

    pub fn wipe(&mut self) {
        self.buf.iter_mut().for_each(|b| *b = 0);
        self.len = 0;
    }

    pub fn all_zero_for_test(&self) -> bool {
        self.buf.iter().all(|&b| b == 0)
    }

    fn release(&mut self) {
        if !self.buf.is_empty() {
            let len = self.buf.len();
            let ptr = self.buf.as_ptr();
            // PRIVACY: Zeroize export scratch bytes before unlocking and dropping the buffer.
            self.buf.zeroize();
            if self.locked {
                // SAFETY: ptr and len match the exact self.buf region locked in prepare() and self.buf stays alive until after this call.
                unsafe {
                    let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
                }
            }
        }
        self.buf = Vec::new();
        self.locked = false;
        self.len = 0;
    }
}

impl Drop for LockedScratch {
    fn drop(&mut self) {
        self.release();
    }
}

fn window_start(packets: &VecDeque<RingPacket>, cutoff: i64) -> Option<usize> {
    let mut last_key: Option<usize> = None;
    for (i, p) in packets.iter().enumerate() {
        if p.pts <= cutoff {
            if p.key {
                last_key = Some(i);
            }
            continue;
        }
        let Some(k) = last_key else {
            if p.key {
                return Some(i);
            }
            continue;
        };
        let gap = p.pts - packets[i - 1].pts;
        if gap <= PAUSE_GAP_TICKS {
            return Some(k);
        }
        return packets.iter().skip(i).position(|x| x.key).map(|n| i + n);
    }
    last_key
}

const PAUSE_GAP_TICKS: i64 = 20_000_000;
