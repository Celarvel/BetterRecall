// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Dark Setup (plan 0.4.4 item 5): when Windows apps use dark mode (Settings > Personalization >
//! Colors), the wizard is dark too. It follows the system when Setup starts; there is no switch.
//! High contrast keeps the system colours.
//!
//! Pages answer `WM_CTLCOLOR*` with the dark brush, push buttons and scroll bars take the
//! system's `DarkMode_Explorer` theme, and check boxes and radio buttons are drawn here (their
//! themed text stays black otherwise). The Aero Wizard frame paints its header and button bar
//! itself; [`sheet_proc`] lets it paint into a bitmap and turns its greys dark.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DT_CALCRECT, DT_HIDEPREFIX, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW,
    EndPaint, FillRect, GetDeviceCaps, HBRUSH, HDC, HFONT, HGDIOBJ, LOGPIXELSX, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    CDDS_PREPAINT, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_DODEFAULT, CDRF_SKIPDEFAULT,
    CloseThemeData, DrawThemeBackground, GetThemePartSize, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR,
    OpenThemeData, PBM_SETBARCOLOR, PBM_SETBKCOLOR, SetWindowTheme, TS_DRAW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, DWLP_MSGRESULT, EnumChildWindows, WINDOW_LONG_PTR_INDEX, GWL_STYLE, GetClassNameW, GetClientRect,
    GetWindowLongW, GetWindowTextW, PRF_CLIENT, PRF_ERASEBKGND, SPI_GETHIGHCONTRAST,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetWindowLongPtrW, SystemParametersInfoW,
    UISF_HIDEACCEL, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_PRINTCLIENT, WM_QUERYUISTATE,
};
use windows::core::{BOOL, PCSTR, PCWSTR, w};

/// Window background (WinUI dark `SolidBackgroundFillColorBase`).
pub const BG: COLORREF = rgb(0x20, 0x20, 0x20);
/// Main text.
pub const TEXT: COLORREF = rgb(0xff, 0xff, 0xff);
/// Disabled text.
pub const TEXT_DISABLED: COLORREF = rgb(0x78, 0x78, 0x78);
/// Progress bar fill.
const ACCENT: COLORREF = rgb(0x4c, 0xc2, 0xff);

/// First Windows build with the dark app mode this module relies on (1903).
const MIN_BUILD: u32 = 18362;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

static DARK: OnceLock<bool> = OnceLock::new();
static BRUSH: OnceLock<isize> = OnceLock::new();
static SHEET_DONE: AtomicBool = AtomicBool::new(false);

/// Whether Setup is dark. Decided once, by [`init`].
pub fn is_dark() -> bool {
    DARK.get().copied().unwrap_or(false)
}

/// Pure choice: dark when apps use dark mode, high contrast is off and Windows is new enough.
pub fn wants_dark(apps_use_light: Option<u32>, high_contrast: bool, build: u32) -> bool {
    apps_use_light == Some(0) && !high_contrast && build >= MIN_BUILD
}

/// Reads the system setting and, when dark, asks Windows for dark common controls. Call before
/// the wizard is created.
pub fn init(build: u32) {
    let dark = wants_dark(apps_use_light_theme(), high_contrast_on(), build);
    let _ = DARK.set(dark);
    if dark {
        // uxtheme ordinal 135 `SetPreferredAppMode(AllowDark)`, then 136 `FlushMenuThemes`.
        if let Some(f) = uxtheme_ordinal(135) {
            let set: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
            unsafe { set(1) };
        }
        if let Some(f) = uxtheme_ordinal(136) {
            let flush: unsafe extern "system" fn() = unsafe { std::mem::transmute(f) };
            unsafe { flush() };
        }
    }
}

fn apps_use_light_theme() -> Option<u32> {
    let mut v = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut v).cast::<c_void>()),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(v)
}

fn high_contrast_on() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(std::ptr::from_mut(&mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

fn uxtheme_ordinal(n: u16) -> Option<unsafe extern "system" fn() -> isize> {
    let module = unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
    unsafe { GetProcAddress(module, PCSTR(n as usize as *const u8)) }
}

fn allow_dark_for(hwnd: HWND) {
    // uxtheme ordinal 133 `AllowDarkModeForWindow`.
    if let Some(f) = uxtheme_ordinal(133) {
        let allow: unsafe extern "system" fn(HWND, BOOL) -> BOOL = unsafe { std::mem::transmute(f) };
        let _ = unsafe { allow(hwnd, BOOL(1)) };
    }
}

/// The page and picture background brush (the dark one when dark).
pub fn background_brush() -> Option<HBRUSH> {
    if !is_dark() {
        return None;
    }
    let h = *BRUSH.get_or_init(|| unsafe { CreateSolidBrush(BG) }.0 as isize);
    Some(HBRUSH(h as *mut c_void))
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn button_kind(hwnd: HWND) -> u32 {
    (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32) & 0x0F
}

/// Check box or radio button styles (BS_CHECKBOX, AUTOCHECKBOX, RADIOBUTTON, 3STATE,
/// AUTO3STATE, AUTORADIOBUTTON).
fn is_check_or_radio(kind: u32) -> bool {
    matches!(kind, 2 | 3 | 4 | 5 | 6 | 9)
}

fn is_radio(kind: u32) -> bool {
    matches!(kind, 4 | 9)
}

unsafe extern "system" fn theme_child(child: HWND, _: LPARAM) -> BOOL {
    let class = class_name(child);
    allow_dark_for(child);
    unsafe {
        if class.eq_ignore_ascii_case("Button") || class.eq_ignore_ascii_case("Edit") {
            let _ = SetWindowTheme(child, w!("DarkMode_Explorer"), PCWSTR::null());
        } else if class.eq_ignore_ascii_case("msctls_progress32") {
            // The themed bar has no dark look: a flat bar in the accent colour.
            let _ = SetWindowTheme(child, w!(""), w!(""));
            SendMessageW(child, PBM_SETBKCOLOR, None, Some(LPARAM(BG.0 as isize)));
            SendMessageW(child, PBM_SETBARCOLOR, None, Some(LPARAM(ACCENT.0 as isize)));
        }
    }
    BOOL(1)
}

/// Shared handling for every page's dialog procedure; `Some` is the procedure's return value.
pub fn page_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    if !is_dark() {
        return None;
    }
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT => {
            Some(color_dc(HDC(wparam.0 as *mut c_void)))
        }
        WM_NOTIFY => {
            let r = custom_draw(lparam)?;
            unsafe { SetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32), r) };
            Some(1)
        }
        _ => None,
    }
}

/// Call from each page's `WM_INITDIALOG`: themes its controls and, once, the wizard frame.
pub fn page_init(page: HWND, sheet: Option<HWND>) {
    if !is_dark() {
        return;
    }
    allow_dark_for(page);
    unsafe {
        let _ = EnumChildWindows(Some(page), Some(theme_child), LPARAM(0));
    }
    if let Some(sheet) = sheet
        && !SHEET_DONE.swap(true, Ordering::AcqRel)
    {
        allow_dark_for(sheet);
        let on = BOOL(1);
        unsafe {
            let _ = DwmSetWindowAttribute(
                sheet,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                std::ptr::from_ref(&on).cast(),
                std::mem::size_of::<BOOL>() as u32,
            );
            let _ = EnumChildWindows(Some(sheet), Some(theme_child), LPARAM(0));
            let _ = SetWindowSubclass(sheet, Some(sheet_proc), 1, 0);
        }
    }
}

fn color_dc(hdc: HDC) -> isize {
    unsafe {
        SetTextColor(hdc, TEXT);
        SetBkColor(hdc, BG);
    }
    background_brush().map(|b| b.0 as isize).unwrap_or(0)
}

/// `NM_CUSTOMDRAW` from a check box or radio button: glyph from the theme, text in [`TEXT`].
fn custom_draw(lparam: LPARAM) -> Option<isize> {
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    if hdr.code != NM_CUSTOMDRAW || class_name(hdr.hwndFrom) != "Button" {
        return None;
    }
    let kind = button_kind(hdr.hwndFrom);
    if !is_check_or_radio(kind) {
        return None;
    }
    let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
    if cd.dwDrawStage != CDDS_PREPAINT {
        return Some(CDRF_DODEFAULT as isize);
    }
    draw_check(hdr.hwndFrom, cd, kind);
    Some(CDRF_SKIPDEFAULT as isize)
}

/// Theme state of a check box or radio glyph (`CBS_*`/`RBS_*` share the numbering;
/// mixed check boxes add 9..12).
pub fn glyph_state(check: usize, enabled: bool, pressed: bool, hot: bool) -> i32 {
    let base = match check {
        1 => 5,
        2 => 9,
        _ => 1,
    };
    let offset = if !enabled {
        3
    } else if pressed {
        2
    } else if hot {
        1
    } else {
        0
    };
    base + offset
}

fn draw_check(hwnd: HWND, cd: &NMCUSTOMDRAW, kind: u32) {
    let hdc = cd.hdc;
    let rc = cd.rc;
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool();
    let check = unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None) }.0 as usize;
    let state = glyph_state(
        check,
        enabled,
        cd.uItemState.contains(CDIS_SELECTED),
        cd.uItemState.contains(CDIS_HOT),
    );
    let part = if is_radio(kind) { 2 } else { 3 };
    unsafe {
        if let Some(b) = background_brush() {
            FillRect(hdc, &rc, b);
        }
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSX).max(96);
        let theme = OpenThemeData(Some(hwnd), w!("Button"));
        let glyph = if theme.is_invalid() {
            windows::Win32::Foundation::SIZE {
                cx: 13 * dpi / 96,
                cy: 13 * dpi / 96,
            }
        } else {
            GetThemePartSize(theme, Some(hdc), part, state, None, TS_DRAW).unwrap_or(
                windows::Win32::Foundation::SIZE {
                    cx: 13 * dpi / 96,
                    cy: 13 * dpi / 96,
                },
            )
        };
        let multiline = (GetWindowLongW(hwnd, GWL_STYLE) as u32) & 0x2000 != 0;
        let font = SendMessageW(hwnd, WM_GETFONT, None, None).0;
        let old_font = (font != 0).then(|| SelectObject(hdc, HGDIOBJ(HFONT(font as *mut c_void).0)));
        let mut text = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut text).max(0) as usize;
        let gap = 6 * dpi / 96;
        let mut text_rc = RECT {
            left: rc.left + glyph.cx + gap,
            ..rc
        };
        let hide_accel =
            SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEACCEL != 0;
        let mut flags = DT_LEFT;
        if hide_accel {
            flags |= DT_HIDEPREFIX;
        }
        // Multi-line labels wrap and are centred as a block, like the default drawing.
        let mut measure = text_rc;
        let text_h = if multiline {
            DrawTextW(hdc, &mut text[..n], &mut measure, flags | DT_WORDBREAK | DT_CALCRECT)
        } else {
            DrawTextW(hdc, &mut text[..n], &mut measure, flags | DT_SINGLELINE | DT_CALCRECT)
        };
        let block_top = rc.top + ((rc.bottom - rc.top) - text_h).max(0) / 2;
        let glyph_rc = RECT {
            left: rc.left,
            top: rc.top + ((rc.bottom - rc.top) - glyph.cy) / 2,
            right: rc.left + glyph.cx,
            bottom: rc.top + ((rc.bottom - rc.top) - glyph.cy) / 2 + glyph.cy,
        };
        if !theme.is_invalid() {
            let _ = DrawThemeBackground(theme, hdc, part, state, &glyph_rc, None);
            let _ = CloseThemeData(theme);
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, if enabled { TEXT } else { TEXT_DISABLED });
        text_rc.top = block_top;
        text_rc.bottom = block_top + text_h;
        text_rc.right = text_rc.right.min(measure.right.max(text_rc.left));
        if multiline {
            DrawTextW(hdc, &mut text[..n], &mut text_rc, flags | DT_WORDBREAK);
        } else {
            DrawTextW(hdc, &mut text[..n], &mut text_rc, flags | DT_SINGLELINE | DT_VCENTER);
        }
        if cd.uItemState.contains(CDIS_FOCUS) && !hide_accel {
            let mut f = text_rc;
            f.left -= 1;
            f.right += 1;
            let _ = DrawFocusRect(hdc, &f);
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// Turns a light grey into its dark counterpart: white becomes [`BG`], black becomes white.
/// Colours (not greys) stay as they are. Pure.
pub fn darken_pixel(b: u8, g: u8, r: u8) -> (u8, u8, u8) {
    let max = b.max(g).max(r);
    let min = b.min(g).min(r);
    if max - min > 12 {
        return (b, g, r);
    }
    let grey = (u32::from(b) + u32::from(g) + u32::from(r)) / 3;
    let lo = u32::from(0x20u8);
    let v = (lo + (255 - grey) * (255 - lo) / 255) as u8;
    (v, v, v)
}

/// Darkens a top-down BGRA bitmap below the frame's glass rows (all-black rows at the top,
/// where Windows draws the caption). Pure.
pub fn darken_bitmap(px: &mut [u8], w: usize, h: usize) {
    let row = w * 4;
    let probe = 4.min(w.saturating_sub(1));
    let first = (0..h)
        .find(|&y| {
            let i = y * row + probe * 4;
            px[i] != 0 || px[i + 1] != 0 || px[i + 2] != 0
        })
        .unwrap_or(h);
    for y in first..h {
        for x in 0..w {
            let i = y * row + x * 4;
            let (b, g, r) = darken_pixel(px[i], px[i + 1], px[i + 2]);
            px[i] = b;
            px[i + 1] = g;
            px[i + 2] = r;
        }
    }
}

unsafe extern "system" fn sheet_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            return LRESULT(color_dc(HDC(wparam.0 as *mut c_void)));
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            paint_sheet(hwnd);
            return LRESULT(0);
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(sheet_proc), 1);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Lets the wizard frame paint itself into a bitmap, darkens it and puts it on screen.
fn paint_sheet(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w > 0 && h > 0 {
            let info = BITMAPINFO {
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
            let mem = CreateCompatibleDC(Some(hdc));
            if let Ok(dib) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                && !bits.is_null()
            {
                let old = SelectObject(mem, HGDIOBJ(dib.0));
                DefSubclassProc(
                    hwnd,
                    WM_PRINTCLIENT,
                    WPARAM(mem.0 as usize),
                    LPARAM((PRF_CLIENT | PRF_ERASEBKGND) as isize),
                );
                let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
                darken_bitmap(px, w as usize, h as usize);
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
            let _ = DeleteDC(mem);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_only_when_apps_are_dark_without_high_contrast_on_1903_or_later() {
        assert!(wants_dark(Some(0), false, 26100));
        assert!(!wants_dark(Some(1), false, 26100), "apps light");
        assert!(!wants_dark(None, false, 26100), "value missing");
        assert!(!wants_dark(Some(0), true, 26100), "high contrast");
        assert!(!wants_dark(Some(0), false, 17763), "before 1903");
    }

    #[test]
    fn greys_flip_and_colours_stay() {
        assert_eq!((0x20, 0x20, 0x20), darken_pixel(0xff, 0xff, 0xff));
        assert_eq!((0xff, 0xff, 0xff), darken_pixel(0, 0, 0));
        let (v, _, _) = darken_pixel(0xf0, 0xf0, 0xf0);
        assert!((0x2a..=0x30).contains(&v), "command bar grey {v:#x}");
        assert_eq!((0xd7, 0x78, 0x00), darken_pixel(0xd7, 0x78, 0x00), "accent kept");
    }

    #[test]
    fn glass_rows_at_the_top_stay_black() {
        let (w, h) = (8, 3);
        let mut px = vec![0u8; w * h * 4];
        // Rows 1 and 2 are white content.
        for b in &mut px[w * 4..] {
            *b = 0xff;
        }
        darken_bitmap(&mut px, w, h);
        assert!(px[..w * 4].iter().all(|&b| b == 0), "glass row untouched");
        assert_eq!(0x20, px[w * 4]);
    }

    #[test]
    fn glyph_states_follow_the_theme_numbering() {
        assert_eq!(1, glyph_state(0, true, false, false));
        assert_eq!(2, glyph_state(0, true, false, true));
        assert_eq!(7, glyph_state(1, true, true, false));
        assert_eq!(8, glyph_state(1, false, false, true));
        assert_eq!(9, glyph_state(2, true, false, false));
    }
}
