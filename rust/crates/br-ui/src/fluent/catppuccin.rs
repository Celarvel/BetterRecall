// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Catppuccin themes (Latte, Frappé, Macchiato, Mocha) mapped onto the Fluent token set.
//! Palette values from catppuccin/palette v1. Flat colors: the windows paint `mantle` instead of
//! letting Mica show through, the content layer is `base`, cards and controls sit on `surface*`.

use gpui::Hsla;

use super::tokens::{AccentPalette, FluentTheme, danger_states, hex_argb, with_opacity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Latte,
    Frappe,
    Macchiato,
    Mocha,
}

impl Flavor {
    /// `ui.theme` value (`catppuccin-mocha`) to a flavor; anything else is not a Catppuccin theme.
    pub fn from_setting(theme: &str) -> Option<Self> {
        match theme {
            "catppuccin-latte" => Some(Self::Latte),
            "catppuccin-frappe" => Some(Self::Frappe),
            "catppuccin-macchiato" => Some(Self::Macchiato),
            "catppuccin-mocha" => Some(Self::Mocha),
            _ => None,
        }
    }

    pub fn is_light(self) -> bool {
        self == Self::Latte
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Latte => "Catppuccin Latte",
            Self::Frappe => "Catppuccin Frapp\u{e9}",
            Self::Macchiato => "Catppuccin Macchiato",
            Self::Mocha => "Catppuccin Mocha",
        }
    }

    fn column(self) -> usize {
        match self {
            Self::Latte => 0,
            Self::Frappe => 1,
            Self::Macchiato => 2,
            Self::Mocha => 3,
        }
    }
}

/// Accent names in palette order; index into `ACCENTS`.
pub const ACCENT_NAMES: [&str; 14] = [
    "rosewater", "flamingo", "pink", "mauve", "red", "maroon", "peach", "yellow", "green", "teal", "sky",
    "sapphire", "blue", "lavender",
];

/// Accent colors, `[latte, frappe, macchiato, mocha]` per accent, same order as `ACCENT_NAMES`.
const ACCENTS: [[u32; 4]; 14] = [
    [0xdc8a78, 0xf2d5cf, 0xf4dbd6, 0xf5e0dc], // rosewater
    [0xdd7878, 0xeebebe, 0xf0c6c6, 0xf2cdcd], // flamingo
    [0xea76cb, 0xf4b8e4, 0xf5bde6, 0xf5c2e7], // pink
    [0x8839ef, 0xca9ee6, 0xc6a0f6, 0xcba6f7], // mauve
    [0xd20f39, 0xe78284, 0xed8796, 0xf38ba8], // red
    [0xe64553, 0xea999c, 0xee99a0, 0xeba0ac], // maroon
    [0xfe640b, 0xef9f76, 0xf5a97f, 0xfab387], // peach
    [0xdf8e1d, 0xe5c890, 0xeed49f, 0xf9e2af], // yellow
    [0x40a02b, 0xa6d189, 0xa6da95, 0xa6e3a1], // green
    [0x179299, 0x81c8be, 0x8bd5ca, 0x94e2d5], // teal
    [0x04a5e5, 0x99d1db, 0x91d7e3, 0x89dceb], // sky
    [0x209fb5, 0x85c1dc, 0x7dc4e4, 0x74c7ec], // sapphire
    [0x1e66f5, 0x8caaee, 0x8aadf4, 0x89b4fa], // blue
    [0x7287fd, 0xbabbf1, 0xb7bdf8, 0xb4befe], // lavender
];

const RED: usize = 4;
const YELLOW: usize = 7;
const GREEN: usize = 8;

/// Neutral colors, `[latte, frappe, macchiato, mocha]`.
struct Neutrals {
    text: [u32; 4],
    subtext1: [u32; 4],
    subtext0: [u32; 4],
    overlay2: [u32; 4],
    overlay1: [u32; 4],
    overlay0: [u32; 4],
    surface2: [u32; 4],
    surface1: [u32; 4],
    surface0: [u32; 4],
    base: [u32; 4],
    mantle: [u32; 4],
    crust: [u32; 4],
}

const NEUTRALS: Neutrals = Neutrals {
    text: [0x4c4f69, 0xc6d0f5, 0xcad3f5, 0xcdd6f4],
    subtext1: [0x5c5f77, 0xb5bfe2, 0xb8c0e0, 0xbac2de],
    subtext0: [0x6c6f85, 0xa5adce, 0xa5adcb, 0xa6adc8],
    overlay2: [0x7c7f93, 0x949cbb, 0x939ab7, 0x9399b2],
    overlay1: [0x8c8fa1, 0x838ba7, 0x8087a2, 0x7f849c],
    overlay0: [0x9ca0b0, 0x737994, 0x6e738d, 0x6c7086],
    surface2: [0xacb0be, 0x626880, 0x5b6078, 0x585b70],
    surface1: [0xbcc0cc, 0x51576d, 0x494d64, 0x45475a],
    surface0: [0xccd0da, 0x414559, 0x363a4f, 0x313244],
    base: [0xeff1f5, 0x303446, 0x24273a, 0x1e1e2e],
    mantle: [0xe6e9ef, 0x292c3c, 0x1e2030, 0x181825],
    crust: [0xdce0e8, 0x232634, 0x181926, 0x11111b],
};

fn opaque(rgb: u32) -> Hsla {
    hex_argb(0xFF00_0000 | rgb)
}

/// Accent name to its palette index; unknown names fall back to mauve (the default).
pub fn accent_index(name: &str) -> usize {
    ACCENT_NAMES.iter().position(|n| *n == name).unwrap_or(3)
}

/// The accent color of `name` in `flavor`, opaque.
pub fn accent_color(flavor: Flavor, name: &str) -> Hsla {
    opaque(ACCENTS[accent_index(name)][flavor.column()])
}

impl FluentTheme {
    /// Catppuccin `flavor` with the user's `accent` (one of `ACCENT_NAMES`), on the Fluent token set.
    /// Starts from the WinUI Light (Latte) or Dark (others) palette for the derived alpha tokens, then sets
    /// every color a Catppuccin port is expected to own.
    pub fn catppuccin(flavor: Flavor, accent: &str) -> Self {
        let col = flavor.column();
        let n = |c: [u32; 4]| opaque(c[col]);
        let text = n(NEUTRALS.text);
        let subtext1 = n(NEUTRALS.subtext1);
        let subtext0 = n(NEUTRALS.subtext0);
        let overlay2 = n(NEUTRALS.overlay2);
        let overlay1 = n(NEUTRALS.overlay1);
        let overlay0 = n(NEUTRALS.overlay0);
        let surface2 = n(NEUTRALS.surface2);
        let surface1 = n(NEUTRALS.surface1);
        let surface0 = n(NEUTRALS.surface0);
        let base = n(NEUTRALS.base);
        let mantle = n(NEUTRALS.mantle);
        let crust = n(NEUTRALS.crust);

        let acc = accent_color(flavor, accent);
        let red = opaque(ACCENTS[RED][col]);
        let yellow = opaque(ACCENTS[YELLOW][col]);
        let green = opaque(ACCENTS[GREEN][col]);

        // Every step of the accent ramp is the Catppuccin accent itself: WinUI picks a lighter step in dark mode
        // and a darker one in light mode, Catppuccin already tunes each flavor's accent for its background.
        let palette = AccentPalette {
            light3: acc,
            light2: acc,
            light1: acc,
            base: acc,
            dark1: acc,
            dark2: acc,
            dark3: acc,
        };
        let light = flavor.is_light();
        let mut t = if light { Self::light(palette) } else { Self::dark(palette) };
        t.flat = true;

        // Text on an accent or a status color: Catppuccin uses the background color (crust on pastel accents,
        // base on Latte's saturated ones).
        let on_accent = if light { base } else { crust };
        // Raised surfaces: lighter than base in the dark flavors, but Latte has nothing lighter than base,
        // so its cards and flyouts stay base and are told apart by their strokes.
        let raised = if light { base } else { surface0 };

        t.text_primary = text;
        t.text_secondary = subtext1;
        t.text_tertiary = subtext0;
        t.text_disabled = overlay0;
        t.text_inverse = on_accent;
        t.accent_text_primary = acc;
        t.accent_text_secondary = acc;
        t.accent_text_tertiary = acc;
        t.accent_text_disabled = overlay0;
        t.text_on_accent_primary = on_accent;
        t.text_on_accent_secondary = with_opacity(on_accent, 0.7);
        t.text_on_accent_disabled = overlay1;
        t.text_on_accent_selected = on_accent;

        t.control_fill_default = with_opacity(surface0, if light { 0.55 } else { 0.7 });
        t.control_fill_secondary = surface1;
        t.control_fill_tertiary = with_opacity(surface0, 0.45);
        t.control_fill_disabled = with_opacity(surface0, 0.35);
        t.control_fill_input_active = if light { base } else { mantle };
        t.control_strong_fill_default = overlay1;
        t.control_strong_fill_disabled = with_opacity(overlay0, 0.5);
        t.control_alt_fill_secondary = with_opacity(crust, 0.4);

        t.subtle_fill_secondary = with_opacity(surface0, 0.7);
        t.subtle_fill_tertiary = with_opacity(surface0, 0.45);

        t.accent_fill_default = acc;
        t.accent_fill_secondary = with_opacity(acc, 0.9);
        t.accent_fill_tertiary = with_opacity(acc, 0.8);
        t.accent_fill_disabled = with_opacity(overlay0, 0.5);
        t.accent_selected_text_bg = with_opacity(acc, 0.35);

        t.card_bg_default = if light { with_opacity(crust, 0.35) } else { with_opacity(surface0, 0.5) };
        t.layer_fill_default = base;
        t.solid_bg_base = base;
        t.solid_bg_secondary = mantle;
        t.solid_bg_tertiary = raised;
        t.solid_bg_quarternary = if light { mantle } else { surface1 };
        t.acrylic_in_app_fill_default = raised;
        t.smoke_fill_default = with_opacity(crust, 0.6);
        t.window_bg = mantle;

        let stroke = with_opacity(surface1, if light { 0.9 } else { 0.7 });
        t.control_stroke_default = stroke;
        t.card_stroke_default = stroke;
        t.surface_stroke_default = surface2;
        t.surface_stroke_flyout = surface1;
        t.divider_stroke_default = stroke;
        t.control_strong_stroke_default = overlay1;
        t.control_elevation_top = stroke;
        t.control_elevation_bottom = with_opacity(surface2, 0.8);
        t.text_control_border_default = stroke;
        t.text_control_border_bottom_rest = overlay1;
        t.text_control_border_bottom_focused = acc;

        t.focus_stroke_outer = text;
        t.focus_stroke_inner = crust;

        t.system_success = green;
        t.system_caution = yellow;
        t.system_critical = red;
        t.system_neutral = overlay1;
        t.system_attention = acc;
        let tint = if light { 0.14 } else { 0.18 };
        t.system_success_bg = with_opacity(green, tint);
        t.system_caution_bg = with_opacity(yellow, tint);
        t.system_critical_bg = with_opacity(red, tint);
        t.system_attention_bg = with_opacity(surface0, 0.5);
        // Destructive button: the flavor's red with the label color that reads on it (black on the
        // pastel reds, white on Latte's), same rule as the Windows themes.
        (t.danger_fill, t.danger_fill_hover, t.danger_fill_pressed, t.text_on_danger) = danger_states(red);

        t.nav_content_bg = base;
        t.nav_content_border = stroke;
        t.nav_pane_overlay_bg = mantle;
        t.nav_item_hover_bg = t.subtle_fill_secondary;
        t.nav_item_pressed_bg = t.subtle_fill_tertiary;
        t.nav_item_selected_bg = t.subtle_fill_secondary;
        t.nav_item_selected_fg = text;
        t.nav_selection_indicator = acc;

        t.toggle_fill_off = with_opacity(surface0, 0.4);
        t.toggle_fill_off_hover = with_opacity(surface0, 0.7);
        t.toggle_fill_off_pressed = surface1;
        t.toggle_stroke_off = overlay1;
        t.toggle_stroke_off_hover = overlay2;
        t.toggle_stroke_off_disabled = overlay0;
        t.toggle_knob_off = subtext0;
        t.toggle_knob_off_hover = subtext1;
        t.toggle_knob_off_disabled = overlay0;
        t.toggle_fill_on = acc;
        t.toggle_fill_on_hover = t.accent_fill_secondary;
        t.toggle_fill_on_pressed = t.accent_fill_tertiary;
        t.toggle_fill_on_disabled = t.accent_fill_disabled;
        t.toggle_knob_on = on_accent;
        t.toggle_knob_on_hover = on_accent;
        t.toggle_knob_on_disabled = overlay1;

        t.caption_fg = text;
        t.caption_inactive_fg = overlay1;
        t.caption_hover_bg = surface0;
        t.caption_pressed_bg = surface1;
        t.caption_close_hover_bg = red;
        t.caption_close_pressed_bg = with_opacity(red, 0.9);
        t.caption_close_hover_fg = on_accent;
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fluent::tokens::ThemeVariant;

    #[test]
    fn flavor_names_round_trip_with_the_contract() {
        for theme in br_contracts::settings::UI_THEMES {
            let is_cat = theme.starts_with("catppuccin-");
            assert_eq!(Flavor::from_setting(theme).is_some(), is_cat, "{theme}");
        }
        assert_eq!(br_contracts::settings::CATPPUCCIN_ACCENTS, ACCENT_NAMES.as_slice());
    }

    #[test]
    fn mocha_mauve_uses_the_palette() {
        let t = FluentTheme::catppuccin(Flavor::Mocha, "mauve");
        assert_eq!(t.variant, ThemeVariant::Dark);
        assert!(t.flat);
        assert_eq!(t.window_bg, opaque(0x181825));
        assert_eq!(t.layer_fill_default, opaque(0x1e1e2e));
        assert_eq!(t.text_primary, opaque(0xcdd6f4));
        assert_eq!(t.accent_fill_default, opaque(0xcba6f7));
        assert_eq!(t.text_on_accent_primary, opaque(0x11111b));
    }

    #[test]
    fn latte_is_light_and_unknown_accent_is_mauve() {
        let t = FluentTheme::catppuccin(Flavor::Latte, "nope");
        assert_eq!(t.variant, ThemeVariant::Light);
        assert_eq!(t.accent_fill_default, opaque(0x8839ef));
        assert_eq!(t.window_bg, opaque(0xe6e9ef));
    }

    #[test]
    fn destructive_buttons_read_in_every_flavor() {
        use crate::fluent::tokens::contrast_ratio;
        for flavor in [Flavor::Latte, Flavor::Frappe, Flavor::Macchiato, Flavor::Mocha] {
            let t = FluentTheme::catppuccin(flavor, "mauve");
            for fill in [t.danger_fill, t.danger_fill_hover, t.danger_fill_pressed] {
                let ratio = contrast_ratio(fill, t.text_on_danger);
                assert!(ratio >= 4.5, "{flavor:?}: {ratio}");
            }
        }
    }

    #[test]
    fn windows_themes_are_not_flat() {
        assert!(!FluentTheme::from_flags(true, false).flat);
        assert!(!FluentTheme::from_flags(false, false).flat);
    }
}
