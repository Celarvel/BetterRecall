// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP `capture_app_now` (plan 0.4.2 item 7.3): a fresh capture of one app's window, refused for
//! excluded apps, private windows, windows that block capture, and BetterRecall's own windows.

use std::ffi::c_void;

use br_contracts::{PrivacySettings, ThumbData};
use br_core::ai::cloud_describer::{LiveArea, LiveScene};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HDC,
    HGDIOBJ, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, GetWindowRect, IsIconic, IsWindowVisible,
};
use windows::core::BOOL;
use zeroize::Zeroize;

use crate::capture::image_codec::ImageCodec;
use crate::guardrails::ShellSurfaces;
use crate::guardrails::{
    BadgeResult, BrowserBadgeDetector, GuardReason, GuardrailPolicy, WindowInspector,
};
use crate::native::Rect;

const PW_RENDERFULLCONTENT: u32 = 2;
const MAX_WIDTH: i32 = 2048;

pub const ERR_NSFW_BLOCKED: &str = "Not sent: the explicit-image filter blocked this window.";
pub const ERR_NSFW_UNCHECKED: &str =
    "Not sent: the explicit-image filter could not check this window. Try again later.";

// PRIVACY: Fail closed when the NSFW filter flags the window or cannot run; never return an unchecked capture over MCP.
pub fn nsfw_gate(
    filter_on: bool,
    check: impl FnOnce() -> Result<bool, String>,
) -> Result<(), &'static str> {
    if !filter_on {
        return Ok(());
    }
    match check() {
        Ok(false) => Ok(()),
        Ok(true) => Err(ERR_NSFW_BLOCKED),
        Err(_) => Err(ERR_NSFW_UNCHECKED),
    }
}

fn is_own_window(pid: u32, exe_path: &str) -> bool {
    pid == std::process::id()
        || std::path::Path::new(exe_path).file_name().is_some_and(|n| {
            n.to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("betterrecall")
        })
}

// PRIVACY: Refuse live MCP capture for BetterRecall windows, excluded apps, display-affinity-protected windows, and private or unchecked browsers.
pub fn refusal(
    exe_path: &str,
    title: &str,
    pid: u32,
    affinity: u32,
    p: &PrivacySettings,
    badge: impl FnOnce() -> BadgeResult,
) -> Option<&'static str> {
    let info = crate::guardrails::WindowInfo {
        hwnd: 0,
        pid,
        exe_path: exe_path.to_string(),
        title: title.to_string(),
        class_name: String::new(),
    };
    refusal_for(&info, affinity, p, badge)
}

pub fn refusal_for(
    info: &crate::guardrails::WindowInfo,
    affinity: u32,
    p: &PrivacySettings,
    badge: impl FnOnce() -> BadgeResult,
) -> Option<&'static str> {
    if is_own_window(info.pid, &info.exe_path) {
        return Some("BetterRecall does not capture its own windows.");
    }
    if GuardrailPolicy::match_deny_lists(info, p) != GuardReason::None {
        return Some("That app or window is excluded from capture in BetterRecall.");
    }
    if p.honor_display_affinity && affinity != 0 {
        return Some("That window blocks screen capture.");
    }
    if GuardrailPolicy::is_private_firefox(info)
        || GuardrailPolicy::is_chromium_browser(info.process_name())
            && (!p.browser_badge_detection || GuardrailPolicy::badge_hides(badge()))
    {
        return Some(
            "That browser window may be private, so it is not captured. Use get_app_screenshot for a stored one.",
        );
    }
    None
}

fn find_window(app: &str) -> Option<crate::guardrails::WindowInfo> {
    let want = app.trim().to_lowercase();
    WindowInspector::top_level_windows()
        .into_iter()
        .filter(|&h| {
            let hw = HWND(h as *mut c_void);
            // SAFETY: Win32 window queries tolerate any HWND value and return false if the window has closed.
            unsafe { IsWindowVisible(hw).as_bool() && !IsIconic(hw).as_bool() }
        })
        .filter_map(WindowInspector::describe)
        .find(|w| !w.title.is_empty() && w.process_name().to_lowercase().contains(&want))
}

pub fn capture_app(app: &str, privacy: &PrivacySettings) -> Result<(ThumbData, LiveScene), String> {
    capture_app_max(app, privacy, MAX_WIDTH)
}

pub fn capture_app_max(app: &str, privacy: &PrivacySettings, max_width: i32) -> Result<(ThumbData, LiveScene), String> {
    let w = find_window(app).ok_or("No visible window of that app.")?;
    let hwnd = HWND(w.hwnd as *mut c_void);
    let mut affinity = 0u32;
    // SAFETY: affinity is a valid writable stack u32 and GetWindowDisplayAffinity validates hwnd.
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) };
    let badge = || {
        BrowserBadgeDetector::new()
            .map(|mut d| d.check(w.hwnd))
            .unwrap_or(BadgeResult::CheckFailed)
    };
    if let Some(why) = refusal_for(&w, affinity, privacy, badge) {
        return Err(why.to_string());
    }
    let (px, width, height) = grab(hwnd)?;
    let area = LiveArea { left: 0, top: 0, right: width, bottom: height };
    let title = WindowInspector::describe(w.hwnd).map_or(w.title, |now| now.title);
    Ok((encode_captured(px, width, height, max_width)?, LiveScene { area, windows: vec![(area, title)] }))
}

pub fn capture_monitor(
    monitor: u32,
    privacy: &PrivacySettings,
    max_width: i32,
    recently_denied: impl Fn() -> Vec<Rect>,
) -> Result<(ThumbData, LiveScene), String> {
    let monitors = list_monitors();
    let idx = monitor.checked_sub(1).ok_or("Monitor must be 1 or greater.")? as usize;
    let rect = *monitors
        .get(idx)
        .ok_or_else(|| format!("Monitor {monitor} was not found."))?;
    let mut detector: Option<BrowserBadgeDetector> = None;
    let (px, width, height) = grab_masked(
        rect,
        || monitor_masks(rect, privacy, &recently_denied(), &mut detector),
        || grab_rect(rect),
    )?;
    let windows = WindowInspector::titled_over_desktop()
        .into_iter()
        .map(|w| (LiveArea { left: w.area.left, top: w.area.top, right: w.area.right, bottom: w.area.bottom }, w.title))
        .collect();
    let area = LiveArea { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom };
    Ok((encode_captured(px, width, height, max_width)?, LiveScene { area, windows }))
}

// PRIVACY: a window that opened or moved while the first scan ran is only found by the second one, so the picture is masked with both and either can refuse it.
fn grab_masked(
    rect: RECT,
    mut scan: impl FnMut() -> Result<Vec<RECT>, String>,
    grab: impl FnOnce() -> Result<(Vec<u8>, i32, i32), String>,
) -> Result<(Vec<u8>, i32, i32), String> {
    let mut masks = scan()?;
    let (mut px, width, height) = grab()?;
    match scan() {
        Ok(after) => masks.extend(after),
        Err(e) => {
            px.zeroize();
            return Err(e);
        }
    }
    for m in masks {
        mask_rect(&mut px, width, height, rect, m);
    }
    Ok((px, width, height))
}

fn monitor_masks(
    rect: RECT,
    privacy: &PrivacySettings,
    recently_denied: &[Rect],
    detector: &mut Option<BrowserBadgeDetector>,
) -> Result<Vec<RECT>, String> {
    // PRIVACY: a denied window that was just closed or moved can still be on screen, so its last places are masked too.
    let mut masks: Vec<RECT> = recently_denied
        .iter()
        .map(|r| RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        })
        .collect();
    // PRIVACY: with private window detection off nothing is known about browser windows, so an open Alt+Tab, Task View or taskbar preview can show a private one.
    if !privacy.browser_badge_detection {
        masks.extend(ShellSurfaces::default().find_others().visible().iter().map(|r| RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }));
    }
    // PRIVACY: refuse monitor capture on display-affinity-protected windows and mask own, excluded, and private windows including untitled ones.
    for h in WindowInspector::top_level_windows() {
        let hw = HWND(h as *mut c_void);
        // SAFETY: Win32 window queries tolerate any HWND value and return false if the window has closed.
        let visible = unsafe { IsWindowVisible(hw).as_bool() && !IsIconic(hw).as_bool() };
        if !visible || crate::native::is_cloaked(h) {
            continue;
        }
        let mut wr = RECT::default();
        // SAFETY: wr is a valid writable stack RECT and GetWindowRect validates hw.
        if unsafe { GetWindowRect(hw, &mut wr) }.is_err() || !rects_overlap(wr, rect) {
            continue;
        }
        let Some(w) = WindowInspector::describe(h) else {
            continue;
        };
        if is_own_window(w.pid, &w.exe_path) {
            masks.push(wr);
            continue;
        }
        let mut affinity = 0u32;
        // SAFETY: affinity is a valid writable stack u32 and GetWindowDisplayAffinity validates hw.
        let _ = unsafe { GetWindowDisplayAffinity(hw, &mut affinity) };
        if privacy.honor_display_affinity && affinity != 0 {
            return Err("That window blocks screen capture.".to_string());
        }
        if crate::guardrails::window_inspector::SHELL_CLASSES.contains(&w.class_name.as_str()) {
            continue;
        }
        let denied = GuardrailPolicy::match_deny_lists(&w, privacy) != GuardReason::None;
        let private_browser = if denied {
            false
        } else if !privacy.browser_badge_detection {
            GuardrailPolicy::is_private_firefox(&w)
                || GuardrailPolicy::is_chromium_browser(w.process_name())
                    && (!w.title.is_empty() || WindowInspector::titled_owner(h).is_some())
        } else {
            GuardrailPolicy::hides_browser_window(
                &w,
                Some(|hwnd| {
                    let det = match detector.as_mut() {
                        Some(d) => d,
                        None => match BrowserBadgeDetector::new() {
                            Ok(d) => detector.insert(d),
                            Err(_) => return BadgeResult::CheckFailed,
                        },
                    };
                    det.check(hwnd)
                }),
            )
        };
        if denied || private_browser {
            masks.push(wr);
        }
    }
    Ok(masks)
}

fn mask_rect(px: &mut [u8], width: i32, height: i32, mon: RECT, win: RECT) {
    let x0 = (win.left - mon.left).clamp(0, width) as usize;
    let y0 = (win.top - mon.top).clamp(0, height) as usize;
    let x1 = (win.right - mon.left).clamp(0, width) as usize;
    let y1 = (win.bottom - mon.top).clamp(0, height) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let row_bytes = (width as usize) * 4;
    for y in y0..y1 {
        let start = y * row_bytes + x0 * 4;
        let end = y * row_bytes + x1 * 4;
        for p in px[start..end].as_chunks_mut::<4>().0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
            p[3] = 255;
        }
    }
}

fn encode_captured(mut px: Vec<u8>, width: i32, height: i32, max_width: i32) -> Result<ThumbData, String> {
    let cap = max_width.max(64);
    let enc = if width > cap {
        let webp =
            // SAFETY: grab() returned width * height * 4 initialized BGRA bytes and encode_bgra does not retain the pointer.
            unsafe { ImageCodec::encode_bgra(px.as_ptr(), width, height, width * 4, "webp", 90) };
        // PRIVACY: Zeroize raw captured window pixels immediately after encoding.
        px.zeroize();
        let mut webp = webp?;
        let out = ImageCodec::resize_to_webp(&webp, "image/webp", cap, 85);
        webp.zeroize();
        out?
    } else {
        let out =
            // SAFETY: grab() returned width * height * 4 initialized BGRA bytes and encode_bgra does not retain the pointer.
            unsafe { ImageCodec::encode_bgra(px.as_ptr(), width, height, width * 4, "webp", 85) };
        // PRIVACY: Zeroize raw captured window pixels immediately after encoding.
        px.zeroize();
        (out?, width, height)
    };
    Ok(ThumbData {
        id: "now".to_string(),
        mime: "image/webp".to_string(),
        width: enc.1,
        height: enc.2,
        bytes: enc.0,
    })
}

fn rects_overlap(a: RECT, b: RECT) -> bool {
    a.right > a.left && a.bottom > a.top && a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

fn list_monitors() -> Vec<RECT> {
    unsafe extern "system" fn collect(hm: HMONITOR, _hdc: HDC, _rc: *mut RECT, data: LPARAM) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: info.cbSize is initialized and GetMonitorInfoW writes only to info.
        if unsafe { GetMonitorInfoW(hm, &mut info) }.as_bool() {
            // SAFETY: data points to the Vec<(bool, RECT)> stack local for the duration of EnumDisplayMonitors.
            let out = unsafe { &mut *(data.0 as *mut Vec<(bool, RECT)>) };
            let primary = (info.dwFlags & 1) != 0;
            out.push((primary, info.rcMonitor));
        }
        BOOL(1)
    }
    let mut found: Vec<(bool, RECT)> = Vec::new();
    // SAFETY: &mut found outlives the synchronous EnumDisplayMonitors call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut found as isize)) };
    found.sort_by_key(|(primary, r)| (!*primary, r.left, r.top));
    found.into_iter().map(|(_, r)| r).collect()
}

fn grab_rect(r: RECT) -> Result<(Vec<u8>, i32, i32), String> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 || w > 16_384 || h > 16_384 {
        return Err("The monitor has no usable size.".to_string());
    }
    // SAFETY: w and h are positive and <= 16384 so CreateDIBSection allocates w*h*4 readable bytes at non-null bits; every GDI handle is restored and freed before return.
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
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
        let result = match CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                let ok = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok();
                let px = if ok {
                    let len = (w as usize) * (h as usize) * 4;
                    let mut v = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                    for a in v.iter_mut().skip(3).step_by(4) {
                        *a = 255;
                    }
                    Ok((v, w, h))
                } else {
                    Err("The monitor could not be captured.".to_string())
                };
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                px
            }
            _ => Err("No memory for the capture.".to_string()),
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

fn grab(hwnd: HWND) -> Result<(Vec<u8>, i32, i32), String> {
    let mut r = RECT::default();
    // SAFETY: r is a valid writable stack RECT and GetWindowRect validates hwnd.
    unsafe { GetWindowRect(hwnd, &mut r) }.map_err(|e| e.to_string())?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 || w > 16_384 || h > 16_384 {
        return Err("The window has no usable size.".to_string());
    }
    // SAFETY: w and h are positive and <= 16384 so CreateDIBSection allocates w*h*4 readable bytes at non-null bits; every GDI handle is restored and freed before return.
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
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
        let result = match CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                let ok = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
                let px = if ok {
                    let len = (w as usize) * (h as usize) * 4;
                    let mut v = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                    for a in v.iter_mut().skip(3).step_by(4) {
                        *a = 255;
                    }
                    Ok((v, w, h))
                } else {
                    Err("The window could not be captured.".to_string())
                };
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                px
            }
            _ => Err("No memory for the capture.".to_string()),
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 0, top: 0, right: 8, bottom: 1 };

    fn span(left: i32, right: i32) -> RECT {
        RECT { left, top: 0, right, bottom: 1 }
    }

    fn white() -> Result<(Vec<u8>, i32, i32), String> {
        Ok((vec![255; 8 * 4], 8, 1))
    }

    #[test]
    fn a_window_that_appears_during_the_scan_is_masked() {
        let _why = br_testwhy::why!("S21-A6: a hidden window that opened or moved between the window scan and the monitor screenshot was left visible; a second scan after the screenshot masks it too");
        let mut scans = vec![Ok(vec![span(5, 7)]), Ok(vec![span(0, 2)])];
        let (px, _, _) = grab_masked(MON, || scans.pop().unwrap(), white).unwrap();
        let black: Vec<bool> = px.chunks(4).map(|p| p[0] == 0).collect();
        assert_eq!(
            vec![true, true, false, false, false, true, true, false],
            black
        );
    }

    #[test]
    fn a_protected_window_found_after_the_screenshot_refuses_it() {
        let _why = br_testwhy::why!("S21-A6: a window that blocks capture and appeared during the scan did not stop the monitor screenshot; either scan can refuse it");
        let mut scans = vec![Err("blocked".to_string()), Ok(Vec::new())];
        assert_eq!(
            Err("blocked".to_string()),
            grab_masked(MON, || scans.pop().unwrap(), white)
        );
    }
}
