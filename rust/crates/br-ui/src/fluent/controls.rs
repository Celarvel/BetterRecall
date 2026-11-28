// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 / Fluent Design controls with exact metrics, states (rest, pointer over,
//! pressed, disabled, keyboard focus with two-ring focus visual), and motion.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    ColorExt as _,
    Animation, AnimationExt as _, AnyElement, App, BoxShadow, ClickEvent, Div, ElementId, Entity,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, PathBuilder, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div,
    ease_out_quint, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::select::{Select, SelectDelegate, SelectState};
use gpui_component::{h_flex, v_flex};

use crate::motion;

use super::icons::{
    CHECKMARK_GLYPH, CHEVRON_DOWN, DISMISS, ERROR_GLYPH, EXCLAMATION_GLYPH, INFO_GLYPH, glyph_icon,
};
use super::tokens::{FluentTheme, ThemeVariant, hex_argb};
use super::typography::{
    FONT_TEXT, TypeStyle, apply_type_style, body, body_strong, caption, subtitle,
};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// WinUI 3 two-ring keyboard focus visual (`FocusVisualPrimaryThickness=2`, `SecondaryThickness=1`).
pub fn focus_visual_shadows(t: &FluentTheme) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: t.focus_stroke_outer.into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(3.0),
            inset: false,
        },
        BoxShadow {
            color: t.focus_stroke_inner.into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(1.0),
            inset: false,
        },
    ]
}

// ---------------- Card ----------------

/// WinUI 3 `CardStyle` surface (`CardBackgroundFillColorDefault`, `1px` `CardStrokeColorDefault`,
/// `OverlayCornerRadius = 8px`, default padding `16px`).
pub fn fluent_card(t: &FluentTheme) -> Div {
    div()
        .bg(t.card_bg_default)
        .border_1()
        .border_color(t.card_stroke_default)
        .rounded(px(8.0))
        .p(px(16.0))
}

// ---------------- Keycap ----------------

/// WinUI 3 `KeyChipStyle` from `App.xaml`:
/// `ControlFillColorDefault`, `ControlStrokeColorDefault`, `BorderThickness="1,1,1,2"`,
/// `CornerRadius="4"`, `Padding="8,2,8,3"`, `CaptionTextBlockStyle` (12/16).
pub fn fluent_keycap(label: impl Into<SharedString>, t: &FluentTheme) -> Div {
    div()
        .bg(t.control_fill_default)
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_b_2()
        .border_color(t.control_stroke_default)
        .rounded(px(4.0))
        .pl(px(8.0))
        .pr(px(8.0))
        .pt(px(2.0))
        .pb(px(3.0))
        .flex()
        .items_center()
        .justify_center()
        .child(caption(label).text_color(t.text_primary))
}

// ---------------- Button ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluentButtonKind {
    Standard,
    Accent,
    Subtle,
    Danger,
}

#[derive(IntoElement)]
pub struct FluentButton {
    id: ElementId,
    kind: FluentButtonKind,
    label: Option<SharedString>,
    child: Option<AnyElement>,
    disabled: bool,
    min_width: Option<Pixels>,
    min_height: Option<Pixels>,
    width: Option<Pixels>,
    height: Option<Pixels>,
    padding: Option<(Pixels, Pixels, Pixels, Pixels)>, // top, right, bottom, left
    on_click: Option<ClickHandler>,
}

impl FluentButton {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            kind: FluentButtonKind::Standard,
            label: None,
            child: None,
            disabled: false,
            min_width: None,
            min_height: Some(px(32.0)),
            width: None,
            height: None,
            padding: None,
            on_click: None,
        }
    }

    pub fn accent(mut self) -> Self {
        self.kind = FluentButtonKind::Accent;
        self
    }

    pub fn subtle(mut self) -> Self {
        self.kind = FluentButtonKind::Subtle;
        self
    }

    pub fn danger(mut self) -> Self {
        self.kind = FluentButtonKind::Danger;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn content(mut self, child: impl IntoElement) -> Self {
        self.child = Some(child.into_any_element());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn min_w(mut self, w: Pixels) -> Self {
        self.min_width = Some(w);
        self
    }

    pub fn size(mut self, w: Pixels, h: Pixels) -> Self {
        self.width = Some(w);
        self.height = Some(h);
        self.min_height = None;
        self
    }

    pub fn padding(mut self, top: Pixels, right: Pixels, bottom: Pixels, left: Pixels) -> Self {
        self.padding = Some((top, right, bottom, left));
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = window
            .use_keyed_state(gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-btn-focus".into()), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();

        let (bg, bg_hover, bg_active, bg_dis, fg, fg_hover, fg_active, fg_dis, bd, bd_hover, bd_active, bd_dis) =
            match self.kind {
                FluentButtonKind::Standard => (
                    t.control_fill_default,
                    t.control_fill_secondary,
                    t.control_fill_tertiary,
                    t.control_fill_disabled,
                    t.text_primary,
                    if t.is_high_contrast() {
                        t.text_on_accent_primary
                    } else {
                        t.text_primary
                    },
                    if t.is_high_contrast() {
                        t.text_on_accent_primary
                    } else {
                        t.text_secondary
                    },
                    t.text_disabled,
                    t.control_elevation_bottom,
                    t.control_elevation_top,
                    t.control_stroke_default,
                    t.control_stroke_default,
                ),
                FluentButtonKind::Accent => (
                    t.accent_fill_default,
                    t.accent_fill_secondary,
                    t.accent_fill_tertiary,
                    t.accent_fill_disabled,
                    t.text_on_accent_primary,
                    t.text_on_accent_primary,
                    t.text_on_accent_secondary,
                    t.text_on_accent_disabled,
                    t.accent_elevation_bottom,
                    t.accent_elevation_top,
                    t.control_fill_transparent,
                    t.control_fill_transparent,
                ),
                FluentButtonKind::Subtle => (
                    t.subtle_button_bg,
                    t.subtle_fill_secondary,
                    t.subtle_fill_tertiary,
                    t.subtle_fill_disabled,
                    t.text_primary,
                    if t.is_high_contrast() {
                        t.text_on_accent_primary
                    } else {
                        t.text_primary
                    },
                    if t.is_high_contrast() {
                        t.text_on_accent_primary
                    } else {
                        t.text_secondary
                    },
                    t.text_disabled,
                    t.subtle_button_border,
                    t.subtle_button_border,
                    t.subtle_button_border,
                    t.subtle_button_border,
                ),
                FluentButtonKind::Danger => (
                    t.system_critical,
                    t.system_critical.opacity(0.9),
                    t.system_critical.opacity(0.8),
                    t.accent_fill_disabled,
                    t.text_on_accent_primary,
                    t.text_on_accent_primary,
                    t.text_on_accent_secondary,
                    t.text_on_accent_disabled,
                    t.system_critical,
                    t.system_critical,
                    t.control_fill_transparent,
                    t.control_fill_transparent,
                ),
            };

        // WinUI ButtonPadding = 11,5,11,6
        let (pt, pr, pb, pl) = self
            .padding
            .unwrap_or((px(5.0), px(11.0), px(6.0), px(11.0)));

        let disabled = self.disabled;
        let on_click_key = self.on_click.clone();
        let on_click_mouse = self.on_click;
        let shadows = focus_visual_shadows(&t);
        let reduced = motion::is_reduced(cx);

        let mut base = div()
            .id(self.id)
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .border_1()
            .pt(pt)
            .pr(pr)
            .pb(pb)
            .pl(pl)
            .when_some(self.min_width, |d, w| d.min_w(w))
            .when_some(self.min_height, |d, h| d.min_h(h))
            .when_some(self.width, |d, w| d.w(w))
            .when_some(self.height, |d, h| d.h(h))
            .bg(if disabled { bg_dis } else { bg })
            .border_color(if disabled { bd_dis } else { bd })
            .text_color(if disabled { fg_dis } else { fg });

        base = apply_type_style(base, TypeStyle::Body);

        if !disabled {
            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover).text_color(fg_hover))
                .active(move |s| {
                    let s = s.bg(bg_active).border_color(bd_active).text_color(fg_active);
                    if reduced { s } else { s.opacity(0.95) }
                })
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| cb(ev, window, cx))
                })
                .when_some(on_click_key, |d, cb| {
                    d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cb(&ClickEvent::default(), window, cx);
                            cx.stop_propagation();
                        }
                    })
                });
        }

        if let Some(child) = self.child {
            base.child(child)
        } else if let Some(label) = self.label {
            base.child(label)
        } else {
            base
        }
    }
}

// ---------------- HyperlinkButton ----------------

#[derive(IntoElement)]
pub struct FluentHyperlinkButton {
    id: ElementId,
    label: SharedString,
    disabled: bool,
    padding: (Pixels, Pixels, Pixels, Pixels),
    on_click: Option<ClickHandler>,
}

impl FluentHyperlinkButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            // WinUI DefaultHyperlinkButtonStyle Padding = 12,6,12,7
            padding: (px(6.0), px(12.0), px(7.0), px(12.0)),
            on_click: None,
        }
    }

    pub fn padding(mut self, top: Pixels, right: Pixels, bottom: Pixels, left: Pixels) -> Self {
        self.padding = (top, right, bottom, left);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentHyperlinkButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = window
            .use_keyed_state(gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-link-focus".into()), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();

        let (pt, pr, pb, pl) = self.padding;
        let shadows = focus_visual_shadows(&t);
        let on_click_key = self.on_click.clone();
        let on_click_mouse = self.on_click;

        let mut base = div()
            .id(self.id)
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .border_1()
            .border_color(t.subtle_fill_transparent)
            .bg(t.subtle_fill_transparent)
            .pt(pt)
            .pr(pr)
            .pb(pb)
            .pl(pl)
            .text_color(if self.disabled {
                t.accent_text_disabled
            } else {
                t.accent_text_primary
            });

        base = apply_type_style(base, TypeStyle::Body);

        if !self.disabled {
            let hover_bg = t.subtle_fill_secondary;
            let active_bg = t.subtle_fill_tertiary;
            let hover_fg = t.accent_text_secondary;
            let active_fg = t.accent_text_tertiary;

            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(move |s| s.bg(active_bg).text_color(active_fg))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| cb(ev, window, cx))
                })
                .when_some(on_click_key, |d, cb| {
                    d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cb(&ClickEvent::default(), window, cx);
                            cx.stop_propagation();
                        }
                    })
                });
        }

        base.child(self.label)
    }
}

// ---------------- ToggleSwitch ----------------

struct ToggleAnimState {
    last_checked: bool,
    generation: u64,
    hovered: bool,
}

/// WinUI 3 `ToggleSwitch`:
/// - `40x20` pill track (`CornerRadius = 10`)
/// - `12x12` knob at rest (`14x14` on hover)
/// - Animated knob transition (150ms cubic-out), instant when Limited Motion is enabled
/// - Optional header and on/off content text
#[derive(IntoElement)]
pub struct FluentToggleSwitch {
    id: ElementId,
    checked: bool,
    disabled: bool,
    header: Option<SharedString>,
    on_content: Option<SharedString>,
    off_content: Option<SharedString>,
    on_toggle: Option<ToggleHandler>,
}

impl FluentToggleSwitch {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            header: None,
            on_content: None,
            off_content: None,
            on_toggle: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn header(mut self, header: impl Into<SharedString>) -> Self {
        self.header = Some(header.into());
        self
    }

    pub fn on_off_content(
        mut self,
        on_text: impl Into<SharedString>,
        off_text: impl Into<SharedString>,
    ) -> Self {
        self.on_content = Some(on_text.into());
        self.off_content = Some(off_text.into());
        self
    }

    pub fn on_toggle(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentToggleSwitch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let checked = self.checked;
        let disabled = self.disabled;
        let reduced = motion::is_reduced(cx);

        let focus_handle = window
            .use_keyed_state(gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-toggle-focus".into()), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();

        let anim_state = window.use_keyed_state(
            gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-toggle-anim".into()),
            cx,
            |_, _| ToggleAnimState {
                last_checked: checked,
                generation: 0,
                hovered: false,
            },
        );
        let (prev_checked, anim_gen, hovered) = anim_state.update(cx, |st, _| {
            let prev = st.last_checked;
            if st.last_checked != checked {
                st.last_checked = checked;
                st.generation = st.generation.wrapping_add(1);
            }
            (prev, st.generation, st.hovered)
        });

        let (track_bg, track_bg_hover, track_bg_pressed, track_border, track_border_hover, knob_bg) =
            if disabled {
                if checked {
                    (
                        t.toggle_fill_on_disabled,
                        t.toggle_fill_on_disabled,
                        t.toggle_fill_on_disabled,
                        t.toggle_fill_on_disabled,
                        t.toggle_fill_on_disabled,
                        t.toggle_knob_on_disabled,
                    )
                } else {
                    (
                        t.toggle_fill_off_disabled,
                        t.toggle_fill_off_disabled,
                        t.toggle_fill_off_disabled,
                        t.toggle_stroke_off_disabled,
                        t.toggle_stroke_off_disabled,
                        t.toggle_knob_off_disabled,
                    )
                }
            } else if checked {
                (
                    t.toggle_fill_on,
                    t.toggle_fill_on_hover,
                    t.toggle_fill_on_pressed,
                    if t.is_high_contrast() {
                        t.toggle_fill_on
                    } else {
                        t.control_fill_transparent
                    },
                    if t.is_high_contrast() {
                        t.toggle_stroke_off
                    } else {
                        t.control_fill_transparent
                    },
                    if hovered {
                        t.toggle_knob_on_hover
                    } else {
                        t.toggle_knob_on
                    },
                )
            } else {
                (
                    t.toggle_fill_off,
                    t.toggle_fill_off_hover,
                    t.toggle_fill_off_pressed,
                    t.toggle_stroke_off,
                    t.toggle_stroke_off_hover,
                    if hovered {
                        t.toggle_knob_off_hover
                    } else {
                        t.toggle_knob_off
                    },
                )
            };

        let knob_size = if hovered && !disabled { 14.0 } else { 12.0 };
        let knob_top = (18.0 - knob_size) / 2.0; // inside 20px track with 1px border (18px inner)
        let off_x = if hovered && !disabled { 2.0 } else { 3.0 };
        let on_x = 38.0 - knob_size - off_x;
        let start_x = if prev_checked { on_x } else { off_x };
        let end_x = if checked { on_x } else { off_x };

        let knob_base = div()
            .absolute()
            .top(px(knob_top))
            .w(px(knob_size))
            .h(px(knob_size))
            .rounded_full()
            .bg(knob_bg);

        let knob_el: AnyElement = if reduced || anim_gen == 0 {
            knob_base.left(px(end_x)).into_any_element()
        } else {
            knob_base
                .with_animation(
                    ("fluent-toggle-knob", anim_gen),
                    Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                    move |el, delta| {
                        let x = start_x + (end_x - start_x) * delta;
                        el.left(px(x))
                    },
                )
                .into_any_element()
        };

        let track = div()
            .id(gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-toggle-track".into()))
            .relative()
            .w(px(40.0))
            .h(px(20.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(track_border)
            .bg(track_bg)
            .when(!disabled, |d| {
                d.hover(move |s| s.bg(track_bg_hover).border_color(track_border_hover))
                    .active(move |s| s.bg(track_bg_pressed))
            })
            .child(knob_el);

        let state_label = if checked {
            self.on_content.filter(|s| !s.is_empty())
        } else {
            self.off_content.filter(|s| !s.is_empty())
        };

        let on_toggle_click = self.on_toggle.clone();
        let on_toggle_key = self.on_toggle;
        let shadows = focus_visual_shadows(&t);
        let anim_state_hover = anim_state.clone();

        // WinUI ToggleSwitch hit container: 40px tall; when no on/off text, 52px min width
        // matches HomePage UIA bounds (52x40 with 12px trailing space).
        let switch_row = h_flex()
            .id(self.id)
            .h(px(40.0))
            .when(state_label.is_none(), |d| d.min_w(px(52.0)))
            .items_center()
            .rounded(px(4.0))
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .track_focus(&focus_handle)
                    .focus_visible(move |s| s.shadow(shadows.clone()))
                    .on_hover(move |is_hover, _window, cx| {
                        anim_state_hover.update(cx, |st, cx| {
                            if st.hovered != *is_hover {
                                st.hovered = *is_hover;
                                cx.notify();
                            }
                        });
                    })
                    .when_some(on_toggle_click, |d, cb| {
                        d.on_click(move |_, window, cx| cb(!checked, window, cx))
                    })
                    .when_some(on_toggle_key, |d, cb| {
                        d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if matches!(ev.keystroke.key.as_str(), "space" | "enter") {
                                cb(!checked, window, cx);
                                cx.stop_propagation();
                            }
                        })
                    })
            })
            .child(track)
            .when_some(state_label, |d, text| {
                d.gap(px(12.0)).child(body(text).text_color(if disabled {
                    t.text_disabled
                } else {
                    t.text_primary
                }))
            });

        if let Some(header) = self.header {
            v_flex()
                .gap(px(4.0))
                .child(body(header).text_color(if disabled {
                    t.text_disabled
                } else {
                    t.text_primary
                }))
                .child(switch_row)
        } else {
            v_flex().child(switch_row)
        }
    }
}

// ---------------- InfoBar ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoBarSeverity {
    Informational,
    Success,
    Warning,
    Error,
}

/// WinUI 3 `InfoBar`:
/// `MinHeight=48`, `BorderThickness=1`, `CornerRadius=4`, severity fill & 16x16 circular badge,
/// Title (`BodyStrong`) + Message (`Body`) + optional action button + optional close button.
#[derive(IntoElement)]
pub struct FluentInfoBar {
    id: ElementId,
    severity: InfoBarSeverity,
    title: SharedString,
    message: SharedString,
    closable: bool,
    action_label: Option<SharedString>,
    on_action: Option<ClickHandler>,
    on_close: Option<ClickHandler>,
}

impl FluentInfoBar {
    pub fn new(
        id: impl Into<ElementId>,
        severity: InfoBarSeverity,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            severity,
            title: title.into(),
            message: message.into(),
            closable: true,
            action_label: None,
            on_action: None,
            on_close: None,
        }
    }

    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action_label = Some(label.into());
        self.on_action = Some(Rc::new(on_click));
        self
    }

    pub fn on_close(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentInfoBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let (bg, icon_bg, glyph) = match self.severity {
            InfoBarSeverity::Informational => (t.system_attention_bg, t.system_attention, INFO_GLYPH),
            InfoBarSeverity::Success => (t.system_success_bg, t.system_success, CHECKMARK_GLYPH),
            InfoBarSeverity::Warning => (t.system_caution_bg, t.system_caution, EXCLAMATION_GLYPH),
            InfoBarSeverity::Error => (t.system_critical_bg, t.system_critical, ERROR_GLYPH),
        };

        let badge = div()
            .w(px(16.0))
            .h(px(16.0))
            .rounded_full()
            .bg(icon_bg)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(glyph_icon(glyph, 9.0).text_color(t.text_inverse));

        let has_title = !self.title.is_empty();
        let has_msg = !self.message.is_empty();

        h_flex()
            .id(self.id.clone())
            .w_full()
            .min_h(px(48.0))
            .pl(px(16.0))
            .pr(if self.closable { px(4.0) } else { px(16.0) })
            .py(px(8.0))
            .gap(px(12.0))
            .items_center()
            .bg(bg)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(4.0))
            .child(badge)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(12.0))
                    .gap_y(px(2.0))
                    .when(has_title, |d| {
                        d.child(body_strong(self.title).text_color(t.text_primary))
                    })
                    .when(has_msg, |d| {
                        d.child(body(self.message).text_color(t.text_primary))
                    })
                    .when_some(self.action_label, |d, label| {
                        let on_action = self.on_action;
                        let mut btn = FluentButton::new((self.id.clone(), "action")).label(label);
                        if let Some(cb) = on_action {
                            btn = btn.on_click(move |ev, window, cx| cb(ev, window, cx));
                        }
                        d.child(btn)
                    }),
            )
            .when(self.closable, |d| {
                let on_close = self.on_close;
                let mut close_btn = FluentButton::new((self.id.clone(), "close"))
                    .subtle()
                    .size(px(38.0), px(38.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(DISMISS, 12.0).text_color(t.text_primary));
                if let Some(cb) = on_close {
                    close_btn = close_btn.on_click(move |ev, window, cx| cb(ev, window, cx));
                }
                d.child(close_btn)
            })
    }
}

// ---------------- TextBox & PasswordBox ----------------

/// Style a `gpui_component::input::Input` to match WinUI 3 `TextBox` metrics:
/// `MinHeight=32`, `CornerRadius=4`, `Padding=10,4,6,4`, `Segoe UI Variable Text 14/20`
/// so ascenders, descenders, stacked Vietnamese marks ("Tiếng Việt đây", "Ổ"), Japanese,
/// and emoji never clip.
pub fn fluent_text_box(state: &Entity<InputState>, cx: &App) -> Input {
    let t = FluentTheme::of(cx);
    Input::new(state)
        .font_family(SharedString::new_static(FONT_TEXT))
        .text_size(px(14.0))
        .line_height(px(20.0))
        .h(px(32.0))
        .min_h(px(32.0))
        .pt(px(4.0))
        .pb(px(4.0))
        .pl(px(10.0))
        .pr(px(6.0))
        .rounded(px(4.0))
        .bg(t.control_fill_default)
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_b_1()
        .border_color(t.text_control_border_default)
}

/// WinUI 3 `PasswordBox` (masked `Input` with reveal toggle and non-clipping 14/20 line height).
pub fn fluent_password_box(state: &Entity<InputState>, cx: &App) -> Input {
    fluent_text_box(state, cx).mask_toggle()
}

// ---------------- ComboBox ----------------

/// Style a `gpui_component::select::Select` to match WinUI 3 `ComboBox` metrics:
/// `MinHeight=32`, `CornerRadius=4`, `Segoe UI Variable Text 14/20`.
pub fn fluent_combo_box<D>(state: &Entity<SelectState<D>>, cx: &App) -> Select<D>
where
    D: SelectDelegate + 'static,
    <D::Item as gpui_component::select::SelectItem>::Value: PartialEq + Clone,
{
    let t = FluentTheme::of(cx);
    Select::new(state)
        .font_family(SharedString::new_static(FONT_TEXT))
        .text_size(px(14.0))
        .line_height(px(20.0))
        .min_h(px(32.0))
        .rounded(px(4.0))
        .bg(t.control_fill_default)
        .border_1()
        .border_color(t.control_stroke_default)
}

// ---------------- ProgressRing ----------------

/// WinUI 3 indeterminate `ProgressRing` (`32x32` default, `3px` stroke in `AccentFillColorDefault`).
/// Honors `motion::is_reduced(cx)` by rendering a static partial ring when Limited Motion is active.
#[derive(IntoElement)]
pub struct FluentProgressRing {
    id: ElementId,
    size_px: f32,
    stroke_px: f32,
}

impl FluentProgressRing {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            size_px: 32.0,
            stroke_px: 3.0,
        }
    }

    pub fn size(mut self, size_px: f32) -> Self {
        self.size_px = size_px;
        self
    }
}

impl RenderOnce for FluentProgressRing {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let color = t.accent_fill_default;
        let size_px = self.size_px;
        let stroke_px = self.stroke_px;
        let reduced = motion::is_reduced(cx);

        let paint_arc = move |angle_deg: f32| {
            canvas(
                move |_bounds, _window, _cx| {},
                move |bounds, _, window, _cx| {
                    let cx_p = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
                    let cy_p = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                    let radius = (f32::from(bounds.size.width).min(f32::from(bounds.size.height))
                        - stroke_px)
                        * 0.5;
                    if radius <= 1.0 {
                        return;
                    }
                    let start_rad = angle_deg.to_radians();
                    let sweep_rad = 220.0_f32.to_radians();
                    let steps = 28usize;
                    let mut pb = PathBuilder::stroke(px(stroke_px));
                    for i in 0..=steps {
                        let a = start_rad + sweep_rad * (i as f32 / steps as f32);
                        let p = point(px(cx_p + radius * a.cos()), px(cy_p + radius * a.sin()));
                        if i == 0 {
                            pb.move_to(p);
                        } else {
                            pb.line_to(p);
                        }
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .w(px(size_px))
            .h(px(size_px))
        };

        if reduced {
            div().id(self.id).child(paint_arc(-90.0)).into_any_element()
        } else {
            div()
                .id(self.id.clone())
                .w(px(size_px))
                .h(px(size_px))
                .with_animation(
                    gpui::ElementId::NamedChild(std::sync::Arc::new(self.id), "fluent-ring".into()),
                    Animation::new(Duration::from_millis(1200)).repeat(),
                    move |el, delta| el.child(paint_arc(-90.0 + delta * 360.0)),
                )
                .into_any_element()
        }
    }
}

// ---------------- Flyout Shadow Helper ----------------

pub fn flyout_shadows(t: &FluentTheme) -> Vec<BoxShadow> {
    let color = match t.variant {
        ThemeVariant::Dark => hex_argb(0x42000000),
        ThemeVariant::Light => hex_argb(0x24000000),
        ThemeVariant::HighContrast => hex_argb(0x00000000),
    };
    vec![BoxShadow {
        color: color.into(),
        offset: point(px(0.0), px(8.0)),
        blur_radius: px(16.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

// ---------------- ToggleButton ----------------

/// WinUI 3 `ToggleButton` (`AskToggle` in LauncherWindow):
/// Unchecked uses Standard button tokens; checked uses Accent button tokens.
#[derive(IntoElement)]
pub struct FluentToggleButton {
    id: ElementId,
    checked: bool,
    disabled: bool,
    width: Option<Pixels>,
    height: Option<Pixels>,
    child: Option<AnyElement>,
    on_toggle: Option<ToggleHandler>,
}

impl FluentToggleButton {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            width: None,
            height: None,
            child: None,
            on_toggle: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn size(mut self, w: Pixels, h: Pixels) -> Self {
        self.width = Some(w);
        self.height = Some(h);
        self
    }

    pub fn content(mut self, child: impl IntoElement) -> Self {
        self.child = Some(child.into_any_element());
        self
    }

    pub fn on_toggle(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentToggleButton {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let checked = self.checked;
        let on_toggle = self.on_toggle;
        let mut btn = FluentButton::new(self.id)
            .disabled(self.disabled)
            .padding(px(0.0), px(0.0), px(0.0), px(0.0));
        if checked {
            btn = btn.accent();
        }
        if let (Some(w), Some(h)) = (self.width, self.height) {
            btn = btn.size(w, h);
        }
        if let Some(child) = self.child {
            btn = btn.content(child);
        }
        if let Some(cb) = on_toggle {
            btn = btn.on_click(move |_, window, cx| cb(!checked, window, cx));
        }
        btn
    }
}

// ---------------- FluentDropdown (WinUI 3 ComboBox) ----------------

/// WinUI 3 `ComboBox` trigger button: `32px` height, `CornerRadius=4`,
/// `Padding=12,5,10,6`, `Segoe UI Variable Text 14/20`, right chevron `\u{E70D}`.
#[derive(IntoElement)]
pub struct FluentDropdownButton {
    id: ElementId,
    label: SharedString,
    min_width: Option<Pixels>,
    max_width: Option<Pixels>,
    disabled: bool,
    open: bool,
    on_click: Option<ClickHandler>,
}

impl FluentDropdownButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            min_width: Some(px(150.0)),
            max_width: None,
            disabled: false,
            open: false,
            on_click: None,
        }
    }

    pub fn min_w(mut self, w: Pixels) -> Self {
        self.min_width = Some(w);
        self
    }

    pub fn max_w(mut self, w: Pixels) -> Self {
        self.max_width = Some(w);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentDropdownButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = window
            .use_keyed_state(
                gpui::ElementId::NamedChild(
                    std::sync::Arc::new(self.id.clone()),
                    "fluent-combo-focus".into(),
                ),
                cx,
                |_, cx| cx.focus_handle().tab_stop(true),
            )
            .read(cx)
            .clone();

        let shadows = focus_visual_shadows(&t);
        let disabled = self.disabled;
        let bg = if disabled {
            t.control_fill_disabled
        } else if self.open {
            t.control_fill_tertiary
        } else {
            t.control_fill_default
        };
        let bg_hover = t.control_fill_secondary;
        let bg_active = t.control_fill_tertiary;
        let bd = if disabled {
            t.control_stroke_default
        } else {
            t.control_elevation_bottom
        };
        let bd_hover = t.control_elevation_top;
        let fg = if disabled {
            t.text_disabled
        } else {
            t.text_primary
        };
        let chevron_fg = if disabled {
            t.text_disabled
        } else {
            t.text_secondary
        };

        let on_click_mouse = self.on_click.clone();
        let on_click_key = self.on_click;

        let mut base = h_flex()
            .id(self.id)
            .h(px(32.0))
            .when_some(self.min_width, |d, w| d.min_w(w))
            .when_some(self.max_width, |d, w| d.max_w(w))
            .pl(px(12.0))
            .pr(px(10.0))
            .gap(px(8.0))
            .items_center()
            .justify_between()
            .rounded(px(4.0))
            .border_1()
            .bg(bg)
            .border_color(bd)
            .text_color(fg);

        base = apply_type_style(base, TypeStyle::Body);

        if !disabled {
            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover))
                .active(move |s| s.bg(bg_active))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| cb(ev, window, cx))
                })
                .when_some(on_click_key, |d, cb| {
                    d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space" | "down") {
                            cb(&ClickEvent::default(), window, cx);
                            cx.stop_propagation();
                        }
                    })
                });
        }

        base.child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(self.label),
        )
        .child(glyph_icon(CHEVRON_DOWN, 10.0).text_color(chevron_fg))
    }
}

/// WinUI 3 `ComboBox` popup list (`SolidBackgroundFillColorTertiary`, `CornerRadius=8`,
/// `SurfaceStrokeColorFlyout` border, 3×16 accent indicator pill on selected item).
pub fn render_dropdown_popup(
    id: &'static str,
    items: &[SharedString],
    selected_idx: usize,
    highlighted_idx: Option<usize>,
    min_w_px: f32,
    t: &FluentTheme,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let on_select = Rc::new(on_select);
    div()
        .min_w(px(min_w_px))
        .max_w(px(300.0))
        .bg(t.solid_bg_tertiary)
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .rounded(px(8.0))
        .shadow(flyout_shadows(t))
        .p(px(4.0))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .id(id)
                .max_h(px(320.0))
                .overflow_y_scroll()
                .child(
                    v_flex().gap(px(2.0)).children(items.iter().enumerate().map(|(i, label)| {
                        let is_selected = i == selected_idx;
                        let is_highlighted = highlighted_idx == Some(i);
                        let cb = on_select.clone();
                        let hover_bg = t.subtle_fill_secondary;
                        let active_bg = t.subtle_fill_tertiary;
                        h_flex()
                            .id((id, i))
                            .relative()
                            .w_full()
                            .h(px(32.0))
                            .pl(px(11.0))
                            .pr(px(11.0))
                            .items_center()
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .when(is_selected || is_highlighted, |d| {
                                d.bg(t.subtle_fill_secondary)
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                            .on_click(move |_, window, cx| {
                                cb(i, window, cx);
                                cx.stop_propagation();
                            })
                            .when(is_selected, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .left(px(0.0))
                                        .top(px(8.0))
                                        .w(px(3.0))
                                        .h(px(16.0))
                                        .rounded(px(1.5))
                                        .bg(t.accent_fill_default),
                                )
                            })
                            .child(
                                body(label.clone())
                                    .text_color(t.text_primary)
                                    .overflow_hidden()
                                    .whitespace_nowrap(),
                            )
                    })),
                ),
        )
}

// ---------------- FluentMenuFlyout (WinUI 3 MenuFlyout) ----------------

pub type MenuActionHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub enum MenuFlyoutEntry {
    Item {
        id: &'static str,
        label: SharedString,
        glyph: &'static str,
        accelerator: Option<&'static str>,
        on_click: MenuActionHandler,
    },
    Separator,
}

/// WinUI 3 `MenuFlyoutPresenter` matching `launcher_menu.png` / `launcher_menu.json`:
/// `302px` width including border, `CornerRadius=8`, `SolidBackgroundFillColorQuarternary` (dark)
/// / `SolidBackgroundFillColorTertiary` (light), `SurfaceStrokeColorFlyout` border, `p=4`,
/// `32px` row height (`2px` keyboard focus rectangle with transparent fill — no grey fill),
/// `16px` icon, `12px` icon-to-text gap, full-width `1px` separator, right-aligned `Caption` accelerator.
pub fn render_menu_flyout(
    entries: Vec<MenuFlyoutEntry>,
    highlighted_item_idx: Option<usize>,
    show_focus_ring: bool,
    t: &FluentTheme,
) -> Div {
    let mut item_counter = 0usize;
    let hover_bg = t.subtle_fill_secondary;
    let active_bg = t.subtle_fill_tertiary;
    let text_primary = t.text_primary;
    let text_secondary = t.text_secondary;
    let focus_outline = t.focus_stroke_outer;
    let transparent = t.subtle_fill_transparent;
    let surface_bg = match t.variant {
        ThemeVariant::Dark => t.solid_bg_quarternary,
        ThemeVariant::Light => t.solid_bg_tertiary,
        ThemeVariant::HighContrast => t.solid_bg_tertiary,
    };
    let divider_color = match t.variant {
        ThemeVariant::Dark => hex_argb(0x1EFFFFFF),
        ThemeVariant::Light => hex_argb(0x14000000),
        ThemeVariant::HighContrast => t.divider_stroke_default,
    };

    v_flex()
        .w(px(302.0))
        .bg(surface_bg)
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .rounded(px(8.0))
        .shadow(flyout_shadows(t))
        .p(px(4.0))
        .gap(px(2.0))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .children(entries.into_iter().map(move |entry| match entry {
            MenuFlyoutEntry::Separator => div()
                .mx(px(-4.0))
                .h(px(1.0))
                .my(px(4.0))
                .bg(divider_color)
                .into_any_element(),
            MenuFlyoutEntry::Item {
                id,
                label,
                glyph,
                accelerator,
                on_click,
            } => {
                let my_idx = item_counter;
                item_counter += 1;
                let is_hi = highlighted_item_idx == Some(my_idx);
                let is_focused = is_hi && show_focus_ring;

                // Use border_2() instead of BoxShadow so focused item has a crisp 2px rounded
                // outline with transparent interior (no grey shadow fill). Unfocused items reserve
                // the same 2px transparent border so icon/text columns align identically.
                h_flex()
                    .id(id)
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .gap(px(12.0))
                    .items_center()
                    .rounded(px(4.0))
                    .border_2()
                    .border_color(if is_focused {
                        focus_outline
                    } else {
                        transparent
                    })
                    .cursor_pointer()
                    .when(is_hi && !show_focus_ring, |d| d.bg(hover_bg))
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_click(move |_, window, cx| {
                        on_click(window, cx);
                        cx.stop_propagation();
                    })
                    .child(glyph_icon(glyph, 16.0).text_color(text_primary))
                    .child(
                        body(label)
                            .text_color(text_primary)
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap(),
                    )
                    .when_some(accelerator, |d, accel| {
                        d.child(
                            caption(accel)
                                .text_color(text_secondary)
                                .ml(px(16.0))
                                .flex_shrink_0(),
                        )
                    })
                    .into_any_element()
            }
        }))
}

// ---------------- FluentContentDialog (WinUI 3 ContentDialog) ----------------

/// WinUI 3 `ContentDialog` modal overlay (`SmokeFillColorDefaultBrush` backdrop,
/// `CornerRadius=8`, `24px` content padding, split footer bar with Primary + Close buttons).
#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog(
    id_prefix: &'static str,
    title_text: impl Into<SharedString>,
    body_el: AnyElement,
    primary_label: impl Into<SharedString>,
    close_label: impl Into<SharedString>,
    danger: bool,
    primary_disabled: bool,
    t: &FluentTheme,
    on_primary: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut primary_btn = FluentButton::new((id_prefix, 1usize))
        .label(primary_label)
        .disabled(primary_disabled)
        .on_click(on_primary);
    primary_btn = if danger {
        primary_btn.danger()
    } else {
        primary_btn.accent()
    };

    let close_btn = FluentButton::new((id_prefix, 2usize))
        .label(close_label)
        .on_click(on_close);

    div()
        .id((id_prefix, 0usize))
        .absolute()
        .inset_0()
        .bg(t.smoke_fill_default)
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            v_flex()
                .min_w(px(340.0))
                .max_w(px(548.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(t.surface_stroke_default)
                .overflow_hidden()
                .shadow(flyout_shadows(t))
                .child(
                    v_flex()
                        .w_full()
                        .bg(t.solid_bg_tertiary)
                        .p(px(24.0))
                        .gap(px(12.0))
                        .child(subtitle(title_text).text_color(t.text_primary))
                        .child(body_el),
                )
                .child(
                    h_flex()
                        .w_full()
                        .bg(t.solid_bg_base)
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .p(px(24.0))
                        .gap(px(8.0))
                        .child(div().flex_1().child(primary_btn))
                        .child(div().flex_1().child(close_btn)),
                ),
        )
        .into_any_element()
}
