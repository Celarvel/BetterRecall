// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The toggle switch.

use super::*;

pub(super) struct ToggleAnimState {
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
