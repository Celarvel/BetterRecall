// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationElement, AnimationExt, App, ElementId, Global, Hsla, IntoElement, Motion,
    StyleTransitions, Styled, Window, px,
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

/// 0.4.3: Windows' own open/close/show/hide window animations (DWM) follow the motion setting, so
/// Limited Motion in BetterRecall also turns them off when Windows still has them on.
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

// ---------------- 0.4.3 motion tokens and helpers ----------------
//
// Durations and curves follow WinUI 3 (`ControlFasterAnimationDuration` 83 ms,
// `ControlFastAnimationDuration` 167 ms, `ControlNormalAnimationDuration` 250 ms,
// `ControlFastOutSlowInKeySpline` 0,0,0,1). GPUI draws on the compositor clock (`DwmFlush`), so
// every animation runs at the monitor's refresh rate (60, 120 Hz or more) and is time-based.
// Under reduced motion `with_animation` and `transitions` render their end state at once.

/// Hover and press colour changes (WinUI `BrushTransition`).
pub const FASTER: Duration = Duration::from_millis(83);
/// Flyouts, menus, dialog backdrops, banners.
pub const FAST: Duration = Duration::from_millis(167);
/// Dialogs, page changes, window content.
pub const NORMAL: Duration = Duration::from_millis(250);

/// CSS-style `cubic-bezier(x1, y1, x2, y2)` easing for `t` in 0..=1.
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
        // x(s) is monotonic for x1, x2 in 0..=1: bisection finds s with x(s) = t.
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

/// WinUI decelerate curve (`ControlFastOutSlowInKeySpline`, 0,0,0,1) for things that enter.
pub fn decelerate() -> impl Fn(f32) -> f32 + Clone {
    cubic_bezier(0.0, 0.0, 0.0, 1.0)
}

/// Motion for colour transitions on hover and press.
pub fn brush() -> Motion {
    Motion::new(FASTER)
}

/// Hover and press colour transitions for a control: `.transitions(motion::brushes)`.
pub fn brushes(t: StyleTransitions) -> StyleTransitions {
    t.bg(brush()).border_color(brush()).text_color(brush())
}

/// Resting background for an element whose hover or press colour is `hover`: the same colour at zero
/// alpha. GPUI starts an unset background from palette's `Hsla::default()`, which is opaque black, so a
/// hover transition from no background flashed black (sweep 11 U3/B5). Set it before any conditional `bg`.
pub fn clear_of(hover: Hsla) -> Hsla {
    let mut c = hover;
    c.alpha = 0.0;
    c
}

/// A number that eases to each new target (sizes drawn on a canvas, like the slider thumb).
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

    /// Moves toward `target` (restarting from the current value when the target changed) and
    /// returns the value for this frame plus whether another frame is needed.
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

/// Entrance: fades `el` in and slides it up from `dy` px below its place. Replays whenever `id`
/// changes or the element is rendered again after it was gone.
pub fn enter<E>(el: E, id: impl Into<ElementId>, dy: f32, duration: Duration) -> AnimationElement<E>
where
    E: IntoElement + Styled + 'static,
{
    slide_in(el, id, 0.0, dy, duration)
}

/// Entrance from an offset of (`dx`, `dy`) px, fading in. Only the offset axes are styled, so an
/// element keeps its own `left` / `top` on the other axis.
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

/// Page entrance starts at this opacity, so the first frame of a page change already shows the
/// new page instead of a blank content area (sweep 11 B1).
pub const PAGE_ENTER_FROM_OPACITY: f32 = 0.4;

/// WinUI entrance timing for dialogs and pages (sweep 11 B1): the element rises `dy` px over the
/// whole `duration` on the decelerate curve, while the fade runs linearly over the first third
/// only (83 of 250 ms), from `from_opacity`. With fade and rise on the same curve the element was
/// still nearly transparent while it moved, so only the last 2 px of a 16 px rise were seen.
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

/// `(top offset, opacity)` of [`rise_in`] at linear progress `p` (0..=1).
pub fn rise_in_frame(p: f32, dy: f32, from_opacity: f32, ease: &impl Fn(f32) -> f32) -> (f32, f32) {
    let p = p.clamp(0.0, 1.0);
    let fade = (p * 3.0).min(1.0);
    (
        dy * (1.0 - ease(p)),
        from_opacity + (1.0 - from_opacity) * fade,
    )
}

/// Overlay pane entrance (sweep 11 U30): slides in from `dx` px on the decelerate curve without a
/// fade, as the WinUI NavigationView overlay pane does.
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

/// Dialog exit (sweep 11 U33): smoke opacity factor `elapsed` after the dialog closed, `None`
/// once the fade is over. Reduced motion has no exit fade.
pub fn exit_fade(elapsed: Duration, reduced: bool) -> Option<f32> {
    if reduced || elapsed >= FAST {
        return None;
    }
    Some(1.0 - decelerate()(elapsed.as_secs_f32() / FAST.as_secs_f32()))
}

/// Entrance with a fade only (window content, dialog backdrops).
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
        let e = decelerate();
        // Fully opaque after a third of the time, with most of the rise still to come.
        let (offset, opacity) = rise_in_frame(1.0 / 3.0, 16.0, 0.0, &e);
        assert_eq!(opacity, 1.0);
        assert!(offset > 0.5, "{offset}");
        // A page's first frame is already visible.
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
        assert_eq!(exit_fade(Duration::ZERO, false), Some(1.0));
        assert!(exit_fade(Duration::from_millis(80), false).is_some_and(|f| f < 1.0));
        assert_eq!(exit_fade(FAST, false), None);
        assert_eq!(exit_fade(Duration::ZERO, true), None);
    }

    #[test]
    fn cubic_bezier_hits_its_end_points() {
        let e = decelerate();
        assert_eq!(e(0.0), 0.0);
        assert_eq!(e(1.0), 1.0);
        assert_eq!(e(-1.0), 0.0);
        assert_eq!(e(2.0), 1.0);
    }

    #[test]
    fn decelerate_is_fast_first_then_slow_and_monotonic() {
        let e = decelerate();
        // 0,0,0,1 covers most of the distance early.
        assert!(e(0.25) > 0.6, "{}", e(0.25)); // x = s^3, y = 3s^2 - 2s^3: about 0.69
        let mut last = 0.0;
        for i in 0..=100 {
            let v = e(i as f32 / 100.0);
            assert!(v + 1e-4 >= last, "not monotonic at {i}");
            last = v;
        }
    }

    #[test]
    fn tween_eases_to_a_new_target_and_stops() {
        let t0 = Instant::now();
        let mut tw = Tween::new(12.0, FASTER);
        assert_eq!(tw.step(12.0, t0, false), (12.0, false));
        let (v, running) = tw.step(14.0, t0, false);
        assert_eq!(v, 12.0);
        assert!(running);
        let (mid, running) = tw.step(14.0, t0 + Duration::from_millis(20), false);
        assert!(mid > 12.0 && mid < 14.0, "{mid}");
        assert!(running);
        assert_eq!(tw.step(14.0, t0 + FASTER, false), (14.0, false));
    }

    #[test]
    fn tween_retargets_from_where_it_is() {
        let t0 = Instant::now();
        let mut tw = Tween::new(12.0, FASTER);
        tw.step(14.0, t0, false);
        let (mid, _) = tw.step(14.0, t0 + Duration::from_millis(20), false);
        let (v, running) = tw.step(10.0, t0 + Duration::from_millis(20), false);
        assert!((v - mid).abs() < 1e-4, "{v} vs {mid}");
        assert!(running);
    }

    #[test]
    fn hover_from_clear_never_passes_through_black() {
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
        let mut tw = Tween::new(12.0, FASTER);
        assert_eq!(tw.step(14.0, Instant::now(), true), (14.0, false));
    }

    #[test]
    fn linear_bezier_is_identity() {
        let e = cubic_bezier(1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0);
        for i in 0..=10 {
            let t = i as f32 / 10.0;
            assert!((e(t) - t).abs() < 1e-3, "{t} -> {}", e(t));
        }
    }
}
