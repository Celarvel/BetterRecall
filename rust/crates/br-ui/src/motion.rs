// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationElement, AnimationExt, App, Div, ElementId, Global, Hsla, IntoElement,
    Motion, ParentElement as _, StyleTransitions, Styled, Window, div, px,
};

use crate::args::MotionArg;
use crate::platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionMode {
    System,
    Full,
    Limited,
}

impl From<MotionArg> for MotionMode {
    fn from(arg: MotionArg) -> Self {
        match arg {
            MotionArg::System => Self::System,
            MotionArg::Full => Self::Full,
            MotionArg::Limited => Self::Limited,
        }
    }
}

impl MotionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Full => "Full",
            Self::Limited => "Limited",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MotionState {
    pub mode: MotionMode,
    pub reduced: bool,
}

impl Global for MotionState {}

pub fn init(mode: MotionMode, cx: &mut App) {
    let reduced = compute_reduced(mode);
    cx.set_global(MotionState { mode, reduced });
    cx.set_reduce_motion(reduced);
}

pub fn refresh_from_system(cx: &mut App) {
    let mode = cx
        .try_global::<MotionState>()
        .map(|s| s.mode)
        .unwrap_or(MotionMode::System);
    if mode == MotionMode::System {
        let reduced = compute_reduced(mode);
        if cx.has_global::<MotionState>() {
            cx.global_mut::<MotionState>().reduced = reduced;
        }
        cx.set_reduce_motion(reduced);
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| apply_window_transitions(window, reduced));
        }
        cx.refresh_windows();
    }
}

pub fn apply_to_window(window: &Window, cx: &App) {
    apply_window_transitions(window, is_reduced(cx));
}

fn apply_window_transitions(window: &Window, reduced: bool) {
    if let Some(hwnd) = platform::hwnd_from_window(window) {
        platform::set_window_transitions(hwnd, !reduced);
    }
}

pub fn current_mode(cx: &App) -> MotionMode {
    cx.try_global::<MotionState>()
        .map(|s| s.mode)
        .unwrap_or(MotionMode::System)
}

pub fn is_reduced(cx: &App) -> bool {
    cx.reduce_motion()
}

fn compute_reduced(mode: MotionMode) -> bool {
    match mode {
        MotionMode::Full => false,
        MotionMode::Limited => true,
        MotionMode::System => !platform::client_area_animation_enabled(),
    }
}

pub const FASTER: Duration = Duration::from_millis(83);
pub const FAST: Duration = Duration::from_millis(167);
pub const NORMAL: Duration = Duration::from_millis(250);
pub const SLOW: Duration = Duration::from_millis(333);
pub const EXIT_FAST: Duration = Duration::from_millis(110);
pub const EXIT_NORMAL: Duration = FAST;
pub const RING_CYCLE: Duration = Duration::from_millis(1200);
pub const BAR_CYCLE: Duration = Duration::from_millis(1400);
pub const AMBIENT_LOOP: Duration = Duration::from_millis(1800);

pub const PAGE_ENTER_DY: f32 = 28.0;
pub const SUBPAGE_ENTER_DY: f32 = 16.0;
pub const DIALOG_ENTER_DY: f32 = 16.0;
pub const FLYOUT_ENTER_DY: f32 = -8.0;
pub const BANNER_ENTER_DY: f32 = -8.0;
pub const EXPAND_REVEAL_DY: f32 = -12.0;
pub const LIST_ITEM_DY: f32 = 8.0;
pub const STEP_SLIDE_DX: f32 = 24.0;
pub const EXIT_DY: f32 = 8.0;

pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32) -> impl Fn(f32) -> f32 + Clone {
    move |t: f32| {
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        let bez = |a: f32, b: f32, s: f32| {
            let u = 1.0 - s;
            3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
        };
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if bez(x1, x2, mid) < t {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        bez(y1, y2, (lo + hi) * 0.5)
    }
}

pub fn decelerate() -> impl Fn(f32) -> f32 + Clone {
    cubic_bezier(0.0, 0.0, 0.0, 1.0)
}

pub fn accelerate() -> impl Fn(f32) -> f32 + Clone {
    cubic_bezier(0.7, 0.0, 1.0, 0.5)
}

pub fn brush() -> Motion {
    Motion::new(FASTER)
}

pub fn brushes(t: StyleTransitions) -> StyleTransitions {
    t.bg(brush()).border_color(brush()).text_color(brush())
}

pub fn clear_of(hover: Hsla) -> Hsla {
    let mut c = hover;
    c.alpha = 0.0;
    c
}

#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Option<Instant>,
    duration: Duration,
}

impl Tween {
    pub fn new(value: f32, duration: Duration) -> Self {
        Self {
            from: value,
            to: value,
            start: None,
            duration,
        }
    }

    fn sample(&self, now: Instant) -> f32 {
        let Some(start) = self.start else {
            return self.to;
        };
        let t = now.saturating_duration_since(start).as_secs_f32() / self.duration.as_secs_f32();
        if t >= 1.0 {
            self.to
        } else {
            self.from + (self.to - self.from) * decelerate()(t)
        }
    }

    pub fn step(&mut self, target: f32, now: Instant, reduced: bool) -> (f32, bool) {
        if reduced || self.duration.is_zero() {
            *self = Self::new(target, self.duration);
            return (target, false);
        }
        if target != self.to {
            self.from = self.sample(now);
            self.to = target;
            self.start = Some(now);
        }
        let v = self.sample(now);
        let running = self
            .start
            .is_some_and(|s| now.saturating_duration_since(s) < self.duration);
        if !running {
            self.start = None;
        }
        (v, running)
    }
}

pub fn enter<E>(el: E, id: impl Into<ElementId>, dy: f32, duration: Duration) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    slide_in(el, id, 0.0, dy, duration)
}

pub fn slide_in<E>(
    el: E,
    id: impl Into<ElementId>,
    dx: f32,
    dy: f32,
    duration: Duration,
) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        Animation::new(duration).with_easing(decelerate()),
        move |el, d| {
            let rest = 1.0 - d;
            let el = el.opacity(d.clamp(0.0, 1.0));
            let el = if dx != 0.0 { el.left(px(dx * rest)) } else { el };
            if dy != 0.0 { el.top(px(dy * rest)) } else { el }
        },
    )
}

pub const PAGE_ENTER_FROM_OPACITY: f32 = 0.4;

pub fn rise_in<E>(
    el: E,
    id: impl Into<ElementId>,
    dy: f32,
    duration: Duration,
    from_opacity: f32,
) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    let ease = decelerate();
    el.with_animation(id, Animation::new(duration), move |el, p| {
        let (offset, opacity) = rise_in_frame(p, dy, from_opacity, &ease);
        el.opacity(opacity).top(px(offset))
    })
}

pub fn rise_in_frame(p: f32, dy: f32, from_opacity: f32, ease: &impl Fn(f32) -> f32) -> (f32, f32) {
    let p = p.clamp(0.0, 1.0);
    let fade = (p * 3.0).min(1.0);
    (
        dy * (1.0 - ease(p)),
        from_opacity + (1.0 - from_opacity) * fade,
    )
}

pub fn slide_in_solid<E>(
    el: E,
    id: impl Into<ElementId>,
    dx: f32,
    duration: Duration,
) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        Animation::new(duration).with_easing(decelerate()),
        move |el, d| el.left(px(dx * (1.0 - d))),
    )
}

pub fn exit_progress(elapsed: Duration, duration: Duration, reduced: bool) -> Option<f32> {
    if reduced || duration.is_zero() || elapsed >= duration {
        return None;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    Some(accelerate()(t))
}

pub fn exit_fade(elapsed: Duration, reduced: bool) -> Option<f32> {
    exit_progress(elapsed, EXIT_NORMAL, reduced).map(|p| 1.0 - p)
}

pub fn exit_frame(
    elapsed: Duration,
    duration: Duration,
    dy: f32,
    reduced: bool,
) -> Option<(f32, f32)> {
    exit_progress(elapsed, duration, reduced).map(|p| ((1.0 - p).clamp(0.0, 1.0), dy * p))
}

pub fn expand_reveal<E>(el: E, id: impl Into<ElementId>, duration: Duration) -> Div
where
    E: IntoElement + Styled + 'static,
{
    div()
        .w_full()
        .overflow_hidden()
        .child(enter(el, id, EXPAND_REVEAL_DY, duration))
}

pub fn fade_in<E>(el: E, id: impl Into<ElementId>, duration: Duration) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        Animation::new(duration).with_easing(decelerate()),
        |el, d| el.opacity(d.clamp(0.0, 1.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rise_in_shows_the_rise_and_never_starts_blank_b1() {
        let _why = br_testwhy::why!("B1 (60b299c): pages entered from a blank frame; rise_in_frame must start at PAGE_ENTER_FROM_OPACITY and animate offset to 0 (agents.md 5)");
        let e = decelerate();
        let (offset, opacity) = rise_in_frame(1.0 / 3.0, 16.0, 0.0, &e);
        assert_eq!(opacity, 1.0);
        assert!(offset > 0.5, "{offset}");
        assert_eq!(
            rise_in_frame(0.0, 28.0, PAGE_ENTER_FROM_OPACITY, &e),
            (28.0, PAGE_ENTER_FROM_OPACITY)
        );
        assert_eq!(
            rise_in_frame(1.0, 28.0, PAGE_ENTER_FROM_OPACITY, &e),
            (0.0, 1.0)
        );
    }

    #[test]
    fn dialog_exit_fades_unless_reduced_u33() {
        let _why = br_testwhy::why!("U33 (60b299c): dialog smoke closed without fade; exit_fade must fade out over FAST and skip immediately under reduced motion (agents.md 5)");
        assert_eq!(exit_fade(Duration::ZERO, false), Some(1.0));
        assert!(exit_fade(Duration::from_millis(80), false).is_some_and(|f| f < 1.0));
        assert_eq!(exit_fade(FAST, false), None);
        assert_eq!(exit_fade(Duration::ZERO, true), None);
    }

    #[test]
    fn hover_from_clear_never_passes_through_black() {
        let _why = br_testwhy::why!("U3 (86e9aac): button hover flashed black when transitioning from transparent brush; clear_of must preserve target RGB with alpha 0 (agents.md 5)");
        use gpui::Lerp as _;
        let hover = crate::fluent::tokens::hex_argb(0x0FFFFFFF);
        let mid = clear_of(hover).lerp(&hover, 0.5);
        let rgba = gpui::hsla_to_rgba(mid);
        assert_eq!(clear_of(hover).alpha, 0.0);
        assert!(rgba.red > 0.99 && rgba.green > 0.99, "{rgba:?}");
        assert!(mid.alpha < hover.alpha);
    }

    #[test]
    fn tween_jumps_under_reduced_motion() {
        let _why = br_testwhy::why!("documented: reduced motion (--motion limited or Windows Animation effects off) must jump tweens straight to end state (agents.md 3.12)");
        let mut tw = Tween::new(12.0, FASTER);
        assert_eq!(tw.step(14.0, Instant::now(), true), (14.0, false));
    }
}
