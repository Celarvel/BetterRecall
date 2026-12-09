// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 / Fluent Design controls with exact metrics, states (rest, pointer over,
//! pressed, disabled, keyboard focus with two-ring focus visual), and motion.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike as _, NaiveDate};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, BoxShadow, ClickEvent,
    Context, Div, ElementId, Entity, FocusHandle, Font, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, PathBuilder, Pixels, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, TextRun, Window, canvas, div,
    ease_out_quint, point, prelude::FluentBuilder as _, px, Role, Toggled,
};
use gpui_component::input::{Input, InputState};
use gpui_component::{h_flex, v_flex};

use crate::motion;

use super::icons::{
    ACCEPT, CALENDAR, CHECKMARK_GLYPH, CHEVRON_DOWN, CHEVRON_LEFT, CHEVRON_RIGHT, CHEVRON_UP_DOWN,
    DISMISS, STATUS_CIRCLE_CHECKMARK, STATUS_CIRCLE_ERROR_X, STATUS_CIRCLE_EXCLAMATION, STATUS_CIRCLE_INFO,
    STATUS_CIRCLE_OUTER, glyph_icon,
};
use super::tokens::{FluentTheme, ThemeVariant, hex_argb};
use super::typography::{
    FONT_TEXT, TypeStyle, apply_type_style, body, body_strong, caption, subtitle,
};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type SliderValueHandler = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// Tab-stop focus handle kept in element state under `NamedChild(id, suffix)`.
fn keyed_focus_handle(
    window: &mut Window,
    cx: &mut App,
    id: &ElementId,
    suffix: &'static str,
) -> FocusHandle {
    window
        .use_keyed_state(
            gpui::ElementId::NamedChild(std::sync::Arc::new(id.clone()), suffix.into()),
            cx,
            |_, cx| cx.focus_handle().tab_stop(true),
        )
        .read(cx)
        .clone()
}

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

/// V18 / U32: space between a toggle switch row's edge and its track / On-Off text, so the 3 px
/// inset focus ring has 3 px of clearance and never touches or cuts them.
pub const TOGGLE_FOCUS_PAD: f32 = 6.0;

/// Sweep 11: the same two rings drawn inside the element, for controls whose outer ring would
/// cover a neighbouring label (toggle switch rows).
pub fn focus_visual_shadows_inset(t: &FluentTheme) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: t.focus_stroke_inner.into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(3.0),
            inset: true,
        },
        BoxShadow {
            color: t.focus_stroke_outer.into(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(2.0),
            inset: true,
        },
    ]
}

// ---------------- Card ----------------

/// WinUI 3 `CardStyle` surface (`CardBackgroundFillColorDefault`, `1px` `CardStrokeColorDefault`,
/// `OverlayCornerRadius = 8px`, default padding `16px`).
pub fn fluent_card(t: &FluentTheme) -> Div {
    div()
        .w_full()
        .min_w_0()
        .bg(t.card_bg_default)
        .border_1()
        .border_color(t.card_stroke_default)
        .rounded(px(8.0))
        .p(px(16.0))
}

// ---------------- SettingsCard ----------------

/// 0.4.6 Y1.4: Windows Community Toolkit `SettingsCard`, clickable variant, as Windows 11
/// Settings shows a sub-category: icon, header, description (or a note when the feature is
/// off on this PC), and a chevron at the right. The whole card is one tab stop.
#[derive(IntoElement)]
pub struct FluentSettingsCard {
    id: ElementId,
    glyph: &'static str,
    header: SharedString,
    description: Option<SharedString>,
    action_glyph: Option<&'static str>,
    disabled_note: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl FluentSettingsCard {
    pub fn new(id: impl Into<ElementId>, glyph: &'static str, header: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            glyph,
            header: header.into(),
            description: None,
            action_glyph: Some(CHEVRON_RIGHT),
            disabled_note: None,
            on_click: None,
        }
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// The glyph at the right edge (`CHEVRON_RIGHT` by default; `OPEN_IN_NEW` for a page
    /// outside Settings).
    pub fn action_glyph(mut self, glyph: &'static str) -> Self {
        self.action_glyph = Some(glyph);
        self
    }

    /// Shown instead of the description, like Windows' "Off" or "Unavailable" line.
    pub fn disabled_note(mut self, note: Option<SharedString>) -> Self {
        self.disabled_note = note;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

/// `SettingsCard` metrics (Toolkit defaults).
pub const SETTINGS_CARD_MIN_H: f32 = 68.0;

impl RenderOnce for FluentSettingsCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus = keyed_focus_handle(window, cx, &self.id, "fluent-settings-card-focus");
        let shadows = focus_visual_shadows(&t);
        let hover_bg = t.control_fill_secondary;
        let active_bg = t.control_fill_tertiary;
        let line = self.disabled_note.clone().or(self.description.clone());
        let on_click_mouse = self.on_click.clone();
        let on_click_key = self.on_click;
        div()
            .id(self.id)
            .role(Role::Button)
            .aria_label(self.header.clone())
            .when_some(line.clone(), |d, l| d.aria_description(l))
            .w_full()
            .min_w_0()
            .min_h(px(SETTINGS_CARD_MIN_H))
            .flex()
            .items_center()
            .gap(px(16.0))
            .px(px(16.0))
            .py(px(12.0))
            .bg(t.card_bg_default)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(8.0))
            .cursor_pointer()
            .track_focus(&focus)
            .focus_visible(move |s| s.shadow(shadows.clone()))
            .transitions(motion::brushes)
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .when_some(on_click_mouse, |d, cb| {
                d.on_click(move |ev, window, cx| {
                    if !ev.is_keyboard() {
                        cb(ev, window, cx);
                    }
                })
            })
            .when_some(on_click_key, |d, cb| {
                d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cb(&ClickEvent::default(), window, cx);
                        cx.stop_propagation();
                    }
                })
            })
            .child(
                glyph_icon(self.glyph, 20.0)
                    .flex_none()
                    .text_color(t.text_primary),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(body(self.header).text_color(t.text_primary))
                    .when_some(line, |d, l| d.child(caption(l).text_color(t.text_secondary))),
            )
            .when_some(self.action_glyph, |d, g| {
                d.child(glyph_icon(g, 13.0).flex_none().text_color(t.text_secondary))
            })
    }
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
    focus_handle: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
    /// Screen-reader name when the button shows only an icon (WinUI AutomationProperties.Name).
    accessible_name: Option<SharedString>,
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
            focus_handle: None,
            on_click: None,
            accessible_name: None,
        }
    }

    /// Screen-reader name for an icon-only button (WinUI `AutomationProperties.Name`).
    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
        self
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

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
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
        let focus_handle = match self.focus_handle {
            Some(h) => h,
            None => keyed_focus_handle(window, cx, &self.id, "fluent-btn-focus"),
        };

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
                    t.danger_fill,
                    t.danger_fill_hover,
                    t.danger_fill_pressed,
                    t.accent_fill_disabled,
                    t.text_on_danger,
                    t.text_on_danger,
                    t.text_on_danger,
                    t.text_on_accent_disabled,
                    t.danger_fill,
                    t.danger_fill_hover,
                    t.danger_fill_pressed,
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

        let a11y_name = self.accessible_name.clone().or_else(|| self.label.clone());
        let mut base = div()
            .id(self.id)
            .role(Role::Button)
            .when_some(a11y_name, |d, n| d.aria_label(n))
            .aria_disabled(self.disabled)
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
                .transitions(motion::brushes)
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover).text_color(fg_hover))
                .active(move |s| {
                    let s = s.bg(bg_active).border_color(bd_active).text_color(fg_active);
                    if reduced { s } else { s.opacity(0.95) }
                })
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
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
            // 0.4.5: translated labels ellipsize instead of growing the button past its row.
            base.child(div().min_w_0().truncate().child(label))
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

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentHyperlinkButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-link-focus");

        let (pt, pr, pb, pl) = self.padding;
        let shadows = focus_visual_shadows(&t);
        let on_click_key = self.on_click.clone();
        let on_click_mouse = self.on_click;

        let mut base = div()
            .id(self.id)
            .role(Role::Link)
            .aria_label(self.label.clone())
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
                .transitions(motion::brushes)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(move |s| s.bg(active_bg).text_color(active_fg))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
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
    /// Sweep 12 Dc16: the state the running knob animation started from (kept for every frame
    /// of that animation, not only the first).
    from_checked: bool,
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
    /// Screen-reader name when there is no header (WinUI `AutomationProperties.Name`).
    accessible_name: Option<SharedString>,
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
            accessible_name: None,
            on_content: None,
            off_content: None,
            on_toggle: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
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

        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-toggle-focus");

        let anim_state = window.use_keyed_state(
            gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-toggle-anim".into()),
            cx,
            |_, _| ToggleAnimState {
                last_checked: checked,
                from_checked: checked,
                generation: 0,
                hovered: false,
            },
        );
        let (prev_checked, anim_gen, hovered) = anim_state.update(cx, |st, _| {
            if st.last_checked != checked {
                st.from_checked = st.last_checked;
                st.last_checked = checked;
                st.generation = st.generation.wrapping_add(1);
            }
            (st.from_checked, st.generation, st.hovered)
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
                d.transitions(motion::brushes).hover(move |s| s.bg(track_bg_hover).border_color(track_border_hover))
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
        let shadows = focus_visual_shadows_inset(&t);
        let anim_state_hover = anim_state.clone();

        // WinUI ToggleSwitch hit container: 40px tall; 52px min width when no on/off text
        // (HomePage UIA 52x40), 72px min width with "On"/"Off" text (Settings UIA 72x40).
        // V18 / U32: the inset focus ring needs room of its own: TOGGLE_FOCUS_PAD inside the row
        // keeps the 3 px ring clear of the track and the On/Off text, and the same negative
        // margin keeps the switch where it was in its column.
        let switch_row = h_flex()
            .id(self.id)
            .role(Role::Switch)
            .when_some(self.accessible_name.clone().or_else(|| self.header.clone()), |d, n| d.aria_label(n))
            .aria_toggled(if checked { Toggled::True } else { Toggled::False })
            .h(px(40.0))
            .px(px(TOGGLE_FOCUS_PAD))
            .mx(px(-TOGGLE_FOCUS_PAD))
            .when(state_label.is_none(), |d| d.min_w(px(52.0 + 2.0 * TOGGLE_FOCUS_PAD)))
            .when(state_label.is_some(), |d| d.min_w(px(72.0 + 2.0 * TOGGLE_FOCUS_PAD)))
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
                        d.on_click(move |ev, window, cx| {
                            if !ev.is_keyboard() {
                                cb(!checked, window, cx);
                            }
                        })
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
    available_width_px: Option<f32>,
    action_label: Option<SharedString>,
    on_action: Option<ClickHandler>,
    action2_label: Option<SharedString>,
    on_action2: Option<ClickHandler>,
    on_close: Option<ClickHandler>,
    compact: bool,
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
            available_width_px: None,
            action_label: None,
            action2_label: None,
            on_action2: None,
            on_action: None,
            on_close: None,
            compact: false,
        }
    }

    /// One 32 px row (the height of a standard button row) for a status line beside buttons, e.g.
    /// Settings' "Settings saved.": 5 px vertical padding, a 28 px Close button, text centred.
    /// A message too long for the row wraps inside it instead of stacking like a full InfoBar.
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    pub fn available_width(mut self, width_px: f32) -> Self {
        self.available_width_px = Some(width_px);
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

    /// Second button after the action (WinUI InfoBar custom content), e.g. "Ignore all".
    pub fn secondary_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action2_label = Some(label.into());
        self.on_action2 = Some(Rc::new(on_click));
        self
    }

    pub fn on_close(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

fn measure_text_px(text: &SharedString, weight: FontWeight, window: &Window) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let font = Font {
        family: SharedString::new_static(FONT_TEXT),
        weight,
        fallbacks: Some(crate::i18n::font_fallbacks()),
        ..Default::default()
    };
    let run = TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    };
    let shaped = window
        .text_system()
        .shape_line(text.clone(), px(14.0), &[run]);
    f32::from(shaped.width)
}

impl RenderOnce for FluentInfoBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let (bg, icon_bg, glyph) = match self.severity {
            InfoBarSeverity::Informational => (t.system_attention_bg, t.system_attention, STATUS_CIRCLE_INFO),
            InfoBarSeverity::Success => (t.system_success_bg, t.system_success, STATUS_CIRCLE_CHECKMARK),
            InfoBarSeverity::Warning => (t.system_caution_bg, t.system_caution, STATUS_CIRCLE_EXCLAMATION),
            InfoBarSeverity::Error => (t.system_critical_bg, t.system_critical, STATUS_CIRCLE_ERROR_X),
        };

        // Two stacked 16 px glyphs, as WinUI draws it; a small glyph inside a drawn circle sits off-centre.
        let badge = div()
            .relative()
            .w(px(16.0))
            .h(px(16.0))
            .flex_shrink_0()
            .child(glyph_icon(STATUS_CIRCLE_OUTER, 16.0).absolute().top_0().left_0().text_color(icon_bg))
            .child(glyph_icon(glyph, 16.0).absolute().top_0().left_0().text_color(t.text_inverse));

        let has_title = !self.title.is_empty();
        let has_msg = !self.message.is_empty();
        let has_action = self.action_label.is_some() || self.action2_label.is_some();

        // Measure actual shaped widths (DirectWrite) and compare against available InfoBar width,
        // matching WinUI InfoBar's single-row vs stacked transition rule.
        let title_w = measure_text_px(&self.title, FontWeight::SEMIBOLD, window);
        let msg_w = measure_text_px(&self.message, FontWeight::NORMAL, window);
        let action_w = [self.action_label.as_ref(), self.action2_label.as_ref()]
            .into_iter()
            .flatten()
            .map(|lbl| measure_text_px(lbl, FontWeight::NORMAL, window) + 24.0)
            .sum::<f32>()
            + if self.action_label.is_some() && self.action2_label.is_some() {
                8.0
            } else {
                0.0
            };

        let chrome_w = 2.0 // 1px left + 1px right border
            + 16.0 // left padding
            + 16.0 // severity badge
            + 14.0 // icon-to-content gap
            + if self.closable { 14.0 + 38.0 + 5.0 } else { 16.0 };
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let has_explicit_w = self.available_width_px.is_some();
        let bar_w = self
            .available_width_px
            .unwrap_or_else(|| {
                let nav_w = if viewport_w >= 1008.0 {
                    261.0
                } else if viewport_w >= 641.0 {
                    49.0
                } else {
                    28.0
                };
                (viewport_w - nav_w - 48.0).max(240.0)
            });
        let content_avail_w = (bar_w - chrome_w).max(80.0);
        let inline_needed_w = title_w
            + if has_title && has_msg { 12.0 } else { 0.0 }
            + msg_w
            + if has_action { 16.0 + action_w } else { 0.0 };
        let single_row = inline_needed_w <= content_avail_w;

        let single_row_min_h = if has_action { 50.0 } else { 53.0 };

        let a11y_text: SharedString = match (self.title.is_empty(), self.message.is_empty()) {
            (false, false) => format!("{}. {}", self.title, self.message).into(),
            (false, true) => self.title.clone(),
            _ => self.message.clone(),
        };

        let first_btn = self.action_label.map(|label| {
            let on_action = self.on_action;
            let mut btn = FluentButton::new((self.id.clone(), "action")).label(label);
            if let Some(cb) = on_action {
                btn = btn.on_click(move |ev, window, cx| cb(ev, window, cx));
            }
            btn
        });
        let second_btn = self.action2_label.map(|label| {
            let on_action = self.on_action2;
            let mut btn = FluentButton::new((self.id.clone(), "action2")).label(label);
            if let Some(cb) = on_action {
                btn = btn.on_click(move |ev, window, cx| cb(ev, window, cx));
            }
            btn
        });
        let action_btn = has_action.then(|| {
            h_flex()
                .gap(px(8.0))
                .children(first_btn)
                .children(second_btn)
        });

        if self.compact {
            let on_close = self.on_close;
            return h_flex()
                .id(self.id.clone())
                .role(Role::Status)
                .aria_label(a11y_text)
                .w_full()
                .min_w_0()
                .min_h(px(32.0))
                .pl(px(12.0))
                .pr(if self.closable { px(1.0) } else { px(12.0) })
                .gap(px(10.0))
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
                        .items_center()
                        .gap_x(px(12.0))
                        .py(px(5.0))
                        .when(has_title, |d| {
                            d.child(body_strong(self.title).text_color(t.text_primary).flex_shrink_0())
                        })
                        .when(has_msg, |d| {
                            d.child(body(self.message).text_color(t.text_primary).flex_1().min_w_0())
                        })
                        .when_some(action_btn, |d, btn| d.child(h_flex().flex_shrink_0().child(btn))),
                )
                .when(self.closable, |d| {
                    let mut close_btn = FluentButton::new((self.id.clone(), "close"))
                        .accessible_name(crate::i18n::tr("Close"))
                        .subtle()
                        .size(px(28.0), px(28.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(DISMISS, 12.0).text_color(t.text_primary));
                    if let Some(cb) = on_close {
                        close_btn = close_btn.on_click(move |ev, window, cx| cb(ev, window, cx));
                    }
                    d.child(div().flex_shrink_0().child(close_btn))
                })
                .into_any_element();
        }

        let content_el: AnyElement = if single_row {
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_x(px(12.0))
                .when(has_title, |d| {
                    d.child(
                        body_strong(self.title)
                            .text_color(t.text_primary)
                            .flex_shrink_0(),
                    )
                })
                .when(has_msg, |d| {
                    d.child(
                        body(self.message)
                            .text_color(t.text_primary)
                            .flex_shrink_0(),
                    )
                })
                .when_some(action_btn, |d, btn| {
                    d.child(h_flex().ml(px(4.0)).flex_shrink_0().child(btn))
                })
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.0))
                .when(has_title, |d| {
                    d.child(
                        body_strong(self.title)
                            .w_full()
                            .when(has_explicit_w, |el| el.w(px(content_avail_w)))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                })
                .when(has_msg, |d| {
                    d.child(
                        body(self.message)
                            .w_full()
                            .when(has_explicit_w, |el| el.w(px(content_avail_w)))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                })
                .when_some(action_btn, |d, btn| {
                    d.child(h_flex().mt(px(8.0)).child(btn))
                })
                .into_any_element()
        };

        let enter_id = ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-infobar-enter".into());
        let bar = h_flex()
            .id(self.id.clone())
            .role(Role::Status)
            .aria_label(a11y_text)
            .w_full()
            .min_w_0()
            .min_h(px(single_row_min_h))
            .pl(px(16.0))
            .pr(if self.closable { px(5.0) } else { px(16.0) })
            .gap(px(14.0))
            .when(single_row, |d| d.items_center())
            .when(!single_row, |d| d.items_start())
            .bg(bg)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(4.0))
            .child(if single_row { badge } else { badge.mt(px(16.0)) })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .when(single_row, |d| d.py(px(8.0)))
                    .when(!single_row, |d| d.pt(px(14.0)).pb(px(18.0)))
                    .child(content_el),
            )
            .when(self.closable, |d| {
                let on_close = self.on_close;
                let mut close_btn = FluentButton::new((self.id.clone(), "close"))
                .accessible_name(crate::i18n::tr("Close"))
                    .subtle()
                    .size(px(38.0), px(38.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(DISMISS, 12.0).text_color(t.text_primary));
                if let Some(cb) = on_close {
                    close_btn = close_btn.on_click(move |ev, window, cx| cb(ev, window, cx));
                }
                d.child(
                    div()
                        .when(!single_row, |c| c.mt(px(5.0)))
                        .flex_shrink_0()
                        .child(close_btn),
                )
            });
        // 0.4.3: banners fade in and slide down from above when they appear.
        motion::enter(bar, enter_id, -8.0, motion::FAST).into_any_element()
    }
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

/// WinUI 3 `ToggleButton` (`AskToggle` in LauncherWindow, `Whole day` in TimelinePage):
/// Unchecked uses Standard button tokens; checked uses Accent button tokens.
#[derive(IntoElement)]
pub struct FluentToggleButton {
    id: ElementId,
    checked: bool,
    disabled: bool,
    width: Option<Pixels>,
    height: Option<Pixels>,
    padding: Option<(Pixels, Pixels, Pixels, Pixels)>,
    label: Option<SharedString>,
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
            padding: None,
            label: None,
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

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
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
        let mut btn = FluentButton::new(self.id).disabled(self.disabled);
        if let Some((pt, pr, pb, pl)) = self.padding {
            btn = btn.padding(pt, pr, pb, pl);
        } else if self.child.is_some() && self.label.is_none() {
            btn = btn.padding(px(0.0), px(0.0), px(0.0), px(0.0));
        }
        if checked {
            btn = btn.accent();
        }
        if let (Some(w), Some(h)) = (self.width, self.height) {
            btn = btn.size(w, h);
        }
        if let Some(child) = self.child {
            btn = btn.content(child);
        } else if let Some(label) = self.label {
            btn = btn.label(label);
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
    /// V17: every choice the box can show; its width is fixed to fit the widest one.
    choices: Option<Vec<SharedString>>,
    disabled: bool,
    open: bool,
    on_click: Option<ClickHandler>,
}

/// ComboBox chrome around the label: 12 + 10 padding, 16 gap, 10 chevron, 2 border.
const COMBO_CHROME_W: f32 = 50.0;

/// V17: fixed ComboBox width for a set of choice widths: the widest label plus the chrome, at
/// least `min_w`, so the box (and the text beside it) does not move when the value changes.
pub fn combo_width_for(label_widths: impl IntoIterator<Item = f32>, min_w: f32) -> f32 {
    let widest = label_widths.into_iter().fold(0.0f32, f32::max);
    (widest + COMBO_CHROME_W).ceil().max(min_w)
}

impl FluentDropdownButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            min_width: Some(px(150.0)),
            max_width: None,
            choices: None,
            disabled: false,
            open: false,
            on_click: None,
        }
    }

    /// V17: fix the width to the widest of `choices` (at least `min_w`, at most `max_w`).
    pub fn fit_choices(mut self, choices: Vec<SharedString>) -> Self {
        self.choices = Some(choices);
        self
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
        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-combo-focus");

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
        let fixed_w = self.choices.as_ref().map(|choices| {
            let min_w = self.min_width.map_or(0.0, f32::from);
            let w = combo_width_for(
                choices
                    .iter()
                    .map(|c| measure_text_px(c, FontWeight::NORMAL, window)),
                min_w,
            );
            px(self.max_width.map_or(w, |m| w.min(f32::from(m))))
        });

        let mut base = h_flex()
            .id(self.id)
            .role(Role::ComboBox)
            .aria_label(self.label.clone())
            .h(px(32.0))
            .when_some(fixed_w, |d, w| d.w(w).flex_shrink_0())
            .when_some(self.min_width, |d, w| d.min_w(w))
            .when_some(self.max_width, |d, w| d.max_w(w))
            // U29: never wider than its row on a narrow window.
            .when(self.max_width.is_none(), |d| d.max_w_full())
            .pl(px(12.0))
            .pr(px(10.0))
            .gap(px(16.0))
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
                .transitions(motion::brushes)
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover))
                .active(move |s| s.bg(bg_active))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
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
) -> AnyElement {
    let popup = dropdown_popup_div(id, items, selected_idx, highlighted_idx, min_w_px, t, on_select);
    // 0.4.3: flyouts fade in and slide down 6 px (WinUI popup open).
    motion::enter(popup, (id, usize::MAX), -6.0, motion::FAST).into_any_element()
}

fn dropdown_popup_div(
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
                            .bg(motion::clear_of(hover_bg))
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
                            .transitions(motion::brushes)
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

/// Menu item handler that runs `f` on the view behind `cx` (no-op once the view is gone).
pub fn menu_action<V: 'static>(
    cx: &Context<V>,
    f: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> MenuActionHandler {
    let weak = cx.entity().downgrade();
    Rc::new(move |_, cx| {
        let _ = weak.update(cx, |this, cx| f(this, cx));
    })
}

pub enum MenuFlyoutEntry {
    Item {
        id: &'static str,
        label: SharedString,
        glyph: &'static str,
        accelerator: Option<&'static str>,
        on_click: MenuActionHandler,
    },
    /// A destructive item (Delete): label and glyph in `SystemFillColorCritical`. Put a
    /// `Separator` before it, away from the harmless items (sweep 12 V10).
    DangerItem {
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
    compact: bool,
    t: &FluentTheme,
) -> AnyElement {
    let menu = menu_flyout_div(entries, highlighted_item_idx, show_focus_ring, compact, t);
    motion::enter(menu, "fluent-menu-flyout-enter", -6.0, motion::FAST).into_any_element()
}

fn menu_flyout_div(
    entries: Vec<MenuFlyoutEntry>,
    highlighted_item_idx: Option<usize>,
    show_focus_ring: bool,
    compact: bool,
    t: &FluentTheme,
) -> Div {
    let mut item_counter = 0usize;
    let hover_bg = t.subtle_fill_secondary;
    let active_bg = t.subtle_fill_tertiary;
    let text_primary = t.text_primary;
    let text_secondary = t.text_secondary;
    let text_critical = t.system_critical;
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

    let (pt_menu, pb_menu, px_menu, row_h, list_gap, sep_mt, sep_mb) = if compact {
        (2.0, 2.0, 2.0, 32.0, 1.0, 0.0, 0.0)
    } else {
        // Mouse mode: top edge at y=158, 3px top + 1px border -> Item 0 top 162, 41px pitch,
        // separator centered between Save as and Delete (y=243), bottom edge at y=369 (h=212).
        (3.0, 4.0, 2.0, 37.0, 4.0, -1.0, -2.0)
    };

    v_flex()
        .w(px(280.0))
        .bg(surface_bg)
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .rounded(px(8.0))
        .shadow(flyout_shadows(t))
        .pt(px(pt_menu))
        .pb(px(pb_menu))
        .px(px(px_menu))
        .gap(px(list_gap))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .children(entries.into_iter().map(move |entry| {
            let danger = matches!(entry, MenuFlyoutEntry::DangerItem { .. });
            match entry {
                MenuFlyoutEntry::Separator => div()
                    .mx(px(-px_menu))
                    .h(px(1.0))
                    .mt(px(sep_mt))
                    .mb(px(sep_mb))
                    .bg(divider_color)
                    .into_any_element(),
                MenuFlyoutEntry::Item {
                    id,
                    label,
                    glyph,
                    accelerator,
                    on_click,
                }
                | MenuFlyoutEntry::DangerItem {
                    id,
                    label,
                    glyph,
                    accelerator,
                    on_click,
                } => {
                    let item_fg = if danger { text_critical } else { text_primary };
                    let my_idx = item_counter;
                    item_counter += 1;
                    let is_hi = highlighted_item_idx == Some(my_idx);
                    let is_focused = is_hi && show_focus_ring;

                    // Use border_2() instead of BoxShadow so focused item has a crisp 2px rounded
                    // outline with transparent interior (no grey shadow fill). Unfocused items reserve
                    // the same 2px transparent border so icon/text columns align identically.
                    h_flex()
                        .id(id)
                        .bg(motion::clear_of(hover_bg))
                        .w_full()
                        .h(px(row_h))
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
                        .transitions(motion::brushes)
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(active_bg))
                        .on_click(move |_, window, cx| {
                            on_click(window, cx);
                            cx.stop_propagation();
                        })
                        .child(glyph_icon(glyph, 16.0).text_color(item_fg))
                        .child(
                            body(label)
                                .text_color(item_fg)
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
            }
        }))
}

// ---------------- FluentContentDialog (WinUI 3 ContentDialog) ----------------

type ClosingDialogs = std::collections::HashMap<&'static str, std::time::Instant>;
type DialogHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

thread_local! {
    static MODAL_SHOWN: Cell<bool> = const { Cell::new(false) };
    /// U33: dialogs fading out after a button press, by id prefix, with the time it was pressed.
    static CLOSING: std::cell::RefCell<ClosingDialogs> = std::cell::RefCell::new(ClosingDialogs::new());
    /// U33: opacity of the closing dialog in this frame (1.0 when none is closing); the smoke over
    /// the nav pane and status bar follows it.
    static MODAL_OPACITY: Cell<f32> = const { Cell::new(1.0) };
    /// U33: a dialog has just faded out itself, so the shell's smoke exit fade is not run again.
    static FADED_OUT: Cell<bool> = const { Cell::new(false) };
}

/// U33: the closing dialog already faded out; the shell skips its own smoke fade once.
pub fn take_faded_out() -> bool {
    FADED_OUT.with(|f| f.replace(false))
}

/// U33: forget a stale "faded out" mark while a dialog is still shown.
pub fn clear_faded_out() {
    FADED_OUT.with(|f| f.set(false));
}

/// Opacity of the window smoke this frame (U33 exit fade).
pub fn modal_opacity() -> f32 {
    MODAL_OPACITY.with(Cell::get)
}

/// U33: WinUI's ContentDialog fades out before its result is acted on. A button press starts the
/// dialog's fade (`motion::FAST`) and runs the handler when it ends; the page then closes the
/// dialog. A handler that keeps the dialog open (an error to show) gets it back at full opacity.
/// Reduced motion runs the handler at once.
fn fade_then(
    id_prefix: &'static str,
    handler: DialogHandler,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |ev, window, cx| {
        if CLOSING.with(|c| c.borrow().contains_key(id_prefix)) {
            return;
        }
        if motion::is_reduced(cx) {
            handler(ev, window, cx);
            return;
        }
        CLOSING.with(|c| c.borrow_mut().insert(id_prefix, std::time::Instant::now()));
        window.refresh();
        let ev = ev.clone();
        let handler = handler.clone();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(motion::FAST).await;
                let _ = cx.update(|window, cx| {
                    CLOSING.with(|c| c.borrow_mut().remove(id_prefix));
                    FADED_OUT.with(|f| f.set(true));
                    handler(&ev, window, cx);
                    window.refresh();
                });
            })
            .detach();
    }
}

/// Exit opacity of the dialog `id_prefix` (`None` when it is not closing).
fn closing_opacity(id_prefix: &'static str) -> Option<f32> {
    let start = CLOSING.with(|c| c.borrow().get(id_prefix).copied())?;
    // Past the fade the handler is about to run: keep it invisible until then.
    Some(motion::exit_fade(start.elapsed(), false).unwrap_or(0.0))
}

/// U6: start of a main-window frame; modal dialogs rendered after this mark the frame modal.
pub fn begin_modal_frame() {
    MODAL_SHOWN.with(|m| m.set(false));
    MODAL_OPACITY.with(|m| m.set(1.0));
}

/// A modal dialog (smoke backdrop) is part of the frame being drawn.
pub fn note_modal() {
    MODAL_SHOWN.with(|m| m.set(true));
}

/// Whether a modal dialog was rendered since `begin_modal_frame` (read at prepaint, after every
/// view of the frame has rendered).
pub fn modal_shown() -> bool {
    MODAL_SHOWN.with(|m| m.get())
}

/// U6 / V5: smoke for window parts outside the page (nav pane, status bar). A page's modal dialog
/// covers only its page; WinUI's ContentDialog smoke covers the whole window, so these parts get
/// an absolute layer that, when a modal is in the frame, paints the same smoke and blocks the mouse.
/// Pages render before any prepaint, so the decision is made there. Put it last in a `relative()`
/// parent.
pub fn modal_smoke_layer(t: &FluentTheme) -> impl IntoElement {
    let smoke = t.smoke_fill_default;
    gpui::canvas(
        |bounds, window, _cx| {
            modal_shown().then(|| window.insert_hitbox(bounds, gpui::HitboxBehavior::BlockMouse))
        },
        move |bounds, hitbox, window, _cx| {
            if hitbox.is_some() {
                let mut c = smoke;
                c.alpha *= modal_opacity();
                window.paint_quad(gpui::PaintQuad::new(bounds).background(c));
            }
        },
    )
    .absolute()
    .inset_0()
}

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
    render_content_dialog_with(
        id_prefix,
        title_text,
        body_el,
        primary_label,
        close_label,
        danger,
        primary_disabled,
        t,
        on_primary,
        on_close,
        true,
        None,
    )
}

/// [`render_content_dialog`] with the caller's focus handles for the primary and close buttons,
/// so a page can keep Tab inside the dialog and start focus on Close (sweep 13 Part F: Danger
/// zone dialogs opened with Delete first in the Tab order).
#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog_focused(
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
    focus: &(FocusHandle, FocusHandle),
) -> AnyElement {
    render_content_dialog_with(
        id_prefix,
        title_text,
        body_el,
        primary_label,
        close_label,
        danger,
        primary_disabled,
        t,
        on_primary,
        on_close,
        true,
        Some(focus),
    )
}

/// [`render_content_dialog`] for a dialog whose primary button may keep it open (an agent call
/// that can fail and show its error in the dialog): the primary acts at once, Close still fades.
#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog_async(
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
    render_content_dialog_with(
        id_prefix,
        title_text,
        body_el,
        primary_label,
        close_label,
        danger,
        primary_disabled,
        t,
        on_primary,
        on_close,
        false,
        None,
    )
}

/// Keeps Tab inside a dialog. Tab and Shift+Tab reach a page as gpui-component Root's
/// `root::Tab` / `root::TabPrev` actions, and a keybinding runs before any key-down listener, so a
/// dialog's own `"tab"` key handler never sees them (sweep 13 Part G2: Tab walked the page behind
/// the donation prompt). `el` handles both actions with `on_tab(back)` and stops them there.
pub fn trap_tab<E: gpui::InteractiveElement>(
    el: E,
    cx: &App,
    on_tab: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> E {
    let on_tab = Rc::new(on_tab);
    let mut el = el;
    for (name, back) in [("root::Tab", false), ("root::TabPrev", true)] {
        if let Ok(action) = cx.build_action(name, None) {
            let f = on_tab.clone();
            el = el.on_boxed_action(&*action, move |_, window, cx| f(back, window, cx));
        }
    }
    el
}

#[allow(clippy::too_many_arguments)]
fn render_content_dialog_with(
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
    fade_primary: bool,
    focus: Option<&(FocusHandle, FocusHandle)>,
) -> AnyElement {
    let on_primary: DialogHandler = Rc::new(on_primary);
    let mut primary_btn = FluentButton::new((id_prefix, 1usize))
        .label(primary_label)
        .disabled(primary_disabled);
    if let Some((p, _)) = focus {
        primary_btn = primary_btn.focus_handle(p.clone());
    }
    primary_btn = if fade_primary {
        primary_btn.on_click(fade_then(id_prefix, on_primary))
    } else {
        primary_btn.on_click(move |ev, window, cx| {
            if !CLOSING.with(|c| c.borrow().contains_key(id_prefix)) {
                on_primary(ev, window, cx);
            }
        })
    };
    primary_btn = if danger {
        primary_btn.danger()
    } else {
        primary_btn.accent()
    };

    let mut close_btn = FluentButton::new((id_prefix, 2usize))
        .label(close_label)
        .on_click(fade_then(id_prefix, Rc::new(on_close)));
    if let Some((_, c)) = focus {
        close_btn = close_btn.focus_handle(c.clone());
    }
    note_modal();
    clear_faded_out();
    let exit = closing_opacity(id_prefix);
    if let Some(f) = exit {
        MODAL_OPACITY.with(|m| m.set(m.get().min(f)));
    }

    let backdrop = div()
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
        // Part G2: the wheel over a dialog scrolled the page behind it.
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        // B1: the 16 px rise is visible: the fade ends after 83 ms, the rise runs the full 250 ms.
        .child(motion::rise_in(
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
                        .child(div().flex_1().min_w_0().child(primary_btn))
                        .child(div().flex_1().min_w_0().child(close_btn)),
                ),
            (id_prefix, 8usize),
            16.0,
            motion::NORMAL,
            0.0,
        ));
    // U33: closing, the whole dialog (smoke and box) fades out; a canvas keeps frames coming.
    if let Some(f) = exit {
        return backdrop
            .opacity(f)
            .child(
                canvas(|_, _, _| {}, |_, _, window, _| window.request_animation_frame())
                    .absolute()
                    .size_0(),
            )
            .into_any_element();
    }
    // 0.4.3: the smoke fades in while the dialog rises into place.
    motion::fade_in(backdrop, (id_prefix, 9usize), motion::FAST).into_any_element()
}

// ---------------- FluentSlider (WinUI 3 Slider) ----------------

struct SliderInteractionState {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    hovered: bool,
    last_value: f32,
    /// 0.4.3: inner thumb size eases between 12 / 14 / 10 px (WinUI 83 ms).
    thumb: motion::Tween,
}

/// WinUI 3 horizontal `Slider` (`generic.xaml` Slider metrics):
/// `4px` rounded track, accent active fill, `20px` circular outer thumb with `12px` inner accent
/// dot (`14px` on hover, `10px` while pressed/dragging), optional bottom ticks (`TickPlacement=BottomRight`),
/// mouse click/drag + keyboard Left/Right/Home/End support.
#[derive(IntoElement)]
pub struct FluentSlider {
    id: ElementId,
    min: f32,
    max: f32,
    step: f32,
    value: f32,
    ticks: Option<usize>,
    disabled: bool,
    height_px: f32,
    on_change: Option<SliderValueHandler>,
    on_release: Option<SliderValueHandler>,
}

impl FluentSlider {
    pub fn new(id: impl Into<ElementId>, min: f32, max: f32, value: f32) -> Self {
        Self {
            id: id.into(),
            min,
            max,
            step: 0.0,
            value,
            ticks: None,
            disabled: false,
            height_px: 32.0,
            on_change: None,
            on_release: None,
        }
    }

    pub fn step(mut self, step: f32) -> Self {
        self.step = step.max(0.0);
        self
    }

    pub fn ticks(mut self, count: usize) -> Self {
        self.ticks = (count >= 2).then_some(count);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn height(mut self, height_px: f32) -> Self {
        self.height_px = height_px;
        self
    }

    pub fn on_change(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn on_release(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_release = Some(Rc::new(f));
        self
    }
}

fn slider_value_from_x(x: Pixels, bounds: Bounds<Pixels>, min: f32, max: f32, step: f32) -> f32 {
    let thumb_r = 10.0_f32;
    let left = f32::from(bounds.origin.x) + thumb_r;
    let span = (f32::from(bounds.size.width) - 2.0 * thumb_r).max(1.0);
    let ratio = ((f32::from(x) - left) / span).clamp(0.0, 1.0);
    let raw = min + (max - min) * ratio;
    let snapped = if step > 0.0 {
        min + ((raw - min) / step).round() * step
    } else {
        raw
    };
    snapped.clamp(min, max)
}

impl RenderOnce for FluentSlider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-slider-focus");

        let state = window.use_keyed_state(
            gpui::ElementId::NamedChild(
                std::sync::Arc::new(self.id.clone()),
                "fluent-slider-state".into(),
            ),
            cx,
            |_, _| SliderInteractionState {
                bounds: Rc::new(Cell::new(Bounds::default())),
                dragging: false,
                hovered: false,
                last_value: self.value,
                thumb: motion::Tween::new(12.0, motion::FASTER),
            },
        );
        let (bounds_cell, dragging, hovered) = state.update(cx, |st, _| {
            st.last_value = self.value;
            (st.bounds.clone(), st.dragging, st.hovered)
        });

        let min = self.min;
        let max = self.max.max(min + f32::EPSILON);
        let step = self.step;
        let value = self.value.clamp(min, max);
        let ratio = ((value - min) / (max - min)).clamp(0.0, 1.0);
        let has_ticks = self.ticks.is_some();
        let tick_count = self.ticks.unwrap_or(0);
        let disabled = self.disabled;

        let track_inactive = if disabled {
            t.control_strong_fill_disabled
        } else {
            t.control_strong_fill_default
        };
        let track_active = if disabled {
            t.accent_fill_disabled
        } else {
            t.accent_fill_default
        };
        let thumb_outer_bg = match t.variant {
            ThemeVariant::Dark => hex_argb(0xFF454545),
            ThemeVariant::Light => hex_argb(0xFFFFFFFF),
            ThemeVariant::HighContrast => t.solid_bg_base,
        };
        let thumb_outer_border = match t.variant {
            ThemeVariant::Dark => hex_argb(0x28FFFFFF),
            ThemeVariant::Light => hex_argb(0x26000000),
            ThemeVariant::HighContrast => t.text_primary,
        };
        let thumb_inner_bg = if disabled {
            t.accent_fill_disabled
        } else if dragging {
            t.accent_fill_tertiary
        } else if hovered {
            t.accent_fill_secondary
        } else {
            t.accent_fill_default
        };
        let inner_target: f32 = if disabled {
            12.0
        } else if dragging {
            10.0
        } else if hovered {
            14.0
        } else {
            12.0
        };
        let reduced_thumb = motion::is_reduced(cx);
        let (inner_diameter, thumb_running) = state.update(cx, |st, _| {
            st.thumb
                .step(inner_target, std::time::Instant::now(), reduced_thumb)
        });
        if thumb_running {
            window.request_animation_frame();
        }
        let tick_color = t.control_strong_fill_default;

        let bounds_for_canvas = bounds_cell.clone();
        let paint_layer = canvas(
            move |bounds, _window, _cx| {
                bounds_for_canvas.set(bounds);
            },
            move |bounds, _, window, _cx| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if w < 20.0 || h < 8.0 {
                    return;
                }
                let thumb_r = 10.0_f32;
                let left_x = f32::from(bounds.origin.x) + thumb_r;
                let span = (w - 2.0 * thumb_r).max(1.0);
                let track_cy = f32::from(bounds.origin.y)
                    + if has_ticks { (h - 6.0) * 0.5 } else { h * 0.5 };
                let thumb_cx = left_x + span * ratio;

                let fill_rect = |bounds: Bounds<Pixels>, radius: Pixels, bg: gpui::Hsla| {
                    gpui::PaintQuad::new(bounds)
                        .background(bg)
                        .corner_radii(radius)
                };

                // Full inactive track (4px tall, 2px radius)
                window.paint_quad(fill_rect(
                    Bounds::new(
                        point(px(left_x - 2.0), px(track_cy - 2.0)),
                        gpui::size(px(span + 4.0), px(4.0)),
                    ),
                    px(2.0),
                    track_inactive,
                ));

                // Active filled track from left edge to thumb center
                let active_w = (thumb_cx - (left_x - 2.0)).max(0.0);
                if active_w > 0.5 {
                    window.paint_quad(fill_rect(
                        Bounds::new(
                            point(px(left_x - 2.0), px(track_cy - 2.0)),
                            gpui::size(px(active_w), px(4.0)),
                        ),
                        px(2.0),
                        track_active,
                    ));
                }

                // Bottom ticks (WinUI TickPlacement=BottomRight, 1x4px ticks)
                if tick_count >= 2 {
                    let tick_y = f32::from(bounds.origin.y) + h - 4.0;
                    for i in 0..tick_count {
                        let frac = i as f32 / (tick_count - 1) as f32;
                        let tx = (left_x + span * frac).round();
                        window.paint_quad(fill_rect(
                            Bounds::new(point(px(tx), px(tick_y)), gpui::size(px(1.0), px(4.0))),
                            px(0.0),
                            tick_color,
                        ));
                    }
                }

                // Outer thumb ring (20x20 circle with 1px stroke)
                let outer_bounds = Bounds::new(
                    point(px(thumb_cx - thumb_r), px(track_cy - thumb_r)),
                    gpui::size(px(thumb_r * 2.0), px(thumb_r * 2.0)),
                );
                window.paint_quad(
                    gpui::PaintQuad::new(outer_bounds)
                        .background(thumb_outer_bg)
                        .corner_radii(px(thumb_r))
                        .border_widths(gpui::Edges::all(px(1.0)))
                        .border_color(thumb_outer_border),
                );

                // Inner accent circle (12px rest / 14px hover / 10px pressed)
                let inner_r = inner_diameter * 0.5;
                window.paint_quad(fill_rect(
                    Bounds::new(
                        point(px(thumb_cx - inner_r), px(track_cy - inner_r)),
                        gpui::size(px(inner_diameter), px(inner_diameter)),
                    ),
                    px(inner_r),
                    thumb_inner_bg,
                ));
            },
        )
        .size_full();

        let shadows = focus_visual_shadows(&t);
        let mut root = div()
            .id(self.id)
            .role(Role::Slider)
            .aria_numeric_value(f64::from(value))
            .aria_min_numeric_value(f64::from(min))
            .aria_max_numeric_value(f64::from(max))
            .w_full()
            .h(px(self.height_px))
            .rounded(px(4.0))
            .child(paint_layer);

        if !disabled {
            let state_hover = state.clone();
            let state_down = state.clone();
            let state_move = state.clone();
            let state_up = state.clone();
            let state_up_out = state.clone();

            let on_change_down = self.on_change.clone();
            let on_change_move = self.on_change.clone();
            let on_change_key = self.on_change;
            let on_release_move = self.on_release.clone();
            let on_release_up = self.on_release.clone();
            let on_release_out = self.on_release.clone();
            let on_release_key = self.on_release;

            let bounds_down = bounds_cell.clone();
            let bounds_move = bounds_cell;

            let key_step = if step > 0.0 {
                step
            } else {
                (max - min) / 20.0
            };

            root = root
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .on_hover(move |is_hover, _window, cx| {
                    state_hover.update(cx, |st, cx| {
                        if st.hovered != *is_hover {
                            st.hovered = *is_hover;
                            cx.notify();
                        }
                    });
                })
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                    let v = slider_value_from_x(ev.position.x, bounds_down.get(), min, max, step);
                    state_down.update(cx, |st, cx| {
                        st.dragging = true;
                        st.last_value = v;
                        cx.notify();
                    });
                    if let Some(ref cb) = on_change_down {
                        cb(v, window, cx);
                    }
                    cx.stop_propagation();
                })
                .on_mouse_move(move |ev: &MouseMoveEvent, window, cx| {
                    let is_drag = state_move.read(cx).dragging;
                    if !is_drag {
                        return;
                    }
                    if ev.pressed_button != Some(MouseButton::Left) {
                        let last = state_move.update(cx, |st, cx| {
                            st.dragging = false;
                            cx.notify();
                            st.last_value
                        });
                        if let Some(ref cb) = on_release_move {
                            cb(last, window, cx);
                        }
                        return;
                    }
                    let v = slider_value_from_x(ev.position.x, bounds_move.get(), min, max, step);
                    state_move.update(cx, |st, _| st.last_value = v);
                    if let Some(ref cb) = on_change_move {
                        cb(v, window, cx);
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_ev: &MouseUpEvent, window, cx| {
                    let was = state_up.update(cx, |st, cx| {
                        let was = st.dragging;
                        st.dragging = false;
                        if was {
                            cx.notify();
                        }
                        (was, st.last_value)
                    });
                    if was.0
                        && let Some(ref cb) = on_release_up
                    {
                        cb(was.1, window, cx);
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_ev: &MouseUpEvent, window, cx| {
                    let was = state_up_out.update(cx, |st, cx| {
                        let was = st.dragging;
                        st.dragging = false;
                        if was {
                            cx.notify();
                        }
                        (was, st.last_value)
                    });
                    if was.0
                        && let Some(ref cb) = on_release_out
                    {
                        cb(was.1, window, cx);
                    }
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let next = match ev.keystroke.key.as_str() {
                        "left" | "down" => Some((value - key_step).clamp(min, max)),
                        "right" | "up" => Some((value + key_step).clamp(min, max)),
                        "home" => Some(min),
                        "end" => Some(max),
                        _ => None,
                    };
                    if let Some(v) = next {
                        if let Some(ref cb) = on_change_key {
                            cb(v, window, cx);
                        }
                        if let Some(ref cb) = on_release_key {
                            cb(v, window, cx);
                        }
                        cx.stop_propagation();
                    }
                });
        }

        root
    }
}

// ---------------- FluentCalendarDatePicker (WinUI 3 CalendarDatePicker) ----------------

/// WinUI 3 `CalendarDatePicker` trigger button (`111×32` default):
/// date text on left, `\u{E787}` calendar glyph on right, `ControlFillColorDefault`, `CornerRadius=4`.
#[derive(IntoElement)]
pub struct FluentCalendarDatePicker {
    id: ElementId,
    label: SharedString,
    width: Option<Pixels>,
    open: bool,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl FluentCalendarDatePicker {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            width: None,
            open: false,
            disabled: false,
            on_click: None,
        }
    }

    pub fn w(mut self, width: Pixels) -> Self {
        self.width = Some(width);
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

impl RenderOnce for FluentCalendarDatePicker {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-cal-focus");

        let shadows = focus_visual_shadows(&t);
        let bg = if self.disabled {
            t.control_fill_disabled
        } else if self.open {
            t.control_fill_tertiary
        } else {
            t.control_fill_default
        };
        let bg_hover = t.control_fill_secondary;
        let bg_active = t.control_fill_tertiary;
        let bd = t.control_elevation_bottom;
        let bd_hover = t.control_elevation_top;
        let on_click_mouse = self.on_click.clone();
        let on_click_key = self.on_click;

        let mut base = h_flex()
            .id(self.id)
            .role(Role::DateInput)
            .aria_label(self.label.clone())
            .h(px(32.0))
            .min_w(px(111.0))
            .when_some(self.width, |d, w| d.w(w))
            .pl(px(11.0))
            .pr(px(10.0))
            .gap(px(10.0))
            .items_center()
            .justify_between()
            .rounded(px(4.0))
            .border_1()
            .bg(bg)
            .border_color(bd)
            .text_color(if self.disabled {
                t.text_disabled
            } else {
                t.text_primary
            });

        base = apply_type_style(base, TypeStyle::Body);

        if !self.disabled {
            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .transitions(motion::brushes)
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover))
                .active(move |s| s.bg(bg_active))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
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

        base.child(self.label)
            .child(glyph_icon(CALENDAR, 14.0).text_color(t.text_secondary))
    }
}

/// WinUI 3 `CalendarView` flyout for `CalendarDatePicker`.
#[allow(clippy::too_many_arguments)]
pub fn render_calendar_popup(
    id: &'static str,
    view_year: i32,
    view_month: u32,
    selected: NaiveDate,
    today: NaiveDate,
    t: &FluentTheme,
    on_prev_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_next_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_select: impl Fn(NaiveDate, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let popup = calendar_popup_div(
        id, view_year, view_month, selected, today, t, on_prev_month, on_next_month, on_select,
    );
    motion::enter(popup, (id, usize::MAX), -6.0, motion::FAST).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn calendar_popup_div(
    id: &'static str,
    view_year: i32,
    view_month: u32,
    selected: NaiveDate,
    today: NaiveDate,
    t: &FluentTheme,
    on_prev_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_next_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_select: impl Fn(NaiveDate, &mut Window, &mut App) + 'static,
) -> Div {
    let weekdays = crate::i18n::weekday_short_names();

    let first_of_month =
        NaiveDate::from_ymd_opt(view_year, view_month, 1).unwrap_or(today);
    let month_label = crate::i18n::month_year(first_of_month);
    let leading = first_of_month.weekday().num_days_from_sunday() as i64;
    let grid_start = first_of_month - chrono::Duration::days(leading);
    let can_next = view_year < today.year()
        || (view_year == today.year() && view_month < today.month());

    let on_select = Rc::new(on_select);
    let hover_bg = t.subtle_fill_secondary;
    let active_bg = t.subtle_fill_tertiary;
    let accent_bg = t.accent_fill_default;
    let accent_fg = t.text_on_accent_primary;

    let mut rows: Vec<AnyElement> = Vec::with_capacity(6);
    for week in 0..6i64 {
        let mut cells: Vec<AnyElement> = Vec::with_capacity(7);
        for dow in 0..7i64 {
            let day = grid_start + chrono::Duration::days(week * 7 + dow);
            let in_month = day.month() == view_month && day.year() == view_year;
            let is_today = day == today;
            let is_selected = day == selected;
            let is_future = day > today;
            let cb = on_select.clone();

            let text_col = if is_today {
                accent_fg
            } else if is_future {
                t.text_disabled
            } else if in_month {
                t.text_primary
            } else {
                t.text_tertiary
            };

            let mut cell = div()
                .id((id, (week * 7 + dow) as usize))
                .w(px(36.0))
                .h(px(36.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if is_selected && !is_today {
                    accent_bg
                } else {
                    t.subtle_fill_transparent
                })
                .bg(if is_today { accent_bg } else { motion::clear_of(hover_bg) })
                .child(body(day.day().to_string()).text_color(text_col));

            if !is_future {
                cell = cell
                    .cursor_pointer()
                    .when(!is_today, |d| {
                        d.transitions(motion::brushes).hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                    })
                    .on_click(move |_, window, cx| {
                        cb(day, window, cx);
                        cx.stop_propagation();
                    });
            }
            cells.push(cell.into_any_element());
        }
        rows.push(h_flex().gap(px(2.0)).children(cells).into_any_element());
    }

    v_flex()
        .w(px(284.0))
        .bg(t.solid_bg_tertiary)
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .rounded(px(8.0))
        .shadow(flyout_shadows(t))
        .p(px(10.0))
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .child(body_strong(month_label).text_color(t.text_primary))
                .child(
                    h_flex()
                        .gap(px(2.0))
                        .child(
                            FluentButton::new((id, 100usize))
                                .subtle()
                                .size(px(32.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .content(glyph_icon(CHEVRON_LEFT, 12.0).text_color(t.text_primary))
                                .on_click(on_prev_month),
                        )
                        .child(
                            FluentButton::new((id, 101usize))
                                .subtle()
                                .size(px(32.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .disabled(!can_next)
                                .content(glyph_icon(CHEVRON_RIGHT, 12.0).text_color(if can_next {
                                    t.text_primary
                                } else {
                                    t.text_disabled
                                }))
                                .on_click(on_next_month),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap(px(2.0))
                .children(weekdays.into_iter().map(|wd| {
                    div()
                        .w(px(36.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(caption(wd).text_color(t.text_secondary))
                })),
        )
        .child(v_flex().gap(px(2.0)).children(rows))
}

// ---------------- FluentTimePicker (WinUI 3 TimePicker) ----------------

/// Hour label and optional AM/PM suffix for a 24-hour value `hour` (0..=23).
/// 24-hour: `"00"`..`"23"` with `None`; 12-hour: `"12"` AM for 0, `"1"` PM for 13, etc.
pub(crate) fn format_time_picker_hour(hour: u32, use_12h: bool) -> (String, Option<&'static str>) {
    let h = hour % 24;
    if use_12h {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        let mer = if h >= 12 { "PM" } else { "AM" };
        (h12.to_string(), Some(mer))
    } else {
        (format!("{h:02}"), None)
    }
}

/// 0-based row index of `hour` (0..=23) in the TimePicker hour column (`0..24` or `1..=12`).
pub(crate) fn time_picker_hour_index(hour: u32, use_12h: bool) -> usize {
    let h = hour % 24;
    if use_12h {
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        (h12 - 1) as usize
    } else {
        h as usize
    }
}

fn hour_12_to_24(h12: u32, is_pm: bool) -> u32 {
    match (h12 % 12, is_pm) {
        (v, false) => v,
        (v, true) => v + 12,
    }
}

/// WinUI 3 `TimePicker` trigger button (`242×32`):
/// two equal columns (hour | minute) in 24-hour Regional Format, or three (hour | minute | AM/PM)
/// in 12-hour Regional Format, separated by 1 px dividers.
#[derive(IntoElement)]
pub struct FluentTimePicker {
    id: ElementId,
    hour: u32,
    minute: u32,
    open: bool,
    disabled: bool,
    aria_label: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl FluentTimePicker {
    pub fn new(id: impl Into<ElementId>, hour: u32, minute: u32) -> Self {
        Self {
            id: id.into(),
            hour: hour % 24,
            minute: minute % 60,
            open: false,
            disabled: false,
            aria_label: None,
            on_click: None,
        }
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentTimePicker {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = keyed_focus_handle(window, cx, &self.id, "fluent-time-focus");

        let shadows = focus_visual_shadows(&t);
        let bg = if self.disabled {
            t.control_fill_disabled
        } else if self.open {
            t.control_fill_tertiary
        } else {
            t.control_fill_default
        };
        let bg_hover = t.control_fill_secondary;
        let bg_active = t.control_fill_tertiary;
        let bd = t.control_elevation_bottom;
        let bd_hover = t.control_elevation_top;
        let on_click_mouse = self.on_click.clone();
        let on_click_key = self.on_click;

        let use_12h = crate::i18n::uses_12_hour_clock();
        let (hour_text, mer) = format_time_picker_hour(self.hour, use_12h);
        let min_text = format!("{:02}", self.minute);
        let a11y_label = self
            .aria_label
            .unwrap_or_else(|| crate::i18n::short_time(self.hour, self.minute).into());

        let mut base = h_flex()
            .id(self.id)
            .role(Role::TimeInput)
            .aria_label(a11y_label)
            .w(px(242.0))
            .h(px(32.0))
            .items_center()
            .rounded(px(4.0))
            .border_1()
            .overflow_hidden()
            .bg(bg)
            .border_color(bd)
            .text_color(if self.disabled {
                t.text_disabled
            } else {
                t.text_primary
            });

        base = apply_type_style(base, TypeStyle::Body);

        if !self.disabled {
            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .transitions(motion::brushes)
                .hover(move |s| s.bg(bg_hover).border_color(bd_hover))
                .active(move |s| s.bg(bg_active))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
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

        let cell = |text: String| {
            div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(text)
        };
        let divider = || div().w(px(1.0)).h_full().bg(t.control_stroke_default);

        base.child(cell(hour_text))
            .child(divider())
            .child(cell(min_text))
            .when_some(mer, |row, m| row.child(divider()).child(cell(m.to_string())))
    }
}

/// WinUI 3 `TimePickerFlyout`: scrollable hour / minute (and AM/PM in 12-hour format) columns
/// above Accept / Dismiss footer buttons.
#[allow(clippy::too_many_arguments)]
pub fn render_time_picker_popup(
    id: &'static str,
    hour: u32,
    minute: u32,
    hour_scroll: &gpui::ScrollHandle,
    minute_scroll: &gpui::ScrollHandle,
    t: &FluentTheme,
    on_change: impl Fn(u32, u32, &mut Window, &mut App) + 'static,
    on_accept: impl Fn(&mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let cur_h = hour % 24;
    let cur_m = minute % 60;
    let use_12h = crate::i18n::uses_12_hour_clock();
    let cur_is_pm = cur_h >= 12;
    let cur_h12 = match cur_h % 12 {
        0 => 12,
        v => v,
    };

    let on_change = Rc::new(on_change);
    let hover_bg = t.subtle_fill_secondary;
    let active_bg = t.subtle_fill_tertiary;
    let accent_bg = t.accent_fill_default;
    let accent_fg = t.text_on_accent_primary;
    let primary_fg = t.text_primary;

    let make_row = |row_id: usize, label: String, selected: bool, next_h: u32, next_m: u32| {
        let cb = on_change.clone();
        let inner = div()
            .id((id, row_id))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(if selected { accent_bg } else { motion::clear_of(hover_bg) })
            .when(!selected, |d| {
                d.transitions(motion::brushes)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
            })
            .on_click(move |_, window, cx| {
                cb(next_h, next_m, window, cx);
                cx.stop_propagation();
            })
            .child(body(label).text_color(if selected { accent_fg } else { primary_fg }));

        div()
            .w_full()
            .h(px(40.0))
            .flex_shrink_0()
            .p(px(4.0))
            .child(inner)
            .into_any_element()
    };

    let hour_rows: Vec<AnyElement> = if use_12h {
        (1u32..=12)
            .map(|h12| {
                make_row(
                    h12 as usize,
                    h12.to_string(),
                    h12 == cur_h12,
                    hour_12_to_24(h12, cur_is_pm),
                    cur_m,
                )
            })
            .collect()
    } else {
        (0u32..24)
            .map(|h| make_row(h as usize, format!("{h:02}"), h == cur_h, h, cur_m))
            .collect()
    };

    let min_rows: Vec<AnyElement> = (0u32..60)
        .map(|m| make_row(100 + m as usize, format!("{m:02}"), m == cur_m, cur_h, m))
        .collect();

    let mer_rows: Vec<AnyElement> = if use_12h {
        [(false, "AM"), (true, "PM")]
            .into_iter()
            .enumerate()
            .map(|(i, (is_pm, label))| {
                make_row(
                    200 + i,
                    label.to_string(),
                    is_pm == cur_is_pm,
                    hour_12_to_24(cur_h12, is_pm),
                    cur_m,
                )
            })
            .collect()
    } else {
        Vec::new()
    };

    let popup = v_flex()
        .w(px(242.0))
        .bg(t.solid_bg_tertiary)
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .rounded(px(8.0))
        .shadow(flyout_shadows(t))
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            h_flex()
                .w_full()
                .h(px(280.0))
                .child(
                    div()
                        .id((id, 1000usize))
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .track_scroll(hour_scroll)
                        .flex()
                        .flex_col()
                        .children(hour_rows),
                )
                .child(div().w(px(1.0)).h_full().bg(t.control_stroke_default))
                .child(
                    div()
                        .id((id, 1001usize))
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .track_scroll(minute_scroll)
                        .flex()
                        .flex_col()
                        .children(min_rows),
                )
                .when(use_12h, |row| {
                    row.child(div().w(px(1.0)).h_full().bg(t.control_stroke_default))
                        .child(
                            div()
                                .id((id, 1002usize))
                                .flex_1()
                                .h_full()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .children(mer_rows),
                        )
                }),
        )
        .child(div().w_full().h(px(1.0)).bg(t.control_stroke_default))
        .child(
            h_flex()
                .w_full()
                .h(px(40.0))
                .child(
                    FluentButton::new((id, 2000usize))
                        .subtle()
                        .accessible_name(crate::i18n::tr("Accept"))
                        .size(px(120.0), px(40.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(ACCEPT, 14.0).text_color(t.text_primary))
                        .on_click(move |_, window, cx| {
                            on_accept(window, cx);
                            cx.stop_propagation();
                        }),
                )
                .child(
                    FluentButton::new((id, 2001usize))
                        .subtle()
                        .accessible_name(crate::i18n::tr("Dismiss"))
                        .size(px(120.0), px(40.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(DISMISS, 14.0).text_color(t.text_primary))
                        .on_click(move |_, window, cx| {
                            on_dismiss(window, cx);
                            cx.stop_propagation();
                        }),
                ),
        );

    motion::enter(popup, (id, usize::MAX), -6.0, motion::FAST).into_any_element()
}

// ---------------- FluentProgressBar (WinUI 3 ProgressBar) ----------------

/// WinUI 3 horizontal `ProgressBar`: `3px` tall rounded track with accent fill (`0.0..=1.0`),
/// or indeterminate sliding bar when `indeterminate == true` (static partial bar in Limited Motion).
#[derive(IntoElement)]
pub struct FluentProgressBar {
    id: ElementId,
    progress: f32,
    indeterminate: bool,
}

impl FluentProgressBar {
    pub fn new(id: impl Into<ElementId>, progress: f32) -> Self {
        Self {
            id: id.into(),
            progress: progress.clamp(0.0, 1.0),
            indeterminate: false,
        }
    }

    pub fn indeterminate(mut self, indeterminate: bool) -> Self {
        self.indeterminate = indeterminate;
        self
    }
}

impl RenderOnce for FluentProgressBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let track_color = t.control_strong_fill_disabled;
        let fill_color = t.accent_fill_default;
        let progress = self.progress;
        let reduced = motion::is_reduced(cx);

        let paint_bar = move |start_frac: f32, end_frac: f32| {
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if w <= 1.0 {
                        return;
                    }
                    let cy = f32::from(bounds.origin.y) + h * 0.5;
                    // Track (1px thin line as in WinUI 3)
                    window.paint_quad(
                        gpui::PaintQuad::new(Bounds::new(
                            point(bounds.origin.x, px(cy - 0.5)),
                            gpui::size(px(w), px(1.0)),
                        ))
                        .background(track_color),
                    );
                    let x0 = f32::from(bounds.origin.x) + w * start_frac.clamp(0.0, 1.0);
                    let x1 = f32::from(bounds.origin.x) + w * end_frac.clamp(0.0, 1.0);
                    if x1 > x0 + 0.5 {
                        window.paint_quad(
                            gpui::PaintQuad::new(Bounds::new(
                                point(px(x0), px(cy - 1.5)),
                                gpui::size(px(x1 - x0), px(3.0)),
                            ))
                            .background(fill_color)
                            .corner_radii(px(1.5)),
                        );
                    }
                },
            )
            .w_full()
            .h(px(4.0))
        };

        if self.indeterminate && !reduced {
            div()
                .id(self.id.clone())
                .role(Role::ProgressIndicator)
                .w_full()
                .h(px(4.0))
                .with_animation(
                    gpui::ElementId::NamedChild(std::sync::Arc::new(self.id), "fluent-pbar".into()),
                    Animation::new(Duration::from_millis(1400)).repeat(),
                    move |el, delta| {
                        let start = (delta * 1.35 - 0.35).clamp(0.0, 1.0);
                        let end = (delta * 1.35).clamp(0.0, 1.0);
                        el.child(paint_bar(start, end))
                    },
                )
                .into_any_element()
        } else if self.indeterminate {
            div()
                .id(self.id)
                .role(Role::ProgressIndicator)
                .w_full()
                .h(px(4.0))
                .child(paint_bar(0.15, 0.55))
                .into_any_element()
        } else {
            div()
                .id(self.id)
                .role(Role::ProgressIndicator)
                .aria_numeric_value(f64::from(progress) * 100.0)
                .aria_min_numeric_value(0.0)
                .aria_max_numeric_value(100.0)
                .w_full()
                .h(px(4.0))
                .child(paint_bar(0.0, progress))
                .into_any_element()
        }
    }
}

// ---------------- FluentInputBox & FluentNumberBox ----------------

/// Styled single-line WinUI 3 `TextBox` (`32px` height, `ControlFillColorDefault`,
/// focused `ControlFillColorInputActive` + 2px accent bottom line, `Segoe UI Variable Text 14/20`
/// so ascenders, descenders, and stacked Vietnamese diacritics never clip).
pub fn render_fluent_text_box(
    id: impl Into<ElementId>,
    state: &Entity<InputState>,
    disabled: bool,
    masked: bool,
    min_w_px: Option<f32>,
    window: &Window,
    cx: &App,
) -> gpui::Stateful<Div> {
    let t = FluentTheme::of(cx);
    let focused = !disabled && gpui::Focusable::focus_handle(state.read(cx), cx).is_focused(window);
    let mut input = Input::new(state)
        .appearance(false)
        .disabled(disabled)
        .py(px(0.0))
        .px(px(0.0))
        .font(crate::i18n::ui_font())
        .text_size(px(14.0))
        .line_height(px(20.0))
        .text_color(if disabled {
            t.text_disabled
        } else {
            t.text_primary
        });
    if masked {
        input = input.mask_toggle();
    }
    input = gpui::Styled::h(input, px(28.0));

    div()
        .id(id)
        .relative()
        .h(px(32.0))
        .when_some(min_w_px, |d, w| d.min_w(px(w)))
        .rounded(px(4.0))
        .bg(if disabled {
            t.control_fill_disabled
        } else if focused {
            t.control_fill_input_active
        } else {
            t.control_fill_default
        })
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_color(t.text_control_border_default)
        .flex()
        .items_center()
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(30.0))
                .pl(px(10.0))
                .pr(px(6.0))
                .flex()
                .items_center()
                .child(input),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(if focused { px(2.0) } else { px(1.0) })
                .bg(if disabled {
                    t.control_stroke_default
                } else if focused {
                    t.text_control_border_bottom_focused
                } else {
                    t.text_control_border_bottom_rest
                }),
        )
}

/// WinUI 3 `NumberBox` (`SpinButtonPlacementMode=Compact`, `MinWidth=160`, `Height=32`):
/// single-line input on the left + compact up/down spin chevron column on the right.
#[allow(clippy::too_many_arguments)]
pub fn render_fluent_number_box(
    id_prefix: &'static str,
    state: &Entity<InputState>,
    disabled: bool,
    min_w_px: f32,
    window: &Window,
    cx: &App,
    on_increment: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_decrement: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let t = FluentTheme::of(cx);
    let focused = !disabled && gpui::Focusable::focus_handle(state.read(cx), cx).is_focused(window);
    let mut input = Input::new(state)
        .appearance(false)
        .disabled(disabled)
        .py(px(0.0))
        .px(px(0.0))
        .font(crate::i18n::ui_font())
        .text_size(px(14.0))
        .line_height(px(20.0))
        .text_color(if disabled {
            t.text_disabled
        } else {
            t.text_primary
        });
    input = gpui::Styled::h(input, px(28.0));

    let hover_bg = t.subtle_fill_secondary;
    let active_bg = t.subtle_fill_tertiary;
    let glyph_col = if disabled {
        t.text_disabled
    } else {
        t.text_secondary
    };

    // WinUI NumberBox SpinButtonPlacementMode=Compact: single centered combined up/down glyph
    // (`&#xEC8F;`, 12px, Margin="0,0,8,0") with upper/lower interactive hit halves.
    let spin_col = div()
        .relative()
        .w(px(28.0))
        .h(px(30.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .pr(px(4.0))
        .child(glyph_icon(CHEVRON_UP_DOWN, 12.0).text_color(glyph_col))
        .child(
            v_flex()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id((id_prefix, 1usize))
                        .bg(motion::clear_of(hover_bg))
                        .w_full()
                        .h(px(15.0))
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .transitions(motion::brushes)
                                .hover(move |s| s.bg(hover_bg))
                                .active(move |s| s.bg(active_bg))
                                .on_click(on_increment)
                        }),
                )
                .child(
                    div()
                        .id((id_prefix, 2usize))
                        .bg(motion::clear_of(hover_bg))
                        .w_full()
                        .h(px(15.0))
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .transitions(motion::brushes)
                                .hover(move |s| s.bg(hover_bg))
                                .active(move |s| s.bg(active_bg))
                                .on_click(on_decrement)
                        }),
                ),
        );

    div()
        .id((id_prefix, 0usize))
        .relative()
        .h(px(32.0))
        .min_w(px(min_w_px))
        .w(px(min_w_px))
        .rounded(px(4.0))
        .bg(if disabled {
            t.control_fill_disabled
        } else if focused {
            t.control_fill_input_active
        } else {
            t.control_fill_default
        })
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_color(t.text_control_border_default)
        .flex()
        .items_center()
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(30.0))
                .pl(px(10.0))
                .pr(px(2.0))
                .flex()
                .items_center()
                .child(input),
        )
        .child(spin_col)
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(if focused { px(2.0) } else { px(1.0) })
                .bg(if disabled {
                    t.control_stroke_default
                } else if focused {
                    t.text_control_border_bottom_focused
                } else {
                    t.text_control_border_bottom_rest
                }),
        )
}

// ---------------- CheckBox ----------------

/// WinUI 3 `CheckBox` (`20×20` rounded `4px` box, accent fill + checkmark when checked,
/// optional `Body` label on the right).
#[derive(IntoElement)]
pub struct FluentCheckBox {
    id: ElementId,
    checked: bool,
    disabled: bool,
    label: Option<SharedString>,
    on_toggle: Option<ToggleHandler>,
    focus_handle: Option<FocusHandle>,
}

impl FluentCheckBox {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            label: None,
            on_toggle: None,
            focus_handle: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The caller's focus handle (a dialog that keeps Tab inside it).
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_toggle(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for FluentCheckBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus_handle = match self.focus_handle {
            Some(h) => h,
            None => keyed_focus_handle(window, cx, &self.id, "fluent-chk-focus"),
        };

        let checked = self.checked;
        let disabled = self.disabled;
        let shadows = focus_visual_shadows(&t);
        let on_click = self.on_toggle.clone();
        let on_key = self.on_toggle;

        let (box_bg, box_bd) = if checked {
            if disabled {
                (t.accent_fill_disabled, t.accent_fill_disabled)
            } else {
                (t.accent_fill_default, t.accent_fill_default)
            }
        } else if disabled {
            (t.control_fill_disabled, t.control_stroke_default)
        } else {
            (t.control_alt_fill_secondary, t.control_strong_stroke_default)
        };

        let box_el = div()
            .w(px(20.0))
            .h(px(20.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(box_bd)
            .bg(box_bg)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |d| {
                d.child(glyph_icon(CHECKMARK_GLYPH, 12.0).text_color(if disabled {
                    t.text_on_accent_disabled
                } else {
                    t.text_on_accent_primary
                }))
            });

        h_flex()
            .id(self.id)
            .role(Role::CheckBox)
            .aria_toggled(if checked { Toggled::True } else { Toggled::False })
            .when_some(self.label.clone(), |d, l| d.aria_label(l))
            .aria_disabled(disabled)
            .min_h(px(32.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(4.0))
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .track_focus(&focus_handle)
                    .focus_visible(move |s| s.shadow(shadows.clone()))
                    .when_some(on_click, |d, cb| {
                        d.on_click(move |ev, window, cx| {
                            if !ev.is_keyboard() {
                                cb(!checked, window, cx);
                            }
                        })
                    })
                    .when_some(on_key, |d, cb| {
                        d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if matches!(ev.keystroke.key.as_str(), "space" | "enter") {
                                cb(!checked, window, cx);
                                cx.stop_propagation();
                            }
                        })
                    })
            })
            .child(box_el)
            .when_some(self.label, |d, lbl| {
                d.child(body(lbl).text_color(if disabled {
                    t.text_disabled
                } else {
                    t.text_primary
                }))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{combo_width_for, format_time_picker_hour, hour_12_to_24, time_picker_hour_index};

    #[test]
    fn combo_width_follows_the_widest_choice_not_the_value_v17() {
        // "Use Windows setting" vs "Dark": one width whichever is shown.
        assert_eq!(combo_width_for([130.4, 30.0, 32.0], 160.0), 181.0);
        assert_eq!(combo_width_for([30.0, 32.0], 160.0), 160.0);
        assert_eq!(combo_width_for([], 160.0), 160.0);
    }

    #[test]
    fn time_picker_hour_labels_follow_12h_and_24h_rules() {
        assert_eq!(format_time_picker_hour(0, true), ("12".to_string(), Some("AM")));
        assert_eq!(format_time_picker_hour(1, true), ("1".to_string(), Some("AM")));
        assert_eq!(format_time_picker_hour(12, true), ("12".to_string(), Some("PM")));
        assert_eq!(format_time_picker_hour(13, true), ("1".to_string(), Some("PM")));
        assert_eq!(format_time_picker_hour(23, true), ("11".to_string(), Some("PM")));

        for h in 0..24 {
            assert_eq!(format_time_picker_hour(h, false), (format!("{h:02}"), None));
            assert_eq!(time_picker_hour_index(h, false), h as usize);
        }
        assert_eq!(time_picker_hour_index(0, true), 11);
        assert_eq!(time_picker_hour_index(13, true), 0);
        assert_eq!(hour_12_to_24(12, false), 0);
        assert_eq!(hour_12_to_24(12, true), 12);
        assert_eq!(hour_12_to_24(1, true), 13);
        assert_eq!(hour_12_to_24(11, true), 23);
    }
}
