// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pictures of a window that is never shown, for tests.

use std::sync::Arc;
use anyhow::Result;
use gpui::{DevicePixels, PlatformAtlas, PlatformHeadlessRenderer, PlatformTextSystem, Scene, Size, WindowBackgroundAppearance};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED};
use windows::core::w;
use crate::*;

struct Shot { hwnd: HWND, renderer: DirectXRenderer }
impl Drop for Shot { fn drop(&mut self) { unsafe { DestroyWindow(self.hwnd) }.ok(); } }
impl PlatformHeadlessRenderer for Shot {
    fn render_scene_to_image(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<image::RgbaImage> {
        self.renderer.resize(size)?;
        self.renderer.render_to_image(scene, WindowBackgroundAppearance::Opaque)
    }
    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        self.render_scene_to_image(scene, size).map(drop)
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> { self.renderer.sprite_atlas() }
}
pub fn text_system() -> Result<Arc<dyn PlatformTextSystem>> {
    let devices = DirectXDevices::new()?;
    Ok(Arc::new(DirectWriteTextSystem::new(Some(&devices))?))
}
pub fn renderer() -> Result<Option<Box<dyn PlatformHeadlessRenderer>>> {
    let devices = DirectXDevices::new()?;
    let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("headless"), WS_OVERLAPPED, 0, 0, 200, 100, None, None, None, None) }?;
    let renderer = DirectXRenderer::new(hwnd, &devices, true)?;
    Ok(Some(Box::new(Shot { hwnd, renderer })))
}
