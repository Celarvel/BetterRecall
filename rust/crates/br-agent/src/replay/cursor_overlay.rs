// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Mouse pointer probe and NV12 cursor painter.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, HICON, ICONINFO,
};

use crate::native::Rect;
use crate::replay::canvas_blit::Nv12Mut;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorState {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub handle: isize,
}

impl CursorState {
    pub const HIDDEN: Self = Self {
        visible: false,
        x: 0,
        y: 0,
        handle: 0,
    };

    pub fn changes_picture(prev: Self, next: Self) -> bool {
        prev != next && (prev.visible || next.visible)
    }
}

#[derive(Debug, Clone)]
pub struct CursorShape {
    pub width: i32,
    pub height: i32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub a: Vec<u8>,
    pub invert: Vec<bool>,
}

impl CursorShape {
    pub fn from_renders(
        on_black: &[u8],
        on_white: &[u8],
        w: i32,
        h: i32,
        hot_x: i32,
        hot_y: i32,
    ) -> Self {
        let n = (w * h) as usize;
        let mut y_buf = vec![0u8; n];
        let mut u_buf = vec![0u8; n];
        let mut v_buf = vec![0u8; n];
        let mut a_buf = vec![0u8; n];
        let mut invert = vec![false; n];
        for i in 0..n {
            let bb = on_black[i * 4] as i32;
            let bg = on_black[i * 4 + 1] as i32;
            let br = on_black[i * 4 + 2] as i32;
            let wb = on_white[i * 4] as i32;
            let wg = on_white[i * 4 + 1] as i32;
            let wr = on_white[i * 4 + 2] as i32;
            let diff = ((wb - bb) + (wg - bg) + (wr - br)) / 3;
            if diff < -32 {
                invert[i] = true;
                a_buf[i] = 255;
                continue;
            }
            let a = (255 - diff).clamp(0, 255);
            a_buf[i] = a as u8;
            if a == 0 {
                continue;
            }
            let af = a as f64;
            let r = (br as f64 * 255.0 / af).min(255.0);
            let g = (bg as f64 * 255.0 / af).min(255.0);
            let b = (bb as f64 * 255.0 / af).min(255.0);
            y_buf[i] = (16.0 + (0.2126 * r + 0.7152 * g + 0.0722 * b) * 219.0 / 255.0)
                .round()
                .clamp(16.0, 235.0) as u8;
            u_buf[i] = (128.0 + (-0.1146 * r - 0.3854 * g + 0.5 * b) * 224.0 / 255.0)
                .round()
                .clamp(16.0, 240.0) as u8;
            v_buf[i] = (128.0 + (0.5 * r - 0.4542 * g - 0.0458 * b) * 224.0 / 255.0)
                .round()
                .clamp(16.0, 240.0) as u8;
        }
        Self {
            width: w,
            height: h,
            hot_x,
            hot_y,
            y: y_buf,
            u: u_buf,
            v: v_buf,
            a: a_buf,
            invert,
        }
    }
}

pub struct CursorProbe;

impl CursorProbe {
    fn cache() -> &'static Mutex<HashMap<isize, Option<Arc<CursorShape>>>> {
        static CACHE: OnceLock<Mutex<HashMap<isize, Option<Arc<CursorShape>>>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub fn current() -> CursorState {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: ci is a valid CURSORINFO with cbSize set to size_of::<CURSORINFO>().
        if unsafe { GetCursorInfo(&mut ci) }.is_err()
            || (ci.flags.0 & CURSOR_SHOWING.0) == 0
            || ci.hCursor.is_invalid()
            || ci.hCursor.0.is_null()
        {
            return CursorState::HIDDEN;
        }
        CursorState {
            visible: true,
            x: ci.ptScreenPos.x,
            y: ci.ptScreenPos.y,
            handle: ci.hCursor.0 as isize,
        }
    }

    pub fn shape(handle: isize) -> Option<Arc<CursorShape>> {
        let mut map = Self::cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = map.get(&handle) {
            return s.clone();
        }
        let rendered = render_cursor(handle).map(Arc::new);
        if map.len() > 64 {
            map.clear();
        }
        map.insert(handle, rendered.clone());
        rendered
    }
}

fn render_cursor(h_cursor: isize) -> Option<CursorShape> {
    let icon = HICON(h_cursor as *mut c_void);
    let mut ii = ICONINFO::default();
    // SAFETY: ii is a valid writable ICONINFO; GetIconInfo validates the cursor handle.
    if unsafe { GetIconInfo(icon, &mut ii) }.is_err() {
        return None;
    }
    let res = (|| {
        let basis = if !ii.hbmColor.is_invalid() && !ii.hbmColor.0.is_null() {
            HGDIOBJ(ii.hbmColor.0)
        } else {
            HGDIOBJ(ii.hbmMask.0)
        };
        let mut bm = BITMAP::default();
        // SAFETY: basis is a live HBITMAP from GetIconInfo and bm is a valid BITMAP buffer of exact size.
        let got = unsafe {
            GetObjectW(
                basis,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast::<c_void>()),
            )
        };
        if got == 0 {
            return None;
        }
        let w = bm.bmWidth;
        let h = if !ii.hbmColor.is_invalid() && !ii.hbmColor.0.is_null() {
            bm.bmHeight
        } else {
            bm.bmHeight / 2
        };
        if w <= 0 || h <= 0 || w > 256 || h > 256 {
            return None;
        }
        let black = render_over(icon, w, h, 0x00)?;
        let white = render_over(icon, w, h, 0xFF)?;
        Some(CursorShape::from_renders(
            &black,
            &white,
            w,
            h,
            ii.xHotspot as i32,
            ii.yHotspot as i32,
        ))
    })();
    // SAFETY: GetIconInfo transfers ownership of non-null hbmColor and hbmMask; each is deleted once here.
    unsafe {
        if !ii.hbmColor.is_invalid() && !ii.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() && !ii.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
    }
    res
}

fn render_over(h_cursor: HICON, w: i32, h: i32, fill: u8) -> Option<Vec<u8>> {
    // SAFETY: Passing None creates a screen-compatible memory DC; handle validity is checked immediately.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() || dc.0.is_null() {
        return None;
    }
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: dc is a valid memory DC, bi has an initialized header, and bits is a valid out-pointer.
    let dib = match unsafe { CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) } {
        Ok(b) if !b.is_invalid() && !bits.is_null() => b,
        _ => {
            // SAFETY: dc is owned by this function and has no caller-selected GDI objects.
            unsafe {
                let _ = DeleteDC(dc);
            }
            return None;
        }
    };
    let byte_len = (w as usize) * (h as usize) * 4;
    // SAFETY: dib is a 32-bpp w*h DIB section so bits covers byte_len writable bytes; old is restored before deleting dib and dc.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        std::ptr::write_bytes(bits.cast::<u8>(), fill, byte_len);
        let ok = DrawIconEx(dc, 0, 0, h_cursor, w, h, 0, None, DI_NORMAL).is_ok();
        let _ = GdiFlush();
        SelectObject(dc, old);
        let res = if ok {
            Some(std::slice::from_raw_parts(bits.cast::<u8>(), byte_len).to_vec())
        } else {
            None
        };
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        res
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CursorDrawParams {
    pub cx: f64,
    pub cy: f64,
    pub sx: f64,
    pub sy: f64,
    pub clip: Rect,
}

#[derive(Default)]
pub struct CursorPainter {
    patch: Rect,
    saved: Vec<u8>,
    has_patch: bool,
}

impl CursorPainter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_patch(&self) -> bool {
        self.has_patch
    }

    pub unsafe fn restore(&mut self, nv12: Nv12Mut) {
        if !self.has_patch {
            return;
        }
        // SAFETY: Caller guarantees nv12 matches the dimensions used when self.patch was saved into self.saved.
        unsafe {
            copy_patch(nv12, self.patch, &mut self.saved, false);
        }
        self.has_patch = false;
    }

    pub unsafe fn draw(&mut self, nv12: Nv12Mut, s: &CursorShape, params: CursorDrawParams) {
        let CursorDrawParams {
            cx,
            cy,
            sx,
            sy,
            clip,
        } = params;
        let dw = ((s.width as f64 * sx).round() as i32).max(1);
        let dh = ((s.height as f64 * sy).round() as i32).max(1);
        let left = (cx - s.hot_x as f64 * sx).round() as i32;
        let top = (cy - s.hot_y as f64 * sy).round() as i32;
        let l = clip.left.max(left) & !1;
        let t = clip.top.max(top) & !1;
        let r = clip.right.min((left + dw + 1) & !1);
        let b = clip.bottom.min((top + dh + 1) & !1);
        if r <= l || b <= t {
            return;
        }
        self.patch = Rect::new(l, t, r, b);
        let need = ((r - l) as usize) * ((b - t) as usize) * 3 / 2;
        if self.saved.len() < need {
            self.saved.resize(need, 0);
        }
        // SAFETY: Caller guarantees nv12 covers even-aligned params.clip; self.patch lies inside clip and self.saved has need bytes.
        unsafe {
            copy_patch(
                Nv12Mut {
                    ptr: nv12.ptr,
                    pitch: nv12.pitch,
                    plane_height: nv12.plane_height,
                },
                self.patch,
                &mut self.saved,
                true,
            );
        }
        self.has_patch = true;

        // SAFETY: Caller guarantees nv12 holds pitch * plane_height Y bytes followed by UV.
        let uv_base = unsafe { nv12.ptr.add(nv12.pitch * nv12.plane_height) };
        let mut by = t;
        while by < b {
            let mut bx = l;
            while bx < r {
                let mut a_sum = 0i32;
                let mut u_sum = 0i32;
                let mut v_sum = 0i32;
                for k in 0..4 {
                    let x = bx + (k & 1);
                    let y = by + (k >> 1);
                    if x < left || y < top {
                        continue;
                    }
                    let ix = ((x - left) as f64 / sx) as i32;
                    let iy = ((y - top) as f64 / sy) as i32;
                    if ix < 0 || iy < 0 || ix >= s.width || iy >= s.height {
                        continue;
                    }
                    let i = (iy * s.width + ix) as usize;
                    // SAFETY: x in [l, r) and y in [t, b) lie inside even-aligned clip bounds of the writable Y plane.
                    let py = unsafe { nv12.ptr.add((y as usize) * nv12.pitch + (x as usize)) };
                    if s.invert[i] {
                        // SAFETY: py points to a valid writable Y byte within the caller-owned NV12 buffer.
                        unsafe {
                            *py = 251u8.wrapping_sub(*py);
                        }
                        continue;
                    }
                    let a = s.a[i] as i32;
                    if a == 0 {
                        continue;
                    }
                    // SAFETY: py points to a valid writable Y byte within the caller-owned NV12 buffer.
                    unsafe {
                        let cur = *py as i32;
                        *py = ((s.y[i] as i32 * a + cur * (255 - a) + 127) / 255) as u8;
                    }
                    a_sum += a;
                    u_sum += s.u[i] as i32 * a;
                    v_sum += s.v[i] as i32 * a;
                }
                if a_sum > 0 {
                    // SAFETY: bx and by are even coordinates in [l, r) x [t, b), so (by/2, bx) is an in-bounds UV pair.
                    let uv = unsafe {
                        uv_base.add(((by / 2) as usize) * nv12.pitch + (bx as usize))
                    };
                    let ab = a_sum / 4;
                    // SAFETY: uv and uv+1 are writable interleaved U and V bytes for the 2x2 block at (bx, by).
                    unsafe {
                        let cur_u = *uv as i32;
                        let cur_v = *uv.add(1) as i32;
                        *uv = (((u_sum / a_sum) * ab + cur_u * (255 - ab) + 127) / 255) as u8;
                        *uv.add(1) =
                            (((v_sum / a_sum) * ab + cur_v * (255 - ab) + 127) / 255) as u8;
                    }
                }
                bx += 2;
            }
            by += 2;
        }
    }
}

unsafe fn copy_patch(nv12: Nv12Mut, r: Rect, buf: &mut [u8], save: bool) {
    let w = (r.right - r.left) as usize;
    let left = r.left as usize;
    let mut o = 0usize;
    for y in (r.top as usize)..(r.bottom as usize) {
        // SAFETY: Caller guarantees even-aligned r lies in nv12, buf has w*h*3/2 bytes, and buf does not overlap nv12.
        unsafe {
            let line = nv12.ptr.add(y * nv12.pitch + left);
            if save {
                std::ptr::copy_nonoverlapping(line, buf.as_mut_ptr().add(o), w);
            } else {
                std::ptr::copy_nonoverlapping(buf.as_ptr().add(o), line, w);
            }
        }
        o += w;
    }
    // SAFETY: Caller guarantees nv12 holds pitch * plane_height Y bytes followed by UV.
    let uv_base = unsafe { nv12.ptr.add(nv12.pitch * nv12.plane_height) };
    for y in ((r.top / 2) as usize)..((r.bottom / 2) as usize) {
        // SAFETY: Caller guarantees UV rows for r lie in nv12 and buf has enough remaining bytes without overlapping nv12.
        unsafe {
            let line = uv_base.add(y * nv12.pitch + left);
            if save {
                std::ptr::copy_nonoverlapping(line, buf.as_mut_ptr().add(o), w);
            } else {
                std::ptr::copy_nonoverlapping(buf.as_ptr().add(o), line, w);
            }
        }
        o += w;
    }
}
