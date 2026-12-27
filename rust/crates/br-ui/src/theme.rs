// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use gpui::{App, ColorExt as _, Global, SharedString, px};
use gpui_component::{Theme, ThemeMode};
use native_theme::SystemTheme;
use native_theme::theme::ColorMode;

use crate::fluent::catppuccin::Flavor;
use crate::fluent::tokens::{FluentTheme, HighContrastColors, luminance};
use crate::fluent::typography::FONT_TEXT;

#[derive(Debug, Clone)]
pub struct NativeThemeInfo {
    pub is_dark: bool,
    pub high_contrast: bool,
    pub label: Option<&'static str>,
}

impl Global for NativeThemeInfo {}

#[derive(Debug, Clone, Default)]
struct ThemeChoice {
    mode: String,
    accent: String,
}

impl Global for ThemeChoice {}

pub fn apply_system_theme(cx: &mut App) {
    let (is_dark, high_contrast, mono_family) = match SystemTheme::from_system() {
        Ok(sys) => {
            let is_dark = sys.mode == ColorMode::Dark;
            let high_contrast = sys.accessibility.high_contrast;
            let resolved = sys.pick(sys.mode);
            let mono = if resolved.defaults.mono_font.family.is_empty() {
                "Cascadia Mono".into()
            } else {
                resolved.defaults.mono_font.family.to_string().into()
            };
            (is_dark, high_contrast, mono)
        }
        Err(_) => (true, false, SharedString::new_static("Cascadia Mono")),
    };

    apply_fluent_mode(is_dark, high_contrast, mono_family, cx);
}

pub fn apply_theme_setting(mode: &str, accent: &str, cx: &mut App) {
    cx.set_global(ThemeChoice {
        mode: mode.to_string(),
        accent: accent.to_string(),
    });
    apply_choice(mode, accent, cx);
}

fn apply_choice(mode: &str, accent: &str, cx: &mut App) {
    let mono = || SharedString::new_static("Cascadia Mono");
    if system_high_contrast() {
        apply_high_contrast(mono(), cx);
        return;
    }
    if let Some(flavor) = Flavor::from_setting(mode) {
        let fluent = FluentTheme::catppuccin(flavor, accent);
        install_fluent(fluent, !flavor.is_light(), false, Some(flavor.label()), mono(), cx);
        return;
    }
    match mode {
        "light" => apply_fluent_mode(false, false, mono(), cx),
        "dark" => apply_fluent_mode(true, false, mono(), cx),
        "high-contrast" => apply_high_contrast(mono(), cx),
        _ => apply_system_theme(cx),
    }
}

fn system_high_contrast() -> bool {
    SystemTheme::from_system().is_ok_and(|sys| sys.accessibility.high_contrast)
}

fn high_contrast_is_dark(colors: &HighContrastColors) -> bool {
    luminance(colors.window) < 0.5
}

fn apply_high_contrast(mono_family: SharedString, cx: &mut App) {
    let colors = if system_high_contrast() {
        HighContrastColors::from_system()
    } else {
        HighContrastColors::default()
    };
    let is_dark = high_contrast_is_dark(&colors);
    let fluent = FluentTheme::high_contrast(colors);
    install_fluent(fluent, is_dark, true, None, mono_family, cx);
}

pub fn apply_fluent_mode(
    is_dark: bool,
    high_contrast: bool,
    mono_family: SharedString,
    cx: &mut App,
) {
    let fluent = FluentTheme::from_flags(is_dark, high_contrast);
    install_fluent(fluent, is_dark, high_contrast, None, mono_family, cx);
}

fn install_fluent(
    fluent: FluentTheme,
    is_dark: bool,
    high_contrast: bool,
    label: Option<&'static str>,
    mono_family: SharedString,
    cx: &mut App,
) {
    let font_family: SharedString = SharedString::new_static(FONT_TEXT);

    let target_mode = if is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };

    Theme::change(target_mode, None, cx);

    Theme::update(cx, |theme| {
        theme.font_family = font_family.clone();
        theme.mono_font_family = mono_family;
        theme.font_size = px(14.0);
        theme.radius = px(4.0);
        theme.radius_lg = px(8.0);

        let c = &mut theme.colors;
        c.background = fluent.window_bg;
        c.foreground = fluent.text_primary;
        c.border = fluent.card_stroke_default;
        c.input = fluent.control_stroke_default;
        c.ring = fluent.focus_stroke_outer;
        c.caret = fluent.text_primary;
        c.selection = fluent.accent_selected_text_bg;

        c.scrollbar = gpui::transparent_black();
        c.scrollbar_thumb = fluent.accent_fill_default;
        c.scrollbar_thumb_hover = fluent.accent_fill_default;

        c.primary = fluent.accent_fill_default;
        c.primary_foreground = fluent.text_on_accent_primary;
        c.primary_hover = fluent.accent_fill_secondary;
        c.primary_active = fluent.accent_fill_tertiary;

        c.button_primary = fluent.accent_fill_default;
        c.button_primary_foreground = fluent.text_on_accent_primary;
        c.button_primary_hover = fluent.accent_fill_secondary;
        c.button_primary_active = fluent.accent_fill_tertiary;

        c.accent = fluent.subtle_fill_secondary;
        c.accent_foreground = fluent.text_on_subtle_selected();

        c.secondary = fluent.control_fill_default;
        c.secondary_foreground = fluent.text_primary;
        c.secondary_hover = fluent.control_fill_secondary;
        c.secondary_active = fluent.control_fill_tertiary;

        c.button = fluent.control_fill_default;
        c.button_foreground = fluent.text_primary;
        c.button_hover = fluent.control_fill_secondary;
        c.button_active = fluent.control_fill_tertiary;
        c.button_secondary = fluent.control_fill_default;
        c.button_secondary_foreground = fluent.text_primary;
        c.button_secondary_hover = fluent.control_fill_secondary;
        c.button_secondary_active = fluent.control_fill_tertiary;

        c.muted = fluent.solid_bg_secondary;
        c.muted_foreground = fluent.text_secondary;

        c.table_head = fluent.solid_bg_secondary;
        c.table_head_foreground = fluent.text_primary;

        c.group_box = fluent.card_bg_default;
        c.group_box_foreground = fluent.text_primary;
        c.popover = fluent.solid_bg_tertiary;
        c.popover_foreground = fluent.text_primary;
        c.accordion = fluent.card_bg_default;

        c.sidebar = fluent.window_bg;
        c.sidebar_foreground = fluent.text_primary;
        c.sidebar_border = fluent.card_stroke_default;
        c.sidebar_accent = fluent.subtle_fill_secondary;
        c.sidebar_accent_foreground = fluent.text_on_subtle_selected();
        c.sidebar_primary = fluent.accent_fill_default;
        c.sidebar_primary_foreground = fluent.text_on_accent_primary;

        c.title_bar = fluent.window_bg;
        c.title_bar_border = fluent.control_fill_transparent;

        c.list = fluent.solid_bg_tertiary;
        c.list_hover = fluent.subtle_fill_secondary;
        c.list_active = fluent.subtle_fill_secondary;
        c.list_active_border = fluent.accent_fill_default;

        c.slider_bar = fluent.accent_fill_default;
        c.slider_thumb = fluent.text_on_accent_primary;
        c.progress_bar = fluent.accent_fill_default;
        c.switch = fluent.toggle_fill_off;
        c.switch_thumb = fluent.toggle_knob_off;

        c.danger = fluent.system_critical;
        c.danger_foreground = fluent.text_inverse;
        c.danger_hover = fluent.system_critical.opacity(0.9);
        c.danger_active = fluent.system_critical.opacity(0.8);
        c.button_danger = fluent.danger_fill;
        c.button_danger_foreground = fluent.text_on_danger;
        c.button_danger_hover = fluent.danger_fill_hover;
        c.button_danger_active = fluent.danger_fill_pressed;

        c.warning = fluent.system_caution;
        c.warning_foreground = fluent.text_inverse;
        c.warning_hover = fluent.system_caution.opacity(0.9);
        c.warning_active = fluent.system_caution.opacity(0.8);
        c.button_warning = fluent.system_caution;
        c.button_warning_foreground = fluent.text_inverse;
        c.button_warning_hover = c.warning_hover;
        c.button_warning_active = c.warning_active;

        c.success = fluent.system_success;
        c.success_foreground = fluent.text_inverse;
        c.success_hover = fluent.system_success.opacity(0.9);
        c.success_active = fluent.system_success.opacity(0.8);
        c.button_success = fluent.system_success;
        c.button_success_foreground = fluent.text_inverse;
        c.button_success_hover = c.success_hover;
        c.button_success_active = c.success_active;

        c.info = fluent.system_attention;
        c.info_foreground = fluent.text_on_accent_primary;
        c.info_hover = fluent.accent_fill_secondary;
        c.info_active = fluent.accent_fill_tertiary;
        c.button_info = fluent.system_attention;
        c.button_info_foreground = fluent.text_on_accent_primary;
        c.button_info_hover = c.info_hover;
        c.button_info_active = c.info_active;

        c.link = fluent.accent_text_primary;
        c.link_hover = fluent.accent_text_secondary;
        c.link_active = fluent.accent_text_tertiary;
    });

    cx.set_global(fluent);
    cx.set_global(NativeThemeInfo {
        is_dark,
        high_contrast,
        label,
    });
    crate::platform::set_dark_frame_all(is_dark);
}

pub(crate) fn app_is_dark(cx: &App) -> bool {
    cx.try_global::<NativeThemeInfo>().is_some_and(|t| t.is_dark)
}

pub fn follow_app_theme(window: &mut gpui::Window, cx: &mut App) {
    if let Some(hwnd) = crate::platform::hwnd_from_window(window) {
        crate::platform::set_dark_frame(hwnd, app_is_dark(cx));
    }
    window
        .observe_window_appearance(|window, cx| {
            let Some(hwnd) = crate::platform::hwnd_from_window(window) else {
                return;
            };
            let hwnd_raw = hwnd.0 as isize;
            cx.spawn(async move |cx| {
                cx.update(|cx| {
                    let hwnd = windows::Win32::Foundation::HWND(hwnd_raw as *mut std::ffi::c_void);
                    crate::platform::set_dark_frame(hwnd, app_is_dark(cx));
                });
            })
            .detach();
        })
        .detach();
}

struct ThemeWatcherGuard(#[allow(dead_code)] native_theme::watch::ThemeSubscription);

impl Global for ThemeWatcherGuard {}

pub fn start_theme_watcher(cx: &mut App) {
    let (tx, rx) = async_channel::bounded::<()>(4);
    let sub = match native_theme::watch::on_theme_change(move |_event| {
        let _ = tx.try_send(());
    }) {
        Ok(sub) => sub,
        Err(err) => {
            eprintln!("br-ui: theme watcher failed to start: {err}");
            return;
        }
    };

    cx.set_global(ThemeWatcherGuard(sub));
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.update(|cx| {
                native_theme::detect::invalidate_caches();
                let choice = cx.try_global::<ThemeChoice>().cloned().unwrap_or_default();
                apply_choice(&choice.mode, &choice.accent, cx);
                crate::motion::refresh_from_system(cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_high_contrast_scheme_is_not_dark_s19_a09() {
        let _why = br_testwhy::why!("S19-A-09: app High contrast with Windows Desert got a dark frame (is_dark hard true); is_dark now follows the HC window colour");
        assert!(high_contrast_is_dark(&HighContrastColors::default()));
        let desert = HighContrastColors {
            window: gpui::hsla(0.0, 0.0, 1.0, 1.0),
            ..HighContrastColors::default()
        };
        assert!(!high_contrast_is_dark(&desert));
    }
}
