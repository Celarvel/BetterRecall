// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Fluent look for Setup (plan 0.7.0 section 1): colours from the app theme (light, dark, high
//! contrast, Catppuccin flavor and accent), the Mica backdrop, reduced motion, fonts, and a
//! software canvas that draws antialiased Fluent shapes with GDI text on top.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK,
    DeleteDC, DeleteObject, DrawTextW, FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetSysColor,
    GetTextExtentExPointW, HBITMAP, HDC, HFONT, HGDIOBJ, IntersectClipRect, OUT_DEFAULT_PRECIS,
    RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};

const DARK_MIN_BUILD: u32 = 18362;
const MICA_MIN_BUILD: u32 = 22621;
const CAPTION_COLOR_MIN_BUILD: u32 = 22000;
const VARIABLE_FONT_MIN_BUILD: u32 = 22000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Self((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    pub fn lerp(self, to: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Rgb(m(self.0, to.0), m(self.1, to.1), m(self.2, to.2))
    }

    pub fn colorref(self) -> COLORREF {
        COLORREF(u32::from(self.0) | u32::from(self.1) << 8 | u32::from(self.2) << 16)
    }

    fn from_colorref(c: u32) -> Rgb {
        Rgb(c as u8, (c >> 8) as u8, (c >> 16) as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Latte,
    Frappe,
    Macchiato,
    Mocha,
}

impl Flavor {
    fn column(self) -> usize {
        match self {
            Self::Latte => 0,
            Self::Frappe => 1,
            Self::Macchiato => 2,
            Self::Mocha => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Light,
    Dark,
    HighContrast,
    Catppuccin(Flavor),
}

pub const ACCENT_NAMES: [&str; 14] = [
    "rosewater", "flamingo", "pink", "mauve", "red", "maroon", "peach", "yellow", "green", "teal",
    "sky", "sapphire", "blue", "lavender",
];

const ACCENTS: [[u32; 4]; 14] = [
    [0xdc8a78, 0xf2d5cf, 0xf4dbd6, 0xf5e0dc],
    [0xdd7878, 0xeebebe, 0xf0c6c6, 0xf2cdcd],
    [0xea76cb, 0xf4b8e4, 0xf5bde6, 0xf5c2e7],
    [0x8839ef, 0xca9ee6, 0xc6a0f6, 0xcba6f7],
    [0xd20f39, 0xe78284, 0xed8796, 0xf38ba8],
    [0xe64553, 0xea999c, 0xee99a0, 0xeba0ac],
    [0xfe640b, 0xef9f76, 0xf5a97f, 0xfab387],
    [0xdf8e1d, 0xe5c890, 0xeed49f, 0xf9e2af],
    [0x40a02b, 0xa6d189, 0xa6da95, 0xa6e3a1],
    [0x179299, 0x81c8be, 0x8bd5ca, 0x94e2d5],
    [0x04a5e5, 0x99d1db, 0x91d7e3, 0x89dceb],
    [0x209fb5, 0x85c1dc, 0x7dc4e4, 0x74c7ec],
    [0x1e66f5, 0x8caaee, 0x8aadf4, 0x89b4fa],
    [0x7287fd, 0xbabbf1, 0xb7bdf8, 0xb4befe],
];

const YELLOW: usize = 7;

struct Neutrals {
    text: [u32; 4],
    subtext1: [u32; 4],
    overlay0: [u32; 4],
    overlay1: [u32; 4],
    surface0: [u32; 4],
    surface1: [u32; 4],
    surface2: [u32; 4],
    base: [u32; 4],
    mantle: [u32; 4],
    crust: [u32; 4],
}

const NEUTRALS: Neutrals = Neutrals {
    text: [0x4c4f69, 0xc6d0f5, 0xcad3f5, 0xcdd6f4],
    subtext1: [0x5c5f77, 0xb5bfe2, 0xb8c0e0, 0xbac2de],
    overlay0: [0x9ca0b0, 0x737994, 0x6e738d, 0x6c7086],
    overlay1: [0x8c8fa1, 0x838ba7, 0x8087a2, 0x7f849c],
    surface0: [0xccd0da, 0x414559, 0x363a4f, 0x313244],
    surface1: [0xbcc0cc, 0x51576d, 0x494d64, 0x45475a],
    surface2: [0xacb0be, 0x626880, 0x5b6078, 0x585b70],
    base: [0xeff1f5, 0x303446, 0x24273a, 0x1e1e2e],
    mantle: [0xe6e9ef, 0x292c3c, 0x1e2030, 0x181825],
    crust: [0xdce0e8, 0x232634, 0x181926, 0x11111b],
};

pub fn accent_index(name: &str) -> usize {
    ACCENT_NAMES.iter().position(|n| *n == name).unwrap_or(3)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPrefs {
    pub theme: String,
    pub accent: String,
    pub motion: String,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            accent: "mauve".to_string(),
            motion: "system".to_string(),
        }
    }
}

pub fn prefs_from_settings(raw: &str) -> UiPrefs {
    let mut prefs = UiPrefs::default();
    let Ok(value) =
        serde_json::from_str::<serde_json::Value>(&br_contracts::strip_jsonc(raw))
    else {
        return prefs;
    };
    let Some(ui) = value.get("ui") else {
        return prefs;
    };
    let pick = |key: &str, allowed: &[&str], out: &mut String| {
        if let Some(v) = ui.get(key).and_then(serde_json::Value::as_str)
            && allowed.contains(&v)
        {
            *out = v.to_string();
        }
    };
    pick("theme", br_contracts::settings::UI_THEMES, &mut prefs.theme);
    pick(
        "catppuccinAccent",
        br_contracts::settings::CATPPUCCIN_ACCENTS,
        &mut prefs.accent,
    );
    pick("motion", br_contracts::settings::UI_MOTIONS, &mut prefs.motion);
    prefs
}

pub fn read_prefs(home: &Path) -> UiPrefs {
    std::fs::read_to_string(br_contracts::DataPaths::settings_file(home))
        .map(|raw| prefs_from_settings(&raw))
        .unwrap_or_default()
}

pub fn resolve_kind(theme: &str, apps_use_light: Option<u32>, os_high_contrast: bool, build: u32) -> ThemeKind {
    if os_high_contrast || theme == "high-contrast" {
        return ThemeKind::HighContrast;
    }
    match theme {
        "light" => ThemeKind::Light,
        "dark" => ThemeKind::Dark,
        "catppuccin-latte" => ThemeKind::Catppuccin(Flavor::Latte),
        "catppuccin-frappe" => ThemeKind::Catppuccin(Flavor::Frappe),
        "catppuccin-macchiato" => ThemeKind::Catppuccin(Flavor::Macchiato),
        "catppuccin-mocha" => ThemeKind::Catppuccin(Flavor::Mocha),
        _ if apps_use_light == Some(0) && build >= DARK_MIN_BUILD => ThemeKind::Dark,
        _ => ThemeKind::Light,
    }
}

pub fn reduced_motion(motion: &str, system_animations_on: bool) -> bool {
    match motion {
        "reduced" => true,
        "full" => false,
        _ => !system_animations_on,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub kind: ThemeKind,
    pub dark: bool,
    pub mica: bool,
    pub bg: Rgb,
    pub footer: Rgb,
    pub divider: Rgb,
    pub card: Rgb,
    pub card_hover: Rgb,
    pub card_pressed: Rgb,
    pub card_stroke: Rgb,
    pub text: Rgb,
    pub text2: Rgb,
    pub text_disabled: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_pressed: Rgb,
    pub accent_disabled: Rgb,
    pub on_accent: Rgb,
    pub on_accent_disabled: Rgb,
    pub control: Rgb,
    pub control_hover: Rgb,
    pub control_pressed: Rgb,
    pub control_stroke: Rgb,
    pub control_stroke_bottom: Rgb,
    pub control_alt: Rgb,
    pub strong_stroke: Rgb,
    pub strong_stroke_disabled: Rgb,
    pub caution_bg: Rgb,
    pub focus_outer: Rgb,
    pub focus_inner: Rgb,
    pub track: Rgb,
    pub scroll_thumb: Rgb,
}

pub fn palette(kind: ThemeKind, accent_name: &str, system_accent: Option<[Rgb; 7]>, mica: bool) -> Palette {
    match kind {
        ThemeKind::Light => light_palette(system_accent.map_or(Rgb::hex(0x005fb8), |p| p[4]), mica),
        ThemeKind::Dark => dark_palette(system_accent.map_or(Rgb::hex(0x60cdff), |p| p[1]), mica),
        ThemeKind::HighContrast => high_contrast_palette(high_contrast_on()),
        ThemeKind::Catppuccin(flavor) => catppuccin_palette(flavor, accent_name),
    }
}

fn light_palette(accent: Rgb, mica: bool) -> Palette {
    let bg = Rgb::hex(0xf3f3f3);
    Palette {
        kind: ThemeKind::Light,
        dark: false,
        mica,
        bg,
        footer: Rgb::hex(0xf9f9f9),
        divider: Rgb::hex(0xe5e5e5),
        card: Rgb::hex(0xfbfbfb),
        card_hover: Rgb::hex(0xf6f6f6),
        card_pressed: Rgb::hex(0xf2f2f2),
        card_stroke: Rgb::hex(0xe5e5e5),
        text: Rgb::hex(0x1b1b1b),
        text2: Rgb::hex(0x5d5d5d),
        text_disabled: Rgb::hex(0xa0a0a0),
        accent,
        accent_hover: bg.lerp(accent, 0.9),
        accent_pressed: bg.lerp(accent, 0.8),
        accent_disabled: Rgb::hex(0xbfbfbf),
        on_accent: Rgb::hex(0xffffff),
        on_accent_disabled: Rgb::hex(0xffffff),
        control: Rgb::hex(0xfdfdfd),
        control_hover: Rgb::hex(0xf6f6f6),
        control_pressed: Rgb::hex(0xf3f3f3),
        control_stroke: Rgb::hex(0xe5e5e5),
        control_stroke_bottom: Rgb::hex(0xcccccc),
        control_alt: Rgb::hex(0xf0f0f0),
        strong_stroke: Rgb::hex(0x8a8a8a),
        strong_stroke_disabled: Rgb::hex(0xc5c5c5),
        caution_bg: Rgb::hex(0xfff4ce),
        focus_outer: Rgb::hex(0x1b1b1b),
        focus_inner: Rgb::hex(0xffffff),
        track: Rgb::hex(0x8a8a8a),
        scroll_thumb: Rgb::hex(0x8a8a8a),
    }
}

fn dark_palette(accent: Rgb, mica: bool) -> Palette {
    let bg = Rgb::hex(0x202020);
    Palette {
        kind: ThemeKind::Dark,
        dark: true,
        mica,
        bg,
        footer: Rgb::hex(0x1c1c1c),
        divider: Rgb::hex(0x333333),
        card: Rgb::hex(0x2b2b2b),
        card_hover: Rgb::hex(0x323232),
        card_pressed: Rgb::hex(0x282828),
        card_stroke: Rgb::hex(0x1d1d1d),
        text: Rgb::hex(0xffffff),
        text2: Rgb::hex(0xcfcfcf),
        text_disabled: Rgb::hex(0x717171),
        accent,
        accent_hover: bg.lerp(accent, 0.9),
        accent_pressed: bg.lerp(accent, 0.8),
        accent_disabled: Rgb::hex(0x434343),
        on_accent: Rgb::hex(0x000000),
        on_accent_disabled: Rgb::hex(0x878787),
        control: Rgb::hex(0x2d2d2d),
        control_hover: Rgb::hex(0x323232),
        control_pressed: Rgb::hex(0x272727),
        control_stroke: Rgb::hex(0x303030),
        control_stroke_bottom: Rgb::hex(0x3a3a3a),
        control_alt: Rgb::hex(0x1a1a1a),
        strong_stroke: Rgb::hex(0x9a9a9a),
        strong_stroke_disabled: Rgb::hex(0x4f4f4f),
        caution_bg: Rgb::hex(0x433519),
        focus_outer: Rgb::hex(0xffffff),
        focus_inner: Rgb::hex(0x000000),
        track: Rgb::hex(0x9a9a9a),
        scroll_thumb: Rgb::hex(0x9f9f9f),
    }
}

fn high_contrast_palette(use_system: bool) -> Palette {
    let sys = |i| {
        // SAFETY: GetSysColor takes a plain colour index and only reads the current system colours.
        Rgb::from_colorref(unsafe { GetSysColor(i) })
    };
    let (bg, text, hi, hi_text, gray, face) = if use_system {
        (
            sys(COLOR_WINDOW),
            sys(COLOR_WINDOWTEXT),
            sys(COLOR_HIGHLIGHT),
            sys(COLOR_HIGHLIGHTTEXT),
            sys(COLOR_GRAYTEXT),
            sys(COLOR_BTNFACE),
        )
    } else {
        (
            Rgb::hex(0x000000),
            Rgb::hex(0xffffff),
            Rgb::hex(0x8ee3f0),
            Rgb::hex(0x263b50),
            Rgb::hex(0xa6a6a6),
            Rgb::hex(0x000000),
        )
    };
    Palette {
        kind: ThemeKind::HighContrast,
        dark: (u32::from(bg.0) + u32::from(bg.1) + u32::from(bg.2)) < 384,
        mica: false,
        bg,
        footer: bg,
        divider: text,
        card: bg,
        card_hover: bg,
        card_pressed: bg,
        card_stroke: text,
        text,
        text2: text,
        text_disabled: gray,
        accent: hi,
        accent_hover: hi,
        accent_pressed: hi,
        accent_disabled: gray,
        on_accent: hi_text,
        on_accent_disabled: bg,
        control: face,
        control_hover: face,
        control_pressed: face,
        control_stroke: text,
        control_stroke_bottom: text,
        control_alt: bg,
        strong_stroke: text,
        strong_stroke_disabled: gray,
        caution_bg: bg,
        focus_outer: text,
        focus_inner: bg,
        track: text,
        scroll_thumb: text,
    }
}

fn catppuccin_palette(flavor: Flavor, accent_name: &str) -> Palette {
    let col = flavor.column();
    let n = |c: [u32; 4]| Rgb::hex(c[col]);
    let light = flavor == Flavor::Latte;
    let text = n(NEUTRALS.text);
    let base = n(NEUTRALS.base);
    let mantle = n(NEUTRALS.mantle);
    let crust = n(NEUTRALS.crust);
    let surface0 = n(NEUTRALS.surface0);
    let surface1 = n(NEUTRALS.surface1);
    let surface2 = n(NEUTRALS.surface2);
    let overlay0 = n(NEUTRALS.overlay0);
    let overlay1 = n(NEUTRALS.overlay1);
    let acc = Rgb::hex(ACCENTS[accent_index(accent_name)][col]);
    let on_accent = if light { base } else { crust };
    let bg = base;
    let stroke = bg.lerp(surface1, if light { 0.9 } else { 0.7 });
    Palette {
        kind: ThemeKind::Catppuccin(flavor),
        dark: !light,
        mica: false,
        bg,
        footer: mantle,
        divider: stroke,
        card: if light { bg.lerp(crust, 0.35) } else { bg.lerp(surface0, 0.5) },
        card_hover: bg.lerp(surface0, 0.7),
        card_pressed: bg.lerp(surface0, 0.45),
        card_stroke: stroke,
        text,
        text2: n(NEUTRALS.subtext1),
        text_disabled: overlay0,
        accent: acc,
        accent_hover: bg.lerp(acc, 0.9),
        accent_pressed: bg.lerp(acc, 0.8),
        accent_disabled: bg.lerp(overlay0, 0.5),
        on_accent,
        on_accent_disabled: overlay1,
        control: bg.lerp(surface0, if light { 0.55 } else { 0.7 }),
        control_hover: surface1,
        control_pressed: bg.lerp(surface0, 0.45),
        control_stroke: stroke,
        control_stroke_bottom: bg.lerp(surface2, 0.8),
        control_alt: if light { base } else { mantle },
        strong_stroke: overlay1,
        strong_stroke_disabled: bg.lerp(overlay0, 0.5),
        caution_bg: bg.lerp(Rgb::hex(ACCENTS[YELLOW][col]), if light { 0.14 } else { 0.18 }),
        focus_outer: text,
        focus_inner: crust,
        track: overlay1,
        scroll_thumb: overlay1,
    }
}

fn reg_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: subkey and value are static NUL-terminated UTF-16 literals and v holds size writable bytes for a DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut v).cast::<c_void>()),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(v)
}

fn apps_use_light_theme() -> Option<u32> {
    reg_dword(
        w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
        w!("AppsUseLightTheme"),
    )
}

fn system_accent_palette() -> Option<[Rgb; 7]> {
    let mut buf = [0u8; 32];
    let mut size = buf.len() as u32;
    // SAFETY: subkey and value are static NUL-terminated UTF-16 literals and buf holds size writable bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    if r.is_err() || size < 28 {
        return None;
    }
    let mut out = [Rgb(0, 0, 0); 7];
    for (i, c) in out.iter_mut().enumerate() {
        *c = Rgb(buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2]);
    }
    Some(out)
}

pub fn high_contrast_on() -> bool {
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

pub fn system_animations_on() -> bool {
    let mut on = BOOL(1);
    // SAFETY: &mut on is a valid aligned BOOL pointer matching SPI_GETCLIENTAREAANIMATION.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    !ok.is_ok() || on.as_bool()
}

pub fn current(home: &Path, build: u32) -> (Palette, bool) {
    let prefs = read_prefs(home);
    let hc = high_contrast_on();
    let kind = resolve_kind(&prefs.theme, apps_use_light_theme(), hc, build);
    let mica = build >= MICA_MIN_BUILD && matches!(kind, ThemeKind::Light | ThemeKind::Dark);
    let p = palette(kind, &prefs.accent, system_accent_palette(), mica);
    (p, reduced_motion(&prefs.motion, system_animations_on()))
}

pub fn apply_window(hwnd: HWND, p: &Palette, build: u32) {
    let dark = BOOL::from(p.dark && build >= DARK_MIN_BUILD);
    // SAFETY: hwnd is the live Setup window on the UI thread and every attribute value outlives its synchronous call with the matching size.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        if build >= CAPTION_COLOR_MIN_BUILD {
            if matches!(p.kind, ThemeKind::Catppuccin(_)) {
                let caption = p.footer.colorref();
                let text = p.text.colorref();
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CAPTION_COLOR,
                    std::ptr::from_ref(&caption).cast(),
                    std::mem::size_of::<COLORREF>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TEXT_COLOR,
                    std::ptr::from_ref(&text).cast(),
                    std::mem::size_of::<COLORREF>() as u32,
                );
            } else {
                let default_color = DWMWA_COLOR_DEFAULT;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CAPTION_COLOR,
                    std::ptr::from_ref(&default_color).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TEXT_COLOR,
                    std::ptr::from_ref(&default_color).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
        if p.mica {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            let backdrop = DWMSBT_MAINWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                std::ptr::from_ref(&backdrop).cast(),
                std::mem::size_of_val(&backdrop) as u32,
            );
        } else if build >= MICA_MIN_BUILD {
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            let backdrop = DWMSBT_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                std::ptr::from_ref(&backdrop).cast(),
                std::mem::size_of_val(&backdrop) as u32,
            );
        }
    }
}

pub struct Fonts {
    pub body: HFONT,
    pub body_strong: HFONT,
    pub caption: HFONT,
    pub subtitle: HFONT,
    pub icons: HFONT,
}

impl Fonts {
    pub fn new(scale: f32, build: u32) -> Self {
        let variable = build >= VARIABLE_FONT_MIN_BUILD;
        let text_face = if variable { w!("Segoe UI Variable Text") } else { w!("Segoe UI") };
        let display_face = if variable { w!("Segoe UI Variable Display") } else { w!("Segoe UI") };
        let icon_face = if variable { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
        let px = |dip: f32| -((dip * scale).round() as i32);
        Self {
            body: make_font(px(14.0), FW_NORMAL.0 as i32, text_face),
            body_strong: make_font(px(14.0), FW_SEMIBOLD.0 as i32, text_face),
            caption: make_font(px(12.0), FW_NORMAL.0 as i32, text_face),
            subtitle: make_font(px(20.0), FW_SEMIBOLD.0 as i32, display_face),
            icons: make_font(px(12.0), FW_NORMAL.0 as i32, icon_face),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.body, self.body_strong, self.caption, self.subtitle, self.icons] {
            // SAFETY: every font is owned by this struct and no longer selected into a DC once Fonts is dropped.
            let _ = unsafe { DeleteObject(HGDIOBJ(f.0)) };
        }
    }
}

fn make_font(height: i32, weight: i32, face: PCWSTR) -> HFONT {
    // SAFETY: face is a static NUL-terminated UTF-16 literal; CreateFontW only reads its arguments.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face,
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    pub fn inflate(&self, d: f32) -> Self {
        Self::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }

    pub fn scaled(&self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.w * s, self.h * s)
    }

    pub fn to_rect(self) -> RECT {
        RECT {
            left: self.x.round() as i32,
            top: self.y.round() as i32,
            right: (self.x + self.w).round() as i32,
            bottom: (self.y + self.h).round() as i32,
        }
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn measure_height(dc: HDC, font: HFONT, text: &str, width: i32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut buf = wide(text);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: width.max(1),
        bottom: 0,
    };
    // SAFETY: dc is a live memory DC owned by the caller; the font is selected and restored around the synchronous DrawTextW call.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        DrawTextW(dc, &mut buf, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(dc, old);
    }
    rc.bottom - rc.top
}

pub fn measure_width(dc: HDC, font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let buf = wide(text);
    let mut size = windows::Win32::Foundation::SIZE::default();
    // SAFETY: dc is a live memory DC owned by the caller; font is selected and restored around the synchronous call.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let _ = GetTextExtentExPointW(
            dc,
            PCWSTR(buf.as_ptr()),
            buf.len() as i32,
            10_000,
            None,
            None,
            &mut size,
        );
        SelectObject(dc, old);
    }
    size.cx.max(0)
}

pub fn line_height(dc: HDC, font: HFONT) -> i32 {
    measure_height(dc, font, "Ag", 10_000).max(1)
}

pub fn wrap_lines(dc: HDC, font: HFONT, text: &str, width: i32) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    // SAFETY: dc is a live memory DC owned by the caller; the font is selected for the measurements and restored before returning.
    let old = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    for para in text.replace('\r', "").replace('\t', "    ").split('\n') {
        let mut rest: Vec<u16> = wide(para);
        if rest.is_empty() {
            out.push(Vec::new());
            continue;
        }
        while !rest.is_empty() {
            let mut fit = 0i32;
            let mut size = windows::Win32::Foundation::SIZE::default();
            // SAFETY: rest is a live UTF-16 buffer of rest.len() units and fit/size are valid stack out-pointers.
            let _ = unsafe {
                GetTextExtentExPointW(
                    dc,
                    PCWSTR(rest.as_ptr()),
                    rest.len() as i32,
                    width.max(1),
                    Some(&mut fit),
                    None,
                    &mut size,
                )
            };
            let fit = (fit.max(1) as usize).min(rest.len());
            let cut = if fit >= rest.len() {
                rest.len()
            } else {
                match rest[..=fit].iter().rposition(|&c| c == u16::from(b' ')) {
                    Some(sp) if sp > 0 => sp,
                    _ => fit,
                }
            };
            let line: Vec<u16> = rest[..cut].to_vec();
            let mut skip = cut;
            while skip < rest.len() && rest[skip] == u16::from(b' ') {
                skip += 1;
            }
            rest.drain(..skip);
            out.push(line);
        }
    }
    // SAFETY: restores the font that was selected into dc before this function.
    unsafe { SelectObject(dc, old) };
    out
}

#[derive(Debug, Clone, Copy)]
enum Shape {
    Fill { r: RectF, radius: f32, c: Rgb },
    Stroke { r: RectF, radius: f32, width: f32, c: Rgb },
}

pub struct TextOp {
    pub font: HFONT,
    pub text: Vec<u16>,
    pub rect: RECT,
    pub color: Rgb,
    pub flags: DRAW_TEXT_FORMAT,
    pub clip: Option<RECT>,
    pub single: bool,
}

pub struct ImageOp {
    pub bmp: HBITMAP,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Default)]
pub struct Painter {
    shapes: Vec<Shape>,
    texts: Vec<TextOp>,
    images: Vec<ImageOp>,
}

impl Painter {
    pub fn fill(&mut self, r: RectF, radius: f32, c: Rgb) {
        self.shapes.push(Shape::Fill { r, radius, c });
    }

    pub fn stroke(&mut self, r: RectF, radius: f32, width: f32, c: Rgb) {
        self.shapes.push(Shape::Stroke { r, radius, width, c });
    }

    pub fn text(&mut self, op: TextOp) {
        self.texts.push(op);
    }

    pub fn image(&mut self, op: ImageOp) {
        self.images.push(op);
    }
}

pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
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
        // SAFETY: CreateCompatibleDC(None) makes a screen-compatible memory DC; info describes a top-down 32bpp DIB and bits receives its pixel pointer.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            SetBkMode(dc, TRANSPARENT);
            Some(Self {
                dc,
                bmp,
                old,
                bits: bits.cast(),
                w,
                h,
            })
        }
    }

    pub fn dc(&self) -> HDC {
        self.dc
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: GdiFlush finishes pending GDI writes; bits points to the w*h*4 byte DIB owned by this Canvas for its whole life.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    pub fn render(&mut self, bg: Rgb, painter: &Painter, key_out: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.pixels();
        for p in px.as_chunks_mut::<4>().0 {
            *p = [bg.2, bg.1, bg.0, 0xff];
        }
        for s in &painter.shapes {
            match *s {
                Shape::Fill { r, radius, c } => raster(px, w, h, r, radius, None, c),
                Shape::Stroke { r, radius, width, c } => raster(px, w, h, r, radius, Some(width), c),
            }
        }
        for t in &painter.texts {
            self.draw_text(t);
        }
        for img in &painter.images {
            self.draw_image(img);
        }
        if key_out {
            let px = self.pixels();
            key_out_pixels(px, bg);
            for img in &painter.images {
                force_opaque(px, w, h, img.x, img.y, img.w, img.h);
            }
        }
    }

    fn draw_text(&self, t: &TextOp) {
        let mut buf = t.text.clone();
        let mut rc = t.rect;
        // SAFETY: self.dc is the live memory DC; the font is selected and the DC state is saved and restored around the synchronous text calls.
        unsafe {
            let saved = SaveDC(self.dc);
            if let Some(c) = t.clip {
                IntersectClipRect(self.dc, c.left, c.top, c.right, c.bottom);
            }
            SelectObject(self.dc, HGDIOBJ(t.font.0));
            SetTextColor(self.dc, t.color.colorref());
            SetBkMode(self.dc, TRANSPARENT);
            if t.single {
                let _ = TextOutW(self.dc, rc.left, rc.top, &buf);
            } else if !buf.is_empty() {
                DrawTextW(self.dc, &mut buf, &mut rc, t.flags | DT_NOPREFIX);
            }
            let _ = RestoreDC(self.dc, saved);
        }
    }

    fn draw_image(&self, img: &ImageOp) {
        // SAFETY: img.bmp is a live DIB owned by the tour player and not selected elsewhere; the temporary DC is released before returning.
        unsafe {
            let mem = CreateCompatibleDC(Some(self.dc));
            let old = SelectObject(mem, HGDIOBJ(img.bmp.0));
            let _ = BitBlt(self.dc, img.x, img.y, img.w, img.h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteDC(mem);
        }
    }

    pub fn present(&self, dst: HDC) {
        // SAFETY: dst is the BeginPaint DC of the live window and self.dc holds the finished frame.
        unsafe {
            let _ = BitBlt(dst, 0, 0, self.w, self.h, Some(self.dc), 0, 0, SRCCOPY);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the bitmap is deselected before it and the memory DC are deleted; both are owned by this Canvas.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn key_out_pixels(px: &mut [u8], key: Rgb) {
    let k = [key.2, key.1, key.0];
    for p in px.as_chunks_mut::<4>().0 {
        if p[..3] == k {
            *p = [0, 0, 0, 0];
        } else {
            p[3] = 0xff;
        }
    }
}

fn force_opaque(px: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, rw: i32, rh: i32) {
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + rw).min(w);
    let ey = (y0 + rh).min(h);
    for y in sy..ey {
        for x in sx..ex {
            let i = ((y * w + x) * 4) as usize;
            px[i + 3] = 0xff;
        }
    }
}

pub fn round_rect_coverage(r: RectF, radius: f32, x: f32, y: f32) -> f32 {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let cx = r.x + r.w / 2.0;
    let cy = r.y + r.h / 2.0;
    let qx = (x - cx).abs() - (r.w / 2.0 - radius);
    let qy = (y - cy).abs() - (r.h / 2.0 - radius);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let d = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius;
    (0.5 - d).clamp(0.0, 1.0)
}

fn raster(px: &mut [u8], w: i32, h: i32, r: RectF, radius: f32, stroke: Option<f32>, c: Rgb) {
    if r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    let x0 = (r.x.floor() as i32).max(0);
    let y0 = (r.y.floor() as i32).max(0);
    let x1 = ((r.x + r.w).ceil() as i32).min(w);
    let y1 = ((r.y + r.h).ceil() as i32).min(h);
    if radius <= 0.0 && stroke.is_none() {
        let sx = (r.x.round() as i32).max(0);
        let sy = (r.y.round() as i32).max(0);
        let ex = ((r.x + r.w).round() as i32).min(w);
        let ey = ((r.y + r.h).round() as i32).min(h);
        for y in sy..ey {
            for x in sx..ex {
                let i = ((y * w + x) * 4) as usize;
                px[i] = c.2;
                px[i + 1] = c.1;
                px[i + 2] = c.0;
                px[i + 3] = 0xff;
            }
        }
        return;
    }
    let inner = stroke.map(|sw| {
        (
            RectF::new(r.x + sw, r.y + sw, r.w - 2.0 * sw, r.h - 2.0 * sw),
            (radius - sw).max(0.0),
        )
    });
    for y in y0..y1 {
        for x in x0..x1 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut a = round_rect_coverage(r, radius, fx, fy);
            if let Some((ir, irad)) = inner
                && ir.w > 0.0
                && ir.h > 0.0
            {
                a -= round_rect_coverage(ir, irad, fx, fy);
            }
            if a <= 0.0 {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            let dst = Rgb(px[i + 2], px[i + 1], px[i]);
            let out = dst.lerp(c, a);
            px[i] = out.2;
            px[i + 1] = out.1;
            px[i + 2] = out.0;
        }
    }
}

pub fn measure_dc() -> HDC {
    // SAFETY: CreateCompatibleDC(None) returns a screen-compatible memory DC owned by the caller.
    unsafe { CreateCompatibleDC(None) }
}

pub fn free_dc(dc: HDC) {
    // SAFETY: dc was created by measure_dc and is not used after this call.
    let _ = unsafe { DeleteDC(dc) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_only_when_apps_are_dark_without_high_contrast_on_1903_or_later() {
        let _why = br_testwhy::why!("documented: dark Setup activates only when AppsUseLightTheme=0, High Contrast is off, and Windows is 1903+ (agents.md 3.9); r01 2026-12-21 moved from the Aero wizard to the Fluent theme resolver");
        assert_eq!(ThemeKind::Dark, resolve_kind("system", Some(0), false, 26100));
        assert_eq!(ThemeKind::Light, resolve_kind("system", Some(1), false, 26100), "apps light");
        assert_eq!(ThemeKind::Light, resolve_kind("system", None, false, 26100), "value missing");
        assert_eq!(ThemeKind::HighContrast, resolve_kind("system", Some(0), true, 26100), "high contrast");
        assert_eq!(ThemeKind::Light, resolve_kind("system", Some(0), false, 17763), "before 1903");
    }
}
