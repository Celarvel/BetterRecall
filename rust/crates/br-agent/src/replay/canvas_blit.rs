// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pure CPU NV12 compositing helpers.

use crate::capture::output_capture::DirtyMapper;
use crate::native::Rect;

pub struct Nv12Mut {
    pub ptr: *mut u8,
    pub pitch: usize,
    pub plane_height: usize,
}

pub struct Nv12Ref {
    pub ptr: *const u8,
    pub pitch: usize,
    pub plane_height: usize,
}

pub struct CanvasBlit;

impl CanvasBlit {
    pub unsafe fn copy_rect(src: Nv12Ref, dst: Nv12Mut, r: Rect, dx: i32, dy: i32) {
        if DirtyMapper::is_empty(r) {
            return;
        }
        let w = (r.right - r.left) as usize;
        let h = (r.bottom - r.top) as usize;
        if w == 0 || h == 0 {
            return;
        }
        let src_left = r.left as usize;
        let src_top = r.top as usize;
        let dst_left = (dx + r.left) as usize;
        let dst_top = (dy + r.top) as usize;

        for y in 0..h {
            // SAFETY: Caller guarantees src and dst cover r and r+(dx,dy) in Y without overlap.
            unsafe {
                let s_line = src.ptr.add((src_top + y) * src.pitch + src_left);
                let d_line = dst.ptr.add((dst_top + y) * dst.pitch + dst_left);
                std::ptr::copy_nonoverlapping(s_line, d_line, w);
            }
        }

        // SAFETY: Caller guarantees src holds pitch * plane_height Y bytes followed by UV.
        let src_uv_base = unsafe { src.ptr.add(src.pitch * src.plane_height) };
        // SAFETY: Caller guarantees dst holds pitch * plane_height Y bytes followed by UV.
        let dst_uv_base = unsafe { dst.ptr.add(dst.pitch * dst.plane_height) };
        let uv_rows = h / 2;
        let src_uv_top = src_top / 2;
        let dst_uv_top = dst_top / 2;
        for y in 0..uv_rows {
            // SAFETY: Caller guarantees even-aligned UV rows for r and r+(dx,dy) lie within non-overlapping planes.
            unsafe {
                let s_line = src_uv_base.add((src_uv_top + y) * src.pitch + src_left);
                let d_line = dst_uv_base.add((dst_uv_top + y) * dst.pitch + dst_left);
                std::ptr::copy_nonoverlapping(s_line, d_line, w);
            }
        }
    }

    pub unsafe fn fill_black(nv12: Nv12Mut, r: Rect) {
        if DirtyMapper::is_empty(r) {
            return;
        }
        let w = (r.right - r.left) as usize;
        let h = (r.bottom - r.top) as usize;
        if w == 0 || h == 0 {
            return;
        }
        let left = r.left as usize;
        let top = r.top as usize;
        let bottom = r.bottom as usize;

        for y in top..bottom {
            // SAFETY: Caller guarantees nv12.ptr is writable across r within the Y plane.
            unsafe {
                let line = nv12.ptr.add(y * nv12.pitch + left);
                std::ptr::write_bytes(line, 16, w);
            }
        }

        // SAFETY: Caller guarantees nv12 holds pitch * plane_height Y bytes followed by UV.
        let uv_base = unsafe { nv12.ptr.add(nv12.pitch * nv12.plane_height) };
        let uv_top = top / 2;
        let uv_bottom = bottom / 2;
        for y in uv_top..uv_bottom {
            // SAFETY: Caller guarantees even-aligned UV rows for r lie within the writable UV plane.
            unsafe {
                let line = uv_base.add(y * nv12.pitch + left);
                std::ptr::write_bytes(line, 128, w);
            }
        }
    }

    pub unsafe fn clear(nv12: Nv12Mut, width: usize) {
        if width == 0 || nv12.plane_height == 0 {
            return;
        }
        for y in 0..nv12.plane_height {
            // SAFETY: Caller guarantees nv12.ptr has plane_height writable Y rows of at least width bytes.
            unsafe {
                let line = nv12.ptr.add(y * nv12.pitch);
                std::ptr::write_bytes(line, 16, width);
            }
        }
        // SAFETY: Caller guarantees nv12 holds pitch * plane_height Y bytes followed by UV.
        let uv_base = unsafe { nv12.ptr.add(nv12.pitch * nv12.plane_height) };
        let uv_height = nv12.plane_height / 2;
        for y in 0..uv_height {
            // SAFETY: Caller guarantees nv12 has plane_height / 2 writable UV rows of at least width bytes.
            unsafe {
                let line = uv_base.add(y * nv12.pitch);
                std::ptr::write_bytes(line, 128, width);
            }
        }
    }

    pub unsafe fn paint_motion(nv12: Nv12Mut, width: usize, height: usize, frame: i64) {
        let w = (width / 2) & !15;
        let h = (height / 2) & !15;
        if w == 0 || h == 0 {
            return;
        }
        // SAFETY: Caller guarantees nv12 holds pitch * plane_height Y bytes followed by UV.
        let uv_base = unsafe { nv12.ptr.add(nv12.pitch * nv12.plane_height) };
        for ty in 0..(h / 16) {
            for tx in 0..(w / 16) {
                let v = hash(tx as u32, (ty as i64 + frame) as u32);
                let y_val = (16 + v % 220) as u8;
                let u_val = (16 + (v >> 8) % 225) as u8;
                let v_val = (16 + (v >> 16) % 225) as u8;
                for r in 0..16 {
                    // SAFETY: w and h are rounded to multiples of 16 within width/2 and height/2, keeping each Y tile row in bounds.
                    unsafe {
                        let line = nv12.ptr.add((ty * 16 + r) * nv12.pitch + tx * 16);
                        std::ptr::write_bytes(line, y_val, 16);
                    }
                }
                for r in 0..8 {
                    // SAFETY: Caller guarantees writable UV rows for height/2 and width/2; each 16-byte UV row slice is valid and unique.
                    unsafe {
                        let line = uv_base.add((ty * 8 + r) * nv12.pitch + tx * 16);
                        let slice = std::slice::from_raw_parts_mut(line, 16);
                        for pair in slice.as_chunks_mut::<2>().0 {
                            pair[0] = u_val;
                            pair[1] = v_val;
                        }
                    }
                }
            }
        }
    }
}

const fn hash(x: u32, y: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h
}
