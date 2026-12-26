// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 / Fluent Design controls with exact metrics, states (rest, pointer over,
//! pressed, disabled, keyboard focus with two-ring focus visual), and motion.

use std::cell::Cell;
use std::rc::Rc;

use chrono::{Datelike as _, NaiveDate};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, BoxShadow, ClickEvent,
    Context, Div, ElementId, Entity, FocusHandle, Font, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, TextRun, Window, anchored, canvas, deferred, div,
    point, prelude::FluentBuilder as _, px, Role, Toggled, TransformationMatrix,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::{h_flex, v_flex};

use crate::motion;

use super::icons::{
    ACCEPT, CALENDAR, CHECKMARK_GLYPH, CHEVRON_DOWN, CHEVRON_LEFT, CHEVRON_RIGHT, CHEVRON_UP_DOWN,
    DISMISS, STATUS_CIRCLE_CHECKMARK, STATUS_CIRCLE_ERROR_X, STATUS_CIRCLE_EXCLAMATION, STATUS_CIRCLE_INFO,
    STATUS_CIRCLE_OUTER, glyph_icon,
};
use super::tokens::{FillStyle, FluentTheme, ThemeVariant, hex_argb};
use super::typography::{
    FONT_TEXT, TypeStyle, apply_type_style, body, body_strong, caption, subtitle,
};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type SliderValueHandler = Rc<dyn Fn(f32, &mut Window, &mut App)>;

pub fn keyed_focus_handle(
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

pub fn list_step(key: &str, at: Option<usize>, len: usize, page: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    let to = match (key, at) {
        ("home", _) => 0,
        ("end", _) => last,
        ("up" | "down" | "pageup" | "pagedown", None) => 0,
        ("up", Some(i)) => i.saturating_sub(1),
        ("down", Some(i)) => i + 1,
        ("pageup", Some(i)) => i.saturating_sub(page),
        ("pagedown", Some(i)) => i + page,
        _ => return None,
    };
    Some(to.min(last))
}

pub fn keyboard_target(
    el: gpui::Stateful<Div>,
    focus: &FocusHandle,
    role: gpui::Role,
    label: impl Into<SharedString>,
    t: &FluentTheme,
) -> gpui::Stateful<Div> {
    let shadows = focus_visual_shadows_inset(t);
    el.role(role)
        .aria_label(label)
        .track_focus(focus)
        .focus_visible(move |s| s.shadow(shadows.clone()))
}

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

pub const TOGGLE_FOCUS_PAD: f32 = 6.0;

pub fn mark_row<E: gpui::Styled>(row: E, bg: gpui::Hsla, t: &FluentTheme) -> E {
    if t.is_high_contrast() { row.shadow(focus_visual_shadows_inset(t)) } else { row.bg(bg) }
}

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

#[derive(IntoElement)]
pub struct FluentSettingsCard {
    id: ElementId,
    glyph: &'static str,
    header: SharedString,
    description: Option<SharedString>,
    action_glyph: Option<&'static str>,
    disabled_note: Option<SharedString>,
    focus: Option<FocusHandle>,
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
            focus: None,
            on_click: None,
        }
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    pub fn action_glyph(mut self, glyph: &'static str) -> Self {
        self.action_glyph = Some(glyph);
        self
    }

    pub fn disabled_note(mut self, note: Option<SharedString>) -> Self {
        self.disabled_note = note;
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus = Some(handle);
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

pub const SETTINGS_CARD_MIN_H: f32 = 68.0;

impl RenderOnce for FluentSettingsCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus = self.focus.unwrap_or_else(|| keyed_focus_handle(window, cx, &self.id, "fluent-settings-card-focus"));
        let shadows = focus_visual_shadows(&t);
        let rest = t.fill(t.card_bg_default, t.text_primary);
        let hover = t.fill(t.control_fill_secondary, t.text_primary);
        let active = t.fill(t.control_fill_tertiary, t.text_primary);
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
            .painted(rest)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(8.0))
            .cursor_pointer()
            .track_focus(&focus)
            .focus_visible(move |s| s.shadow(shadows.clone()))
            .transitions(motion::brushes)
            .hover(move |s| s.painted(hover))
            .active(move |s| s.painted(active))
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
                        if !ev.is_held {
                            cb(&ClickEvent::default(), window, cx);
                        }
                        cx.stop_propagation();
                    }
                })
            })
            .child(glyph_icon(self.glyph, 20.0).flex_none())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(body(self.header))
                    .when_some(line, |d, l| d.child(caption(l).text_in_fill(&t, t.text_secondary))),
            )
            .when_some(self.action_glyph, |d, g| {
                d.child(glyph_icon(g, 13.0).flex_none().text_in_fill(&t, t.text_secondary))
            })
    }
}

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
    padding: Option<(Pixels, Pixels, Pixels, Pixels)>,
    focus_handle: Option<FocusHandle>,
    force_focus_ring: bool,
    on_click: Option<ClickHandler>,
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
            force_focus_ring: false,
            on_click: None,
            accessible_name: None,
        }
    }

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

    pub fn force_focus_ring(mut self, force: bool) -> Self {
        self.force_focus_ring = force;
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
                .track_focus(&focus_handle);
            if self.force_focus_ring {
                let s = shadows.clone();
                base = base.focus(move |st| st.shadow(s.clone()));
            } else {
                base = base.focus_visible(move |st| st.shadow(shadows.clone()));
            }
            base = base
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
                            if !ev.is_held {
                                cb(&ClickEvent::default(), window, cx);
                            }
                            cx.stop_propagation();
                        }
                    })
                });
        }

        if !disabled && focus_handle.is_focused(window) {
            base = base.child(focus_mark(&focus_handle));
        }
        if let Some(child) = self.child {
            base.child(child)
        } else if let Some(label) = self.label {
            base.child(div().min_w_0().truncate().child(label))
        } else {
            base
        }
    }
}

#[derive(IntoElement)]
pub struct FluentHyperlinkButton {
    id: ElementId,
    label: SharedString,
    disabled: bool,
    padding: (Pixels, Pixels, Pixels, Pixels),
    focus: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

impl FluentHyperlinkButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            padding: (px(6.0), px(12.0), px(7.0), px(12.0)),
            focus: None,
            on_click: None,
        }
    }

    pub fn padding(mut self, top: Pixels, right: Pixels, bottom: Pixels, left: Pixels) -> Self {
        self.padding = (top, right, bottom, left);
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus = Some(handle);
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
        let focus_handle = self.focus.unwrap_or_else(|| keyed_focus_handle(window, cx, &self.id, "fluent-link-focus"));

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
            let hover = t.fill(t.subtle_fill_secondary, t.accent_text_secondary);
            let active = t.fill(t.subtle_fill_tertiary, t.accent_text_tertiary);

            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .transitions(motion::brushes)
                .hover(move |s| s.painted(hover))
                .active(move |s| s.painted(active))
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
                            if !ev.is_held {
                                cb(&ClickEvent::default(), window, cx);
                            }
                            cx.stop_propagation();
                        }
                    })
                });
        }

        base.child(self.label)
    }
}

struct ToggleAnimState {
    last_checked: bool,
    from_checked: bool,
    generation: u64,
    hovered: bool,
}

#[derive(IntoElement)]
pub struct FluentToggleSwitch {
    id: ElementId,
    checked: bool,
    disabled: bool,
    header: Option<SharedString>,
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
        let knob_top = (18.0 - knob_size) / 2.0;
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
                    Animation::new(motion::FAST).with_easing(motion::decelerate()),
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

        let switch_row = h_flex()
            .id(self.id)
            .role(Role::Switch)
            .when_some(self.accessible_name.clone().or_else(|| self.header.clone()), |d, n| d.aria_label(n))
            .aria_toggled(if checked { Toggled::True } else { Toggled::False })
            .aria_disabled(disabled)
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
                                if !ev.is_held {
                                    cb(!checked, window, cx);
                                }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoBarSeverity {
    Informational,
    Success,
    Warning,
    Error,
}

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
    more_actions: Vec<(SharedString, ClickHandler)>,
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
            more_actions: Vec::new(),
            on_action: None,
            on_close: None,
            compact: false,
        }
    }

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

    pub fn secondary_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action2_label = Some(label.into());
        self.on_action2 = Some(Rc::new(on_click));
        self
    }

    pub fn more_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.more_actions.push((label.into(), Rc::new(on_click)));
        self
    }

    pub fn on_close(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

pub(crate) fn measure_text_px(text: &SharedString, weight: FontWeight, window: &Window) -> f32 {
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

        let badge = div()
            .relative()
            .w(px(16.0))
            .h(px(16.0))
            .flex_shrink_0()
            .child(glyph_icon(STATUS_CIRCLE_OUTER, 16.0).absolute().top_0().left_0().text_color(icon_bg))
            .child(glyph_icon(glyph, 16.0).absolute().top_0().left_0().text_color(t.text_inverse));

        let has_title = !self.title.is_empty();
        let has_msg = !self.message.is_empty();
        let has_action =
            self.action_label.is_some() || self.action2_label.is_some() || !self.more_actions.is_empty();

        let title_w = measure_text_px(&self.title, FontWeight::SEMIBOLD, window);
        let msg_w = measure_text_px(&self.message, FontWeight::NORMAL, window);
        let action_labels: Vec<&SharedString> = [self.action_label.as_ref(), self.action2_label.as_ref()]
            .into_iter()
            .flatten()
            .chain(self.more_actions.iter().map(|(l, _)| l))
            .collect();
        let action_w = action_labels
            .iter()
            .map(|lbl| measure_text_px(lbl, FontWeight::NORMAL, window) + 24.0)
            .sum::<f32>()
            + 8.0 * action_labels.len().saturating_sub(1) as f32;

        let chrome_w = 2.0
            + 16.0
            + 16.0
            + 14.0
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
        let more_btns: Vec<FluentButton> = self
            .more_actions
            .into_iter()
            .enumerate()
            .map(|(i, (label, cb))| {
                FluentButton::new(ElementId::NamedChild(
                    std::sync::Arc::new(self.id.clone()),
                    format!("action-more-{i}").into(),
                ))
                    .label(label)
                    .on_click(move |ev, window, cx| cb(ev, window, cx))
            })
            .collect();
        let action_btn = has_action.then(|| {
            h_flex()
                .flex_wrap()
                .gap(px(8.0))
                .children(first_btn)
                .children(second_btn)
                .children(more_btns)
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
                        .content(glyph_icon(DISMISS, 12.0));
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
                            .when(has_explicit_w, |el| el.flex_shrink_0())
                            .when(!has_explicit_w, |el| el.min_w_0()),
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
                    d.child(btn.w_full().min_w_0().mt(px(8.0)))
                })
                .into_any_element()
        };

        let close_state = window.use_keyed_state(
            ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-infobar-close".into()),
            cx,
            |_, _| None::<std::time::Instant>,
        );
        let closing_start = *close_state.read(cx);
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
                    .content(glyph_icon(DISMISS, 12.0));
                if let Some(cb) = on_close {
                    let close_state_click = close_state.clone();
                    close_btn = close_btn.on_click(move |ev, window, cx| {
                        if close_state_click.read(cx).is_some() {
                            return;
                        }
                        if motion::is_reduced(cx) {
                            cb(ev, window, cx);
                            return;
                        }
                        close_state_click.update(cx, |s, _| *s = Some(std::time::Instant::now()));
                        window.refresh();
                        let ev = ev.clone();
                        let cb = cb.clone();
                        let close_state_done = close_state_click.clone();
                        window
                            .spawn(cx, async move |cx| {
                                cx.background_executor().timer(motion::EXIT_FAST).await;
                                let _ = cx.update(|window, cx| {
                                    close_state_done.update(cx, |s, _| *s = None);
                                    cb(&ev, window, cx);
                                    window.refresh();
                                });
                            })
                            .detach();
                    });
                }
                d.child(
                    div()
                        .when(!single_row, |c| c.mt(px(5.0)))
                        .flex_shrink_0()
                        .child(close_btn),
                )
            });
        if let Some(start) = closing_start {
            let (opacity, offset) =
                motion::exit_frame(start.elapsed(), motion::EXIT_FAST, motion::BANNER_ENTER_DY, false)
                    .unwrap_or((0.0, motion::BANNER_ENTER_DY));
            return bar
                .opacity(opacity)
                .top(px(offset))
                .child(
                    canvas(|_, _, _| {}, |_, _, window, _| window.request_animation_frame())
                        .absolute()
                        .size_0(),
                )
                .into_any_element();
        }
        motion::enter(bar, enter_id, motion::BANNER_ENTER_DY, motion::NORMAL).into_any_element()
    }
}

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

const RING_PAD: f32 = (std::f32::consts::SQRT_2 - 1.0) * 0.5;

fn ring_svg(size: f32, stroke: f32, pad: f32) -> (SharedString, String) {
    let mid = size * 0.5 + pad;
    let radius = ((size - stroke) * 0.5).max(1.0);
    let end = 220.0_f32.to_radians();
    let full = size + pad * 2.0;
    let art = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {full} {full}\"><path d=\"M{} {mid}A{radius} {radius} 0 1 1 {} {}\" fill=\"none\" stroke=\"#000\" stroke-width=\"{stroke}\"/></svg>",
        mid + radius,
        mid + radius * end.cos(),
        mid + radius * end.sin(),
    );
    (format!("fluent-ring-{size}-{stroke}").into(), art)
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
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let bounds = window.pixel_snap_bounds(bounds);
                    let scale = window.scale_factor();
                    let center = bounds.center();
                    let turn = TransformationMatrix::unit()
                        .translate(center.scale(scale))
                        .rotate(gpui::radians(angle_deg.to_radians()))
                        .translate(center.scale(-scale));
                    let size = f32::from(bounds.size.width) * scale;
                    let pad = (size * RING_PAD).ceil() + 1.0;
                    let (path, art) = ring_svg(size, stroke_px * scale, pad);
                    window.with_content_mask(Some(gpui::ContentMask { bounds, fade_out: Default::default() }), |window| {
                        let _ = window.paint_svg(
                            bounds.dilate(px(pad / scale)),
                            path,
                            Some(art.as_bytes()),
                            turn,
                            color,
                            cx,
                        );
                    });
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
                    Animation::new(motion::RING_CYCLE).repeat(),
                    move |el, delta| el.child(paint_arc(-90.0 + delta * 360.0)),
                )
                .into_any_element()
        }
    }
}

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

#[derive(IntoElement)]
pub struct FluentDropdownButton {
    id: ElementId,
    label: SharedString,
    min_width: Option<Pixels>,
    max_width: Option<Pixels>,
    choices: Option<Vec<SharedString>>,
    disabled: bool,
    open: bool,
    on_click: Option<ClickHandler>,
    keys: Option<DropdownKeys>,
}

type NavHandler = Rc<dyn Fn(&DropdownNav, &mut Window, &mut App)>;
type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

#[derive(Clone)]
struct DropdownKeys {
    len: usize,
    selected: Option<usize>,
    highlighted: Option<usize>,
    arrows_open: bool,
    on_nav: NavHandler,
}

struct DropdownBlurWatch(std::cell::RefCell<Option<gpui::Subscription>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownNav {
    Open(Option<usize>),
    Move(usize),
    Pick(usize),
    Close,
    Ignore,
}

pub fn dropdown_nav(key: &str, highlighted: Option<usize>, selected: usize, len: usize) -> DropdownNav {
    if len == 0 {
        return if key == "escape" { DropdownNav::Close } else { DropdownNav::Ignore };
    }
    let at = highlighted.unwrap_or(selected).min(len - 1);
    match key {
        "down" => DropdownNav::Move((at + 1).min(len - 1)),
        "up" => DropdownNav::Move(at.saturating_sub(1)),
        "home" | "pageup" => DropdownNav::Move(0),
        "end" | "pagedown" => DropdownNav::Move(len - 1),
        "enter" | "space" => DropdownNav::Pick(at),
        "escape" | "tab" => DropdownNav::Close,
        _ => DropdownNav::Ignore,
    }
}

pub fn dropdown_key(
    open: bool,
    key: &str,
    alt: bool,
    highlighted: Option<usize>,
    selected: Option<usize>,
    len: usize,
) -> DropdownNav {
    let at = highlighted.or(selected).filter(|_| len > 0).map(|i| i.min(len - 1));
    if open {
        if (alt && matches!(key, "up" | "down")) || key == "f4" {
            return at.map_or(DropdownNav::Close, DropdownNav::Pick);
        }
        if at.is_none() {
            return match key {
                "down" | "home" | "pageup" if len > 0 => DropdownNav::Move(0),
                "up" | "end" | "pagedown" if len > 0 => DropdownNav::Move(len - 1),
                "enter" | "space" | "escape" | "tab" => DropdownNav::Close,
                _ => DropdownNav::Ignore,
            };
        }
        return dropdown_nav(key, highlighted, selected.unwrap_or(0), len);
    }
    match key {
        "enter" | "space" | "f4" => DropdownNav::Open(at),
        "down" if alt => DropdownNav::Open(at),
        _ => match (selected.filter(|_| len > 0).map(|s| s.min(len - 1)), key) {
            (Some(s), "down") => DropdownNav::Pick((s + 1).min(len - 1)),
            (Some(s), "up") => DropdownNav::Pick(s.saturating_sub(1)),
            (Some(_), "home") => DropdownNav::Pick(0),
            (Some(_), "end") => DropdownNav::Pick(len - 1),
            _ => DropdownNav::Ignore,
        },
    }
}

const COMBO_CHROME_W: f32 = 50.0;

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
            keys: None,
        }
    }

    pub fn keyboard(
        mut self,
        len: usize,
        selected: Option<usize>,
        highlighted: Option<usize>,
        on_nav: impl Fn(&DropdownNav, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.keys = Some(DropdownKeys {
            len,
            selected,
            highlighted,
            arrows_open: false,
            on_nav: Rc::new(on_nav),
        });
        self
    }

    pub fn arrows_open_list(mut self) -> Self {
        if let Some(k) = self.keys.as_mut() {
            k.arrows_open = true;
        }
        self
    }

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
        let hover = t.fill(t.control_fill_secondary, t.text_primary);
        let active = t.fill(t.control_fill_tertiary, t.text_primary);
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
        let open = self.open;
        let keys = self.keys.filter(|_| !disabled);
        let blur_watch = window.use_keyed_state(
            gpui::ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-combo-blur".into()),
            cx,
            |_, _| DropdownBlurWatch(std::cell::RefCell::new(None)),
        );
        match keys.as_ref().filter(|_| open) {
            Some(k) if blur_watch.read(cx).0.borrow().is_none() => {
                let on_nav = k.on_nav.clone();
                let sub = window.on_focus_out(&focus_handle, cx, move |_, window, cx| {
                    on_nav(&DropdownNav::Close, window, cx);
                });
                *blur_watch.read(cx).0.borrow_mut() = Some(sub);
            }
            Some(_) => {}
            None => {
                blur_watch.read(cx).0.borrow_mut().take();
            }
        }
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
            .when(self.max_width.is_none(), |d| d.max_w_full())
            .pl(px(12.0))
            .pr(px(10.0))
            .gap(px(16.0))
            .items_center()
            .justify_between()
            .rounded(px(4.0))
            .border_1()
            .painted(t.fill(bg, fg))
            .border_color(bd);

        base = apply_type_style(base, TypeStyle::Body);

        if !disabled {
            base = base
                .cursor_pointer()
                .track_focus(&focus_handle)
                .focus_visible(move |s| s.shadow(shadows.clone()))
                .transitions(motion::brushes)
                .hover(move |s| s.painted(hover).border_color(bd_hover))
                .active(move |s| s.painted(active))
                .when_some(on_click_mouse, |d, cb| {
                    d.on_click(move |ev, window, cx| {
                        if !ev.is_keyboard() {
                            cb(ev, window, cx);
                        }
                    })
                })
                .when_some(keys.clone(), |d, k| {
                    d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        let ks = &ev.keystroke;
                        let key = ks.key.as_str();
                        if key == "tab" {
                            if open {
                                (k.on_nav)(&DropdownNav::Close, window, cx);
                            }
                            return;
                        }
                        if ks.modifiers.control || ks.modifiers.platform || ks.modifiers.shift {
                            return;
                        }
                        let mut nav = dropdown_key(open, key, ks.modifiers.alt, k.highlighted, k.selected, k.len);
                        if !open && k.arrows_open && matches!(nav, DropdownNav::Pick(_)) {
                            nav = DropdownNav::Open(k.selected);
                        }
                        let skip = match nav {
                            DropdownNav::Ignore => return,
                            DropdownNav::Open(_) => ev.is_held,
                            DropdownNav::Pick(i) => !open && k.selected == Some(i),
                            DropdownNav::Move(i) => k.highlighted == Some(i),
                            DropdownNav::Close => false,
                        };
                        if !skip {
                            (k.on_nav)(&nav, window, cx);
                        }
                        cx.stop_propagation();
                    })
                })
                .when_some(on_click_key.filter(|_| keys.is_none()), |d, cb| {
                    d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space" | "down") {
                            if !ev.is_held {
                                cb(&ClickEvent::default(), window, cx);
                            }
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
        .child(glyph_icon(CHEVRON_DOWN, 10.0).text_in_fill(&t, chevron_fg))
    }
}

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
    motion::enter(popup, (id, usize::MAX), motion::FLYOUT_ENTER_DY, motion::FAST).into_any_element()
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
        .child(DropdownList {
            id,
            items: items.to_vec(),
            selected_idx,
            highlighted_idx,
            on_select: Rc::new(on_select),
        })
}

struct DropdownScrollFollow {
    handle: gpui::ScrollHandle,
    shown: Cell<Option<usize>>,
}

#[derive(IntoElement)]
struct DropdownList {
    id: &'static str,
    items: Vec<SharedString>,
    selected_idx: usize,
    highlighted_idx: Option<usize>,
    on_select: SelectHandler,
}

impl RenderOnce for DropdownList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let id = self.id;
        let follow = window.use_keyed_state(
            gpui::ElementId::NamedChild(std::sync::Arc::new(id.into()), "fluent-dropdown-scroll".into()),
            cx,
            |_, _| DropdownScrollFollow {
                handle: gpui::ScrollHandle::new(),
                shown: Cell::new(None),
            },
        );
        let follow = follow.read(cx);
        let handle = follow.handle.clone();
        let target = self
            .highlighted_idx
            .unwrap_or(self.selected_idx)
            .min(self.items.len().saturating_sub(1));
        if !self.items.is_empty() && follow.shown.get() != Some(target) {
            follow.shown.set(Some(target));
            handle.scroll_to_item(target);
        }
        let selected_idx = self.selected_idx;
        let highlighted_idx = self.highlighted_idx;
        let on_select = self.on_select;
        v_flex()
            .id(id)
            .max_h(px(320.0))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .gap(px(2.0))
            .children(self.items.into_iter().enumerate().map(|(i, label)| {
                let is_selected = i == selected_idx;
                let is_highlighted = highlighted_idx == Some(i);
                let filled = is_highlighted || (is_selected && highlighted_idx.is_none());
                let cb = on_select.clone();
                let hover_bg = t.subtle_fill_secondary;
                let hover = t.fill(hover_bg, t.text_primary);
                let active = t.fill(t.subtle_fill_tertiary, t.text_primary);
                h_flex()
                    .id((id, i))
                    .bg(motion::clear_of(hover_bg))
                    .relative()
                    .w_full()
                    .flex_shrink_0()
                    .h(px(32.0))
                    .pl(px(11.0))
                    .pr(px(11.0))
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_color(t.text_primary)
                    .when(filled, |d| d.painted(hover))
                    .transitions(motion::brushes)
                    .hover(move |s| s.painted(hover))
                    .active(move |s| s.painted(active))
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
                        body(label)
                            .overflow_hidden()
                            .whitespace_nowrap(),
                    )
            }))
    }
}

pub type MenuActionHandler = Rc<dyn Fn(&mut Window, &mut App)>;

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
    DangerItem {
        id: &'static str,
        label: SharedString,
        glyph: &'static str,
        accelerator: Option<&'static str>,
        on_click: MenuActionHandler,
    },
    Separator,
}

pub fn render_context_menu(
    scrim_id: &'static str,
    at: Point<Pixels>,
    flyout: AnyElement,
    close: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let placed = anchored()
        .position(at)
        .snap_to_window_with_margin(px(8.0))
        .child(div().occlude().child(flyout));
    render_popup_layer(scrim_id, None, placed, move |_, _, cx| close(cx))
}

type DismissHandler = Rc<dyn Fn(&(), &mut Window, &mut App)>;

#[derive(IntoElement)]
struct PopupLayer {
    id: &'static str,
    own_box: Option<Bounds<Pixels>>,
    placed: AnyElement,
    close: DismissHandler,
}

impl RenderOnce for PopupLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let layer = div().absolute().inset_0();
        let close = self.close;
        if dialog_shown(window) {
            window.defer(cx, move |window, cx| close(&(), window, cx));
            return layer;
        }
        let vp = window.viewport_size();
        let own_box = self.own_box;
        let (on_down, on_right, on_scroll, on_modal) = (close.clone(), close.clone(), close.clone(), close);
        let dismiss = div()
            .id(self.id)
            .w(vp.width)
            .h(vp.height)
            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                if own_box.is_some_and(|b| b.contains(&ev.position)) {
                    cx.stop_propagation();
                }
                on_down(&(), window, cx);
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| on_right(&(), window, cx))
            .on_scroll_wheel(move |_, window, cx| on_scroll(&(), window, cx))
            .child(canvas(
                move |_, window, cx| {
                    if dialog_shown(window) {
                        window.defer(cx, move |window, cx| on_modal(&(), window, cx));
                    }
                },
                |_, _, _, _| {},
            ));
        layer
            .child(deferred(anchored().position(point(px(0.0), px(0.0))).child(dismiss)).priority(4))
            .child(deferred(self.placed).priority(5))
    }
}

pub fn render_popup_layer(
    id: &'static str,
    own_box: Option<Bounds<Pixels>>,
    placed: impl IntoElement,
    close: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    PopupLayer { id, own_box, placed: placed.into_any_element(), close: Rc::new(close) }.into_any_element()
}

pub fn bounds_probe(cell: &Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    let cell = cell.clone();
    canvas(move |b, _, _| cell.set(Some(b)), |_, _, _, _| {}).absolute().inset_0()
}

pub fn below_anchor(anchor: Option<Bounds<Pixels>>, gap: f32, popup: impl IntoElement) -> AnyElement {
    let popup = div().occlude().child(popup);
    match anchor {
        Some(b) => anchored()
            .position(point(b.left(), b.bottom()))
            .offset(point(px(0.0), px(gap)))
            .child(popup)
            .into_any_element(),
        None => div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(popup)
            .into_any_element(),
    }
}

pub fn render_menu_flyout(
    entries: Vec<MenuFlyoutEntry>,
    highlighted_item_idx: Option<usize>,
    show_focus_ring: bool,
    compact: bool,
    t: &FluentTheme,
) -> AnyElement {
    let menu = menu_flyout_div(entries, highlighted_item_idx, show_focus_ring, compact, t);
    motion::enter(menu, "fluent-menu-flyout-enter", motion::FLYOUT_ENTER_DY, motion::FAST).into_any_element()
}

fn menu_flyout_div(
    entries: Vec<MenuFlyoutEntry>,
    highlighted_item_idx: Option<usize>,
    show_focus_ring: bool,
    compact: bool,
    t: &FluentTheme,
) -> Div {
    let mut item_counter = 0usize;
    let theme = t.clone();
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
                    let hover = theme.fill(hover_bg, item_fg);
                    let active = theme.fill(active_bg, item_fg);
                    let my_idx = item_counter;
                    item_counter += 1;
                    let is_hi = highlighted_item_idx == Some(my_idx);
                    let is_focused = is_hi && show_focus_ring;

                    h_flex()
                        .id(id)
                        .bg(motion::clear_of(hover_bg))
                        .text_color(item_fg)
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
                        .when(is_hi && !show_focus_ring, |d| d.painted(hover))
                        .transitions(motion::brushes)
                        .hover(move |s| s.painted(hover))
                        .active(move |s| s.painted(active))
                        .on_click(move |_, window, cx| {
                            on_click(window, cx);
                            cx.stop_propagation();
                        })
                        .child(glyph_icon(glyph, 16.0))
                        .child(
                            body(label)
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis(),
                        )
                        .when_some(accelerator, |d, accel| {
                            d.child(
                                caption(accel)
                                    .text_in_fill(&theme, text_secondary)
                                    .ml(px(16.0))
                                    .flex_shrink_0(),
                            )
                        })
                        .into_any_element()
                }
            }
        }))
}

type DialogKey = (gpui::WindowId, &'static str);
pub(crate) type DialogHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

struct ModalFrame {
    modal: bool,
    question: bool,
    dialog: bool,
    opacity: f32,
    faded_out: bool,
    return_focus: Option<FocusHandle>,
    serial: u64,
}

impl Default for ModalFrame {
    fn default() -> Self {
        Self { modal: false, question: false, dialog: false, opacity: 1.0, faded_out: false, return_focus: None, serial: 0 }
    }
}

#[derive(Default)]
struct ModalFrames {
    drawing: Option<gpui::WindowId>,
    height: f32,
    frames: std::collections::HashMap<gpui::WindowId, ModalFrame>,
    closing: std::collections::HashMap<DialogKey, std::time::Instant>,
}

impl ModalFrames {
    fn frame(&mut self, win: gpui::WindowId) -> &mut ModalFrame {
        self.frames.entry(win).or_default()
    }

    fn drawn(&mut self) -> Option<&mut ModalFrame> {
        let win = self.drawing?;
        Some(self.frame(win))
    }

    fn begin(&mut self, win: gpui::WindowId) {
        self.drawing = Some(win);
        let f = self.frame(win);
        f.modal = false;
        f.question = false;
        f.dialog = false;
        f.opacity = 1.0;
        f.serial += 1;
    }

    fn is_closing(&self, win: gpui::WindowId) -> bool {
        self.closing.keys().any(|(w, _)| *w == win)
    }

    fn forget(&mut self, win: gpui::WindowId) {
        self.frames.remove(&win);
        self.closing.retain(|(w, _), _| *w != win);
    }
}

thread_local! {
    static MODALS: std::cell::RefCell<ModalFrames> = std::cell::RefCell::new(ModalFrames::default());
    static DIALOG_TRAPS: std::cell::RefCell<std::collections::HashMap<&'static str, FocusHandle>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static DIALOG_DEFAULT_FOCUS: std::cell::RefCell<std::collections::HashMap<&'static str, FocusHandle>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static DIALOG_LISTS: std::cell::RefCell<std::collections::HashSet<&'static str>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
    static DIALOG_SCROLLS: std::cell::RefCell<std::collections::HashMap<&'static str, gpui::ScrollHandle>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static PAGE_SCROLLS: std::cell::RefCell<std::collections::HashMap<gpui::WindowId, gpui::ScrollHandle>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static BODY_SEEN: std::cell::RefCell<BodySeen> = std::cell::RefCell::new(BodySeen::default());
    static BODY_REVEAL: std::cell::RefCell<std::collections::HashMap<DialogKey, BodyReveal>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static TAB_ACTIONS: std::cell::RefCell<Option<TabActions>> = const { std::cell::RefCell::new(None) };

    static TOP_TRAP: std::cell::RefCell<std::collections::HashMap<gpui::WindowId, (FocusHandle, FocusHandle)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

type Span = (f32, f32);

#[derive(Default)]
struct BodySeen {
    focus: Option<(gpui::WeakFocusHandle, Span)>,
    error: Option<(SharedString, Span)>,
}

#[derive(Default)]
struct BodyReveal {
    serial: u64,
    focus: Option<gpui::WeakFocusHandle>,
    error: Option<SharedString>,
    want_focus: bool,
    want_error: bool,
}

type TabActions = Rc<Vec<(Box<dyn gpui::Action>, bool)>>;

fn modals<R>(f: impl FnOnce(&mut ModalFrames) -> R) -> R {
    MODALS.with(|m| f(&mut m.borrow_mut()))
}

fn window_id(window: &Window) -> gpui::WindowId {
    window.window_handle().window_id()
}

pub fn note_dialog() {
    modals(|m| {
        if let Some(f) = m.drawn() {
            f.dialog = true;
        }
    });
}

pub fn note_return_focus(window: &Window, cx: &App) {
    if DIALOG_TRAPS.with(|m| m.borrow().values().any(|t| t.contains_focused(window, cx))) {
        return;
    }
    let focused = window.focused(cx);
    modals(|m| {
        let f = m.frame(window_id(window));
        if !f.dialog {
            f.return_focus = focused;
        }
    });
}

pub fn take_return_focus(window: &Window) -> Option<FocusHandle> {
    modals(|m| m.frame(window_id(window)).return_focus.take())
}

fn dialog_return_focus(window: &Window) -> Option<Option<FocusHandle>> {
    let win = window_id(window);
    modals(|m| {
        let closing = m.is_closing(win);
        let f = m.frame(win);
        may_restore_focus(f.dialog, closing).then(|| f.return_focus.clone())
    })
}

pub fn restore_dialog_focus(window: &mut Window, cx: &mut App) {
    if let Some(Some(f)) = dialog_return_focus(window) {
        window.focus(&f, cx);
    }
}

pub fn restore_dialog_focus_in(root: &FocusHandle, window: &mut Window, cx: &mut App) {
    if let Some(back) = dialog_return_focus(window) {
        let back = back.filter(|f| root.contains(f, window)).unwrap_or_else(|| root.clone());
        window.focus(&back, cx);
    }
}

pub fn forget_window(window: gpui::WindowId) {
    BODY_REVEAL.with(|m| m.borrow_mut().retain(|(w, _), _| *w != window));
    PAGE_SCROLLS.with(|m| m.borrow_mut().remove(&window));
    modals(|m| m.forget(window));
}

fn may_restore_focus(dialog_shown: bool, dialog_closing: bool) -> bool {
    !dialog_shown || dialog_closing
}

fn dialog_trap(id_prefix: &'static str) -> Option<(FocusHandle, TabActions)> {
    let focus = DIALOG_TRAPS.with(|m| m.borrow().get(id_prefix).cloned())?;
    let actions = TAB_ACTIONS.with(|a| a.borrow().clone())?;
    Some((focus, actions))
}

fn dialog_default_focus(id_prefix: &'static str) -> Option<FocusHandle> {
    DIALOG_DEFAULT_FOCUS.with(|m| m.borrow().get(id_prefix).cloned())
}

fn dialog_scroll(id_prefix: &'static str) -> gpui::ScrollHandle {
    DIALOG_SCROLLS.with(|m| m.borrow_mut().entry(id_prefix).or_default().clone())
}

pub fn dialog_list(dialog: &'static str, max_h: Pixels, content: Div, t: &FluentTheme) -> AnyElement {
    DIALOG_LISTS.with(|m| m.borrow_mut().insert(dialog));
    let scroll = dialog_scroll(dialog);
    div()
        .relative()
        .child(
            div()
                .id((dialog, 7usize))
                .max_h(max_h)
                .mr(px(-24.0))
                .pr(px(24.0))
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(content),
        )
        .child(dialog_scrollbar(dialog, &scroll, t))
        .into_any_element()
}

fn dialog_scrollbar(dialog: &'static str, scroll: &gpui::ScrollHandle, t: &FluentTheme) -> Scrollbar {
    let thumb = t.control_strong_fill_default;
    Scrollbar::vertical(scroll)
        .id((dialog, 10usize))
        .mode(ScrollbarMode::Always)
        .styles(move |s| s.thumb(move |b| b.bg(thumb)))
}

const DIALOG_SCROLL_LINE: f32 = 48.0;

fn scrolled_by_key(key: &str, top: f32, view: f32, max: f32) -> Option<f32> {
    let to = match key {
        "up" => top - DIALOG_SCROLL_LINE,
        "down" => top + DIALOG_SCROLL_LINE,
        "pageup" => top - view,
        "pagedown" => top + view,
        "home" => 0.0,
        "end" => max,
        _ => return None,
    };
    Some(to.clamp(0.0, max.max(0.0)))
}

pub fn scroll_dialog(scroll: &gpui::ScrollHandle, key: &str) -> bool {
    let at = scroll.offset();
    let view = f32::from(scroll.bounds().size.height);
    let Some(top) = scrolled_by_key(key, -f32::from(at.y), view, f32::from(scroll.max_offset().y)) else {
        return false;
    };
    scroll.set_offset(gpui::point(at.x, px(-top)));
    true
}

const DIALOG_REVEAL_PAD: f32 = 8.0;

fn reveal_top(top: f32, view: f32, max: f32, must: Span, also: Option<Span>) -> f32 {
    let pad = |s: Span| (s.0 - DIALOG_REVEAL_PAD, s.1 + DIALOG_REVEAL_PAD);
    let (from, to) = also
        .map(|a| pad((must.0.min(a.0), must.1.max(a.1))))
        .filter(|(from, to)| to - from <= view)
        .unwrap_or_else(|| pad(must));
    let at = if from < top || to - from > view {
        from
    } else if to > top + view {
        to - view
    } else {
        top
    };
    at.clamp(0.0, max.max(0.0))
}

fn span_of(bounds: Bounds<Pixels>) -> Span {
    (f32::from(bounds.top()), f32::from(bounds.bottom()))
}

fn focus_mark(focus: &FocusHandle) -> impl IntoElement {
    let focus = focus.downgrade();
    canvas(
        move |bounds, _, _| BODY_SEEN.with(|s| s.borrow_mut().focus = Some((focus, span_of(bounds)))),
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

pub fn dialog_error(text: impl Into<SharedString>, t: &FluentTheme) -> Div {
    let text: SharedString = text.into();
    caption(text.clone()).relative().text_color(t.system_critical).child(
        canvas(
            move |bounds, _, _| BODY_SEEN.with(|s| s.borrow_mut().error = Some((text, span_of(bounds)))),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

fn want_reveal(id_prefix: &'static str, window: &Window, error: bool) {
    BODY_REVEAL.with(|m| {
        if let Some(r) = m.borrow_mut().get_mut(&(window_id(window), id_prefix)) {
            if error {
                r.want_error = true;
            } else {
                r.want_focus = true;
            }
        }
    });
}

fn reveal_in_body(id_prefix: &'static str, scroll: &gpui::ScrollHandle, window: &Window) {
    let seen = BODY_SEEN.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let win = window_id(window);
    let serial = modals(|m| m.frame(win).serial);
    let (focus, focus_at) = seen.focus.unzip();
    let (error, error_at) = seen.error.unzip();
    let (opened, want_error, want_focus) = BODY_REVEAL.with(|m| {
        let mut m = m.borrow_mut();
        let old = m.remove(&(win, id_prefix)).filter(|r| serial <= r.serial + 2);
        let opened = old.is_none();
        let old = old.unwrap_or_default();
        let want_error = error.is_some() && (old.want_error || error != old.error);
        let want_focus = !opened && focus.is_some() && (old.want_focus || focus != old.focus);
        m.insert((win, id_prefix), BodyReveal { serial, focus, error, ..Default::default() });
        (opened, want_error, want_focus)
    });
    let at = scroll.offset();
    let shown = -f32::from(at.y);
    let view = scroll.bounds();
    let in_body = |s: Span| {
        let by = shown - f32::from(view.top());
        (s.0 + by, s.1 + by)
    };
    let (focus_at, error_at) = (focus_at.map(in_body), error_at.map(in_body));
    let (must, also) = match (error_at, focus_at) {
        (Some(e), f) if want_error => (Some(e), f),
        (e, Some(f)) if want_focus => (Some(f), e),
        _ => (None, None),
    };
    let from = if opened { 0.0 } else { shown };
    let to = must.map_or(from, |must| {
        reveal_top(from, f32::from(view.size.height), f32::from(scroll.max_offset().y), must, also)
    });
    if (to - shown).abs() > 0.5 {
        scroll.set_offset(gpui::point(at.x, px(-to)));
        window.request_animation_frame();
    }
}

fn ensure_dialog_trap(id_prefix: &'static str, use_default_btn: bool, window: &mut Window, cx: &mut App) {
    if TAB_ACTIONS.with(|a| a.borrow().is_none()) {
        let actions: Vec<_> = [("root::Tab", false), ("root::TabPrev", true)]
            .into_iter()
            .filter_map(|(name, back)| cx.build_action(name, None).ok().map(|a| (a, back)))
            .collect();
        TAB_ACTIONS.with(|a| *a.borrow_mut() = Some(Rc::new(actions)));
    }
    let Some(trap) = DIALOG_TRAPS.with(|m| m.borrow().get(id_prefix).cloned()) else {
        let f = cx.focus_handle();
        let def = cx.focus_handle().tab_stop(true);
        DIALOG_TRAPS.with(|m| m.borrow_mut().insert(id_prefix, f));
        DIALOG_DEFAULT_FOCUS.with(|m| m.borrow_mut().insert(id_prefix, def));
        window.request_animation_frame();
        window.defer(cx, |window, _| window.refresh());
        return;
    };
    let initial = if use_default_btn {
        dialog_default_focus(id_prefix).unwrap_or_else(|| trap.clone())
    } else {
        trap.clone()
    };
    let win = window_id(window);
    if TOP_TRAP.with(|t| t.borrow_mut().insert(win, (trap, initial))).is_some() {
        return;
    }
    let drawn_with = window.focused(cx);
    window.defer(cx, move |window, cx| {
        let Some((trap, initial)) = TOP_TRAP.with(|t| t.borrow_mut().remove(&win)) else {
            return;
        };
        if !trap.contains_focused(window, cx) && window.focused(cx) == drawn_with {
            if let Some(scroll) = DIALOG_SCROLLS.with(|m| m.borrow().get(id_prefix).cloned()) {
                scroll.set_offset(gpui::Point::default());
            }
            window.focus(&initial, cx);
        }
    });
}

fn dialog_tab_step(trap: &FocusHandle, back: bool, window: &mut Window, cx: &mut App) {
    for _ in 0..256 {
        if back {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if trap.contains_focused(window, cx) && !trap.is_focused(window) {
            return;
        }
    }
    window.focus(trap, cx);
}

pub fn take_faded_out(window: &Window) -> bool {
    modals(|m| std::mem::take(&mut m.frame(window_id(window)).faded_out))
}

fn prompt_fade() -> f32 {
    modals(|m| m.drawn().map_or(1.0, |f| f.opacity))
}

pub fn fade_prompts(opacity: f32) {
    modals(|m| {
        if let Some(f) = m.drawn() {
            f.opacity = opacity;
        }
    });
}

fn dialog_closing(id_prefix: &'static str, window: &Window) -> bool {
    modals(|m| m.closing.contains_key(&(window_id(window), id_prefix)))
}

fn fade_then(
    id_prefix: &'static str,
    handler: DialogHandler,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |ev, window, cx| {
        if dialog_closing(id_prefix, window) {
            return;
        }
        if motion::is_reduced(cx) {
            handler(ev, window, cx);
            return;
        }
        let win = window_id(window);
        modals(|m| m.closing.insert((win, id_prefix), std::time::Instant::now()));
        window.refresh();
        let ev = ev.clone();
        let handler = handler.clone();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(motion::EXIT_NORMAL).await;
                modals(|m| m.closing.remove(&(win, id_prefix)));
                let _ = cx.update(|window, cx| {
                    modals(|m| m.frame(win).faded_out = true);
                    handler(&ev, window, cx);
                    window.refresh();
                });
            })
            .detach();
    }
}

fn closing_frame(id_prefix: &'static str) -> Option<(f32, f32)> {
    let start = modals(|m| m.closing.get(&(m.drawing?, id_prefix)).copied())?;
    Some(
        motion::exit_frame(start.elapsed(), motion::EXIT_NORMAL, motion::EXIT_DY, false)
            .unwrap_or((0.0, motion::EXIT_DY)),
    )
}

pub fn begin_modal_frame(window: &Window) {
    modals(|m| {
        m.begin(window_id(window));
        m.height = f32::from(window.viewport_size().height);
    });
}

pub fn note_modal() {
    modals(|m| {
        if let Some(f) = m.drawn() {
            f.modal = true;
            f.dialog = true;
        }
    });
}

pub fn modal_shown(window: &Window) -> bool {
    modals(|m| m.frame(window_id(window)).modal)
}

pub fn question_shown(window: &Window) -> bool {
    modals(|m| m.frame(window_id(window)).question)
}

fn dialog_shown(window: &Window) -> bool {
    modals(|m| m.frame(window_id(window)).dialog)
}

const PROMPT_LAYER: usize = 3;

pub fn window_smoke(t: &FluentTheme) -> impl IntoElement {
    let smoke = t.smoke_fill_default;
    gpui::canvas(
        |_, window, _cx| {
            let size = window.viewport_size();
            let bar = px(super::title_bar::FLUENT_TITLE_BAR_HEIGHT).min(size.height);
            let below = Bounds::new(point(px(0.0), bar), gpui::size(size.width, size.height - bar));
            window.insert_hitbox(below, gpui::HitboxBehavior::BlockMouse);
        },
        move |_, _, window, _cx| {
            let whole = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
            window.paint_quad(gpui::PaintQuad::new(whole).background(smoke));
        },
    )
    .absolute()
    .inset_0()
}

pub fn over_window(prompt: impl IntoElement) -> AnyElement {
    deferred(div().absolute().inset_0().opacity(prompt_fade()).child(prompt)).priority(PROMPT_LAYER).into_any_element()
}

fn window_shift(area: Bounds<Pixels>, window: gpui::Size<Pixels>, vertical: bool) -> Point<Pixels> {
    let mid = area.center();
    let x = window.width / 2.0 - mid.x;
    if !vertical {
        return point(x, px(0.0));
    }
    let margin = area.size.height * 0.025;
    let above = (area.top() - px(super::title_bar::FLUENT_TITLE_BAR_HEIGHT)).max(px(0.0));
    point(x, (window.height / 2.0 - mid.y).max(-above - margin).min(margin))
}

pub struct WindowCentered {
    child: AnyElement,
    vertical: bool,
}

pub fn window_centered(child: impl IntoElement, vertical: bool) -> WindowCentered {
    WindowCentered { child: child.into_any_element(), vertical }
}

pub fn dialog_place(card: impl IntoElement) -> WindowCentered {
    window_centered(div().size_full().flex().items_center().justify_center().child(card), true)
}

impl IntoElement for WindowCentered {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for WindowCentered {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut shift = window_shift(bounds, window.viewport_size(), self.vertical);
        if !self.vertical {
            let room = bounds.left() - window.content_mask().bounds.left() - px(8.0);
            shift.x = shift.x.max(-room.max(px(0.0)));
        }
        let child = &mut self.child;
        let mut place = |window: &mut Window| {
            window.with_element_offset(shift, |window| {
                child.prepaint(window, cx);
            });
        };
        if self.vertical { window.with_window_content_mask(place) } else { place(window) }
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.vertical {
            window.with_window_content_mask(|window| self.child.paint(window, cx));
        } else {
            self.child.paint(window, cx);
        }
    }
}

#[derive(Clone, Default)]
struct PageScrollState {
    scroll: gpui::ScrollHandle,
    focus: Rc<std::cell::RefCell<Option<Option<gpui::WeakFocusHandle>>>>,
}

#[derive(IntoElement)]
pub struct PageScroll {
    area: gpui::Stateful<Div>,
    id: &'static str,
    scroll: Option<gpui::ScrollHandle>,
}

pub fn page_scroll(id: &'static str, area: gpui::Stateful<Div>) -> PageScroll {
    PageScroll { area, id, scroll: None }
}

impl PageScroll {
    pub fn handle(mut self, scroll: &gpui::ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }
}

impl RenderOnce for PageScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut state = window
            .use_keyed_state((self.id, 1usize), cx, |_, _| PageScrollState::default())
            .read(cx)
            .clone();
        if let Some(scroll) = self.scroll {
            state.scroll = scroll;
        }
        PageArea {
            child: self.area.overflow_y_scroll().track_scroll(&state.scroll).into_any_element(),
            state,
        }
    }
}

struct PageArea {
    child: AnyElement,
    state: PageScrollState,
}

impl IntoElement for PageArea {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl PageArea {
    fn follow_focus(&self, focus_at: Option<Bounds<Pixels>>, window: &mut Window, cx: &App) {
        let focus = focus_at.and_then(|_| window.focused(cx)).map(|f| f.downgrade());
        let before = self.state.focus.borrow_mut().replace(focus.clone());
        let Some(at) = focus_at.filter(|_| before.is_some_and(|b| b != focus) && window.last_input_was_keyboard()) else {
            return;
        };
        let scroll = &self.state.scroll;
        let (offset, view) = (scroll.offset(), scroll.bounds());
        let shown = -f32::from(offset.y);
        let by = shown - f32::from(view.top());
        let span = (f32::from(at.top()) + by, f32::from(at.bottom()) + by);
        let to = page_top_for(shown, f32::from(view.size.height), f32::from(scroll.max_offset().y), span);
        if (to - shown).abs() > 0.5 {
            scroll.set_offset(point(offset.x, px(-to)));
            window.request_animation_frame();
        }
    }
}

fn page_top_for(top: f32, view: f32, max: f32, focus: Span) -> f32 {
    let seen = focus.0 < top + view && focus.1 > top;
    if seen && focus.1 - focus.0 + 2.0 * DIALOG_REVEAL_PAD > view {
        return top;
    }
    reveal_top(top, view, max, focus, None)
}

impl gpui::Element for PageArea {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.take_focused_bounds();
        self.child.prepaint(window, cx);
        let focus_at = window.take_focused_bounds();
        self.follow_focus(focus_at, window, cx);
        let win = window_id(window);
        PAGE_SCROLLS.with(|m| m.borrow_mut().insert(win, self.state.scroll.clone()));
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

pub fn forget_page_scroll(window: &Window) {
    let win = window_id(window);
    PAGE_SCROLLS.with(|m| m.borrow_mut().remove(&win));
}

fn is_page_key(ev: &KeyDownEvent) -> bool {
    !ev.keystroke.modifiers.modified() && matches!(ev.keystroke.key.as_str(), "pageup" | "pagedown" | "home" | "end")
}

pub fn scroll_page(ev: &KeyDownEvent, window: &mut Window) -> bool {
    let win = window_id(window);
    if !is_page_key(ev) || modals(|m| m.frame(win).dialog) {
        return false;
    }
    let Some(scroll) = PAGE_SCROLLS.with(|m| m.borrow().get(&win).cloned()) else {
        return false;
    };
    let moved = scroll_dialog(&scroll, &ev.keystroke.key);
    if moved {
        window.refresh();
    }
    moved
}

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
        None,
        true,
        DialogSize::Content,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog_scroll(
    id_prefix: &'static str,
    title_text: impl Into<SharedString>,
    body_el: AnyElement,
    primary_label: impl Into<SharedString>,
    close_label: impl Into<SharedString>,
    danger: bool,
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
        false,
        t,
        on_primary,
        on_close,
        true,
        None,
        None,
        true,
        DialogSize::Scroll,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog_wide(
    id_prefix: &'static str,
    title_text: impl Into<SharedString>,
    body_el: AnyElement,
    primary_label: impl Into<SharedString>,
    close_label: impl Into<SharedString>,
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
        false,
        false,
        t,
        on_primary,
        on_close,
        true,
        None,
        None,
        true,
        DialogSize::Wide,
    )
}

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
        None,
        false,
        DialogSize::Content,
    )
}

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
        None,
        false,
        DialogSize::Content,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_content_dialog3(
    id_prefix: &'static str,
    title_text: impl Into<SharedString>,
    body_el: AnyElement,
    primary_label: impl Into<SharedString>,
    secondary_label: impl Into<SharedString>,
    close_label: impl Into<SharedString>,
    danger: bool,
    primary_disabled: bool,
    t: &FluentTheme,
    on_primary: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_secondary: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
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
        Some((secondary_label.into(), Rc::new(on_secondary))),
        true,
        DialogSize::Content,
    )
}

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

const DIALOG_SCROLL_BELOW_H: f32 = 720.0;

fn low_window() -> bool {
    modals(|m| m.drawing.is_some() && m.height < DIALOG_SCROLL_BELOW_H)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogSize {
    Content,
    Scroll,
    Wide,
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
    secondary: Option<(SharedString, DialogHandler)>,
    handle_keys: bool,
    size: DialogSize,
) -> AnyElement {
    let secondary_btn = secondary.map(|(label, f)| {
        FluentButton::new((id_prefix, 3usize))
            .label(label)
            .on_click(fade_then(id_prefix, f))
    });
    let on_primary: DialogHandler = Rc::new(on_primary);
    let primary_click: DialogHandler = if fade_primary {
        Rc::new(fade_then(id_prefix, on_primary))
    } else {
        Rc::new(move |ev, window, cx| {
            if !dialog_closing(id_prefix, window) {
                on_primary(ev, window, cx);
            }
        })
    };
    let close_click: DialogHandler = Rc::new(fade_then(id_prefix, Rc::new(on_close)));
    let close_label: SharedString = close_label.into();
    let close_label_empty = close_label.is_empty();
    let default_is_close = (danger || primary_disabled) && !close_label_empty;
    let managed_default = if focus.is_none() && handle_keys {
        dialog_default_focus(id_prefix)
    } else {
        None
    };

    let mut primary_btn = FluentButton::new((id_prefix, 1usize))
        .label(primary_label)
        .disabled(primary_disabled);
    if let Some((p, _)) = focus {
        primary_btn = primary_btn.focus_handle(p.clone()).force_focus_ring(!default_is_close);
    } else if !default_is_close && let Some(def) = managed_default.clone() {
        primary_btn = primary_btn.focus_handle(def).force_focus_ring(true);
    }
    primary_btn = primary_btn.on_click({
        let cb = primary_click.clone();
        move |ev, window, cx| cb(ev, window, cx)
    });
    primary_btn = if danger {
        primary_btn.danger()
    } else {
        primary_btn.accent()
    };

    let mut close_btn = FluentButton::new((id_prefix, 2usize))
        .label(close_label)
        .on_click({
            let cb = close_click.clone();
            move |ev, window, cx| cb(ev, window, cx)
        });
    if let Some((_, c)) = focus {
        close_btn = close_btn.focus_handle(c.clone()).force_focus_ring(default_is_close);
    } else if default_is_close && let Some(def) = managed_default {
        close_btn = close_btn.focus_handle(def).force_focus_ring(true);
    }
    note_modal();
    let exit = closing_frame(id_prefix);
    modals(|m| {
        if let Some(d) = m.drawn() {
            d.question = true;
            d.faded_out = false;
        }
    });

    let close_btn = (!close_label_empty).then_some(close_btn);
    let title_text: SharedString = title_text.into();
    let card = v_flex()
        .id((id_prefix, 10usize))
        .role(gpui::Role::Dialog)
        .aria_label(title_text.clone())
        .rounded(px(8.0))
        .border_1()
        .border_color(t.surface_stroke_default)
        .overflow_hidden()
        .shadow(flyout_shadows(t));
    let low = size == DialogSize::Content && low_window() && !DIALOG_LISTS.with(|m| m.borrow().contains(id_prefix));
    let scroll = (size == DialogSize::Scroll || low).then(|| dialog_scroll(id_prefix));
    let scrolls = scroll.is_some();
    let body_el = if let Some(scroll) = &scroll {
        div()
            .id((id_prefix, 7usize))
            .mr(px(-24.0))
            .pr(px(24.0))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(
                canvas(|_, _, _| BODY_SEEN.with(|s| *s.borrow_mut() = BodySeen::default()), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_0(),
            )
            .child(body_el)
            .child({
                let scroll = scroll.clone();
                canvas(move |_, window, _| reveal_in_body(id_prefix, &scroll, window), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_0()
            })
            .into_any_element()
    } else {
        body_el
    };
    let content = v_flex()
        .w_full()
        .bg(t.solid_bg_tertiary)
        .gap(px(12.0))
        .child(subtitle(title_text).text_color(t.text_primary).when(scrolls, |d| d.flex_none()))
        .child(body_el)
        .when_some(scroll.as_ref(), |d, scroll| {
            d.relative().child(dialog_scrollbar(id_prefix, scroll, t))
        });
    let buttons = h_flex()
        .w_full()
        .bg(t.solid_bg_base)
        .border_t_1()
        .border_color(t.card_stroke_default)
        .gap(px(8.0));
    let pad_y = if low_window() { 16.0 } else { 24.0 };
    let card = match size {
        DialogSize::Content | DialogSize::Scroll => card
            .min_w(px(340.0))
            .max_w(px(548.0))
            .when(scrolls, |c| c.max_h(gpui::relative(0.95)))
            .child(content.when(scrolls, |c| c.flex_1().min_h_0()).px(px(24.0)).py(px(pad_y)))
            .child(
                buttons
                    .when(scrolls, |b| b.flex_none())
                    .px(px(24.0))
                    .py(px(pad_y))
                    .child(div().flex_1().min_w_0().child(primary_btn))
                    .children(secondary_btn.map(|b| div().flex_1().min_w_0().child(b)))
                    .children(close_btn.map(|b| div().flex_1().min_w_0().child(b))),
            ),
        DialogSize::Wide => card
            .w(gpui::relative(0.92))
            .max_w(px(960.0))
            .max_h(gpui::relative(0.9))
            .child(content.flex_1().min_h_0().p(px(20.0)))
            .child(
                buttons
                    .flex_none()
                    .p(px(16.0))
                    .justify_end()
                    .children(close_btn.map(|b| b.min_w(px(110.0))))
                    .child(primary_btn.min_w(px(120.0))),
            ),
    };

    let mut backdrop = div()
        .id((id_prefix, 0usize))
        .absolute()
        .inset_0()
        .child(window_smoke(t))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        .when(size == DialogSize::Wide, |d| d.occlude());
    if let Some((f, dy)) = exit {
        return over_window(
            backdrop
                .child(dialog_place(card.top(px(dy))))
                .opacity(f)
                .child(
                    canvas(|_, _, _| {}, |_, _, window, _| window.request_animation_frame())
                        .absolute()
                        .size_0(),
                ),
        );
    }
    if let Some(scroll) = DIALOG_SCROLLS.with(|m| m.borrow().get(id_prefix).cloned()) {
        backdrop = backdrop.on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let m = &ev.keystroke.modifiers;
            if !m.modified() && scroll_dialog(&scroll, &ev.keystroke.key) {
                window.refresh();
                cx.stop_propagation();
            }
        });
        backdrop = backdrop.capture_key_down(move |ev: &KeyDownEvent, window, _| {
            let m = &ev.keystroke.modifiers;
            match ev.keystroke.key.as_str() {
                _ if m.control || m.alt || m.platform => {}
                "enter" => want_reveal(id_prefix, window, true),
                key if scrolled_by_key(key, 0.0, 0.0, 0.0).is_none() => want_reveal(id_prefix, window, false),
                _ => {}
            }
        });
    }
    if focus.is_none() {
        if handle_keys {
            let esc_cb = close_click;
            let enter_cb = primary_click;
            let trap_for_key = dialog_trap(id_prefix).map(|(f, _)| f);
            backdrop = backdrop.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                match ev.keystroke.key.as_str() {
                    "escape" if !m.control && !m.alt && !m.platform => {
                        if !ev.is_held {
                            esc_cb(&ClickEvent::default(), window, cx);
                        }
                        cx.stop_propagation();
                    }
                    "enter"
                        if !m.control
                            && !m.alt
                            && !m.platform
                            && trap_for_key
                                .as_ref()
                                .is_some_and(|f| f.is_focused(window)) =>
                    {
                        if ev.is_held {
                            cx.stop_propagation();
                        } else if default_is_close {
                            esc_cb(&ClickEvent::default(), window, cx);
                            cx.stop_propagation();
                        } else if !danger && !primary_disabled {
                            enter_cb(&ClickEvent::default(), window, cx);
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            });
        }
        backdrop = dialog_focus_trap_with(backdrop, id_prefix, handle_keys);
    }
    let backdrop = backdrop.child(dialog_place(motion::rise_in(
        card,
        (id_prefix, 8usize),
        motion::DIALOG_ENTER_DY,
        motion::NORMAL,
        0.0,
    )));
    over_window(motion::fade_in(backdrop, (id_prefix, 9usize), motion::NORMAL))
}

pub fn dialog_focus_trap<E: gpui::InteractiveElement + gpui::ParentElement>(el: E, id_prefix: &'static str) -> E {
    dialog_focus_trap_with(el, id_prefix, false)
}

fn dialog_focus_trap_with<E: gpui::InteractiveElement + gpui::ParentElement>(
    el: E,
    id_prefix: &'static str,
    use_default_btn: bool,
) -> E {
    let mut el = el;
    if let Some((trap, actions)) = dialog_trap(id_prefix) {
        el = el.track_focus(&trap);
        for (action, back) in actions.iter() {
            let trap = trap.clone();
            let back = *back;
            el = el.on_boxed_action(&**action, move |_, window, cx| dialog_tab_step(&trap, back, window, cx));
        }
    }
    el.child(
        canvas(move |_, window, cx| ensure_dialog_trap(id_prefix, use_default_btn, window, cx), |_, _, _, _| {})
            .absolute()
            .size_0(),
    )
}

struct SliderInteractionState {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    hovered: bool,
    last_value: f32,
    thumb: motion::Tween,
}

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

                window.paint_quad(fill_rect(
                    Bounds::new(
                        point(px(left_x - 2.0), px(track_cy - 2.0)),
                        gpui::size(px(span + 4.0), px(4.0)),
                    ),
                    px(2.0),
                    track_inactive,
                ));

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

fn picker_trigger(
    base: gpui::Stateful<Div>,
    disabled: bool,
    open: bool,
    on_click: Option<ClickHandler>,
    focus_handle: &FocusHandle,
    t: &FluentTheme,
) -> gpui::Stateful<Div> {
    let shadows = focus_visual_shadows(t);
    let bg = if disabled {
        t.control_fill_disabled
    } else if open {
        t.control_fill_tertiary
    } else {
        t.control_fill_default
    };
    let hover = t.fill(t.control_fill_secondary, t.text_primary);
    let active = t.fill(t.control_fill_tertiary, t.text_primary);
    let bd = t.control_elevation_bottom;
    let bd_hover = t.control_elevation_top;
    let on_click_mouse = on_click.clone();
    let on_click_key = on_click;

    let mut base = base
        .rounded(px(4.0))
        .border_1()
        .border_color(bd)
        .painted(t.fill(bg, if disabled { t.text_disabled } else { t.text_primary }));

    base = apply_type_style(base, TypeStyle::Body);

    if !disabled {
        base = base
            .cursor_pointer()
            .track_focus(focus_handle)
            .focus_visible(move |s| s.shadow(shadows.clone()))
            .transitions(motion::brushes)
            .hover(move |s| s.painted(hover).border_color(bd_hover))
            .active(move |s| s.painted(active))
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
                        if !ev.is_held {
                            cb(&ClickEvent::default(), window, cx);
                        }
                        cx.stop_propagation();
                    }
                })
            });
    }

    base
}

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

        let base = h_flex()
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
            .justify_between();

        picker_trigger(base, self.disabled, self.open, self.on_click, &focus_handle, &t)
            .child(self.label)
            .child(glyph_icon(CALENDAR, 14.0).text_in_fill(&t, t.text_secondary))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_calendar_popup(
    id: &'static str,
    view_year: i32,
    view_month: u32,
    selected: NaiveDate,
    today: NaiveDate,
    counts: Option<Rc<Vec<i64>>>,
    t: &FluentTheme,
    on_prev_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_next_month: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_select: impl Fn(NaiveDate, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let _ = t;
    CalendarPopup {
        id,
        view_year,
        view_month,
        selected,
        today,
        counts,
        on_prev_month: Rc::new(on_prev_month),
        on_next_month: Rc::new(on_next_month),
        on_select: Rc::new(on_select),
    }
    .into_any_element()
}

type DayHandler = Rc<dyn Fn(NaiveDate, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct CalendarPopup {
    id: &'static str,
    view_year: i32,
    view_month: u32,
    selected: NaiveDate,
    today: NaiveDate,
    counts: Option<Rc<Vec<i64>>>,
    on_prev_month: ClickHandler,
    on_next_month: ClickHandler,
    on_select: DayHandler,
}

struct CalendarKeys {
    focus: FocusHandle,
    back: Option<FocusHandle>,
    day: Rc<Cell<NaiveDate>>,
    opened: Cell<bool>,
}

fn calendar_day_in_view(day: NaiveDate, year: i32, month: u32, today: NaiveDate) -> NaiveDate {
    if (day.year(), day.month()) == (year, month) {
        return day;
    }
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today).min(today)
}

fn calendar_step(key: &str, day: NaiveDate, today: NaiveDate) -> Option<NaiveDate> {
    let days = |n| day.checked_add_signed(chrono::Duration::days(n));
    let first = day.with_day(1)?;
    let to = match key {
        "left" => days(-1),
        "right" => days(1),
        "up" => days(-7),
        "down" => days(7),
        "home" => Some(first),
        "end" => first.checked_add_months(chrono::Months::new(1))?.pred_opt(),
        "pageup" => day.checked_sub_months(chrono::Months::new(1)),
        "pagedown" => day.checked_add_months(chrono::Months::new(1)),
        _ => return None,
    };
    to.map(|d| d.min(today))
}

impl RenderOnce for CalendarPopup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let (id, today, view) = (self.id, self.today, (self.view_year, self.view_month));
        let keys = window.use_keyed_state((id, 102usize), cx, |window, cx| CalendarKeys {
            focus: cx.focus_handle().tab_stop(true),
            back: window.focused(cx),
            day: Rc::new(Cell::new(self.selected)),
            opened: Cell::new(false),
        });
        let (focus, back, day, opened) = {
            let k = keys.read(cx);
            (k.focus.clone(), k.back.clone(), k.day.clone(), k.opened.replace(true))
        };
        if !opened {
            let focus = focus.clone();
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        day.set(calendar_day_in_view(day.get(), view.0, view.1, today));
        let ring = (focus.is_focused(window) && window.last_input_was_keyboard()).then(|| day.get());
        let give_back = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &back {
                window.focus(f, cx);
            }
        };
        let select: DayHandler = {
            let (give_back, on_select) = (give_back.clone(), self.on_select);
            Rc::new(move |d, window, cx| {
                give_back(window, cx);
                on_select(d, window, cx);
            })
        };
        let (prev, next) = (self.on_prev_month, self.on_next_month);
        let popup = {
            let (prev, next, select) = (prev.clone(), next.clone(), select.clone());
            calendar_popup_div(
                id,
                view.0,
                view.1,
                self.selected,
                today,
                self.counts.as_ref().map(|c| c.as_slice()),
                &t,
                (&focus, ring),
                move |ev, window, cx| prev(ev, window, cx),
                move |ev, window, cx| next(ev, window, cx),
                move |d, window, cx| select(d, window, cx),
            )
        };
        let popup = popup.on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let key = ev.keystroke.key.as_str();
            if key == "escape" {
                give_back(window, cx);
                return;
            }
            if ev.keystroke.modifiers.modified() || !focus.is_focused(window) {
                return;
            }
            if matches!(key, "enter" | "space") {
                if !ev.is_held {
                    select(day.get(), window, cx);
                }
            } else if let Some(to) = calendar_step(key, day.get(), today) {
                day.set(to);
                match (to.year(), to.month()).cmp(&view) {
                    std::cmp::Ordering::Less => prev(&ClickEvent::default(), window, cx),
                    std::cmp::Ordering::Greater => next(&ClickEvent::default(), window, cx),
                    std::cmp::Ordering::Equal => {}
                }
                window.refresh();
            } else {
                return;
            }
            cx.stop_propagation();
        });
        motion::enter(popup, (id, usize::MAX), motion::FLYOUT_ENTER_DY, motion::FAST)
    }
}

fn day_ring_opacity(count: i64, month: &[i64], floor: f32) -> Option<f32> {
    let days = month.iter().copied().filter(|n| *n > 0);
    let (min, max) = (days.clone().min()?, days.max()?);
    (count > 0).then(|| {
        if max == min { 1.0 } else { floor + (1.0 - floor) * (count - min) as f32 / (max - min) as f32 }
    })
}

#[allow(clippy::too_many_arguments)]
fn calendar_popup_div(
    id: &'static str,
    view_year: i32,
    view_month: u32,
    selected: NaiveDate,
    today: NaiveDate,
    counts: Option<&[i64]>,
    t: &FluentTheme,
    (focus, ring): (&FocusHandle, Option<NaiveDate>),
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
    let ring_floor = if t.is_high_contrast() { 0.5 } else { 0.2 };

    let mut rows: Vec<AnyElement> = Vec::with_capacity(6);
    for week in 0..6i64 {
        let mut cells: Vec<AnyElement> = Vec::with_capacity(7);
        for dow in 0..7i64 {
            let day = grid_start + chrono::Duration::days(week * 7 + dow);
            let in_month = day.month() == view_month && day.year() == view_year;
            let is_today = day == today;
            let is_selected = day == selected;
            let is_future = day > today;
            let is_filled = if counts.is_some() { is_selected } else { is_today };
            let count = counts.filter(|_| in_month).and_then(|c| c.get(day.day0() as usize).copied()).unwrap_or(0);
            let day_ring = counts.and_then(|c| day_ring_opacity(count, c, ring_floor)).filter(|_| !is_filled);
            let cb = on_select.clone();

            let text_col = if is_filled {
                accent_fg
            } else if is_future {
                t.text_disabled
            } else if is_today && counts.is_some() {
                t.accent_text_primary
            } else if in_month {
                t.text_primary
            } else {
                t.text_tertiary
            };

            let mut cell = div()
                .id((id, (week * 7 + dow) as usize))
                .role(Role::GridCell)
                .aria_label(if count > 0 {
                    format!(
                        "{}, {}",
                        crate::i18n::long_date(day),
                        crate::i18n::trn(count, "{0} capture this day", "{0} captures this day")
                    )
                } else {
                    crate::i18n::long_date(day)
                })
                .aria_selected(is_selected)
                .aria_disabled(is_future)
                .when(ring == Some(day), |d| d.shadow(focus_visual_shadows(t)))
                .w(px(36.0))
                .h(px(36.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when_else(day_ring.is_some(), |d| d.border_2(), |d| d.border_1())
                .border_color(if let Some(a) = day_ring {
                    gpui::Hsla { alpha: accent_bg.alpha * a, ..accent_bg }
                } else if is_selected && !is_filled {
                    accent_bg
                } else {
                    t.subtle_fill_transparent
                })
                .bg(if is_filled { accent_bg } else { motion::clear_of(hover_bg) })
                .text_color(text_col)
                .child(
                    if is_today && counts.is_some() {
                        body_strong(day.day().to_string())
                    } else {
                        body(day.day().to_string())
                    },
                );

            if !is_future {
                let hover = t.fill(hover_bg, text_col);
                let active = t.fill(active_bg, text_col);
                cell = cell
                    .cursor_pointer()
                    .when(!is_filled, |d| {
                        d.transitions(motion::brushes).hover(move |s| s.painted(hover))
                            .active(move |s| s.painted(active))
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
                                .accessible_name(crate::i18n::tr("Previous month"))
                                .subtle()
                                .size(px(32.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .content(glyph_icon(CHEVRON_LEFT, 12.0))
                                .on_click(on_prev_month),
                        )
                        .child(
                            FluentButton::new((id, 101usize))
                                .accessible_name(crate::i18n::tr("Next month"))
                                .subtle()
                                .size(px(32.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .disabled(!can_next)
                                .content(glyph_icon(CHEVRON_RIGHT, 12.0))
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
        .child(
            v_flex()
                .id((id, 103usize))
                .role(Role::Grid)
                .aria_label(crate::i18n::month_year(first_of_month))
                .track_focus(focus)
                .gap(px(2.0))
                .children(rows),
        )
}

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

        let use_12h = crate::i18n::uses_12_hour_clock();
        let (hour_text, mer) = format_time_picker_hour(self.hour, use_12h);
        let min_text = format!("{:02}", self.minute);
        let a11y_label = self
            .aria_label
            .unwrap_or_else(|| crate::i18n::short_time(self.hour, self.minute).into());

        let base = h_flex()
            .id(self.id)
            .role(Role::TimeInput)
            .aria_label(a11y_label)
            .w(px(242.0))
            .h(px(32.0))
            .items_center()
            .overflow_hidden();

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

        picker_trigger(base, self.disabled, self.open, self.on_click, &focus_handle, &t)
            .child(cell(hour_text))
            .child(divider())
            .child(cell(min_text))
            .when_some(mer, |row, m| row.child(divider()).child(cell(m.to_string())))
    }
}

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
        let hover = t.fill(hover_bg, primary_fg);
        let active = t.fill(active_bg, primary_fg);
        let inner = div()
            .id((id, row_id))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .painted(if selected { t.fill(accent_bg, accent_fg) } else { t.fill(motion::clear_of(hover_bg), primary_fg) })
            .when(!selected, |d| {
                d.transitions(motion::brushes)
                    .hover(move |s| s.painted(hover))
                    .active(move |s| s.painted(active))
            })
            .on_click(move |_, window, cx| {
                cb(next_h, next_m, window, cx);
                cx.stop_propagation();
            })
            .child(body(label));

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
                        .content(glyph_icon(ACCEPT, 14.0))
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
                        .content(glyph_icon(DISMISS, 14.0))
                        .on_click(move |_, window, cx| {
                            on_dismiss(window, cx);
                            cx.stop_propagation();
                        }),
                ),
        );

    motion::enter(popup, (id, usize::MAX), motion::FLYOUT_ENTER_DY, motion::FAST).into_any_element()
}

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
                    Animation::new(motion::BAR_CYCLE).repeat(),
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

pub fn spoken(id: impl Into<ElementId>, text: impl Into<SharedString>, el: Div) -> gpui::Stateful<Div> {
    el.id(id).role(gpui::Role::Label).aria_value(text)
}

pub fn render_fluent_text_box(
    id: impl Into<ElementId>,
    state: &Entity<InputState>,
    disabled: bool,
    masked: bool,
    min_w_px: Option<f32>,
    window: &Window,
    cx: &App,
) -> gpui::Stateful<Div> {
    render_named_text_box(id, "", state, disabled, masked, min_w_px, window, cx)
}

#[allow(clippy::too_many_arguments)]
pub fn render_named_text_box(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    state: &Entity<InputState>,
    disabled: bool,
    masked: bool,
    min_w_px: Option<f32>,
    window: &Window,
    cx: &App,
) -> gpui::Stateful<Div> {
    let name: SharedString = name.into();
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
    if !name.is_empty() {
        input = input.aria_label(name);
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
        .when(!disabled && !focused && !t.is_high_contrast(), |d| d.hover(|d| d.bg(t.control_fill_secondary)))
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
        .when(focused, |d| d.child(focus_mark(&gpui::Focusable::focus_handle(state.read(cx), cx))))
}

pub fn render_fluent_text_area(
    id: impl Into<ElementId>,
    state: &Entity<TextareaState>,
    height_px: f32,
    window: &Window,
    cx: &App,
) -> gpui::Stateful<Div> {
    let t = FluentTheme::of(cx);
    let focused = gpui::Focusable::focus_handle(state.read(cx), cx).is_focused(window);
    div()
        .id(id)
        .w_full()
        .h(px(height_px))
        .rounded(px(4.0))
        .overflow_hidden()
        .bg(if focused { t.control_fill_input_active } else { t.control_fill_default })
        .border_1()
        .border_color(if focused { t.text_control_border_bottom_focused } else { t.text_control_border_default })
        .p(px(4.0))
        .child(
            Textarea::new(state)
                .appearance(false)
                .bordered(false)
                .h(px(height_px - 10.0))
                .font_family("Cascadia Mono")
                .text_size(px(13.0))
                .text_color(t.text_primary),
        )
}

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

    let over_glyph = |bg| if t.is_high_contrast() { t.control_fill_transparent } else { bg };
    let overlay_hover = over_glyph(t.subtle_fill_secondary);
    let overlay_active = over_glyph(t.subtle_fill_tertiary);
    let glyph_col = if disabled {
        t.text_disabled
    } else {
        t.text_secondary
    };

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
                        .bg(motion::clear_of(overlay_hover))
                        .w_full()
                        .h(px(15.0))
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .transitions(motion::brushes)
                                .hover(move |s| s.bg(overlay_hover))
                                .active(move |s| s.bg(overlay_active))
                                .on_click(on_increment)
                        }),
                )
                .child(
                    div()
                        .id((id_prefix, 2usize))
                        .bg(motion::clear_of(overlay_hover))
                        .w_full()
                        .h(px(15.0))
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .transitions(motion::brushes)
                                .hover(move |s| s.bg(overlay_hover))
                                .active(move |s| s.bg(overlay_active))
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
                                if !ev.is_held {
                                    cb(!checked, window, cx);
                                }
                                cx.stop_propagation();
                            }
                        })
                    })
            })
            .child(box_el)
            .when(!disabled && focus_handle.is_focused(window), |d| d.child(focus_mark(&focus_handle)))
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
    use super::{DropdownNav, ModalFrames, combo_width_for, dropdown_nav};

    #[test]
    fn dialog_state_belongs_to_one_window_s20_h9_h13() {
        let _why = br_testwhy::why!("s20 H9/H13: a dialog fading out while its window closed stayed invisible in the next window, and focus was given back only in the main window; open and closing dialogs are kept per window and go with it");
        let main = gpui::WindowId::from(1);
        let editor = gpui::WindowId::from(2);
        let mut m = ModalFrames::default();
        m.begin(editor);
        m.drawn().unwrap().dialog = true;
        m.closing.insert((editor, "gate-assist-compose"), std::time::Instant::now());
        m.begin(main);
        assert!(!m.frame(main).dialog);
        assert!(m.frame(editor).dialog, "drawing one window keeps the dialog of the other");
        assert!(m.is_closing(editor));
        assert!(!m.is_closing(main));
        m.forget(editor);
        assert!(m.closing.is_empty(), "a closed window leaves no closing dialog behind");
        assert!(!m.frame(editor).dialog);
    }

    #[test]
    fn day_rings_run_from_the_fullest_to_the_emptiest_day() {
        let _why = br_testwhy::why!("0.8.0 calendar rings: 1.0 for the day with the most captures of the month, 0.2 for the fewest, no ring without captures");
        let month = [0, 5, 105, 55];
        let ring = |n| super::day_ring_opacity(n, &month, 0.2);
        assert_eq!(ring(0), None);
        assert_eq!(ring(105), Some(1.0));
        assert_eq!(ring(5), Some(0.2));
        assert!((ring(55).unwrap() - 0.6).abs() < 0.001);
        assert_eq!(super::day_ring_opacity(3, &[3, 0], 0.2), Some(1.0));
    }

    #[test]
    fn dialogs_sit_in_the_middle_of_the_window_and_below_the_title_bar() {
        let _why = br_testwhy::why!("0.8.0 centred prompts: dialogs were centred on the page right of the navigation pane; the middle of the window counts, and a tall dialog must not cover the caption buttons");
        use gpui::{point, px};
        let at = |x: f32, y: f32, w: f32, h: f32| gpui::bounds(point(px(x), px(y)), gpui::size(px(w), px(h)));
        let win = gpui::size(px(1200.0), px(800.0));
        assert_eq!(super::window_shift(at(320.0, 48.0, 880.0, 724.0), win, true), point(px(-160.0), px(-10.0)));
        assert_eq!(super::window_shift(at(320.0, 48.0, 880.0, 724.0), win, false), point(px(-160.0), px(0.0)));
        assert_eq!(super::window_shift(at(0.0, 0.0, 1200.0, 800.0), win, true), point(px(0.0), px(0.0)));
        let low = gpui::size(px(500.0), px(480.0));
        for (top, height) in [(48.0, 432.0), (48.0, 400.0), (148.0, 300.0)] {
            let shift = super::window_shift(at(48.0, top, 452.0, height), low, true);
            assert!(top + height * 0.025 + f32::from(shift.y) >= 47.9, "{top} {height}");
        }
    }

    #[test]
    fn calendar_and_list_keys_g14() {
        let _why = br_testwhy::why!("G14/H19: calendar days, saved chats and audit rows could only be reached with the mouse; arrow, page, Home and End keys move between them and stop at today and at the list ends");
        let d = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = d(2026, 3, 10);
        let step = |key, from| super::calendar_step(key, from, today);
        assert_eq!(step("left", d(2026, 3, 1)), Some(d(2026, 2, 28)));
        assert_eq!(step("down", d(2026, 3, 9)), Some(today), "days after today cannot be chosen");
        assert_eq!(step("pageup", d(2025, 3, 31)), Some(d(2025, 2, 28)));
        assert_eq!(step("end", d(2025, 2, 5)), Some(d(2025, 2, 28)));
        assert_eq!(step("home", d(2025, 2, 5)), Some(d(2025, 2, 1)));
        assert_eq!(step("enter", today), None);
        assert_eq!(super::calendar_day_in_view(today, 2025, 12, today), d(2025, 12, 1));
        assert_eq!(super::calendar_day_in_view(today, 2026, 3, today), today);

        let row = |key, at| super::list_step(key, at, 20, 8);
        assert_eq!((row("down", None), row("down", Some(19)), row("up", Some(0))), (Some(0), Some(19), Some(0)));
        assert_eq!((row("pagedown", Some(15)), row("pageup", Some(5)), row("end", Some(1))), (Some(19), Some(0), Some(19)));
        assert_eq!((row("a", Some(1)), super::list_step("down", None, 0, 8)), (None, None));
    }

    #[test]
    fn a_low_dialog_shows_its_error_and_the_focused_field() {
        let _why = br_testwhy::why!("0.7.1 Optiplex: after a wrong password in a small window the error line was below the visible part, and Tab went into fields out of sight; the dialog scrolls to them");
        let (field, error) = ((60.0, 92.0), (230.0, 262.0));
        assert_eq!(super::reveal_top(0.0, 240.0, 30.0, error, Some(field)), 30.0, "both fit");
        assert_eq!(super::reveal_top(0.0, 150.0, 120.0, error, Some(field)), 120.0, "a new error comes first");
        assert_eq!(super::reveal_top(120.0, 150.0, 120.0, field, Some(error)), 52.0, "then the field that gets the keys");
        assert_eq!(super::reveal_top(20.0, 150.0, 120.0, field, None), 20.0, "what is in view does not move");
        assert_eq!(super::reveal_top(0.0, 40.0, 300.0, (100.0, 200.0), None), 92.0, "a long error starts at its first line");
    }

    #[test]
    fn the_page_follows_the_focus_and_page_keys_r6() {
        let _why = br_testwhy::why!("Keys on the settings pages (0.8.0): Tab moved the focus below the visible part and the page stayed; the page scrolls just far enough, and not for what is in view or larger than the view");
        let to = |top, focus| super::page_top_for(top, 300.0, 700.0, focus);
        assert_eq!(to(0.0, (100.0, 132.0)), 0.0, "in view");
        assert_eq!(to(0.0, (400.0, 432.0)), 140.0, "below");
        assert_eq!(to(500.0, (100.0, 132.0)), 92.0, "above");
        assert_eq!(to(0.0, (980.0, 1000.0)), 700.0, "stops at the end");
        assert_eq!(to(200.0, (100.0, 900.0)), 200.0, "a control larger than the view that is seen stays");
        assert_eq!(to(0.0, (400.0, 900.0)), 392.0, "one that is not seen starts at its top");
        let key = |k: &str| super::is_page_key(&gpui::KeyDownEvent { keystroke: gpui::Keystroke::parse(k).unwrap(), is_held: false, prefer_character_input: false });
        assert!(["pageup", "pagedown", "home", "end"].into_iter().all(key));
        assert!(!["up", "down", "ctrl-home", "shift-end", "tab"].into_iter().any(key));
    }

    #[test]
    fn a_spoken_line_has_its_text_as_name_r6() {
        let _why = br_testwhy::why!("Backup dialogs (0.8.0): UI Automation takes the name of a text from its value, the lines only had a label, so their name was empty");
        let line = super::spoken("line", "Nobody can open it.", gpui::div());
        let mut node = gpui::accesskit::Node::new(gpui::Role::Label);
        gpui::Element::write_a11y_info(&line, &mut node);
        assert_eq!(node.value(), Some("Nobody can open it."));
    }

    #[test]
    fn long_dialogs_scroll_by_key_w2() {
        let _why = br_testwhy::why!("0.8.0 Dialogs: a warning longer than the window could only be read with the mouse wheel; arrow, page, Home and End keys move it and stop at both ends");
        let at = |key, top| super::scrolled_by_key(key, top, 200.0, 500.0);
        assert_eq!(at("down", 0.0), Some(48.0));
        assert_eq!(at("down", 480.0), Some(500.0));
        assert_eq!(at("up", 20.0), Some(0.0));
        assert_eq!(at("pagedown", 100.0), Some(300.0));
        assert_eq!(at("pageup", 100.0), Some(0.0));
        assert_eq!((at("end", 3.0), at("home", 300.0)), (Some(500.0), Some(0.0)));
        assert_eq!(at("enter", 0.0), None);
        assert_eq!(super::scrolled_by_key("end", 0.0, 200.0, 0.0), Some(0.0), "a short text stays");
    }

    #[test]
    fn dialog_close_restores_focus_only_when_gone_s19_focus() {
        let _why = br_testwhy::why!("S19 focus restore: after a dialog closed the next Tab started at the first control; focus goes back to the opener unless a dialog is still open and not closing");
        assert!(super::may_restore_focus(false, false));
        assert!(super::may_restore_focus(true, true));
        assert!(!super::may_restore_focus(true, false));
    }

    #[test]
    fn combo_width_follows_the_widest_choice_not_the_value_v17() {
        let _why = br_testwhy::why!("V17 (fa45a3a): settings combo boxes resized with the selected value; width must follow the widest option with a minimum floor");
        assert_eq!(combo_width_for([130.4, 30.0, 32.0], 160.0), 181.0);
        assert_eq!(combo_width_for([30.0, 32.0], 160.0), 160.0);
        assert_eq!(combo_width_for([], 160.0), 160.0);
    }

    #[test]
    fn open_dropdown_moves_and_picks_by_key_s19_a08() {
        let _why = br_testwhy::why!("S19-A-08: open dropdown popups ignored Up/Down/Enter/Escape; dropdown_nav maps keys to move/pick/close starting from the selected item");
        assert_eq!(dropdown_nav("down", None, 1, 3), DropdownNav::Move(2));
        assert_eq!(dropdown_nav("down", Some(2), 1, 3), DropdownNav::Move(2));
        assert_eq!(dropdown_nav("up", None, 0, 3), DropdownNav::Move(0));
        assert_eq!(dropdown_nav("end", None, 0, 3), DropdownNav::Move(2));
        assert_eq!(dropdown_nav("enter", Some(1), 0, 3), DropdownNav::Pick(1));
        assert_eq!(dropdown_nav("enter", None, 2, 3), DropdownNav::Pick(2));
        assert_eq!(dropdown_nav("escape", Some(1), 0, 3), DropdownNav::Close);
        assert_eq!(dropdown_nav("a", None, 0, 3), DropdownNav::Ignore);
    }
}
