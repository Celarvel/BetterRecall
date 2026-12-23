// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Catppuccin themes (Latte, Frappé, Macchiato, Mocha) mapped onto the Fluent token set.

use gpui::Hsla;

use super::tokens::{
    AccentPalette, FluentTheme, MIN_CONTRAST, contrast_ratio, danger_states, hex_argb, luminance, mix, text_on_fill, with_opacity,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Latte,
    Frappe,
    Macchiato,
    Mocha,
}

impl Flavor {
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

pub const ACCENT_NAMES: [&str; 14] = [
    "rosewater", "flamingo", "pink", "mauve", "red", "maroon", "peach", "yellow", "green", "teal", "sky",
    "sapphire", "blue", "lavender",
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

const RED: usize = 4;
const YELLOW: usize = 7;
const GREEN: usize = 8;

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

fn over(bg: Hsla, tint: Hsla) -> Hsla {
    mix(bg, Hsla { alpha: 1.0, ..tint }, tint.alpha)
}

fn readable_on(c: Hsla, surfaces: &[Hsla], away: Hsla) -> Hsla {
    let reads = |c: &Hsla| surfaces.iter().all(|bg| contrast_ratio(*bg, *c) >= MIN_CONTRAST);
    if reads(&c) {
        return c;
    }
    (1..20)
        .map(|i| mix(c, away, i as f32 * 0.05))
        .find(reads)
        .unwrap_or(away)
}

fn accent_state(acc: Hsla, text: Hsla, surfaces: &[Hsla], alpha: f32) -> Hsla {
    let see_through = with_opacity(acc, alpha);
    if surfaces.iter().all(|bg| contrast_ratio(over(*bg, see_through), text) >= MIN_CONTRAST) {
        return see_through;
    }
    let away = opaque(if luminance(text) > luminance(acc) { 0x000000 } else { 0xffffff });
    mix(acc, away, 1.0 - alpha)
}

pub fn accent_index(name: &str) -> usize {
    ACCENT_NAMES.iter().position(|n| *n == name).unwrap_or(3)
}

pub fn accent_color(flavor: Flavor, name: &str) -> Hsla {
    opaque(ACCENTS[accent_index(name)][flavor.column()])
}

impl FluentTheme {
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

        let on_status = if light { base } else { crust };
        let on_accent = text_on_fill(acc, on_status);
        let raised = if light { base } else { surface0 };

        t.text_primary = text;
        t.text_secondary = subtext1;
        t.text_tertiary = subtext0;
        t.text_disabled = overlay0;
        t.text_inverse = on_status;
        t.card_bg_default = if light { with_opacity(crust, 0.7) } else { with_opacity(surface0, 0.5) };
        let surfaces = [base, mantle, over(base, t.card_bg_default), over(mantle, t.card_bg_default), raised];
        let away = opaque(if light { 0x000000 } else { 0xffffff });
        let soft = |c| if light { mix(c, text, 0.15) } else { c };
        let readable = |c| readable_on(soft(c), &surfaces, away);
        t.accent_text_primary = readable(acc);
        t.accent_text_secondary = readable(acc);
        t.accent_text_tertiary = readable(acc);
        t.accent_text_disabled = overlay0;
        t.text_on_accent_primary = on_accent;
        t.text_on_accent_disabled = overlay1;
        t.text_on_accent_selected = away;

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
        t.accent_fill_secondary = accent_state(acc, on_accent, &surfaces, 0.9);
        t.accent_fill_tertiary = accent_state(acc, on_accent, &surfaces, 0.8);
        let pressed = surfaces.map(|bg| over(bg, t.accent_fill_tertiary));
        t.text_on_accent_secondary = (14..20)
            .map(|i| with_opacity(on_accent, i as f32 * 0.05))
            .find(|c| pressed.iter().all(|bg| contrast_ratio(*bg, over(*bg, *c)) >= MIN_CONTRAST))
            .unwrap_or(on_accent);
        t.accent_fill_disabled = with_opacity(overlay0, 0.5);
        t.accent_selected_text_bg = with_opacity(acc, 0.35);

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

        t.system_success = readable_on(green, &surfaces, away);
        t.system_caution = if light { mix(yellow, opaque(0x000000), 0.4) } else { yellow };
        t.system_critical = readable_on(soft(red), &surfaces, away);
        t.system_neutral = overlay1;
        t.system_attention = acc;
        let tint = if light { 0.14 } else { 0.18 };
        t.system_success_bg = with_opacity(green, tint);
        t.system_caution_bg = with_opacity(yellow, tint);
        t.system_critical_bg = with_opacity(red, tint);
        t.system_attention_bg = with_opacity(surface0, 0.5);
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
        t.caption_close_hover_fg = on_status;
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fluent::tokens::ThemeVariant;

    #[test]
    fn flavor_names_round_trip_with_the_contract() {
        let _why = br_testwhy::why!("documented: UI Catppuccin flavors and accents must match br_contracts UI_THEMES and CATPPUCCIN_ACCENTS setting lists (agents.md 3.10, 3.12)");
        for theme in br_contracts::settings::UI_THEMES {
            let is_cat = theme.starts_with("catppuccin-");
            assert_eq!(Flavor::from_setting(theme).is_some(), is_cat, "{theme}");
        }
        assert_eq!(br_contracts::settings::CATPPUCCIN_ACCENTS, ACCENT_NAMES.as_slice());
    }

    #[test]
    fn latte_is_light_and_unknown_accent_is_mauve() {
        let _why = br_testwhy::why!("documented: Catppuccin Latte is light and unknown ui.catppuccinAccent values fall back to default mauve (agents.md 3.10, 3.12)");
        let t = FluentTheme::catppuccin(Flavor::Latte, "nope");
        assert_eq!(t.variant, ThemeVariant::Light);
        assert_eq!(t.accent_fill_default, opaque(0x8839ef));
        assert_eq!(t.window_bg, opaque(0xe6e9ef));
    }

    #[test]
    fn latte_text_reads_on_cards_s20() {
        let _why = br_testwhy::why!("s20 light theme review: accent and error text fell to 4.3:1 on the darker Latte cards; Latte mixes 15 % text colour into them; the yellow warning text was 2.3:1 and is mixed with 40 % black");
        let t = FluentTheme::catppuccin(Flavor::Latte, "mauve");
        let card = mix(t.nav_content_bg, Hsla { alpha: 1.0, ..t.card_bg_default }, t.card_bg_default.alpha);
        for fg in [t.accent_text_primary, t.system_critical, t.system_caution, t.text_secondary] {
            let ratio = contrast_ratio(card, fg);
            assert!(ratio >= 4.5, "{ratio} for {fg:?}");
        }
    }

    #[test]
    fn latte_success_text_reads_on_cards_r14() {
        let _why = br_testwhy::why!("R14: green text on Catppuccin Latte (Reads images, saved password line) had the low contrast the yellow had; it is mixed with 40 % black too");
        use crate::fluent::tokens::{contrast_ratio, mix};
        let t = FluentTheme::catppuccin(Flavor::Latte, "mauve");
        let card = mix(t.nav_content_bg, Hsla { alpha: 1.0, ..t.card_bg_default }, t.card_bg_default.alpha);
        for bg in [t.nav_content_bg, card] {
            let ratio = contrast_ratio(bg, t.system_success);
            assert!(ratio >= 4.5, "{ratio} on {bg:?}");
        }
    }

    #[test]
    fn destructive_buttons_read_in_every_flavor() {
        let _why = br_testwhy::why!("V1 (c0585d6): destructive buttons had unreadable contrast; every Catppuccin flavor must keep WCAG contrast ratio >= 4.5");
        for flavor in [Flavor::Latte, Flavor::Frappe, Flavor::Macchiato, Flavor::Mocha] {
            let t = FluentTheme::catppuccin(flavor, "mauve");
            for fill in [t.danger_fill, t.danger_fill_hover, t.danger_fill_pressed] {
                let ratio = contrast_ratio(fill, t.text_on_danger);
                assert!(ratio >= 4.5, "{flavor:?}: {ratio}");
            }
        }
    }

    #[test]
    fn every_accent_reads_in_every_flavor_h3() {
        let _why = br_testwhy::why!("s21 H3: with 12 of 14 accents Latte buttons and links fell to 2.3-4.3:1, Latte success text to 2.6:1 and Frappe error text to 3.6:1; text colours are now picked and adjusted by contrast");
        let mut bad = Vec::new();
        for flavor in [Flavor::Latte, Flavor::Frappe, Flavor::Macchiato, Flavor::Mocha] {
            for accent in ACCENT_NAMES {
                let t = FluentTheme::catppuccin(flavor, accent);
                let page = [t.nav_content_bg, t.window_bg, over(t.nav_content_bg, t.card_bg_default), over(t.window_bg, t.card_bg_default)];
                let mut check = |what: &str, bg: Hsla, fg: Hsla| {
                    let ratio = contrast_ratio(bg, fg);
                    if ratio < 4.5 {
                        bad.push(format!("{flavor:?} {accent} {what} {ratio:.2}"));
                    }
                };
                check("on accent", t.accent_fill_default, t.text_on_accent_primary);
                check("selected search text", over(t.nav_content_bg, t.accent_selected_text_bg), t.text_on_accent_selected);
                for bg in page {
                    check("accent text", bg, t.accent_text_primary);
                }
                for bg in page.into_iter().chain([t.solid_bg_tertiary]) {
                    check("error text", bg, t.system_critical);
                    check("success text", bg, t.system_success);
                    check("warning text", bg, t.system_caution);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn dialogs_and_button_states_read_w2() {
        let _why = br_testwhy::why!("0.8.0 Contrast: Frappe links on dialogs and Latte text on hovered and pressed accent buttons were under 4.5:1; accent text also counts the dialog surface and the button states keep their text readable");
        let mut bad = Vec::new();
        for flavor in [Flavor::Latte, Flavor::Frappe, Flavor::Macchiato, Flavor::Mocha] {
            for accent in ACCENT_NAMES {
                let t = FluentTheme::catppuccin(flavor, accent);
                let mut check = |what: &str, bg: Hsla, fg: Hsla| {
                    let ratio = contrast_ratio(bg, over(bg, fg));
                    if ratio < 4.5 {
                        bad.push(format!("{flavor:?} {accent} {what} {ratio:.2}"));
                    }
                };
                check("dialog link", t.solid_bg_tertiary, t.accent_text_primary);
                for bg in [t.nav_content_bg, t.window_bg, t.solid_bg_tertiary] {
                    check("hovered", over(bg, t.accent_fill_secondary), t.text_on_accent_primary);
                    check("pressed", over(bg, t.accent_fill_tertiary), t.text_on_accent_secondary);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn readable_colours_stay_as_they_were_h3() {
        let _why = br_testwhy::why!("s21 H3: only colours below 4.5:1 were changed; the default Latte mauve and the dark flavours keep their Catppuccin colours");
        let latte = FluentTheme::catppuccin(Flavor::Latte, "mauve");
        assert_eq!(latte.text_on_accent_primary, opaque(0xeff1f5));
        assert_eq!(latte.accent_text_primary, mix(opaque(0x8839ef), opaque(0x4c4f69), 0.15));
        assert_eq!(latte.system_critical, mix(opaque(0xd20f39), opaque(0x4c4f69), 0.15));
        for flavor in [Flavor::Frappe, Flavor::Macchiato, Flavor::Mocha] {
            for accent in ACCENT_NAMES {
                let t = FluentTheme::catppuccin(flavor, accent);
                assert_eq!(t.text_on_accent_primary, opaque(NEUTRALS.crust[flavor.column()]), "{flavor:?} {accent}");
                if contrast_ratio(t.solid_bg_tertiary, accent_color(flavor, accent)) >= MIN_CONTRAST {
                    assert_eq!(t.accent_text_primary, accent_color(flavor, accent), "{flavor:?} {accent}");
                }
                assert_eq!(t.system_success, accent_color(flavor, "green"));
                if flavor != Flavor::Frappe {
                    assert_eq!(t.system_critical, accent_color(flavor, "red"));
                }
            }
        }
    }
}
