// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Native-memory ring buffer for encoded video/audio packets (`Replay\PacketRing.cs`).

use std::collections::{HashSet, VecDeque};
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

/// Packet descriptor. `pts` is in 100 ns units (QPC-derived). Holds no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingPacket {
    pub offset: usize,
    pub length: usize,
    pub pts: i64,
    pub key: bool,
    pub format: i32,
    /// 0.4.6 N3: write order in the ring (never reused, also not after `clear`).
    pub seq: u64,
}

struct RingInner {
    base: *mut u8,
    committed: usize,
    head: usize,
    packets: VecDeque<RingPacket>,
    next_seq: u64,
    /// 0.4.6 N3: time eviction keeps packets with `seq >= pin_seq` while an export reads them.
    pin_seq: Option<u64>,
}

/// 0.4.6 N3: the ring dropped packets an export still needed (capacity eviction or panic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingMoved;

/// Clears the ring's export pin on drop.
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

// SAFETY: `base` points to VirtualAlloc'd memory owned exclusively by `RingInner` under `Mutex`.
unsafe impl Send for RingInner {}

/// Encoded packets of one track in reserved VirtualAlloc memory committed on demand.
/// With `lock_memory`, each committed chunk is `VirtualLock`'d.
/// Eviction keeps whole GOPs: the oldest kept packet is the last keyframe at or before `newest - window`.
pub struct PacketRing {
    capacity: usize,
    window_ticks: i64,
    lock_memory: bool,
    lock_failed: AtomicBool,
    inner: Mutex<RingInner>,
}

impl PacketRing {
    const COMMIT_CHUNK: usize = 1 << 20;

    /// The reserved size `new` uses for a requested capacity (whole 1 MiB commit chunks).
    pub fn rounded_capacity(capacity_bytes: usize) -> usize {
        capacity_bytes
            .max(Self::COMMIT_CHUNK)
            .div_ceil(Self::COMMIT_CHUNK)
            * Self::COMMIT_CHUNK
    }

    fn ticks(window: Duration) -> i64 {
        (window.as_nanos() / 100) as i64
    }

    /// True when a ring built with these arguments would equal this one, so it can be kept (S1-7).
    pub fn same_shape(&self, capacity_bytes: usize, window: Duration, lock_memory: bool) -> bool {
        self.capacity == Self::rounded_capacity(capacity_bytes)
            && self.window_ticks == Self::ticks(window)
            && self.lock_memory == lock_memory
    }

    pub fn new(capacity_bytes: usize, window: Duration, lock_memory: bool) -> Result<Self, String> {
        let cap = Self::rounded_capacity(capacity_bytes);
        let window_ticks = Self::ticks(window);
        let base = unsafe { VirtualAlloc(None, cap, MEM_RESERVE, PAGE_READWRITE) };
        if base.is_null() {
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

    /// True when committed chunks are `VirtualLock`ed.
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

    /// Appends one packet. Returns `false` when the packet is empty or larger than the ring.
    pub fn write(&self, data: &[u8], pts: i64, key: bool, format: i32) -> bool {
        if data.is_empty() || data.len() > self.capacity {
            return false;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() {
            return false;
        }
        self.evict_by_time(&mut g, pts);
        let offset = loop {
            if let Some(off) = self.try_place(&mut g, data.len()) {
                break off;
            }
            if g.packets.is_empty() {
                g.head = 0;
                continue;
            }
            g.packets.pop_front();
        };
        if !self.ensure_committed(&mut g, offset + data.len()) {
            return false;
        }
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
            // 0.4.6 N3: never drop packets an export has pinned.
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
        if self.lock_memory
            && unsafe { VirtualLock(g.base.add(g.committed).cast::<c_void>(), size) }.is_err()
            && !self.lock_failed.swap(true, Ordering::AcqRel)
        {
            let err = unsafe { GetLastError().0 };
            AgentLog::warn(&format!(
                "replay ring VirtualLock failed ({err}): replay video can be paged to disk"
            ));
        }
        g.committed = new_committed;
        true
    }

    /// Copies packets from the last keyframe at or before `from_pts` (or the first keyframe after)
    /// to the newest packet into an owned [`RingSnapshot`].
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

    /// 0.4.6 N3: descriptors (no bytes) of the packets [`Self::snapshot`] would copy, and a pin
    /// that keeps them from time eviction until it drops or [`Self::advance_pin`] moves it.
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

    /// 0.4.6 N3: copies the bytes of `pk` (packets from [`Self::index`], in order) into `out`
    /// under the ring lock. Fails when the ring no longer holds `pk[0]`.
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

    /// 0.4.6 N3: the export is done with packets before `seq`; time eviction may drop them.
    pub fn advance_pin(&self, seq: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pin) = g.pin_seq
            && seq > pin
        {
            g.pin_seq = Some(seq);
        }
    }

    /// Returns the format ID of every live packet in the ring.
    pub fn formats_in_use(&self) -> HashSet<i32> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.packets.iter().map(|p| p.format).collect()
    }

    /// Panic: zero every committed byte and forget all packets.
    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.base.is_null() && g.committed > 0 {
            unsafe {
                std::ptr::write_bytes(g.base, 0, g.committed);
            }
        }
        g.packets.clear();
        g.head = 0;
    }

    /// Returns true if all committed bytes in the ring are zero (for tests).
    pub fn committed_bytes_all_zero_for_test(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.base.is_null() || g.committed == 0 {
            return true;
        }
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
            unsafe {
                std::ptr::write_bytes(g.base, 0, g.committed);
                if self.lock_memory {
                    let _ = VirtualUnlock(g.base.cast::<c_void>(), g.committed);
                }
            }
        }
        unsafe {
            let _ = VirtualFree(g.base.cast::<c_void>(), 0, MEM_RELEASE);
        }
        g.base = std::ptr::null_mut();
        g.packets.clear();
    }
}

/// Packets copied out of a ring for muxing. Zeroed and unlocked on drop.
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
            if unsafe { VirtualLock(buf.as_ptr().cast::<c_void>(), size) }.is_ok() {
                locked = true;
            } else {
                lock_failed = true;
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

    /// Constructs a snapshot directly from raw packet payloads (useful for tests).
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
            // D3: save len and ptr before zeroize() empties self.buf
            let len = self.buf.len();
            let ptr = self.buf.as_ptr();
            self.buf.zeroize();
            if self.locked {
                unsafe {
                    let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
                }
            }
        }
    }
}

/// 0.4.6 N3: reusable export buffer for one fragment. `VirtualLock`ed with `lock_memory`;
/// zeroed (and unlocked) before it grows and on drop.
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

    /// Makes room for `size` bytes; the content is undefined until written.
    pub fn prepare(&mut self, size: usize) {
        if size > self.buf.len() {
            self.release();
            let cap = size.next_power_of_two().max(1 << 20);
            self.buf = vec![0u8; cap];
            if self.lock_memory {
                if unsafe { VirtualLock(self.buf.as_ptr().cast::<c_void>(), cap) }.is_ok() {
                    self.locked = true;
                } else {
                    let err = unsafe { GetLastError().0 };
                    AgentLog::warn(&format!(
                        "replay export VirtualLock failed ({err}): the clip being saved can be paged to disk"
                    ));
                }
            }
        }
        self.len = size;
    }

    /// The bytes of the last fragment read.
    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    /// Writable bytes of the current fragment (after [`Self::prepare`]).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }

    /// Zeroes the buffer in place (keeps it allocated and locked).
    pub fn wipe(&mut self) {
        self.buf.iter_mut().for_each(|b| *b = 0);
        self.len = 0;
    }

    /// True when every byte is zero (for tests).
    pub fn all_zero_for_test(&self) -> bool {
        self.buf.iter().all(|&b| b == 0)
    }

    fn release(&mut self) {
        if !self.buf.is_empty() {
            let len = self.buf.len();
            let ptr = self.buf.as_ptr();
            self.buf.zeroize();
            if self.locked {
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

/// First packet to keep for a window starting at `cutoff`: the last keyframe at or before it (its
/// GOP is still on screen at `cutoff`), else the first keyframe after it. S1-2: when recording
/// stopped (pause, sleep, fullscreen) the gap before the next packet is longer than
/// [`PAUSE_GAP_TICKS`]; that old GOP is not on screen at `cutoff`, so it is dropped and a clip no
/// longer opens with an hours-old frozen frame.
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
        // Recording stopped inside the window: start at the first keyframe after the gap.
        return packets.iter().skip(i).position(|x| x.key).map(|n| i + n);
    }
    last_key
}

/// The encoder submits at least once a second while recording, so a longer gap is a pause.
const PAUSE_GAP_TICKS: i64 = 20_000_000;
