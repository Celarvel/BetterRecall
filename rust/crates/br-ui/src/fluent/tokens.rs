// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Exact WinUI 3 theme tokens taken from Microsoft.UI.Xaml `generic.xaml` (Windows App SDK 2.6.5)
//! for Dark (`Default`), Light (`Light`), and High Contrast (`HighContrast`).

use gpui::{App, Global, Hsla, Rgba, rgb_to_hsla};

pub fn argb(a: u8, r: u8, g: u8, b: u8) -> Hsla {
    rgb_to_hsla(Rgba::new(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        f32::from(a) / 255.0,
    ))
}

pub fn hex_argb(v: u32) -> Hsla {
    argb(
        ((v >> 24) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        (v & 0xFF) as u8,
    )
}

pub fn text_on(fill: Hsla) -> Hsla {
    text_on_fill(fill, hex_argb(0xFFFFFFFF))
}

pub const MIN_CONTRAST: f32 = 4.5;

pub fn text_on_fill(fill: Hsla, preferred: Hsla) -> Hsla {
    if contrast_ratio(fill, preferred) >= MIN_CONTRAST {
        return preferred;
    }
    let (black, white) = (hex_argb(0xFF000000), hex_argb(0xFFFFFFFF));
    if contrast_ratio(fill, black) > contrast_ratio(fill, white) { black } else { white }
}

pub fn luminance(c: Hsla) -> f32 {
    let c = gpui::hsla_to_rgba(c);
    let lin = |v: f32| {
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.red) + 0.7152 * lin(c.green) + 0.0722 * lin(c.blue)
}

pub fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fill {
    pub bg: Hsla,
    pub fg: Hsla,
}

pub trait FillStyle: gpui::Styled {
    fn painted(self, fill: Fill) -> Self {
        self.bg(fill.bg).text_color(fill.fg)
    }

    fn text_in_fill(self, t: &FluentTheme, own: Hsla) -> Self {
        if t.is_high_contrast() { self } else { self.text_color(own) }
    }
}

impl<E: gpui::Styled> FillStyle for E {}

pub const DANGER_FILL: u32 = 0xFFC42B1C;

pub fn danger_states(fill: Hsla) -> (Hsla, Hsla, Hsla, Hsla) {
    let (black, white) = (hex_argb(0xFF000000), hex_argb(0xFFFFFFFF));
    let text = if contrast_ratio(fill, black) > contrast_ratio(fill, white) { black } else { white };
    let away = if luminance(text) > luminance(fill) { black } else { white };
    (fill, mix(fill, away, 0.1), mix(fill, away, 0.2), text)
}

pub fn mix(from: Hsla, to: Hsla, amount: f32) -> Hsla {
    let (a, b) = (gpui::hsla_to_rgba(from), gpui::hsla_to_rgba(to));
    let m = |x: f32, y: f32| x + (y - x) * amount;
    rgb_to_hsla(Rgba::new(m(a.red, b.red), m(a.green, b.green), m(a.blue, b.blue), 1.0))
}

pub fn with_opacity(mut c: Hsla, opacity: f32) -> Hsla {
    c.alpha = (c.alpha * opacity).clamp(0.0, 1.0);
    c
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeVariant {
    Dark,
    Light,
    HighContrast,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AccentPalette {
    pub light3: Hsla,
    pub light2: Hsla,
    pub light1: Hsla,
    pub base: Hsla,
    pub dark1: Hsla,
    pub dark2: Hsla,
    pub dark3: Hsla,
}

impl Default for AccentPalette {
    fn default() -> Self {
        Self {
            light3: hex_argb(0xFF99EBFF),
            light2: hex_argb(0xFF4CC2FF),
            light1: hex_argb(0xFF0091F8),
            base: hex_argb(0xFF0078D4),
            dark1: hex_argb(0xFF0067C0),
            dark2: hex_argb(0xFF003E92),
            dark3: hex_argb(0xFF001A68),
        }
    }
}

impl AccentPalette {
    #[cfg(windows)]
    pub fn from_system() -> Self {
        use std::ffi::c_void;
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW,
        };
        use windows::core::w;

        let mut buf = [0u8; 32];
        let mut size = buf.len() as u32;
        // SAFETY: HKEY_CURRENT_USER and wide string literals are valid Win32 inputs; buf is a
        //  writable 32-byte stack array and size carries its exact byte capacity.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
                w!("AccentPalette"),
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            )
        };
        if status.is_ok() && size >= 28 {
            let entry = |idx: usize| -> Hsla {
                let o = idx * 4;
                argb(0xFF, buf[o], buf[o + 1], buf[o + 2])
            };
            return Self {
                light3: entry(0),
                light2: entry(1),
                light1: entry(2),
                base: entry(3),
                dark1: entry(4),
                dark2: entry(5),
                dark3: entry(6),
            };
        }
        Self::default()
    }

    #[cfg(not(windows))]
    pub fn from_system() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HighContrastColors {
    pub window: Hsla,
    pub window_text: Hsla,
    pub button_face: Hsla,
    pub button_text: Hsla,
    pub gray_text: Hsla,
    pub highlight: Hsla,
    pub highlight_text: Hsla,
    pub hotlight: Hsla,
}

impl Default for HighContrastColors {
    fn default() -> Self {
        Self {
            window: hex_argb(0xFF000000),
            window_text: hex_argb(0xFFFFFFFF),
            button_face: hex_argb(0xFF000000),
            button_text: hex_argb(0xFFFFFFFF),
            gray_text: hex_argb(0xFF3FF23F),
            highlight: hex_argb(0xFF1AEBFF),
            highlight_text: hex_argb(0xFF000000),
            hotlight: hex_argb(0xFFFFFF00),
        }
    }
}

impl HighContrastColors {
    #[cfg(windows)]
    pub fn from_system() -> Self {
        use windows::Win32::Graphics::Gdi::{
            COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
            COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
        };

        let sys = |index: SYS_COLOR_INDEX| -> Hsla {
            // SAFETY: GetSysColor is a read-only GDI lookup valid for any SYS_COLOR_INDEX constant.
            let colorref = unsafe { GetSysColor(index) };
            let r = (colorref & 0xFF) as u8;
            let g = ((colorref >> 8) & 0xFF) as u8;
            let b = ((colorref >> 16) & 0xFF) as u8;
            argb(0xFF, r, g, b)
        };

        Self {
            window: sys(COLOR_WINDOW),
            window_text: sys(COLOR_WINDOWTEXT),
            button_face: sys(COLOR_BTNFACE),
            button_text: sys(COLOR_BTNTEXT),
            gray_text: sys(COLOR_GRAYTEXT),
            highlight: sys(COLOR_HIGHLIGHT),
            highlight_text: sys(COLOR_HIGHLIGHTTEXT),
            hotlight: sys(COLOR_HOTLIGHT),
        }
    }

    #[cfg(not(windows))]
    pub fn from_system() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone)]
pub struct FluentTheme {
    pub variant: ThemeVariant,
    pub flat: bool,

    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_tertiary: Hsla,
    pub text_disabled: Hsla,
    pub text_inverse: Hsla,

    pub accent_text_primary: Hsla,
    pub accent_text_secondary: Hsla,
    pub accent_text_tertiary: Hsla,
    pub accent_text_disabled: Hsla,

    pub text_on_accent_primary: Hsla,
    pub text_on_accent_secondary: Hsla,
    pub text_on_accent_disabled: Hsla,
    pub text_on_accent_selected: Hsla,

    pub control_fill_default: Hsla,
    pub control_fill_secondary: Hsla,
    pub control_fill_tertiary: Hsla,
    pub control_fill_disabled: Hsla,
    pub control_fill_input_active: Hsla,
    pub control_fill_transparent: Hsla,

    pub control_strong_fill_default: Hsla,
    pub control_strong_fill_disabled: Hsla,

    pub control_alt_fill_secondary: Hsla,

    pub subtle_fill_transparent: Hsla,
    pub subtle_fill_secondary: Hsla,
    pub subtle_fill_tertiary: Hsla,
    pub subtle_fill_disabled: Hsla,

    pub accent_fill_default: Hsla,
    pub accent_fill_secondary: Hsla,
    pub accent_fill_tertiary: Hsla,
    pub accent_fill_disabled: Hsla,
    pub accent_selected_text_bg: Hsla,

    pub card_bg_default: Hsla,
    pub layer_fill_default: Hsla,
    pub solid_bg_base: Hsla,
    pub solid_bg_secondary: Hsla,
    pub solid_bg_tertiary: Hsla,
    pub solid_bg_quarternary: Hsla,
    pub acrylic_in_app_fill_default: Hsla,
    pub smoke_fill_default: Hsla,
    pub window_bg: Hsla,
    pub window_tint: Hsla,

    pub control_stroke_default: Hsla,
    pub card_stroke_default: Hsla,
    pub surface_stroke_default: Hsla,
    pub surface_stroke_flyout: Hsla,
    pub divider_stroke_default: Hsla,
    pub control_strong_stroke_default: Hsla,

    pub control_elevation_top: Hsla,
    pub control_elevation_bottom: Hsla,
    pub accent_elevation_top: Hsla,
    pub accent_elevation_bottom: Hsla,
    pub text_control_border_default: Hsla,
    pub text_control_border_bottom_rest: Hsla,
    pub text_control_border_bottom_focused: Hsla,

    pub focus_stroke_outer: Hsla,
    pub focus_stroke_inner: Hsla,

    pub system_success: Hsla,
    pub system_caution: Hsla,
    pub system_critical: Hsla,
    pub system_neutral: Hsla,
    pub system_attention: Hsla,

    pub system_success_bg: Hsla,
    pub system_caution_bg: Hsla,
    pub system_critical_bg: Hsla,
    pub system_attention_bg: Hsla,

    pub danger_fill: Hsla,
    pub danger_fill_hover: Hsla,
    pub danger_fill_pressed: Hsla,
    pub text_on_danger: Hsla,

    pub subtle_button_bg: Hsla,
    pub subtle_button_border: Hsla,
    pub nav_content_bg: Hsla,
    pub nav_content_border: Hsla,
    pub nav_pane_overlay_bg: Hsla,
    pub nav_item_hover_bg: Hsla,
    pub nav_item_pressed_bg: Hsla,
    pub nav_item_selected_bg: Hsla,
    pub nav_item_selected_fg: Hsla,
    pub nav_selection_indicator: Hsla,

    pub toggle_fill_off: Hsla,
    pub toggle_fill_off_hover: Hsla,
    pub toggle_fill_off_pressed: Hsla,
    pub toggle_fill_off_disabled: Hsla,
    pub toggle_stroke_off: Hsla,
    pub toggle_stroke_off_hover: Hsla,
    pub toggle_stroke_off_disabled: Hsla,
    pub toggle_knob_off: Hsla,
    pub toggle_knob_off_hover: Hsla,
    pub toggle_knob_off_disabled: Hsla,
    pub toggle_fill_on: Hsla,
    pub toggle_fill_on_hover: Hsla,
    pub toggle_fill_on_pressed: Hsla,
    pub toggle_fill_on_disabled: Hsla,
    pub toggle_knob_on: Hsla,
    pub toggle_knob_on_hover: Hsla,
    pub toggle_knob_on_disabled: Hsla,

    pub caption_fg: Hsla,
    pub caption_inactive_fg: Hsla,
    pub caption_hover_bg: Hsla,
    pub caption_pressed_bg: Hsla,
    pub caption_close_hover_bg: Hsla,
    pub caption_close_pressed_bg: Hsla,
    pub caption_close_hover_fg: Hsla,
}

impl Global for FluentTheme {}

impl FluentTheme {
    pub fn dark(accent: AccentPalette) -> Self {
        let danger = danger_states(hex_argb(DANGER_FILL));
        let accent_default = accent.base;
        let accent_secondary = with_opacity(accent.base, 0.9);
        let accent_tertiary = with_opacity(accent.base, 0.8);
        let accent_disabled = hex_argb(0x28FFFFFF);

        let control_stroke_default = hex_argb(0x12FFFFFF);
        let control_stroke_secondary = hex_argb(0x18FFFFFF);
        let control_stroke_on_accent_default = hex_argb(0x14FFFFFF);
        let control_stroke_on_accent_secondary = hex_argb(0x23000000);
        let control_strong_stroke_default = hex_argb(0x8BFFFFFF);

        let subtle_transparent = hex_argb(0x00FFFFFF);
        let subtle_secondary = hex_argb(0x0FFFFFFF);
        let subtle_tertiary = hex_argb(0x0AFFFFFF);
        let subtle_disabled = hex_argb(0x00FFFFFF);

        let layer_fill_default = hex_argb(0x4C3A3A3A);
        let card_stroke_default = hex_argb(0x19000000);

        let text_primary = hex_argb(0xFFFFFFFF);
        let text_secondary = hex_argb(0xC5FFFFFF);
        let text_disabled = hex_argb(0x5DFFFFFF);
        let text_on_accent_primary = text_on(accent.base);
        let text_on_accent_disabled = hex_argb(0x87FFFFFF);

        Self {
            variant: ThemeVariant::Dark,
            flat: false,

            text_primary,
            text_secondary,
            text_tertiary: hex_argb(0x87FFFFFF),
            text_disabled,
            text_inverse: hex_argb(0xE4000000),

            accent_text_primary: accent.light3,
            accent_text_secondary: accent.light3,
            accent_text_tertiary: accent.light2,
            accent_text_disabled: hex_argb(0x5DFFFFFF),

            text_on_accent_primary,
            text_on_accent_secondary: with_opacity(text_on_accent_primary, 0.7),
            text_on_accent_disabled,
            text_on_accent_selected: hex_argb(0xFFFFFFFF),

            control_fill_default: hex_argb(0x0FFFFFFF),
            control_fill_secondary: hex_argb(0x15FFFFFF),
            control_fill_tertiary: hex_argb(0x08FFFFFF),
            control_fill_disabled: hex_argb(0x0BFFFFFF),
            control_fill_input_active: hex_argb(0xB31E1E1E),
            control_fill_transparent: hex_argb(0x00FFFFFF),

            control_strong_fill_default: hex_argb(0x8BFFFFFF),
            control_strong_fill_disabled: hex_argb(0x3FFFFFFF),

            control_alt_fill_secondary: hex_argb(0x19000000),

            subtle_fill_transparent: subtle_transparent,
            subtle_fill_secondary: subtle_secondary,
            subtle_fill_tertiary: subtle_tertiary,
            subtle_fill_disabled: subtle_disabled,

            accent_fill_default: accent_default,
            accent_fill_secondary: accent_secondary,
            accent_fill_tertiary: accent_tertiary,
            accent_fill_disabled: accent_disabled,
            accent_selected_text_bg: accent.base,

            card_bg_default: hex_argb(0x0DFFFFFF),
            layer_fill_default,
            solid_bg_base: hex_argb(0xFF202020),
            solid_bg_secondary: hex_argb(0xFF1C1C1C),
            solid_bg_tertiary: hex_argb(0xFF282828),
            solid_bg_quarternary: hex_argb(0xFF2C2C2C),
            acrylic_in_app_fill_default: hex_argb(0xD92C2C2C),
            smoke_fill_default: hex_argb(0x4D000000),
            window_bg: hex_argb(0x00000000),
            window_tint: hex_argb(0x00000000),

            control_stroke_default,
            card_stroke_default,
            surface_stroke_default: hex_argb(0x66757575),
            surface_stroke_flyout: hex_argb(0x33000000),
            divider_stroke_default: hex_argb(0x15FFFFFF),
            control_strong_stroke_default,

            control_elevation_top: control_stroke_secondary,
            control_elevation_bottom: control_stroke_default,
            accent_elevation_top: control_stroke_on_accent_default,
            accent_elevation_bottom: control_stroke_on_accent_secondary,
            text_control_border_default: control_stroke_default,
            text_control_border_bottom_rest: control_strong_stroke_default,
            text_control_border_bottom_focused: accent_default,

            focus_stroke_outer: hex_argb(0xFFFFFFFF),
            focus_stroke_inner: hex_argb(0xB3000000),

            system_success: hex_argb(0xFF6CCB5F),
            system_caution: hex_argb(0xFFFCE100),
            system_critical: hex_argb(0xFFFF99A4),
            system_neutral: hex_argb(0x8BFFFFFF),
            system_attention: accent_default,

            system_success_bg: hex_argb(0xFF393D1B),
            system_caution_bg: hex_argb(0xFF433519),
            system_critical_bg: hex_argb(0xFF442726),
            system_attention_bg: hex_argb(0x08FFFFFF),

            danger_fill: danger.0,
            danger_fill_hover: danger.1,
            danger_fill_pressed: danger.2,
            text_on_danger: danger.3,

            subtle_button_bg: subtle_transparent,
            subtle_button_border: subtle_transparent,
            nav_content_bg: layer_fill_default,
            nav_content_border: card_stroke_default,
            nav_pane_overlay_bg: hex_argb(0xF52C2C2C),
            nav_item_hover_bg: subtle_secondary,
            nav_item_pressed_bg: subtle_tertiary,
            nav_item_selected_bg: subtle_secondary,
            nav_item_selected_fg: text_primary,
            nav_selection_indicator: accent_default,

            toggle_fill_off: hex_argb(0x19000000),
            toggle_fill_off_hover: hex_argb(0x0BFFFFFF),
            toggle_fill_off_pressed: hex_argb(0x12FFFFFF),
            toggle_fill_off_disabled: hex_argb(0x00FFFFFF),
            toggle_stroke_off: control_strong_stroke_default,
            toggle_stroke_off_hover: control_strong_stroke_default,
            toggle_stroke_off_disabled: hex_argb(0x28FFFFFF),
            toggle_knob_off: text_secondary,
            toggle_knob_off_hover: text_secondary,
            toggle_knob_off_disabled: text_disabled,
            toggle_fill_on: accent_default,
            toggle_fill_on_hover: accent_secondary,
            toggle_fill_on_pressed: accent_tertiary,
            toggle_fill_on_disabled: accent_disabled,
            toggle_knob_on: text_on_accent_primary,
            toggle_knob_on_hover: text_on_accent_primary,
            toggle_knob_on_disabled: text_on_accent_disabled,

            caption_fg: hex_argb(0xFFFFFFFF),
            caption_inactive_fg: hex_argb(0xFF9A9A9A),
            caption_hover_bg: hex_argb(0x18FFFFFF),
            caption_pressed_bg: hex_argb(0x10FFFFFF),
            caption_close_hover_bg: hex_argb(0xFFC42B1C),
            caption_close_pressed_bg: hex_argb(0xE6C42B1C),
            caption_close_hover_fg: hex_argb(0xFFFFFFFF),
        }
    }

    pub fn light(accent: AccentPalette) -> Self {
        let danger = danger_states(hex_argb(DANGER_FILL));
        let accent_default = accent.dark1;
        let accent_secondary = with_opacity(accent.dark1, 0.9);
        let accent_tertiary = with_opacity(accent.dark1, 0.8);
        let accent_disabled = hex_argb(0x37000000);

        let control_stroke_default = hex_argb(0x17000000);
        let control_stroke_secondary = hex_argb(0x29000000);
        let control_stroke_on_accent_default = hex_argb(0x14FFFFFF);
        let control_stroke_on_accent_secondary = hex_argb(0x66000000);
        let control_strong_stroke_default = hex_argb(0x72000000);

        let subtle_transparent = hex_argb(0x00FFFFFF);
        let subtle_secondary = hex_argb(0x12000000);
        let subtle_tertiary = hex_argb(0x0C000000);
        let subtle_disabled = hex_argb(0x00FFFFFF);

        let layer_fill_default = hex_argb(0x4DFFFFFF);
        let card_stroke_default = hex_argb(0x1A000000);

        let text_primary = hex_argb(0xE4000000);
        let text_secondary = hex_argb(0x9E000000);
        let text_disabled = hex_argb(0x5C000000);
        let text_on_accent_primary = hex_argb(0xFFFFFFFF);
        let text_on_accent_disabled = hex_argb(0xFFFFFFFF);

        Self {
            variant: ThemeVariant::Light,
            flat: false,

            text_primary,
            text_secondary,
            text_tertiary: hex_argb(0x72000000),
            text_disabled,
            text_inverse: hex_argb(0xFFFFFFFF),

            accent_text_primary: accent.dark2,
            accent_text_secondary: accent.dark3,
            accent_text_tertiary: accent.dark1,
            accent_text_disabled: hex_argb(0x5C000000),

            text_on_accent_primary,
            text_on_accent_secondary: hex_argb(0xB3FFFFFF),
            text_on_accent_disabled,
            text_on_accent_selected: hex_argb(0xFFFFFFFF),

            control_fill_default: hex_argb(0xB3FFFFFF),
            control_fill_secondary: hex_argb(0x80F9F9F9),
            control_fill_tertiary: hex_argb(0x4DF9F9F9),
            control_fill_disabled: hex_argb(0x4DF9F9F9),
            control_fill_input_active: hex_argb(0xFFFFFFFF),
            control_fill_transparent: hex_argb(0x00FFFFFF),

            control_strong_fill_default: hex_argb(0x72000000),
            control_strong_fill_disabled: hex_argb(0x51000000),

            control_alt_fill_secondary: hex_argb(0x06000000),

            subtle_fill_transparent: subtle_transparent,
            subtle_fill_secondary: subtle_secondary,
            subtle_fill_tertiary: subtle_tertiary,
            subtle_fill_disabled: subtle_disabled,

            accent_fill_default: accent_default,
            accent_fill_secondary: accent_secondary,
            accent_fill_tertiary: accent_tertiary,
            accent_fill_disabled: accent_disabled,
            accent_selected_text_bg: accent.base,

            card_bg_default: hex_argb(0xB3FFFFFF),
            layer_fill_default,
            solid_bg_base: hex_argb(0xFFEAEAEA),
            solid_bg_secondary: hex_argb(0xFFD9D9D9),
            solid_bg_tertiary: hex_argb(0xFFF6F6F6),
            solid_bg_quarternary: hex_argb(0xFFFBFBFB),
            acrylic_in_app_fill_default: hex_argb(0xD9FCFCFC),
            smoke_fill_default: hex_argb(0x4D000000),
            window_bg: hex_argb(0x00000000),
            window_tint: hex_argb(0x12000000),

            control_stroke_default,
            card_stroke_default,
            surface_stroke_default: hex_argb(0x66757575),
            surface_stroke_flyout: hex_argb(0x1A000000),
            divider_stroke_default: hex_argb(0x1A000000),
            control_strong_stroke_default,

            control_elevation_top: control_stroke_default,
            control_elevation_bottom: control_stroke_secondary,
            accent_elevation_top: control_stroke_on_accent_default,
            accent_elevation_bottom: control_stroke_on_accent_secondary,
            text_control_border_default: control_stroke_default,
            text_control_border_bottom_rest: control_strong_stroke_default,
            text_control_border_bottom_focused: accent_default,

            focus_stroke_outer: hex_argb(0xE4000000),
            focus_stroke_inner: hex_argb(0xB3FFFFFF),

            system_success: hex_argb(0xFF0B640B),
            system_caution: hex_argb(0xFF744500),
            system_critical: hex_argb(0xFF9E1F15),
            system_neutral: hex_argb(0x72000000),
            system_attention: accent.base,

            system_success_bg: hex_argb(0xFFDFF6DD),
            system_caution_bg: hex_argb(0xFFFFF4CE),
            system_critical_bg: hex_argb(0xFFFDE7E9),
            system_attention_bg: hex_argb(0x80F6F6F6),

            danger_fill: danger.0,
            danger_fill_hover: danger.1,
            danger_fill_pressed: danger.2,
            text_on_danger: danger.3,

            subtle_button_bg: subtle_transparent,
            subtle_button_border: subtle_transparent,
            nav_content_bg: layer_fill_default,
            nav_content_border: card_stroke_default,
            nav_pane_overlay_bg: hex_argb(0xF8EFEFEF),
            nav_item_hover_bg: subtle_secondary,
            nav_item_pressed_bg: subtle_tertiary,
            nav_item_selected_bg: subtle_secondary,
            nav_item_selected_fg: text_primary,
            nav_selection_indicator: accent_default,

            toggle_fill_off: hex_argb(0x06000000),
            toggle_fill_off_hover: hex_argb(0x0F000000),
            toggle_fill_off_pressed: hex_argb(0x18000000),
            toggle_fill_off_disabled: hex_argb(0x00FFFFFF),
            toggle_stroke_off: control_strong_stroke_default,
            toggle_stroke_off_hover: control_strong_stroke_default,
            toggle_stroke_off_disabled: hex_argb(0x37000000),
            toggle_knob_off: text_secondary,
            toggle_knob_off_hover: text_secondary,
            toggle_knob_off_disabled: text_disabled,
            toggle_fill_on: accent_default,
            toggle_fill_on_hover: accent_secondary,
            toggle_fill_on_pressed: accent_tertiary,
            toggle_fill_on_disabled: accent_disabled,
            toggle_knob_on: text_on_accent_primary,
            toggle_knob_on_hover: text_on_accent_primary,
            toggle_knob_on_disabled: text_on_accent_disabled,

            caption_fg: hex_argb(0xFF000000),
            caption_inactive_fg: hex_argb(0xFF707070),
            caption_hover_bg: hex_argb(0x18000000),
            caption_pressed_bg: hex_argb(0x10000000),
            caption_close_hover_bg: hex_argb(0xFFC42B1C),
            caption_close_pressed_bg: hex_argb(0xE6C42B1C),
            caption_close_hover_fg: hex_argb(0xFFFFFFFF),
        }
    }

    pub fn high_contrast(hc: HighContrastColors) -> Self {
        let transparent = hex_argb(0x00000000);

        Self {
            variant: ThemeVariant::HighContrast,
            flat: false,

            text_primary: hc.window_text,
            text_secondary: hc.window_text,
            text_tertiary: hc.window_text,
            text_disabled: hc.gray_text,
            text_inverse: hc.window,

            accent_text_primary: hc.hotlight,
            accent_text_secondary: hc.hotlight,
            accent_text_tertiary: hc.hotlight,
            accent_text_disabled: hc.gray_text,

            text_on_accent_primary: hc.highlight_text,
            text_on_accent_secondary: hc.highlight_text,
            text_on_accent_disabled: hc.gray_text,
            text_on_accent_selected: hc.highlight_text,

            control_fill_default: hc.button_face,
            control_fill_secondary: hc.highlight,
            control_fill_tertiary: hc.highlight,
            control_fill_disabled: hc.window,
            control_fill_input_active: hc.window,
            control_fill_transparent: transparent,

            control_strong_fill_default: hc.button_text,
            control_strong_fill_disabled: hc.gray_text,

            control_alt_fill_secondary: hc.button_face,

            subtle_fill_transparent: transparent,
            subtle_fill_secondary: hc.highlight,
            subtle_fill_tertiary: hc.highlight,
            subtle_fill_disabled: hc.window,

            accent_fill_default: hc.highlight,
            accent_fill_secondary: hc.highlight,
            accent_fill_tertiary: hc.highlight,
            accent_fill_disabled: hc.window,
            accent_selected_text_bg: hc.highlight,

            card_bg_default: hc.window,
            layer_fill_default: hc.window,
            solid_bg_base: hc.window,
            solid_bg_secondary: hc.window,
            solid_bg_tertiary: hc.window,
            solid_bg_quarternary: hc.window,
            acrylic_in_app_fill_default: hc.window,
            smoke_fill_default: hex_argb(0x80000000),
            window_bg: hc.window,
            window_tint: transparent,

            control_stroke_default: hc.button_text,
            card_stroke_default: hc.window_text,
            surface_stroke_default: hc.window_text,
            surface_stroke_flyout: hc.window_text,
            divider_stroke_default: hc.window_text,
            control_strong_stroke_default: hc.button_text,

            control_elevation_top: hc.button_text,
            control_elevation_bottom: hc.button_text,
            accent_elevation_top: hc.highlight,
            accent_elevation_bottom: hc.highlight,
            text_control_border_default: hc.button_text,
            text_control_border_bottom_rest: hc.button_text,
            text_control_border_bottom_focused: hc.highlight,

            focus_stroke_outer: hc.window_text,
            focus_stroke_inner: hc.window,

            system_success: hc.window_text,
            system_caution: hc.window_text,
            system_critical: hc.window_text,
            system_neutral: hc.window_text,
            system_attention: hc.highlight,

            system_success_bg: hc.window,
            system_caution_bg: hc.window,
            system_critical_bg: hc.window,
            system_attention_bg: hc.window,

            danger_fill: hc.highlight,
            danger_fill_hover: hc.highlight,
            danger_fill_pressed: hc.highlight,
            text_on_danger: hc.highlight_text,

            subtle_button_bg: hc.button_face,
            subtle_button_border: hc.button_text,
            nav_content_bg: hc.window,
            nav_content_border: hc.window_text,
            nav_pane_overlay_bg: hc.window,
            nav_item_hover_bg: hc.highlight,
            nav_item_pressed_bg: hc.highlight,
            nav_item_selected_bg: hc.highlight,
            nav_item_selected_fg: hc.highlight_text,
            nav_selection_indicator: hc.highlight_text,

            toggle_fill_off: hc.button_face,
            toggle_fill_off_hover: hc.highlight_text,
            toggle_fill_off_pressed: hc.highlight_text,
            toggle_fill_off_disabled: hc.window,
            toggle_stroke_off: hc.button_text,
            toggle_stroke_off_hover: hc.highlight,
            toggle_stroke_off_disabled: hc.gray_text,
            toggle_knob_off: hc.button_text,
            toggle_knob_off_hover: hc.highlight,
            toggle_knob_off_disabled: hc.gray_text,
            toggle_fill_on: hc.highlight,
            toggle_fill_on_hover: hc.button_face,
            toggle_fill_on_pressed: hc.button_face,
            toggle_fill_on_disabled: hc.gray_text,
            toggle_knob_on: hc.highlight_text,
            toggle_knob_on_hover: hc.button_text,
            toggle_knob_on_disabled: hc.window,

            caption_fg: hc.window_text,
            caption_inactive_fg: hc.gray_text,
            caption_hover_bg: hc.highlight,
            caption_pressed_bg: hc.highlight,
            caption_close_hover_bg: hc.highlight,
            caption_close_pressed_bg: hc.highlight,
            caption_close_hover_fg: hc.highlight_text,
        }
    }

    pub fn from_flags(is_dark: bool, high_contrast: bool) -> Self {
        if high_contrast {
            Self::high_contrast(HighContrastColors::from_system())
        } else if is_dark {
            Self::dark(AccentPalette::from_system())
        } else {
            Self::light(AccentPalette::from_system())
        }
    }

    pub fn is_high_contrast(&self) -> bool {
        self.variant == ThemeVariant::HighContrast
    }

    pub fn fill(&self, bg: Hsla, fg: Hsla) -> Fill {
        let highlight = self.is_high_contrast() && bg == self.accent_fill_default;
        Fill { bg, fg: if highlight { self.text_on_accent_primary } else { fg } }
    }

    pub fn passive_fill(&self, bg: Hsla) -> Hsla {
        if self.is_high_contrast() { self.solid_bg_secondary } else { bg }
    }

    pub fn text_on_subtle_selected(&self) -> Hsla {
        if self.is_high_contrast() {
            self.text_on_accent_selected
        } else {
            self.text_primary
        }
    }

    pub fn paints_window_bg(&self) -> bool {
        self.flat || self.is_high_contrast()
    }

    pub fn root_bg(&self) -> Option<Hsla> {
        if self.paints_window_bg() {
            Some(self.window_bg)
        } else {
            (self.window_tint.alpha > 0.0).then_some(self.window_tint)
        }
    }

    pub fn hover_highlight(&self) -> Hsla {
        if self.is_high_contrast() {
            self.subtle_fill_secondary
        } else {
            with_opacity(self.accent_fill_default, 0.22)
        }
    }

    pub fn of(cx: &App) -> Self {
        cx.try_global::<Self>()
            .cloned()
            .unwrap_or_else(|| Self::dark(AccentPalette::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_tokens_match_generic_xaml() {
        let _why = br_testwhy::why!("documented: GPUI copies WinUI exactly; dark/light tokens are WinAppSDK 2.6.5 generic.xaml colours (agents.md 3.12)");
        let accent = AccentPalette::default();
        let dark = FluentTheme::dark(accent);
        let light = FluentTheme::light(accent);

        assert_eq!(dark.variant, ThemeVariant::Dark);
        assert_eq!(light.variant, ThemeVariant::Light);
        assert_eq!(dark.accent_fill_default, accent.base);
        assert_eq!(dark.text_on_accent_primary, hex_argb(0xFFFFFFFF));
        assert_eq!(dark.accent_text_primary, accent.light3);
        assert_eq!(light.accent_fill_default, accent.dark1);
        assert_eq!(light.accent_text_primary, accent.dark2);
        assert_eq!(dark.window_bg.alpha, 0.0);
        assert_eq!(light.window_bg.alpha, 0.0);
    }

    #[test]
    fn dark_text_on_a_light_accent_is_black() {
        let _why = br_testwhy::why!("05b1bbe: Dark theme accent fills use the Windows accent color with black or white text chosen by WCAG luminance (agents.md 3.12)");
        let accent = AccentPalette {
            base: hex_argb(0xFFFFB900),
            ..AccentPalette::default()
        };
        let dark = FluentTheme::dark(accent);
        assert_eq!(dark.accent_fill_default, accent.base);
        assert_eq!(dark.text_on_accent_primary, hex_argb(0xFF000000));
    }

    #[test]
    fn dark_text_reads_on_every_windows_accent_h3() {
        let _why = br_testwhy::why!("s21 H3: the Dark theme put white text on every Windows accent up to a luminance of 0.5, 2.3:1 on orange; white stays while it reads, else the better of black and white");
        for (accent, white) in [
            (0xFF0078D4, true), (0xFF107C10, true), (0xFFC42B1C, true), (0xFF744DA9, true),
            (0xFFFF8C00, false), (0xFFF7630C, false), (0xFF00B7C3, false), (0xFF00CC6A, false),
            (0xFFFFB900, false), (0xFFEA005E, true), (0xFF7A7574, true), (0xFF0099BC, false),
        ] {
            let base = hex_argb(accent);
            let t = FluentTheme::dark(AccentPalette { base, ..AccentPalette::default() });
            let ratio = contrast_ratio(t.accent_fill_default, t.text_on_accent_primary);
            assert!(ratio >= 4.5, "{accent:08X}: {ratio}");
            assert_eq!(t.text_on_accent_primary == hex_argb(0xFFFFFFFF), white, "{accent:08X}");
        }
    }

    fn high_contrast_palettes() -> [(&'static str, HighContrastColors); 5] {
        let of = |[window, window_text, button_face, button_text, gray_text, highlight, highlight_text, hotlight]: [u32; 8]| {
            let c = |rgb: u32| hex_argb(0xFF000000 | rgb);
            HighContrastColors {
                window: c(window),
                window_text: c(window_text),
                button_face: c(button_face),
                button_text: c(button_text),
                gray_text: c(gray_text),
                highlight: c(highlight),
                highlight_text: c(highlight_text),
                hotlight: c(hotlight),
            }
        };
        [
            ("classic black", HighContrastColors::default()),
            ("Aquatic", of([0x202020, 0xFFFFFF, 0x202020, 0xFFFFFF, 0xA6A6A6, 0x8EE3F0, 0x263B50, 0x75E9FC])),
            ("Desert", of([0xFFFAEF, 0x3D3D3D, 0xFFFAEF, 0x202020, 0x676767, 0x903909, 0xFFF5E3, 0x1C5E75])),
            ("Dusk", of([0x2D3236, 0xFFFFFF, 0x2D3236, 0xB6F6F0, 0xA6A6A6, 0xA1BFDE, 0x212D3B, 0x70EBDE])),
            ("Night sky", of([0x000000, 0xFFFFFF, 0x000000, 0xFFEE32, 0xA6A6A6, 0xD6B4FD, 0x2B2B2B, 0x8080FF])),
        ]
    }

    #[test]
    fn text_on_every_high_contrast_fill_reads_r5() {
        let _why = br_testwhy::why!("0.8.0 round 5 (m-g3, m-c2): in high contrast hovered cards, the open date button and rows had window text on the highlight color, white on cyan; FluentTheme::fill gives background and text together");
        for (name, colors) in high_contrast_palettes() {
            let t = FluentTheme::high_contrast(colors);
            let own = [t.text_primary, t.text_secondary, t.text_disabled, t.accent_text_primary, t.system_critical, t.system_caution];
            for bg in [
                t.control_fill_secondary,
                t.control_fill_tertiary,
                t.subtle_fill_secondary,
                t.subtle_fill_tertiary,
                t.accent_fill_default,
                t.accent_fill_secondary,
                t.accent_fill_tertiary,
                t.hover_highlight(),
            ] {
                assert_eq!(colors.highlight, bg, "{name}");
                for fg in own {
                    let f = t.fill(bg, fg);
                    let ratio = contrast_ratio(f.bg, f.fg);
                    assert!(ratio >= 4.5, "{name}: {ratio} for {:?} on {:?}", f.fg, f.bg);
                }
            }
            for (bg, fg) in [
                (t.control_fill_default, t.text_primary),
                (t.card_bg_default, t.text_primary),
                (t.passive_fill(t.subtle_fill_secondary), t.text_primary),
                (t.danger_fill, t.text_on_danger),
                (t.danger_fill_hover, t.text_on_danger),
                (t.danger_fill_pressed, t.text_on_danger),
                (t.nav_item_selected_bg, t.nav_item_selected_fg),
                (t.caption_close_hover_bg, t.caption_close_hover_fg),
                (t.subtle_fill_secondary, t.text_on_subtle_selected()),
            ] {
                let ratio = contrast_ratio(bg, fg);
                assert!(ratio >= 4.5, "{name}: {ratio} for {fg:?} on {bg:?}");
            }
        }
    }

    #[test]
    fn hover_and_pressed_fills_carry_their_text_color_r5() {
        let _why = br_testwhy::why!("0.8.0 round 5: rows set only a background under the mouse, so high contrast kept window text on the highlight color; a hover or pressed background goes through FluentTheme::fill, passive_fill or sets its text color");
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    sources(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let no_text = [
            ("controls.rs", "track_bg_hover"),
            ("controls.rs", "track_bg_pressed"),
            ("controls.rs", "is_high_contrast()"),
            ("canvas.rs", "t.accent_fill_default"),
            ("canvas.rs", "t.text_secondary"),
            ("canvas.rs", "t.solid_bg_"),
            ("controls.rs", "overlay_"),
            ("mod.rs", "d.bg(hover)"),
            ("home.rs", "accent_fill_"),
        ];
        let mut bad = Vec::new();
        for file in files {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&file).unwrap();
            for (i, line) in text.lines().enumerate() {
                let state = [".hover(", ".active("].iter().any(|s| line.contains(s));
                if state
                    && line.contains(".bg(")
                    && !line.contains(".text_color(")
                    && !line.contains("passive_")
                    && !no_text.iter().any(|(f, part)| name == *f && line.contains(part))
                {
                    bad.push(format!("{name}:{} {}", i + 1, line.trim()));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn destructive_buttons_read_in_dark_and_light() {
        let _why = br_testwhy::why!("V1 (c0585d6): destructive buttons were unreadable in Dark and Light themes; danger fills must keep WCAG contrast ratio >= 4.5");
        for t in [
            FluentTheme::dark(AccentPalette::default()),
            FluentTheme::light(AccentPalette::default()),
        ] {
            assert_eq!(t.danger_fill.alpha, 1.0);
            for fill in [t.danger_fill, t.danger_fill_hover, t.danger_fill_pressed] {
                let ratio = contrast_ratio(fill, t.text_on_danger);
                assert!(ratio >= 4.5, "{:?}: {ratio}", t.variant);
            }
        }
        let dark = FluentTheme::dark(AccentPalette::default());
        assert_eq!(dark.danger_fill, hex_argb(DANGER_FILL));
        assert_eq!(dark.text_on_danger, hex_argb(0xFFFFFFFF));
        assert!(contrast_ratio(hex_argb(0xFFFF99A4), hex_argb(0xFFFFFFFF)) < 2.1);
    }

    #[test]
    fn light_status_text_reads_on_the_darker_background_s20() {
        let _why = br_testwhy::why!("s20 light theme review: warning and error text fell to 3.0-4.4:1 when the light background got darker; the light status colours are darker now");
        let t = FluentTheme::light(AccentPalette::default());
        let over = |bg: Hsla, tint: Hsla| mix(bg, Hsla { alpha: 1.0, ..tint }, tint.alpha);
        let window = over(hex_argb(0xFFF3F3F3), t.window_tint);
        let selected = over(window, t.subtle_fill_secondary);
        let content = over(window, t.layer_fill_default);
        for bg in [window, selected, content, over(content, t.card_bg_default)] {
            for fg in [t.system_caution, t.system_critical, t.system_success, over(bg, t.text_secondary)] {
                let ratio = contrast_ratio(bg, fg);
                assert!(ratio >= 4.5, "{ratio} for {fg:?} on {bg:?}");
            }
        }
        assert!(contrast_ratio(content, t.solid_bg_secondary) > 1.15);
    }

    #[test]
    fn high_contrast_uses_opaque_system_window_bg() {
        let _why = br_testwhy::why!("documented: high contrast uses opaque GetSysColor window background (agents.md 3.12 Fluent kit)");
        let hc = FluentTheme::high_contrast(HighContrastColors::default());
        assert!(hc.is_high_contrast());
        assert_eq!(hc.window_bg.alpha, 1.0);
        assert_eq!(hc.subtle_button_border, hc.text_primary);
    }

    #[test]
    fn high_contrast_selected_rows_use_highlight_text_s19_t04() {
        let _why = br_testwhy::why!("S19-T-04: in High Contrast the selected Settings category and highlighted dropdown item drew window text on Highlight; text_on_subtle_selected now gives HighlightText there");
        let hc = FluentTheme::high_contrast(HighContrastColors::default());
        assert_eq!(hc.subtle_fill_secondary, HighContrastColors::default().highlight);
        assert_eq!(hc.text_on_subtle_selected(), HighContrastColors::default().highlight_text);
        let dark = FluentTheme::dark(AccentPalette::default());
        assert_eq!(dark.text_on_subtle_selected(), dark.text_primary);
    }
}
