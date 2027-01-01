// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Onboarding pictures: one animated drawing per page (0.4.6 S11b).

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Div, IntoElement, ParentElement as _, Styled as _,
    div, px,
};

use crate::fluent::catppuccin::{Flavor, accent_color};
use crate::fluent::icons::{
    CHECKMARK_GLYPH, CLOUD, FONT_SIZE, LIGHTNING, LOCK, MICROPHONE, MONITOR, ROBOT, SEARCH, SHIELD,
    glyph_icon,
};
use crate::fluent::tokens::FluentTheme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Art {
    Language,
    Look,
    Capture,
    Privacy,
    Lock,
    Audio,
    Connections,
    Protected,
    New,
    Search,
}

pub const ART_W: f32 = 240.0;
pub const ART_H: f32 = 168.0;

pub const LOOP: Duration = crate::motion::AMBIENT_LOOP;

pub fn breathe(p: f32) -> f32 {
    (1.0 - (p * std::f32::consts::TAU).cos()) / 2.0
}

fn at(s: f32, x: f32, y: f32, w: f32, h: f32) -> Div {
    div()
        .absolute()
        .left(px(x * s))
        .top(px(y * s))
        .w(px(w * s))
        .h(px(h * s))
}

fn window(t: &FluentTheme, s: f32, x: f32, y: f32, w: f32, h: f32) -> Div {
    at(s, x, y, w, h)
        .rounded(px(8.0 * s))
        .bg(t.card_bg_default)
        .border_1()
        .border_color(t.control_strong_stroke_default)
        .overflow_hidden()
        .child(
            at(s, 0.0, 0.0, w, 18.0)
                .bg(t.subtle_fill_secondary)
                .flex()
                .items_center()
                .gap(px(4.0 * s))
                .pl(px(8.0 * s))
                .children((0..3).map(|_| {
                    div()
                        .size(px(5.0 * s))
                        .rounded_full()
                        .bg(t.control_strong_stroke_default)
                })),
        )
}

fn badge(glyph: &'static str, size: f32, bg: gpui::Hsla, fg: gpui::Hsla) -> Div {
    div()
        .size(px(size))
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(glyph_icon(glyph, size * 0.45).text_color(fg))
}

fn pulse(el: Div, id: &'static str, lo: f32, animate: bool) -> AnyElement {
    if animate {
        el.with_animation(id, Animation::new(LOOP).repeat(), move |el, p| {
            el.opacity(lo + (1.0 - lo) * breathe(p))
        })
        .into_any_element()
    } else {
        el.into_any_element()
    }
}

fn float(el: Div, id: impl Into<gpui::ElementId>, top: f32, dy: f32, phase: f32, animate: bool) -> AnyElement {
    if animate {
        el.with_animation(id, Animation::new(LOOP).repeat(), move |el, p| {
            el.top(px(top + dy * breathe((p + phase) % 1.0)))
        })
        .into_any_element()
    } else {
        el.top(px(top)).into_any_element()
    }
}

pub fn render_art(art: Art, t: &FluentTheme, scale: f32, animate: bool) -> AnyElement {
    let s = scale;
    let accent = t.accent_fill_default;
    let on_accent = t.text_on_accent_primary;
    let line = t.control_strong_stroke_default;
    let mut root = div()
        .relative()
        .flex_none()
        .w(px(ART_W * s))
        .h(px(ART_H * s));
    match art {
        Art::Language => {
            root = root
                .child(pulse(
                    at(s, 64.0, 28.0, 112.0, 112.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-lang",
                    0.25,
                    animate,
                ))
                .child(
                    badge(FONT_SIZE, 88.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(76.0 * s))
                        .top(px(40.0 * s)),
                );
        }
        Art::Look => {
            let swatches = ["mauve", "peach", "green", "blue"]
                .map(|name| accent_color(Flavor::Mocha, name));
            root = root.child(
                window(t, s, 20.0, 14.0, 200.0, 136.0)
                    .child(at(s, 0.0, 18.0, 44.0, 118.0).bg(t.subtle_fill_secondary))
                    .child(at(s, 58.0, 34.0, 120.0, 10.0).rounded(px(3.0 * s)).bg(accent))
                    .child(at(s, 58.0, 52.0, 90.0, 6.0).rounded(px(3.0 * s)).bg(line))
                    .children(swatches.into_iter().enumerate().map(|(i, c)| {
                        at(s, 58.0 + i as f32 * 32.0, 82.0, 22.0, 22.0)
                            .rounded_full()
                            .bg(c)
                    })),
            );
            root = root.child(pulse(
                at(s, 74.0, 92.0, 30.0, 30.0)
                    .rounded_full()
                    .border_2()
                    .border_color(accent),
                "onb-art-look",
                0.35,
                animate,
            ));
        }
        Art::Capture => {
            root = root
                .child(
                    at(s, 20.0, 8.0, 170.0, 108.0)
                        .rounded(px(8.0 * s))
                        .border_2()
                        .border_color(line)
                        .bg(t.card_bg_default)
                        .child(at(s, 14.0, 16.0, 100.0, 8.0).rounded(px(3.0 * s)).bg(line))
                        .child(at(s, 14.0, 32.0, 130.0, 8.0).rounded(px(3.0 * s)).bg(line))
                        .child(at(s, 14.0, 48.0, 70.0, 8.0).rounded(px(3.0 * s)).bg(accent)),
                )
                .child(at(s, 90.0, 116.0, 30.0, 14.0).bg(line))
                .child(at(s, 66.0, 130.0, 78.0, 6.0).rounded(px(3.0 * s)).bg(line));
            for i in 0..3usize {
                let x = 150.0 + i as f32 * 12.0;
                let top = (70.0 + i as f32 * 16.0) * s;
                let frame = div()
                    .absolute()
                    .left(px(x * s))
                    .w(px(64.0 * s))
                    .h(px(40.0 * s))
                    .rounded(px(4.0 * s))
                    .bg(t.card_bg_default)
                    .border_1()
                    .border_color(if i == 2 { accent } else { line });
                root = root.child(float(frame, ("onb-art-frame", i), top, -4.0 * s, i as f32 * 0.15, animate));
            }
        }
        Art::Privacy => {
            let rows = [(150.0, false), (110.0, true), (160.0, false), (80.0, true), (130.0, false)];
            root = root.child(
                window(t, s, 14.0, 10.0, 196.0, 140.0).children(rows.into_iter().enumerate().map(
                    |(i, (w, hidden))| {
                        at(s, 16.0, 32.0 + i as f32 * 20.0, w, 9.0)
                            .rounded(px(2.0 * s))
                            .bg(if hidden { t.text_primary } else { line })
                    },
                )),
            );
            root = root.child(pulse(
                badge(SHIELD, 52.0 * s, accent, on_accent)
                    .absolute()
                    .left(px(176.0 * s))
                    .top(px(108.0 * s)),
                "onb-art-privacy",
                0.6,
                animate,
            ));
        }
        Art::Lock => {
            root = root
                .child(pulse(
                    at(s, 64.0, 28.0, 112.0, 112.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-lock",
                    0.25,
                    animate,
                ))
                .child(
                    badge(LOCK, 88.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(76.0 * s))
                        .top(px(40.0 * s)),
                );
        }
        Art::Audio => {
            root = root.child(
                badge(MICROPHONE, 64.0 * s, accent, on_accent)
                    .absolute()
                    .left(px(16.0 * s))
                    .top(px(52.0 * s)),
            );
            for i in 0..9 {
                let base = [30.0, 52.0, 76.0, 44.0, 90.0, 60.0, 38.0, 70.0, 28.0][i];
                let x = 100.0 + i as f32 * 14.0;
                let bar = div()
                    .absolute()
                    .left(px(x * s))
                    .w(px(8.0 * s))
                    .rounded(px(4.0 * s))
                    .bg(if i % 3 == 1 { accent } else { line });
                let el = if animate {
                    let phase = i as f32 * 0.11;
                    bar.with_animation(("onb-art-wave", i), Animation::new(LOOP).repeat(), move |el, p| {
                        let h = base * (0.45 + 0.55 * breathe((p + phase) % 1.0));
                        el.h(px(h * s)).top(px((84.0 - h / 2.0) * s))
                    })
                    .into_any_element()
                } else {
                    bar.h(px(base * s)).top(px((84.0 - base / 2.0) * s)).into_any_element()
                };
                root = root.child(el);
            }
        }
        Art::Connections => {
            let dim = t.text_disabled;
            root = root
                .children((0..5).map(|i| {
                    at(s, 62.0 + i as f32 * 8.0, 83.0, 4.0, 4.0).rounded_full().bg(dim)
                }))
                .children((0..5).map(|i| {
                    at(s, 142.0 + i as f32 * 8.0, 83.0, 4.0, 4.0).rounded_full().bg(dim)
                }))
                .child(
                    badge(CLOUD, 44.0 * s, t.subtle_fill_secondary, dim)
                        .absolute()
                        .left(px(12.0 * s))
                        .top(px(63.0 * s)),
                )
                .child(
                    badge(ROBOT, 44.0 * s, t.subtle_fill_secondary, dim)
                        .absolute()
                        .left(px(184.0 * s))
                        .top(px(63.0 * s)),
                )
                .child(pulse(
                    at(s, 82.0, 46.0, 76.0, 76.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-conn",
                    0.25,
                    animate,
                ))
                .child(
                    badge(MONITOR, 60.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(90.0 * s))
                        .top(px(54.0 * s)),
                );
        }
        Art::Protected => {
            root = root
                .child(pulse(
                    at(s, 60.0, 24.0, 120.0, 120.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-protected",
                    0.25,
                    animate,
                ))
                .child(
                    badge(SHIELD, 96.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(72.0 * s))
                        .top(px(36.0 * s)),
                )
                .child(
                    badge(CHECKMARK_GLYPH, 36.0 * s, t.system_success, on_accent)
                        .absolute()
                        .left(px(146.0 * s))
                        .top(px(108.0 * s)),
                );
        }
        Art::Search => {
            root = root
                .child(pulse(
                    at(s, 64.0, 28.0, 112.0, 112.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-search",
                    0.25,
                    animate,
                ))
                .child(
                    badge(SEARCH, 88.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(76.0 * s))
                        .top(px(40.0 * s)),
                );
        }
        Art::New => {
            root = root
                .child(pulse(
                    at(s, 64.0, 28.0, 112.0, 112.0)
                        .rounded_full()
                        .border_2()
                        .border_color(accent),
                    "onb-art-new",
                    0.25,
                    animate,
                ))
                .child(
                    badge(LIGHTNING, 88.0 * s, accent, on_accent)
                        .absolute()
                        .left(px(76.0 * s))
                        .top(px(40.0 * s)),
                );
        }
    }
    root.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_is_under_two_seconds() {
        let _why = br_testwhy::why!("228b801: onboarding art animation loop must stay under 2 seconds (1.8 s, agents.md 3.12)");
        assert!(LOOP < Duration::from_secs(2));
    }
}
