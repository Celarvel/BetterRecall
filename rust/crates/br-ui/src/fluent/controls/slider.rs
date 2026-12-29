// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The slider.

use super::*;

pub(super) struct SliderInteractionState {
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
    cells: Option<(usize, f32)>,
    disabled: bool,
    height_px: f32,
    on_change: Option<SliderValueHandler>,
    on_release: Option<SliderValueHandler>,
    on_key_value: Option<SliderValueHandler>,
    page_steps: u16,
    name: Option<SharedString>,
}

impl FluentSlider {
    pub fn new(id: impl Into<ElementId>, min: f32, max: f32, value: f32) -> Self {
        Self {
            id: id.into(),
            min,
            max,
            step: 0.0,
            value,
            cells: None,
            disabled: false,
            height_px: 32.0,
            on_change: None,
            on_release: None,
            on_key_value: None,
            page_steps: 10,
            name: None,
        }
    }

    pub fn step(mut self, step: f32) -> Self {
        self.step = step.max(0.0);
        self
    }

    pub fn page_steps(mut self, steps: u16) -> Self {
        self.page_steps = steps.max(1);
        self
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_key_value(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_key_value = Some(Rc::new(f));
        self
    }

    pub fn cells(mut self, count: usize, gap: f32) -> Self {
        self.cells = (count >= 2).then_some((count, gap));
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

pub(super) fn slider_inset(width: f32, cells: Option<(usize, f32)>) -> f32 {
    cells.map_or(10.0, |(count, gap)| ((width - gap * (count - 1) as f32) / count as f32 * 0.5).max(0.0))
}

pub(super) fn slider_value_from_x(
    x: Pixels,
    bounds: Bounds<Pixels>,
    min: f32,
    max: f32,
    step: f32,
    cells: Option<(usize, f32)>,
) -> f32 {
    let inset = slider_inset(f32::from(bounds.size.width), cells);
    let left = f32::from(bounds.origin.x) + inset;
    let span = (f32::from(bounds.size.width) - 2.0 * inset).max(1.0);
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
        let cells = self.cells;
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
                let inset = slider_inset(w, cells);
                let left_x = f32::from(bounds.origin.x) + inset;
                let span = (w - 2.0 * inset).max(1.0);
                let (track_x, track_w) = match cells {
                    Some(_) => (f32::from(bounds.origin.x), w),
                    None => (left_x - 2.0, span + 4.0),
                };
                let track_cy = f32::from(bounds.origin.y) + h * 0.5;
                let thumb_cx = left_x + span * ratio;

                let fill_rect = |bounds: Bounds<Pixels>, radius: Pixels, bg: gpui::Hsla| {
                    gpui::PaintQuad::new(bounds)
                        .background(bg)
                        .corner_radii(radius)
                };

                window.paint_quad(fill_rect(
                    Bounds::new(
                        point(px(track_x), px(track_cy - 2.0)),
                        gpui::size(px(track_w), px(4.0)),
                    ),
                    px(2.0),
                    track_inactive,
                ));

                let active_w = (thumb_cx - track_x).max(0.0);
                if active_w > 0.5 {
                    window.paint_quad(fill_rect(
                        Bounds::new(
                            point(px(track_x), px(track_cy - 2.0)),
                            gpui::size(px(active_w), px(4.0)),
                        ),
                        px(2.0),
                        track_active,
                    ));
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
            .when_some(self.name, |d, name| d.aria_label(name))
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
            let on_release_key = self.on_key_value.or(self.on_release);

            let bounds_down = bounds_cell.clone();
            let bounds_move = bounds_cell;

            let key_step = if step > 0.0 {
                step
            } else {
                (max - min) / 20.0
            };

            let page = key_step * f32::from(self.page_steps);
            let focus_down = focus_handle.clone();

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
                    window.focus(&focus_down, cx);
                    let v = slider_value_from_x(ev.position.x, bounds_down.get(), min, max, step, cells);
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
                    let v = slider_value_from_x(ev.position.x, bounds_move.get(), min, max, step, cells);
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
                        "pagedown" => Some((value - page).clamp(min, max)),
                        "pageup" => Some((value + page).clamp(min, max)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn an_hour_under_a_bar_selects_that_bar() {
        let _why = br_testwhy::why!("0.8.0 F4: the hour slider ran from edge to edge, so its handle stood beside the bar of the chosen hour; the handle stops at the middle of each bar");
        let (width, gap) = (646.0, 2.0);
        let cell = (width - gap * 23.0) / 24.0;
        let bounds = Bounds::new(point(px(40.0), px(0.0)), size(px(width), px(32.0)));
        for hour in 0..24 {
            let x = px(40.0 + hour as f32 * (cell + gap) + cell / 2.0);
            assert_eq!(hour as f32, slider_value_from_x(x, bounds, 0.0, 23.0, 1.0, Some((24, gap))));
        }
        assert_eq!(cell / 2.0, slider_inset(width, Some((24, gap))));
    }
}
