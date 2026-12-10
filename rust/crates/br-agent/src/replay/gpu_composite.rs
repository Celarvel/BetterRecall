// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: replay compositing that stays on the GPU when every captured monitor and the encoder
//! share one D3D11 device.

use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ_WRITE,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::capture::gpu_devices::GpuDevice;
use crate::native::Rect;
use crate::replay::canvas_blit::Nv12Mut;
use crate::replay::cursor_overlay::{CursorDrawParams, CursorPainter, CursorShape};

pub const CURSOR_PATCH: i32 = 256;
const CURSOR_WAIT: Duration = Duration::from_millis(20);

pub struct GpuComposite {
    dev: Arc<GpuDevice>,
    pub canvas: ID3D11Texture2D,
    black: ID3D11Texture2D,
    cursor_stage: ID3D11Texture2D,
    width: i32,
    height: i32,
    painter: CursorPainter,
}

// SAFETY: D3D11 device has multithread protection enabled and context calls are serialized by dev.gate.
unsafe impl Send for GpuComposite {}

pub fn even_box(r: Rect, w: i32, h: i32) -> Option<Rect> {
    let l = (r.left.max(0)) & !1;
    let t = (r.top.max(0)) & !1;
    let rr = ((r.right + 1) & !1).min(w & !1);
    let b = ((r.bottom + 1) & !1).min(h & !1);
    (rr > l && b > t).then(|| Rect::new(l, t, rr, b))
}

pub fn cursor_box(shape_w: i32, shape_h: i32, hot_x: i32, hot_y: i32, p: &CursorDrawParams) -> Option<Rect> {
    let dw = ((shape_w as f64 * p.sx).round() as i32).max(1);
    let dh = ((shape_h as f64 * p.sy).round() as i32).max(1);
    let left = (p.cx - hot_x as f64 * p.sx).round() as i32;
    let top = (p.cy - hot_y as f64 * p.sy).round() as i32;
    let l = p.clip.left.max(left) & !1;
    let t = p.clip.top.max(top) & !1;
    let r = p.clip.right.min((left + dw + 1) & !1).min(l + CURSOR_PATCH);
    let b = p.clip.bottom.min((top + dh + 1) & !1).min(t + CURSOR_PATCH);
    (r > l && b > t).then(|| Rect::new(l, t, r, b))
}

fn nv12_desc(w: i32, h: i32, staging: bool) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w as u32,
        Height: h as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
        },
        CPUAccessFlags: if staging {
            (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32
        } else {
            0
        },
        MiscFlags: 0,
    }
}

fn region(r: Rect) -> D3D11_BOX {
    D3D11_BOX {
        left: r.left as u32,
        top: r.top as u32,
        front: 0,
        right: r.right as u32,
        bottom: r.bottom as u32,
        back: 1,
    }
}

impl GpuComposite {
    pub fn new(dev: Arc<GpuDevice>, width: i32, height: i32) -> Result<Self, String> {
        let (w, h) = (width & !1, height & !1);
        let mut black_px = vec![16u8; (w * h) as usize];
        black_px.extend(std::iter::repeat_n(128u8, (w * h / 2) as usize));
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: black_px.as_ptr().cast(),
            SysMemPitch: w as u32,
            SysMemSlicePitch: 0,
        };
        let mk = |desc: &D3D11_TEXTURE2D_DESC, data: Option<*const D3D11_SUBRESOURCE_DATA>, what: &str| {
            let mut t = None;
            // SAFETY: desc is a valid NV12 texture descriptor; when data is Some, black_px outlives the call with w*h*3/2 bytes.
            unsafe { dev.device.CreateTexture2D(desc, data, Some(&mut t)) }
                .map_err(|e| format!("CreateTexture2D {what}: {e}"))?;
            t.ok_or_else(|| format!("{what} null"))
        };
        let black = mk(&nv12_desc(w, h, false), Some(&init), "black")?;
        let canvas = mk(&nv12_desc(w, h, false), Some(&init), "canvas")?;
        let cursor_stage = mk(&nv12_desc(CURSOR_PATCH, CURSOR_PATCH, true), None, "cursor patch")?;
        Ok(Self {
            dev,
            canvas,
            black,
            cursor_stage,
            width: w,
            height: h,
            painter: CursorPainter::new(),
        })
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    // LOCK: Caller must hold self.dev.gate to serialize D3D11 immediate-context copies.
    pub fn copy_in(&self, src: &ID3D11Texture2D, src_rect: Rect, dst_x: i32, dst_y: i32) -> bool {
        let dst = Rect::new(
            dst_x,
            dst_y,
            dst_x + src_rect.width(),
            dst_y + src_rect.height(),
        );
        let Some(d) = even_box(dst, self.width, self.height) else {
            return false;
        };
        let sx = src_rect.left + (d.left - dst_x);
        let sy = src_rect.top + (d.top - dst_y);
        let s = Rect::new(sx, sy, sx + d.width(), sy + d.height());
        if s.left < 0 || s.top < 0 || (s.left & 1) != 0 || (s.top & 1) != 0 {
            return false;
        }
        let (Ok(dr), Ok(sr)) = (self.canvas.cast::<ID3D11Resource>(), src.cast::<ID3D11Resource>()) else {
            return false;
        };
        // SAFETY: Both resources belong to self.dev; s and d are even-aligned NV12 boxes within src and canvas.
        unsafe {
            self.dev.context.CopySubresourceRegion(
                &dr,
                0,
                d.left as u32,
                d.top as u32,
                0,
                &sr,
                0,
                Some(&region(s)),
            );
        }
        true
    }

    // PRIVACY: Overwrites masked screen regions on the GPU canvas with NV12 black before encoding.
    // LOCK: Caller must hold self.dev.gate to serialize D3D11 immediate-context copies.
    pub fn fill_black(&self, mask: Rect) {
        let Some(m) = even_box(mask, self.width, self.height) else {
            return;
        };
        let (Ok(dr), Ok(sr)) = (self.canvas.cast::<ID3D11Resource>(), self.black.cast::<ID3D11Resource>()) else {
            return;
        };
        // SAFETY: canvas and black are same-size NV12 textures on self.dev and m is even-aligned within both.
        unsafe {
            self.dev.context.CopySubresourceRegion(
                &dr,
                0,
                m.left as u32,
                m.top as u32,
                0,
                &sr,
                0,
                Some(&region(m)),
            );
        }
    }

    // LOCK: Caller must hold self.dev.gate to serialize D3D11 immediate-context copies.
    pub fn copy_out(&self, frame: &ID3D11Texture2D) {
        if let (Ok(dr), Ok(sr)) = (frame.cast::<ID3D11Resource>(), self.canvas.cast::<ID3D11Resource>()) {
            // SAFETY: frame and canvas are NV12 textures on self.dev; box covers the even-aligned canvas dimensions.
            unsafe {
                self.dev.context.CopySubresourceRegion(
                    &dr,
                    0,
                    0,
                    0,
                    0,
                    &sr,
                    0,
                    Some(&region(Rect::new(0, 0, self.width, self.height))),
                );
            }
        }
    }

    // LOCK: Acquires self.dev.gate per GPU step and drops it during Map sleep and CPU painting; caller must not hold it.
    pub fn draw_cursor(&mut self, frame: &ID3D11Texture2D, shape: &CursorShape, params: CursorDrawParams) -> bool {
        let Some(b) = cursor_box(shape.width, shape.height, shape.hot_x, shape.hot_y, &params) else {
            return false;
        };
        let Some(b) = even_box(b, self.width, self.height) else {
            return false;
        };
        let (Ok(fr), Ok(cr)) = (frame.cast::<ID3D11Resource>(), self.cursor_stage.cast::<ID3D11Resource>()) else {
            return false;
        };
        {
            let _g = self.dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: dev.gate is held; b is even-aligned, clamped to CURSOR_PATCH, and lies within frame.
            unsafe {
                self.dev
                    .context
                    .CopySubresourceRegion(&cr, 0, 0, 0, 0, &fr, 0, Some(&region(b)));
            }
        }
        let start = Instant::now();
        let mapped = loop {
            {
                let _g = self.dev.gate.lock().unwrap_or_else(|e| e.into_inner());
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: dev.gate is held, cursor_stage is a CPU-accessible STAGING texture, and m is a valid out-pointer.
                if unsafe {
                    self.dev.context.Map(
                        &cr,
                        0,
                        D3D11_MAP_READ_WRITE,
                        D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                        Some(&mut m),
                    )
                }
                .is_ok()
                {
                    break Some(m);
                }
            }
            if start.elapsed() >= CURSOR_WAIT {
                break None;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let Some(m) = mapped else {
            return false;
        };
        let local = CursorDrawParams {
            cx: params.cx - b.left as f64,
            cy: params.cy - b.top as f64,
            sx: params.sx,
            sy: params.sy,
            clip: Rect::new(
                params.clip.left.max(b.left) - b.left,
                params.clip.top.max(b.top) - b.top,
                params.clip.right.min(b.right) - b.left,
                params.clip.bottom.min(b.bottom) - b.top,
            ),
        };
        // SAFETY: cursor_stage is mapped read-write with CURSOR_PATCH height and local.clip lies within b (<= CURSOR_PATCH).
        unsafe {
            self.painter.draw(
                Nv12Mut {
                    ptr: m.pData.cast::<u8>(),
                    pitch: m.RowPitch as usize,
                    plane_height: CURSOR_PATCH as usize,
                },
                shape,
                local,
            );
        }
        let _g = self.dev.gate.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: dev.gate is held, cursor_stage is mapped, and the unmapped patch copies back into even box b of frame.
        unsafe {
            self.dev.context.Unmap(&cr, 0);
            self.dev.context.CopySubresourceRegion(
                &fr,
                0,
                b.left as u32,
                b.top as u32,
                0,
                &cr,
                0,
                Some(&region(Rect::new(0, 0, b.width(), b.height()))),
            );
        }
        true
    }
}
