// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP `capture_app_now` (plan 0.4.2 item 7.3): a fresh capture of one app's window, refused for
//! excluded apps, private windows, windows that block capture, and BetterRecall's own windows.

use std::ffi::c_void;

use br_contracts::{PrivacySettings, ThumbData};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, GetWindowRect, IsIconic, IsWindowVisible,
};
use zeroize::Zeroize;

use crate::capture::image_codec::ImageCodec;
use crate::guardrails::{
    BadgeResult, BrowserBadgeDetector, GuardReason, GuardrailPolicy, WindowInspector,
};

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

// PRIVACY: Refuse live MCP capture for BetterRecall windows, excluded apps, display-affinity-protected windows, and private or unchecked browsers.
pub fn refusal(
    exe_path: &str,
    title: &str,
    pid: u32,
    affinity: u32,
    p: &PrivacySettings,
    badge: impl FnOnce() -> BadgeResult,
) -> Option<&'static str> {
    if pid == std::process::id()
        || std::path::Path::new(exe_path).file_name().is_some_and(|n| {
            n.to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("betterrecall")
        })
    {
        return Some("BetterRecall does not capture its own windows.");
    }
    let info = crate::guardrails::WindowInfo {
        hwnd: 0,
        pid,
        exe_path: exe_path.to_string(),
        title: title.to_string(),
        class_name: String::new(),
    };
    if GuardrailPolicy::match_deny_lists(&info, p) != GuardReason::None {
        return Some("That app or window is excluded from capture in BetterRecall.");
    }
    if p.honor_display_affinity && affinity != 0 {
        return Some("That window blocks screen capture.");
    }
    if GuardrailPolicy::is_chromium_browser(info.process_name())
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

pub fn capture_app(app: &str, privacy: &PrivacySettings) -> Result<ThumbData, String> {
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
    if let Some(why) = refusal(&w.exe_path, &w.title, w.pid, affinity, privacy, badge) {
        return Err(why.to_string());
    }
    let (mut px, width, height) = grab(hwnd)?;
    let enc = if width > MAX_WIDTH {
        let webp =
            // SAFETY: grab() returned width * height * 4 initialized BGRA bytes and encode_bgra does not retain the pointer.
            unsafe { ImageCodec::encode_bgra(px.as_ptr(), width, height, width * 4, "webp", 90) };
        // PRIVACY: Zeroize raw captured window pixels immediately after encoding.
        px.zeroize();
        let mut webp = webp?;
        let out = ImageCodec::resize_to_webp(&webp, "image/webp", MAX_WIDTH, 85);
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
