// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The yellow "update available" dot, drawn on an icon at any size.

use std::ffi::c_void;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, GetIconInfo, HICON, ICONINFO};

const CORE_BGR: [f32; 3] = [8.0, 210.0, 255.0];
const RIM_BGR: [f32; 3] = [0.0, 74.0, 122.0];
const MAX_SIDE: i32 = 256;
const STEPS: u32 = 8;

pub struct OwnedIcon(HICON);

// SAFETY: an HICON is not bound to the thread that made it; the value is destroyed once, in Drop.
unsafe impl Send for OwnedIcon {}

impl OwnedIcon {
    pub fn handle(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        // SAFETY: self.0 was made by CreateIconIndirect, is owned by this value and destroyed once.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is an owned bitmap from GetIconInfo or CreateBitmap, deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct Dot {
    x: f32,
    y: f32,
    radius: f32,
    rim: f32,
    gap: f32,
}

impl Dot {
    fn for_side(side: f32) -> Self {
        let radius = (side * 0.19).max(3.5);
        Self {
            x: side - radius,
            y: radius,
            radius,
            rim: (side * 0.04).max(0.75),
            gap: (side * 0.045).max(0.9),
        }
    }

    fn covered(&self, px: usize, py: usize, radius: f32) -> f32 {
        let mut hits = 0u32;
        for i in 0..STEPS {
            for j in 0..STEPS {
                let x = px as f32 + (i as f32 + 0.5) / STEPS as f32 - self.x;
                let y = py as f32 + (j as f32 + 0.5) / STEPS as f32 - self.y;
                hits += u32::from(x * x + y * y <= radius * radius);
            }
        }
        hits as f32 / (STEPS * STEPS) as f32
    }
}

pub fn draw(bgra: &mut [u8], width: usize, height: usize) {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return;
    }
    let dot = Dot::for_side(width.min(height) as f32);
    let x_off = width - width.min(height);
    for y in 0..width.min(height) {
        for x in 0..width.min(height) {
            let cut = dot.covered(x, y, dot.radius + dot.gap);
            if cut == 0.0 {
                continue;
            }
            let all = dot.covered(x, y, dot.radius);
            let core = dot.covered(x, y, dot.radius - dot.rim);
            let at = (y * width + x + x_off) * 4;
            let p = &mut bgra[at..at + 4];
            let below = f32::from(p[3]) / 255.0 * (1.0 - cut) * (1.0 - all);
            let alpha = all + below;
            for c in 0..3 {
                let of_dot = CORE_BGR[c] * core + RIM_BGR[c] * (all - core);
                p[c] = if alpha > 0.0 { ((of_dot + f32::from(p[c]) * below) / alpha).round() as u8 } else { 0 };
            }
            p[3] = (alpha * 255.0).round() as u8;
        }
    }
}

pub fn with_dot(icon: HICON) -> Option<OwnedIcon> {
    let (mut px, w, h) = pixels(icon)?;
    draw(&mut px, w, h);
    from_pixels(&px, w, h)
}

pub fn dot_only(side: usize) -> Option<OwnedIcon> {
    let mut px = vec![0u8; side * side * 4];
    let dot = Dot::for_side(side as f32);
    let half = side as f32 / 2.0;
    let big = Dot { x: half, y: half, radius: half * 0.7, rim: dot.rim, gap: 0.0 };
    for y in 0..side {
        for x in 0..side {
            let (all, core) = (big.covered(x, y, big.radius), big.covered(x, y, big.radius - big.rim));
            let p = &mut px[(y * side + x) * 4..][..4];
            if all > 0.0 {
                for c in 0..3 {
                    p[c] = ((CORE_BGR[c] * core + RIM_BGR[c] * (all - core)) / all).round() as u8;
                }
                p[3] = (all * 255.0).round() as u8;
            }
        }
    }
    from_pixels(&px, side, side)
}

pub fn pixels(icon: HICON) -> Option<(Vec<u8>, usize, usize)> {
    let mut info = ICONINFO::default();
    // SAFETY: info is a valid out-pointer; the two bitmaps it receives are owned by the caller and freed by the guards below.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let (mask, color) = (Bitmap(info.hbmMask), Bitmap(info.hbmColor));
    if color.0.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    // SAFETY: color is a live bitmap and bm has the size passed with it.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(color.0.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast::<c_void>()),
        )
    };
    if got == 0 || !(1..=MAX_SIDE).contains(&bm.bmWidth) || !(1..=MAX_SIDE).contains(&bm.bmHeight) {
        return None;
    }
    let mut out = dib(color.0, bm.bmWidth, bm.bmHeight)?;
    if out.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        let see_through = dib(mask.0, bm.bmWidth, bm.bmHeight)?;
        for (p, m) in out.as_chunks_mut::<4>().0.iter_mut().zip(see_through.as_chunks::<4>().0) {
            p[3] = if m[0] == 0 { 255 } else { 0 };
        }
    }
    Some((out, bm.bmWidth as usize, bm.bmHeight as usize))
}

fn dib(bitmap: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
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
    let mut out = vec![0u8; w as usize * h as usize * 4];
    // SAFETY: out holds h rows of w 32-bit pixels as the header says, the bitmap is not selected into a DC, and the screen DC is released once.
    let rows = unsafe {
        let dc = GetDC(None);
        let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(out.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        rows
    };
    (rows == h).then_some(out)
}

fn from_pixels(bgra: &[u8], w: usize, h: usize) -> Option<OwnedIcon> {
    let mask_stride = w.div_ceil(16) * 2;
    let mut mask = vec![0u8; mask_stride * h];
    for (i, p) in bgra.as_chunks::<4>().0.iter().take(w * h).enumerate() {
        if p[3] == 0 {
            mask[i / w * mask_stride + i % w / 8] |= 0x80 >> (i % w % 8);
        }
    }
    // SAFETY: both buffers hold h rows of w pixels in the layout CreateBitmap reads (32 bit, and 1 bit with 16-bit row alignment) and are copied by it.
    let (color, mask) = unsafe {
        (
            Bitmap(CreateBitmap(w as i32, h as i32, 1, 32, Some(bgra.as_ptr().cast()))),
            Bitmap(CreateBitmap(w as i32, h as i32, 1, 1, Some(mask.as_ptr().cast()))),
        )
    };
    if color.0.is_invalid() || mask.0.is_invalid() {
        return None;
    }
    let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask.0, hbmColor: color.0 };
    // SAFETY: info names two live bitmaps, which CreateIconIndirect copies; the guards free them afterwards.
    unsafe { CreateIconIndirect(&info) }.ok().map(OwnedIcon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dot_is_yellow_at_the_top_right_and_leaves_the_rest_of_the_icon_alone() {
        let _why = br_testwhy::why!("U3 verified 2026-12-25 on rendered icons of 16 to 48 px: the update dot sits top right at every size and does not touch the lower left half");
        for side in [16usize, 20, 24, 28, 32, 36, 40, 48] {
            let plain = vec![200u8; side * side * 4];
            let made = from_pixels(&plain, side, side).unwrap();
            let dotted = with_dot(made.handle()).unwrap();
            let (px, w, h) = pixels(dotted.handle()).unwrap();
            assert_eq!((w, h), (side, side));
            let at = |x: usize, y: usize| <[u8; 4]>::try_from(&px[(y * side + x) * 4..][..4]).unwrap();
            let r = (side as f32 * 0.19).max(3.5) as usize;
            let [b, g, red, a] = at(side - 1 - r, r);
            assert!(a == 255 && red > 240 && g > 180 && b < 40, "{side}: {:?}", at(side - 1 - r, r));
            for y in 0..side {
                for x in 0..side {
                    if x < side / 2 || y > side / 2 {
                        assert_eq!(at(x, y), [200; 4], "{side}: {x},{y}");
                    }
                }
            }
        }
    }
}
