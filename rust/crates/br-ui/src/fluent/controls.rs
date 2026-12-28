// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 / Fluent Design controls with exact metrics, states (rest, pointer over,
//! pressed, disabled, keyboard focus with two-ring focus visual), and motion.

mod dialog;
mod dropdown;
mod info_bar;
mod slider;
mod toggle;
pub use dropdown::*;
pub use dialog::*;
pub use slider::*;
pub use info_bar::*;
pub use toggle::*;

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
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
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
                        .scroll_y()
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
                        .scroll_y()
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
                                .scroll_y()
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
