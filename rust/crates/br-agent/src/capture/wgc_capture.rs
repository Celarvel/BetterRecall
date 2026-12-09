// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `Windows.Graphics.Capture` backend for hybrid-GPU systems where DXGI Desktop Duplication
//! cannot duplicate across adapters (0.4.6 C3 + Y2 borderless gate).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::Interface;

use crate::capture::DirtyMapper;
use crate::capture::gpu_devices::GpuDevice;
use crate::capture::output_capture::{CaptureFailure, DownReason};
use crate::capture::wgc_borderless::{Borderless, BorderlessState};
use crate::native::Rect;

pub struct WgcFrame {
    pub tex: ID3D11Texture2D,
    pub content: (i32, i32),
    pub dirty: Option<Vec<Rect>>,
    _frame: Direct3D11CaptureFrame,
}

pub struct WgcCapture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    d3d: IDirect3DDevice,
    pub pool_size: SizeInt32,
    closed: Arc<AtomicBool>,
    closed_token: i64,
    pub dirty_supported: bool,
}

impl WgcCapture {
    pub const fn pool_needs_recreate(pool: (i32, i32), content: (i32, i32)) -> bool {
        content.0 > 0 && content.1 > 0 && (pool.0 != content.0 || pool.1 != content.1)
    }

    pub fn copy_extent(content: (i32, i32), tex: (u32, u32)) -> (u32, u32) {
        let cw = u32::try_from(content.0.max(0)).unwrap_or(0);
        let ch = u32::try_from(content.1.max(0)).unwrap_or(0);
        (cw.min(tex.0), ch.min(tex.1))
    }

    pub fn dirty_summary(rects: &[Rect], w: i32, h: i32) -> (Rect, f64) {
        if w <= 0 || h <= 0 {
            return (Rect::default(), 100.0);
        }
        if rects.is_empty() {
            return (Rect::default(), 1.0);
        }
        let mut union_rect = Rect::default();
        let mut dirty_area = 0i64;
        for &r in rects {
            let left = r.left.clamp(0, w);
            let top = r.top.clamp(0, h);
            let right = r.right.clamp(left, w);
            let bottom = r.bottom.clamp(top, h);
            if right > left && bottom > top {
                dirty_area += (right - left) as i64 * (bottom - top) as i64;
                union_rect = DirtyMapper::union(union_rect, Rect::new(left, top, right, bottom));
            }
        }
        let pct = 100.0 * dirty_area as f64 / ((w as i64) * (h as i64)).max(1) as f64;
        (union_rect, pct.min(100.0))
    }

    pub fn require_borderless(gate: &dyn BorderlessState) -> Result<(), CaptureFailure> {
        let st = gate.state();
        if st != Borderless::Allowed {
            return Err(CaptureFailure::new(
                DownReason::BorderRequired,
                format!("screenshot border is {}", st.as_str()),
            ));
        }
        Ok(())
    }

    pub fn start(
        dev: &GpuDevice,
        hmon: HMONITOR,
        min_interval_100ns: i64,
        gate: &dyn BorderlessState,
    ) -> Result<Self, CaptureFailure> {
        Self::require_borderless(gate)?;
        let supported = GraphicsCaptureSession::IsSupported().map_err(|e| {
            CaptureFailure::new(DownReason::WgcFailed, format!("IsSupported: {e}"))
        })?;
        if !supported {
            return Err(CaptureFailure::new(
                DownReason::WgcFailed,
                "Windows.Graphics.Capture unsupported",
            ));
        }
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("interop: {e}")))?;
        // SAFETY: `interop` is a valid WinRT activation factory and `hmon` is a monitor handle resolved by the caller.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(hmon) }.map_err(|e| {
                CaptureFailure::new(DownReason::WgcFailed, format!("CreateForMonitor: {e}"))
            })?;
        let pool_size = item
            .Size()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("item.Size: {e}")))?;
        if pool_size.Width <= 0 || pool_size.Height <= 0 {
            return Err(CaptureFailure::new(
                DownReason::WgcFailed,
                "empty capture item size",
            ));
        }
        let dxgi: IDXGIDevice = dev
            .device
            .cast()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("IDXGIDevice: {e}")))?;
        // SAFETY: `dxgi` is a live IDXGIDevice queried from the multithread-protected D3D11 device.
        let insp = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.map_err(|e| {
            CaptureFailure::new(
                DownReason::WgcFailed,
                format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"),
            )
        })?;
        let d3d: IDirect3DDevice = insp.cast().map_err(|e| {
            CaptureFailure::new(DownReason::WgcFailed, format!("IDirect3DDevice: {e}"))
        })?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &d3d,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            pool_size,
        )
        .map_err(|e| {
            CaptureFailure::new(DownReason::WgcFailed, format!("CreateFreeThreaded: {e}"))
        })?;
        let session = pool.CreateCaptureSession(&item).map_err(|e| {
            let _ = pool.Close();
            CaptureFailure::new(DownReason::WgcFailed, format!("CreateCaptureSession: {e}"))
        })?;

        if let Err(e) = session.SetIsBorderRequired(false) {
            let _ = session.Close();
            let _ = pool.Close();
            return Err(CaptureFailure {
                reason: DownReason::BorderRequired,
                hr: e.code().0,
                detail: format!("SetIsBorderRequired(false): {e}"),
            });
        }
        if session.IsBorderRequired() != Ok(false) {
            let _ = session.Close();
            let _ = pool.Close();
            return Err(CaptureFailure::new(
                DownReason::BorderRequired,
                "IsBorderRequired readback stayed true",
            ));
        }

        let _ = session.SetIsCursorCaptureEnabled(false);
        let dirty_supported = session
            .SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly)
            .is_ok();
        if min_interval_100ns > 0 {
            let _ = session.SetMinUpdateInterval(TimeSpan {
                Duration: min_interval_100ns,
            });
        }

        let closed = Arc::new(AtomicBool::new(false));
        let closed_cb = closed.clone();
        let closed_token = item
            .Closed(&TypedEventHandler::new(move |_, _| {
                closed_cb.store(true, Ordering::Release);
                Ok(())
            }))
            .map_err(|e| {
                let _ = session.Close();
                let _ = pool.Close();
                CaptureFailure::new(DownReason::WgcFailed, format!("item.Closed: {e}"))
            })?;

        if let Err(e) = session.StartCapture() {
            let _ = item.RemoveClosed(closed_token);
            let _ = session.Close();
            let _ = pool.Close();
            return Err(CaptureFailure::new(
                DownReason::WgcFailed,
                format!("StartCapture: {e}"),
            ));
        }

        Ok(Self {
            item,
            pool,
            session,
            d3d,
            pool_size,
            closed,
            closed_token,
            dirty_supported,
        })
    }

    pub fn next_frame(&mut self) -> Result<Option<WgcFrame>, CaptureFailure> {
        let mut last: Option<Direct3D11CaptureFrame> = None;
        let mut skipped: Option<Vec<Rect>> = Some(Vec::new());
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(prev) = last.replace(frame) {
                if self.dirty_supported {
                    skipped = merge_dirty(skipped, read_dirty_rects(&prev));
                }
                let _ = prev.Close();
            }
        }
        let Some(frame) = last else {
            return Ok(None);
        };
        let surface = frame
            .Surface()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("Surface: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("DxgiAccess: {e}")))?;
        // SAFETY: `access` is a valid IDirect3DDxgiInterfaceAccess backed by a D3D11 texture2D surface.
        let tex: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| {
            CaptureFailure::new(DownReason::WgcFailed, format!("GetInterface: {e}"))
        })?;
        let sz = frame
            .ContentSize()
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("ContentSize: {e}")))?;
        let dirty = if self.dirty_supported {
            merge_dirty(skipped, read_dirty_rects(&frame))
        } else {
            None
        };
        Ok(Some(WgcFrame {
            tex,
            content: (sz.Width, sz.Height),
            dirty,
            _frame: frame,
        }))
    }

    pub fn recreate(&mut self, size: SizeInt32) -> Result<(), CaptureFailure> {
        self.pool
            .Recreate(
                &self.d3d,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| CaptureFailure::new(DownReason::WgcFailed, format!("Recreate: {e}")))?;
        self.pool_size = size;
        Ok(())
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn merge_dirty(acc: Option<Vec<Rect>>, next: Option<Vec<Rect>>) -> Option<Vec<Rect>> {
    let (mut acc, next) = (acc?, next?);
    acc.extend(next);
    Some(acc)
}

fn read_dirty_rects(frame: &Direct3D11CaptureFrame) -> Option<Vec<Rect>> {
    let view = frame.DirtyRegions().ok()?;
    let n = view.Size().ok()?;
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        if let Ok(r) = view.GetAt(i) {
            out.push(Rect::new(r.X, r.Y, r.X + r.Width, r.Y + r.Height));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubGate(Borderless);

    impl BorderlessState for StubGate {
        fn state(&self) -> Borderless {
            self.0
        }
    }

    #[test]
    fn dirty_rects_of_skipped_frames_are_kept() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(20, 20, 30, 30);
        assert_eq!(Some(vec![a, b]), merge_dirty(Some(vec![a]), Some(vec![b])));
        assert_eq!(None, merge_dirty(None, Some(vec![b])));
        assert_eq!(None, merge_dirty(Some(vec![a]), None));
        assert_eq!(Some(vec![b]), merge_dirty(Some(Vec::new()), Some(vec![b])));
    }

    #[test]
    fn pool_recreate_only_on_size_change() {
        assert!(!WgcCapture::pool_needs_recreate((1920, 1080), (1920, 1080)));
        assert!(WgcCapture::pool_needs_recreate((1920, 1080), (1280, 1080)));
        assert!(WgcCapture::pool_needs_recreate((1920, 1080), (1920, 1200)));
        assert!(!WgcCapture::pool_needs_recreate((1920, 1080), (0, 1080)));
        assert!(!WgcCapture::pool_needs_recreate((1920, 1080), (1920, 0)));
    }

    #[test]
    fn copy_extent_clamps_to_texture() {
        assert_eq!((1919, 1079), WgcCapture::copy_extent((1919, 1079), (2560, 1440)));
        assert_eq!((1280, 720), WgcCapture::copy_extent((1920, 1080), (1280, 720)));
        assert_eq!((0, 0), WgcCapture::copy_extent((-10, -20), (1920, 1080)));
    }

    #[test]
    fn dirty_summary_unions_and_clamps() {
        let rects = [
            Rect::new(-10, -5, 100, 50),
            Rect::new(100, 50, 200, 120),
        ];
        let (u, pct) = WgcCapture::dirty_summary(&rects, 200, 100);
        assert_eq!(Rect::new(0, 0, 200, 100), u);
        assert!((pct - 50.0).abs() < 1e-6, "pct={pct}");
    }

    #[test]
    fn dirty_summary_matches_old_process_changes_numbers() {
        assert_eq!((Rect::default(), 1.0), WgcCapture::dirty_summary(&[], 1920, 1080));
        let single = [Rect::new(0, 0, 192, 108)];
        let (u, pct) = WgcCapture::dirty_summary(&single, 1920, 1080);
        assert_eq!(Rect::new(0, 0, 192, 108), u);
        assert!((pct - 1.0).abs() < 1e-6, "pct={pct}");
    }

    #[test]
    fn start_refuses_without_allowed_gate() {
        let gate = StubGate(Borderless::OffUser);
        let err = WgcCapture::require_borderless(&gate).unwrap_err();
        assert_eq!(DownReason::BorderRequired, err.reason);
        assert_eq!("border required", err.reason.name());
        if let Ok(dev) = crate::capture::gpu_devices::GpuDevices::create_device(0) {
            let err2 =
                match WgcCapture::start(&dev, HMONITOR(std::ptr::null_mut()), 0, &gate) {
                    Ok(_) => panic!("must refuse non-allowed gate"),
                    Err(e) => e,
                };
            assert_eq!(DownReason::BorderRequired, err2.reason);
        }
    }
}
