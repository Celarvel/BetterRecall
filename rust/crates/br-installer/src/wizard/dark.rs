// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Dark Setup (plan 0.4.4 item 5): when Windows apps use dark mode (Settings > Personalization >
//! Colors), the wizard is dark too.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DCX_CACHE, DCX_CLIPCHILDREN, DCX_CLIPSIBLINGS, GetDCEx, GetRgnBox, GetUpdateRgn, HRGN,
    NULLREGION, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RGN_ERROR, RedrawWindow, ReleaseDC,
    SelectClipRgn, CreatePen, DT_CENTER, PS_SOLID, RoundRect, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DT_CALCRECT, DT_HIDEPREFIX, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW,
    FillRect, GetDeviceCaps, HBRUSH, HDC, HFONT, HGDIOBJ, LOGPIXELSX,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    CDDS_PREPAINT, DRAWITEMSTRUCT, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_DODEFAULT, CDRF_SKIPDEFAULT,
    CloseThemeData, DrawThemeBackground, GetThemePartSize, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR,
    OpenThemeData, PBM_SETBARCOLOR, PBM_SETBKCOLOR, SetWindowTheme, TS_DRAW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_GETSTATE, DWLP_MSGRESULT, EnumChildWindows, GA_ROOT, GetAncestor, GetClientRect, WM_DRAWITEM, WINDOW_LONG_PTR_INDEX, GWL_STYLE, GetClassNameW,
    GetWindowLongW, GetWindowTextW, SPI_GETHIGHCONTRAST,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetWindowLongPtrW, SystemParametersInfoW,
    UISF_HIDEACCEL, UISF_HIDEFOCUS, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_GETFONT, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_QUERYUISTATE,
};
use windows::core::{BOOL, PCSTR, PCWSTR, w};

pub const BG: COLORREF = rgb(0x20, 0x20, 0x20);
pub const TEXT: COLORREF = rgb(0xff, 0xff, 0xff);
pub const TEXT_DISABLED: COLORREF = rgb(0x78, 0x78, 0x78);
const ACCENT: COLORREF = rgb(0x4c, 0xc2, 0xff);
const TRACK: COLORREF = rgb(0x45, 0x45, 0x45);
const BUTTON: COLORREF = rgb(0x37, 0x37, 0x37);
const BUTTON_HOT: COLORREF = rgb(0x4a, 0x4a, 0x4a);
const BUTTON_BORDER: COLORREF = rgb(0x55, 0x55, 0x55);

const BST_PUSHED: u32 = 0x4;
const BST_FOCUS: u32 = 0x8;
const BST_HOT: u32 = 0x200;

const MIN_BUILD: u32 = 18362;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

static DARK: OnceLock<bool> = OnceLock::new();
static BRUSH: OnceLock<isize> = OnceLock::new();
static SHEET_DONE: AtomicBool = AtomicBool::new(false);
static GLASS_ROWS: AtomicI32 = AtomicI32::new(-1);
static HEADER_TOP: AtomicI32 = AtomicI32::new(-1);

pub fn is_dark() -> bool {
    DARK.get().copied().unwrap_or(false)
}

pub fn wants_dark(apps_use_light: Option<u32>, high_contrast: bool, build: u32) -> bool {
    apps_use_light == Some(0) && !high_contrast && build >= MIN_BUILD
}

pub fn init(build: u32) {
    let dark = wants_dark(apps_use_light_theme(), high_contrast_on(), build);
    let _ = DARK.set(dark);
    if dark {
        if let Some(f) = uxtheme_ordinal(135) {
            // SAFETY: uxtheme ordinal 135 (SetPreferredAppMode) on build >= 18362 has signature fn(i32) -> i32.
            let set: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
            // SAFETY: set is the resolved SetPreferredAppMode entry point and 1 selects AllowDark.
            unsafe { set(1) };
        }
        if let Some(f) = uxtheme_ordinal(136) {
            // SAFETY: uxtheme ordinal 136 (FlushMenuThemes) on build >= 18362 has signature fn().
            let flush: unsafe extern "system" fn() = unsafe { std::mem::transmute(f) };
            // SAFETY: flush is the resolved FlushMenuThemes entry point and takes no arguments.
            unsafe { flush() };
        }
    }
}

fn apps_use_light_theme() -> Option<u32> {
    let mut v = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: subkey and value are static NUL-terminated UTF-16 literals and v holds size writable bytes for a DWORD.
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
    // SAFETY: hc.cbSize matches sizeof(HIGHCONTRASTW) and hc is a valid stack out-pointer.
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
    // SAFETY: static NUL-terminated system DLL name loaded exclusively from System32.
    let module = unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
    // SAFETY: module is a loaded uxtheme.dll HMODULE and n is passed as a Win32 ordinal via MAKEINTRESOURCE.
    unsafe { GetProcAddress(module, PCSTR(n as usize as *const u8)) }
}

fn allow_dark_for(hwnd: HWND) {
    if let Some(f) = uxtheme_ordinal(133) {
        // SAFETY: uxtheme ordinal 133 (AllowDarkModeForWindow) on build >= 18362 has signature fn(HWND, BOOL) -> BOOL.
        let allow: unsafe extern "system" fn(HWND, BOOL) -> BOOL = unsafe { std::mem::transmute(f) };
        // SAFETY: allow is the resolved AllowDarkModeForWindow entry point and hwnd is a live dialog/control window.
        let _ = unsafe { allow(hwnd, BOOL(1)) };
    }
}

pub fn background_brush() -> Option<HBRUSH> {
    if !is_dark() {
        return None;
    }
    // SAFETY: CreateSolidBrush takes a plain COLORREF and returns a process-lifetime GDI brush cached in OnceLock.
    let h = *BRUSH.get_or_init(|| unsafe { CreateSolidBrush(BG) }.0 as isize);
    Some(HBRUSH(h as *mut c_void))
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: hwnd is a valid window handle and buf is a writable UTF-16 slice.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn button_kind(hwnd: HWND) -> u32 {
    // SAFETY: hwnd is a valid window handle and GWL_STYLE reads its style flags.
    (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32) & 0x0F
}

fn is_check_or_radio(kind: u32) -> bool {
    matches!(kind, 2 | 3 | 4 | 5 | 6 | 9)
}

fn is_radio(kind: u32) -> bool {
    matches!(kind, 4 | 9)
}

unsafe extern "system" fn theme_child(child: HWND, _: LPARAM) -> BOOL {
    let class = class_name(child);
    allow_dark_for(child);
    // SAFETY: child is a live child HWND enumerated on the UI thread, and theme strings are static NUL-terminated literals.
    unsafe {
        if class.eq_ignore_ascii_case("Button") && is_back_button(child) {
            let _ = SetWindowSubclass(child, Some(back_proc), 3, 0);
        } else if class.eq_ignore_ascii_case("Button") || class.eq_ignore_ascii_case("Edit") {
            let _ = SetWindowTheme(child, w!("DarkMode_Explorer"), PCWSTR::null());
        } else if class.eq_ignore_ascii_case("msctls_progress32") {
            let _ = SetWindowTheme(child, w!(""), w!(""));
            SendMessageW(child, PBM_SETBKCOLOR, None, Some(LPARAM(TRACK.0 as isize)));
            SendMessageW(child, PBM_SETBARCOLOR, None, Some(LPARAM(ACCENT.0 as isize)));
        }
    }
    BOOL(1)
}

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
            // SAFETY: hwnd is the live dialog page handling WM_NOTIFY on the UI thread and DWLP_MSGRESULT stores the return code.
            unsafe { SetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32), r) };
            Some(1)
        }
        _ => None,
    }
}

pub fn page_init(page: HWND) {
    if !is_dark() {
        return;
    }
    allow_dark_for(page);
    // SAFETY: page is a live dialog HWND on the UI thread and theme_child has the WNDENUMPROC signature.
    unsafe {
        let _ = EnumChildWindows(Some(page), Some(theme_child), LPARAM(0));
    }
    // SAFETY: page is a live dialog HWND on the UI thread.
    let root = unsafe { GetAncestor(page, GA_ROOT) };
    if root.is_invalid() || root == page {
        return;
    }
    // SAFETY: root is a live ancestor HWND verified non-invalid above.
    unsafe {
        let _ = EnumChildWindows(Some(root), Some(theme_child), LPARAM(0));
    }
    if SHEET_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    allow_dark_for(root);
    let on = BOOL(1);
    // SAFETY: root is the live property-sheet HWND on the UI thread, on has size sizeof(BOOL), and found stays alive across the synchronous EnumChildWindows call.
    unsafe {
        let _ = DwmSetWindowAttribute(
            root,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&on).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        let mut found = 0usize;
        let _ = EnumChildWindows(
            Some(root),
            Some(subclass_frame_child),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        );
        if found == 0 {
            let _ = SetWindowSubclass(root, Some(frame_proc), 1, 0);
        }
        let _ = RedrawWindow(Some(root), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
}

pub fn repaint_frame(any_child: HWND) {
    if !is_dark() {
        return;
    }
    // SAFETY: any_child is a live wizard dialog HWND on the UI thread.
    let root = unsafe { GetAncestor(any_child, GA_ROOT) };
    if root.0.is_null() {
        return;
    }
    // SAFETY: root is a non-null live window handle returned by GetAncestor.
    unsafe {
        let _ = RedrawWindow(Some(root), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
}

unsafe extern "system" fn subclass_frame_child(child: HWND, lparam: LPARAM) -> BOOL {
    let class = class_name(child);
    // SAFETY: child is a live child HWND on the UI thread and lparam points to the live stack counter in page_init.
    unsafe {
        if class == "DirectUIHWND" {
            let _ = SetWindowSubclass(child, Some(frame_proc), 1, 0);
            *(lparam.0 as *mut usize) += 1;
        } else if class == "CtrlNotifySink" {
            let _ = SetWindowSubclass(child, Some(host_proc), 2, 0);
        }
    }
    BOOL(1)
}

unsafe extern "system" fn host_proc(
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
        WM_NOTIFY => {
            // SAFETY: Win32 passes a valid pointer to NMHDR in lparam for WM_NOTIFY.
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.code == NM_CUSTOMDRAW
                && class_name(hdr.hwndFrom).eq_ignore_ascii_case("Button")
                && matches!(button_kind(hdr.hwndFrom), 0 | 1)
            {
                // SAFETY: for NM_CUSTOMDRAW from a Button control, lparam points to a valid NMCUSTOMDRAW whose first field is NMHDR.
                let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                if cd.dwDrawStage == CDDS_PREPAINT {
                    draw_push_button(hdr.hwndFrom, cd);
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
                return LRESULT(CDRF_DODEFAULT as isize);
            }
        }
        WM_DRAWITEM => {
            // SAFETY: Win32 passes a valid pointer to DRAWITEMSTRUCT in lparam for WM_DRAWITEM.
            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if is_back_button(dis.hwndItem) {
                paint_back(dis.hwndItem, dis.hDC, dis.rcItem);
                return LRESULT(1);
            }
            if class_name(dis.hwndItem).eq_ignore_ascii_case("Button") {
                let cd = NMCUSTOMDRAW {
                    hdc: dis.hDC,
                    rc: dis.rcItem,
                    uItemState: windows::Win32::UI::Controls::NMCUSTOMDRAW_DRAW_STATE_FLAGS(
                        if dis.itemState.0 & 1 != 0 { CDIS_SELECTED.0 } else { 0 }
                            | if dis.itemState.0 & 0x10 != 0 { CDIS_FOCUS.0 } else { 0 },
                    ),
                    ..Default::default()
                };
                draw_push_button(dis.hwndItem, &cd);
                return LRESULT(1);
            }
        }
        // SAFETY: hwnd is being destroyed and removes the subclass installed under ID 2.
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(host_proc), 2);
        },
        _ => {}
    }
    // SAFETY: forwards unhandled subclass messages on the UI thread with the original Win32 arguments.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

const ID_BACK: i32 = 0x3023;
const BACK_PRESSED: COLORREF = rgb(0x3a, 0x3a, 0x3a);

fn is_back_button(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetDlgCtrlID, GetParent};
    if !class_name(hwnd).eq_ignore_ascii_case("Button") {
        return false;
    }
    // SAFETY: hwnd is a valid button HWND on the UI thread.
    let Ok(parent) = (unsafe { GetParent(hwnd) }) else {
        return false;
    };
    if class_name(parent) == "#32770" {
        return false;
    }
    // SAFETY: hwnd is a valid child control HWND on the UI thread.
    if unsafe { GetDlgCtrlID(hwnd) } == ID_BACK {
        return true;
    }
    let mut rc = RECT::default();
    // SAFETY: hwnd is a valid window handle and rc is a valid stack out-pointer.
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    w > 0 && h > 0 && w * 2 <= h * 3
}

pub fn back_face(enabled: bool, hot: bool, pressed: bool) -> Option<COLORREF> {
    if !enabled {
        None
    } else if pressed {
        Some(BACK_PRESSED)
    } else if hot {
        Some(BUTTON_HOT)
    } else {
        None
    }
}

static BACK_HOT: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn back_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_ENABLE, WM_ERASEBKGND, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_PRINTCLIENT, WM_SETFOCUS,
    };
    const BM_SETSTATE: u32 = 0x00F3;
    const WM_MOUSELEAVE: u32 = 0x02A3;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        // SAFETY: hwnd is a live subclassed back-button HWND during WM_PAINT; BeginPaint and EndPaint are paired.
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            paint_back(hwnd, hdc, rc);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        },
        // SAFETY: hwnd is live and Win32 passes a valid target HDC in wparam for WM_PRINTCLIENT.
        WM_PRINTCLIENT => unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            paint_back(hwnd, HDC(wparam.0 as *mut c_void), rc);
            return LRESULT(0);
        },
        // SAFETY: hwnd is live and TRACKMOUSEEVENT has cbSize set to sizeof(TRACKMOUSEEVENT).
        WM_MOUSEMOVE => unsafe {
            if !BACK_HOT.swap(true, Ordering::AcqRel) {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        },
        // SAFETY: hwnd is a live subclassed button HWND on the UI thread.
        WM_MOUSELEAVE => unsafe {
            BACK_HOT.store(false, Ordering::Release);
            let _ = InvalidateRect(Some(hwnd), None, false);
        },
        // SAFETY: hwnd is being destroyed and removes the subclass installed under ID 3.
        WM_NCDESTROY => unsafe {
            BACK_HOT.store(false, Ordering::Release);
            let _ = RemoveWindowSubclass(hwnd, Some(back_proc), 3);
        },
        _ => {}
    }
    // SAFETY: forwards unhandled subclass messages on the UI thread with the original Win32 arguments.
    let r = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if matches!(
        msg,
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE | BM_SETSTATE
    ) {
        // SAFETY: hwnd is a live button HWND on the UI thread.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
    r
}

fn paint_back(hwnd: HWND, hdc: HDC, rc: RECT) {
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, FW_NORMAL,
        OUT_DEFAULT_PRECIS,
    };
    // SAFETY: hwnd is a valid live button HWND on the UI thread.
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool();
    // SAFETY: hwnd is a valid Button control HWND responding to BM_GETSTATE.
    let state = unsafe { SendMessageW(hwnd, BM_GETSTATE, None, None) }.0 as u32;
    let hot = BACK_HOT.load(Ordering::Acquire) || state & BST_HOT != 0;
    let pressed = state & BST_PUSHED != 0;
    // SAFETY: GetFocus takes no arguments and returns the focused HWND on this UI thread.
    let focused = unsafe { GetFocus() } == hwnd;
    // SAFETY: hdc and hwnd are valid during painting; every created GDI brush, pen, and font is deselected and deleted before returning.
    unsafe {
        if let Some(b) = background_brush() {
            FillRect(hdc, &rc, b);
        }
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSX).max(96);
        if let Some(face) = back_face(enabled, hot, pressed) {
            let side = (rc.right - rc.left).min(rc.bottom - rc.top);
            let x = rc.left + (rc.right - rc.left - side) / 2;
            let y = rc.top + (rc.bottom - rc.top - side) / 2;
            let radius = 4 * dpi / 96;
            let brush = CreateSolidBrush(face);
            let pen = CreatePen(PS_SOLID, 1, face);
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, x, y, x + side, y + side, radius, radius);
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
        let font = CreateFontW(
            -(16 * dpi / 96),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe MDL2 Assets"),
        );
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, if enabled { TEXT } else { TEXT_DISABLED });
        let mut arrow = [0xE72Bu16];
        let mut text_rc = rc;
        DrawTextW(hdc, &mut arrow, &mut text_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let hide_focus =
            SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0;
        if focused && !hide_focus {
            let inset = 2 * dpi / 96;
            let f = RECT {
                left: rc.left + inset,
                top: rc.top + inset,
                right: rc.right - inset,
                bottom: rc.bottom - inset,
            };
            let _ = DrawFocusRect(hdc, &f);
        }
    }
}

fn draw_push_button(hwnd: HWND, cd: &NMCUSTOMDRAW) {
    let hdc = cd.hdc;
    let rc = cd.rc;
    // SAFETY: hwnd is a valid Button HWND passed by Win32 custom/owner draw.
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool();
    // SAFETY: hwnd is a valid Button HWND responding to BM_GETSTATE.
    let state = unsafe { SendMessageW(hwnd, BM_GETSTATE, None, None) }.0 as u32;
    let hot = cd.uItemState.contains(CDIS_HOT)
        || cd.uItemState.contains(CDIS_SELECTED)
        || state & (BST_HOT | BST_PUSHED) != 0;
    // SAFETY: GetFocus takes no arguments and returns the focused HWND on this UI thread.
    let focused = cd.uItemState.contains(CDIS_FOCUS)
        || state & BST_FOCUS != 0
        || unsafe { GetFocus() } == hwnd;
    // SAFETY: hdc and hwnd are valid during drawing; created GDI brush and pen are deselected and deleted and the original font is restored.
    unsafe {
        if let Some(b) = background_brush() {
            FillRect(hdc, &rc, b);
        }
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSX).max(96);
        let radius = 8 * dpi / 96;
        let face = CreateSolidBrush(if hot && enabled { BUTTON_HOT } else { BUTTON });
        let pen = CreatePen(PS_SOLID, 1, BUTTON_BORDER);
        let old_brush = SelectObject(hdc, HGDIOBJ(face.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(face.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));

        let font = SendMessageW(hwnd, WM_GETFONT, None, None).0;
        let old_font = (font != 0).then(|| SelectObject(hdc, HGDIOBJ(HFONT(font as *mut c_void).0)));
        let mut text = [0u16; 128];
        let n = GetWindowTextW(hwnd, &mut text).max(0) as usize;
        let hide_accel =
            SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEACCEL != 0;
        let mut flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        if hide_accel {
            flags |= DT_HIDEPREFIX;
        }
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, if enabled { TEXT } else { TEXT_DISABLED });
        let mut text_rc = rc;
        DrawTextW(hdc, &mut text[..n], &mut text_rc, flags);
        let hide_focus =
            SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0;
        if focused && !hide_focus {
            let inset = 3 * dpi / 96;
            let f = RECT {
                left: rc.left + inset,
                top: rc.top + inset,
                right: rc.right - inset,
                bottom: rc.bottom - inset,
            };
            let _ = DrawFocusRect(hdc, &f);
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

fn color_dc(hdc: HDC) -> isize {
    // SAFETY: hdc is the valid control DC passed in wparam of WM_CTLCOLOR* on the UI thread.
    unsafe {
        SetTextColor(hdc, TEXT);
        SetBkColor(hdc, BG);
    }
    background_brush().map(|b| b.0 as isize).unwrap_or(0)
}

fn custom_draw(lparam: LPARAM) -> Option<isize> {
    // SAFETY: Win32 passes a valid pointer to NMHDR in lparam for WM_NOTIFY.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    if hdr.code != NM_CUSTOMDRAW || class_name(hdr.hwndFrom) != "Button" {
        return None;
    }
    let kind = button_kind(hdr.hwndFrom);
    if !is_check_or_radio(kind) {
        return None;
    }
    // SAFETY: for NM_CUSTOMDRAW from a Button control, lparam points to a valid NMCUSTOMDRAW.
    let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
    if cd.dwDrawStage != CDDS_PREPAINT {
        return Some(CDRF_DODEFAULT as isize);
    }
    draw_check(hdr.hwndFrom, cd, kind);
    Some(CDRF_SKIPDEFAULT as isize)
}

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
    // SAFETY: hwnd is a valid check/radio Button HWND during custom draw.
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool();
    // SAFETY: hwnd is a valid Button HWND responding to BM_GETCHECK.
    let check = unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None) }.0 as usize;
    let state = glyph_state(
        check,
        enabled,
        cd.uItemState.contains(CDIS_SELECTED),
        cd.uItemState.contains(CDIS_HOT),
    );
    let part = if is_radio(kind) { 2 } else { 3 };
    // SAFETY: hdc and hwnd are valid during custom draw; any opened HTHEME is closed and any selected font is restored before returning.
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

pub fn darken_pixel(b: u8, g: u8, r: u8) -> (u8, u8, u8) {
    let (bf, gf, rf) = (f32::from(b), f32::from(g), f32::from(r));
    let max = bf.max(gf).max(rf);
    let min = bf.min(gf).min(rf);
    let l = (max + min) / 2.0;
    let lo = f32::from(0x20u8);
    let l2 = lo + (255.0 - l) * (255.0 - lo) / 255.0;
    let c = max - min;
    let blue = bf > rf + 30.0 && bf > gf + 12.0;
    if c < 48.0 || !blue {
        let v = l2.round() as u8;
        return (v, v, v);
    }
    let span = 255.0 - (2.0 * l - 255.0).abs();
    let sat = if span > 0.0 { (c / span).min(1.0) } else { 0.0 };
    let c2 = sat * (255.0 - (2.0 * l2 - 255.0).abs());
    let m2 = l2 - c2 / 2.0;
    let ch = |v: f32| (m2 + c2 * (v - min) / c).round().clamp(0.0, 255.0) as u8;
    (ch(bf), ch(gf), ch(rf))
}

pub fn darken_bitmap(px: &mut [u8], w: usize, glass: usize, header_top: usize) {
    for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let y = i / w.max(1);
        if y < glass {
            let a = u32::from(p[3]);
            let header = y >= header_top;
            if a == 0 && (p[0] != 0 || p[1] != 0 || p[2] != 0) {
                let (b, g, r) = darken_pixel(p[0], p[1], p[2]);
                *p = [b, g, r, if header { 0xff } else { 0 }];
                continue;
            }
            if a == 0 {
                if header {
                    *p = [rgb_b(BG), rgb_g(BG), rgb_r(BG), 0xff];
                }
                continue;
            }
            let un = |c: u8| (u32::from(c) * 255 / a).min(255) as u8;
            let (b, g, r) = darken_pixel(un(p[0]), un(p[1]), un(p[2]));
            let pre = |c: u8| (u32::from(c) * a / 255) as u8;
            if header {
                let under = |c: u8| (u32::from(c) * (255 - a) / 255) as u8;
                *p = [
                    pre(b) + under(rgb_b(BG)),
                    pre(g) + under(rgb_g(BG)),
                    pre(r) + under(rgb_r(BG)),
                    0xff,
                ];
            } else {
                p[0] = pre(b);
                p[1] = pre(g);
                p[2] = pre(r);
            }
            continue;
        }
        let (b, g, r) = darken_pixel(p[0], p[1], p[2]);
        p[0] = b;
        p[1] = g;
        p[2] = r;
    }
}

const fn rgb_r(c: COLORREF) -> u8 {
    (c.0 & 0xff) as u8
}
const fn rgb_g(c: COLORREF) -> u8 {
    ((c.0 >> 8) & 0xff) as u8
}
const fn rgb_b(c: COLORREF) -> u8 {
    ((c.0 >> 16) & 0xff) as u8
}

pub fn header_row_top(px: &[u8], w: usize, glass: usize) -> usize {
    let drawn = |y: usize| (0..w * 3 / 4).any(|x| px[(y * w + x) * 4 + 3] != 0);
    let rows: Vec<usize> = (0..glass).filter(|&y| drawn(y)).collect();
    let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else {
        return glass;
    };
    (first + last + 1).saturating_sub(glass).min(first)
}

pub fn glass_rows(px: &[u8], w: usize, h: usize) -> usize {
    if w < 6 {
        return 0;
    }
    let blank = |y: usize, x: usize| {
        let i = (y * w + x) * 4;
        px[i..i + 4] == [0, 0, 0, 0]
    };
    (0..h).take_while(|&y| blank(y, 2) && blank(y, w - 3)).count()
}

unsafe extern "system" fn frame_proc(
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
        // SAFETY: hwnd is a live subclassed frame HWND during WM_PAINT and rgn is created and deleted in this block.
        WM_PAINT => unsafe {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            let kind = GetUpdateRgn(hwnd, rgn, false);
            let r = DefSubclassProc(hwnd, msg, wparam, lparam);
            if kind != NULLREGION && kind != RGN_ERROR {
                darken_region(hwnd, rgn);
            }
            let _ = DeleteObject(HGDIOBJ(rgn.0));
            return r;
        },
        // SAFETY: hwnd is being destroyed and removes the subclass installed under ID 1.
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(frame_proc), 1);
        },
        _ => {}
    }
    // SAFETY: forwards unhandled subclass messages on the UI thread with the original Win32 arguments.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn darken_region(hwnd: HWND, rgn: HRGN) {
    // SAFETY: hwnd and rgn are valid during WM_PAINT; CreateDIBSection allocates w*h*4 writable BGRA bytes at bits, and every GDI handle (DIB, mem DC, window DC) is released before returning.
    unsafe {
        let mut rc = RECT::default();
        if GetRgnBox(rgn, &mut rc) == RGN_ERROR {
            return;
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return;
        }
        let hdc = GetDCEx(Some(hwnd), None, DCX_CACHE | DCX_CLIPCHILDREN | DCX_CLIPSIBLINGS);
        if hdc.is_invalid() {
            return;
        }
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
            let _ = BitBlt(mem, 0, 0, w, h, Some(hdc), rc.left, rc.top, SRCCOPY);
            let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            if rc.top == 0 && rc.left == 0 && rc.right >= client.right {
                let glass = glass_rows(px, w as usize, h as usize);
                HEADER_TOP.store(header_row_top(px, w as usize, glass) as i32, Ordering::Release);
                GLASS_ROWS.store(glass as i32, Ordering::Release);
            }
            let glass_abs = GLASS_ROWS.load(Ordering::Acquire);
            let header_abs = HEADER_TOP.load(Ordering::Acquire).max(0).min(glass_abs.max(0));
            let glass = (glass_abs - rc.top).max(0) as usize;
            let header_top = (header_abs - rc.top).max(0) as usize;
            darken_bitmap(px, w as usize, glass, header_top);
            SelectClipRgn(hdc, Some(rgn));
            let _ = BitBlt(hdc, rc.left, rc.top, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(Some(hwnd), hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_only_when_apps_are_dark_without_high_contrast_on_1903_or_later() {
        let _why = br_testwhy::why!("documented: dark Setup activates only when AppsUseLightTheme=0, High Contrast is off, and Windows is 1903+ (agents.md 3.9)");
        assert!(wants_dark(Some(0), false, 26100));
        assert!(!wants_dark(Some(1), false, 26100), "apps light");
        assert!(!wants_dark(None, false, 26100), "value missing");
        assert!(!wants_dark(Some(0), true, 26100), "high contrast");
        assert!(!wants_dark(Some(0), false, 17763), "before 1903");
    }

    #[test]
    fn lightness_flips_and_hue_stays() {
        let _why = br_testwhy::why!("f72fbc6: dark Aero wizard frame stayed light; pixel darkening maps white to #202020 while keeping accent blue hue (agents.md 5)");
        assert_eq!((0x20, 0x20, 0x20), darken_pixel(0xff, 0xff, 0xff));
        assert_eq!((0xff, 0xff, 0xff), darken_pixel(0, 0, 0));
        let (v, _, _) = darken_pixel(0xf0, 0xf0, 0xf0);
        assert!((0x2a..=0x30).contains(&v), "command bar grey {v:#x}");
        let (b, g, r) = darken_pixel(0x99, 0x33, 0x00);
        assert!(b > g && g > r, "hue kept: {b:#x} {g:#x} {r:#x}");
        assert!(u32::from(b) + u32::from(g) + u32::from(r) > 3 * 0x90, "light enough: {b:#x} {g:#x} {r:#x}");
    }

    #[test]
    fn bitmap_is_darkened_pixel_by_pixel() {
        let _why = br_testwhy::why!("f72fbc6: dark Aero frame darkening must flip RGB pixels while leaving alpha intact (agents.md 5)");
        let mut px = vec![0xffu8; 2 * 4];
        px[4..7].copy_from_slice(&[0, 0, 0]);
        darken_bitmap(&mut px, 2, 0, 0);
        assert_eq!(&px[..3], &[0x20, 0x20, 0x20]);
        assert_eq!(&px[4..7], &[0xff, 0xff, 0xff]);
        assert_eq!(px[3], 0xff, "alpha untouched");
    }

    #[test]
    fn glass_rows_keep_blank_pixels_and_flip_drawn_ones() {
        let _why = br_testwhy::why!("4a0870a: dark Setup had a white glass band; glass row darkening keeps blank pixels transparent and flips drawn caption pixels (agents.md 5)");
        let (w, h) = (8, 3);
        let mut px = vec![0u8; w * h * 4];
        px[(w + 4) * 4..(w + 4) * 4 + 4].copy_from_slice(&[0, 0, 0, 0xff]);
        for p in px[2 * w * 4..].chunks_mut(4) {
            p.copy_from_slice(&[0xff, 0xff, 0xff, 0]);
        }
        assert_eq!(2, glass_rows(&px, w, h));
        darken_bitmap(&mut px, w, 2, 2);
        assert_eq!(&px[..4], &[0, 0, 0, 0], "blank glass stays");
        assert_eq!(&px[(w + 4) * 4..(w + 4) * 4 + 3], &[0xff, 0xff, 0xff], "caption pixel flips");
        assert_eq!(&px[2 * w * 4..2 * w * 4 + 3], &[0x20, 0x20, 0x20], "content darkened");
    }

    #[test]
    fn glass_edges_stay_premultiplied() {
        let _why = br_testwhy::why!("675d1b5: premultiplied glass caused jagged dark Setup caption edges; darkened glass pixels must stay premultiplied (agents.md 5)");
        let mut px = vec![0u8, 0, 0, 128];
        darken_bitmap(&mut px, 1, 1, 1);
        assert_eq!(&px[..], &[128, 128, 128, 128]);
        assert!(px[0] <= px[3], "premultiplied: colour never above alpha");
    }

    #[test]
    fn header_row_is_opaque_page_colour_with_the_caption_blended() {
        let _why = br_testwhy::why!("675d1b5: dark Setup header glass needed opaque page grey with alpha-blended caption (agents.md 5)");
        let mut px = vec![0u8, 0, 0, 128, 0, 0, 0, 0];
        darken_bitmap(&mut px, 2, 1, 0);
        assert_eq!(px[3], 0xff);
        let expect = 128 + 0x20 * 127 / 255;
        assert_eq!(u32::from(px[0]), expect);
        assert_eq!(&px[4..8], &[0x20, 0x20, 0x20, 0xff], "blank header glass is BG");
    }

    #[test]
    fn gdi_pixels_on_glass_flip_instead_of_vanishing() {
        let _why = br_testwhy::why!("05c6981: GDI-drawn pixels with zero alpha on glass vanished when darkened; flip non-zero RGB pixels even when alpha is 0");
        let mut px = vec![0x40u8, 0x40, 0x40, 0, 0xe0, 0xe0, 0xe0, 0, 0, 0, 0, 0];
        darken_bitmap(&mut px, 3, 1, 0);
        assert!(px[0] > 0xc0 && px[3] == 0xff, "arrow light: {:?}", &px[..4]);
        assert!(px[4] < 0x40 && px[7] == 0xff, "hover square dark: {:?}", &px[4..8]);
        assert_eq!(&px[8..12], &[0x20, 0x20, 0x20, 0xff]);
    }

    #[test]
    fn header_row_centres_the_caption() {
        let _why = br_testwhy::why!("675d1b5: dark Setup header row must centre the caption vertically with equal space above and below");
        let (w, glass) = (10, 64);
        let mut px = vec![0u8; w * glass * 4];
        for y in 36..=52 {
            px[(y * w + 1) * 4 + 3] = 0xff;
        }
        let top = header_row_top(&px, w, glass);
        assert_eq!(25, top);
        assert_eq!(glass - 53, 36 - top, "same space above and below the caption");
        assert_eq!(glass, header_row_top(&vec![0u8; w * glass * 4], w, glass), "nothing drawn");
    }

    #[test]
    fn cleartype_fringes_turn_grey() {
        let _why = br_testwhy::why!("4a0870a: darkening ClearType subpixel fringes produced colored artifacts; non-blue low-chroma fringes must desaturate to grey");
        let (b, g, r) = darken_pixel(0xe0, 0xd0, 0xf0);
        assert!(b == g && g == r, "fringe {b:#x} {g:#x} {r:#x}");
        let (b, g, r) = darken_pixel(0x60, 0x60, 0xd0);
        assert!(b == g && g == r, "red fringe {b:#x} {g:#x} {r:#x}");
        let (b, g, r) = darken_pixel(0xd0, 0xd0, 0x50);
        assert!(b == g && g == r, "teal fringe {b:#x} {g:#x} {r:#x}");
    }

    #[test]
    fn back_face_only_on_hover_or_press() {
        let _why = br_testwhy::why!("4342d58: Setup-drawn dark Back button must show face fill only when enabled and hovered or pressed (agents.md 5)");
        assert_eq!(back_face(true, false, false), None);
        assert_eq!(back_face(true, true, false), Some(BUTTON_HOT));
        assert_eq!(back_face(true, true, true), Some(BACK_PRESSED));
        assert_eq!(back_face(false, true, true), None);
    }

    #[test]
    fn glyph_states_follow_the_theme_numbering() {
        let _why = br_testwhy::why!("documented: dark custom-drawn checkboxes/radios map check/enabled/pressed/hot to Win32 Visual Styles state IDs 1..12 (f08ce29)");
        assert_eq!(1, glyph_state(0, true, false, false));
        assert_eq!(2, glyph_state(0, true, false, true));
        assert_eq!(7, glyph_state(1, true, true, false));
        assert_eq!(8, glyph_state(1, false, false, true));
        assert_eq!(9, glyph_state(2, true, false, false));
    }
}
