// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationElement, AnimationExt, App, Div, ElementId, Entity, Global, Hsla,
    IntoElement, Motion, ParentElement as _, StyleTransitions, Styled, Window, div, px,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    WINDOW_EX_STYLE, WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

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
    pub forced: bool,
}

impl Global for MotionState {}

pub fn init(mode: MotionMode, cx: &mut App) {
    let reduced = compute_reduced(mode);
    cx.set_global(MotionState { mode, reduced, forced: mode != MotionMode::System });
    cx.set_reduce_motion(reduced);
    if mode == MotionMode::System {
        start_setting_watcher(cx);
    }
}

pub fn mode_from_setting(value: &str) -> MotionMode {
    match value {
        "full" => MotionMode::Full,
        "reduced" => MotionMode::Limited,
        _ => MotionMode::System,
    }
}

pub fn apply_setting(value: &str, cx: &mut App) {
    if cx.try_global::<MotionState>().is_some_and(|s| s.forced) {
        return;
    }
    let mode = mode_from_setting(value);
    let reduced = compute_reduced(mode);
    if cx.try_global::<MotionState>().is_some_and(|s| s.mode == mode && s.reduced == reduced) {
        return;
    }
    cx.set_global(MotionState { mode, reduced, forced: false });
    cx.set_reduce_motion(reduced);
    if mode == MotionMode::System {
        start_setting_watcher(cx);
    }
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| apply_window_transitions(window, reduced));
    }
    cx.refresh_windows();
}

pub fn refresh_from_system(cx: &mut App) {
    let mode = current_mode(cx);
    if mode != MotionMode::System {
        return;
    }
    let Some(reduced) = refreshed_reduced(
        mode,
        is_reduced(cx),
        platform::client_area_animation_enabled(),
    ) else {
        return;
    };
    if cx.has_global::<MotionState>() {
        cx.global_mut::<MotionState>().reduced = reduced;
    }
    cx.set_reduce_motion(reduced);
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| apply_window_transitions(window, reduced));
    }
    cx.refresh_windows();
}

fn refreshed_reduced(mode: MotionMode, current: bool, animations_enabled: bool) -> Option<bool> {
    let reduced = !animations_enabled;
    (mode == MotionMode::System && reduced != current).then_some(reduced)
}

static SETTING_TX: OnceLock<async_channel::Sender<()>> = OnceLock::new();

fn start_setting_watcher(cx: &mut App) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    if SETTING_TX.set(tx).is_err() {
        return;
    }
    if let Err(err) = std::thread::Builder::new()
        .name("br-ui-setting-change".into())
        .spawn(setting_change_pump)
    {
        br_core::Log::warn(&format!("motion: setting watcher failed to start | {err}"));
        return;
    }
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.update(refresh_from_system);
        }
    })
    .detach();
}

extern "system" fn setting_change_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SETTINGCHANGE
        && let Some(tx) = SETTING_TX.get()
    {
        let _ = tx.try_send(());
    }
    // SAFETY: forwards the message unchanged to the default window procedure for this hwnd.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn setting_change_pump() {
    let class = w!("BetterRecall.UI.SettingChange");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(setting_change_proc),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: wc and class are valid for the call; the class name is a static wide string.
    if unsafe { RegisterClassW(&wc) } == 0 {
        br_core::Log::warn("motion: setting watcher class not registered");
        return;
    }
    // SAFETY: hidden top-level popup of the class registered above, so it gets WM_SETTINGCHANGE broadcasts.
    let created = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    };
    if let Err(err) = created {
        br_core::Log::warn(&format!("motion: setting watcher window not created | {err}"));
        return;
    }
    let mut msg = MSG::default();
    // SAFETY: msg is a valid stack MSG; this thread owns the window and pumps its queue until WM_QUIT or error.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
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

pub fn pill_stretch(from_top: f32, to_top: f32, height: f32, delta: f32) -> (f32, f32) {
    let d = delta.clamp(0.0, 1.0);
    let lead = 1.0 - (1.0 - d) * (1.0 - d);
    let trail = d * d;
    let dist = to_top - from_top;
    let (top_t, bottom_t) = if dist >= 0.0 { (trail, lead) } else { (lead, trail) };
    let top = from_top + dist * top_t;
    let bottom = from_top + height + dist * bottom_t;
    (top, bottom - top)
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

pub const EXPAND_ENTER: Duration = SLOW;
pub const EXPAND_EXIT: Duration = EXIT_NORMAL;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RevealFrame {
    Hidden,
    Shown,
    Moving(f32),
}

impl RevealFrame {
    fn visible(self) -> f32 {
        match self {
            Self::Hidden => 0.0,
            Self::Shown => 1.0,
            Self::Moving(v) => v,
        }
    }
}

pub fn reveal_frame(open: bool, from: f32, elapsed: Option<Duration>, reduced: bool) -> RevealFrame {
    let rest = if open { RevealFrame::Shown } else { RevealFrame::Hidden };
    let Some(elapsed) = elapsed.filter(|_| !reduced) else {
        return rest;
    };
    let from = from.clamp(0.0, 1.0);
    if open {
        if elapsed >= EXPAND_ENTER {
            return rest;
        }
        let t = elapsed.as_secs_f32() / EXPAND_ENTER.as_secs_f32();
        RevealFrame::Moving(from + (1.0 - from) * decelerate()(t))
    } else {
        exit_progress(elapsed, EXPAND_EXIT, false)
            .map_or(rest, |p| RevealFrame::Moving(from * (1.0 - p)))
    }
}

#[derive(Debug, Clone, Copy)]
struct RevealState {
    open: bool,
    from: f32,
    since: Option<Instant>,
    height: f32,
}

pub struct Reveal {
    frame: RevealFrame,
    height: f32,
    state: Entity<RevealState>,
}

impl Reveal {
    pub fn track(id: impl Into<ElementId>, open: bool, window: &mut Window, cx: &mut App) -> Self {
        let reduced = is_reduced(cx);
        let now = Instant::now();
        let state = window.use_keyed_state(id, cx, |_, _| RevealState {
            open,
            from: if open { 1.0 } else { 0.0 },
            since: None,
            height: 0.0,
        });
        let (frame, height) = state.update(cx, |s, _| {
            let elapsed = |s: &RevealState| s.since.map(|at| now.saturating_duration_since(at));
            if s.open != open {
                s.from = reveal_frame(s.open, s.from, elapsed(s), reduced).visible();
                s.open = open;
                s.since = Some(now);
            }
            let frame = reveal_frame(s.open, s.from, elapsed(s), reduced);
            if !matches!(frame, RevealFrame::Moving(_)) {
                s.since = None;
            }
            (frame, s.height)
        });
        if matches!(frame, RevealFrame::Moving(_)) {
            window.request_animation_frame();
        }
        Self { frame, height, state }
    }

    pub fn is_visible(&self) -> bool {
        self.frame != RevealFrame::Hidden
    }

    pub fn is_moving(&self) -> bool {
        matches!(self.frame, RevealFrame::Moving(_))
    }

    pub fn wrap(self, el: impl IntoElement) -> Div {
        let state = self.state;
        let outer = div().w_full().on_children_prepainted(move |bounds, _, cx| {
            if let Some(b) = bounds.first() {
                let h = f32::from(b.size.height);
                state.update(cx, |s, _| s.height = h);
            }
        });
        let inner = div().w_full().flex_shrink_0().child(el);
        match self.frame {
            RevealFrame::Moving(v) => outer.overflow_hidden().h(px(self.height * v)).child(
                inner
                    .relative()
                    .top(px(-self.height * (1.0 - v)))
                    .opacity(v),
            ),
            _ => outer.child(inner),
        }
    }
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
    fn reduced_motion_follows_windows_setting_live_unless_forced() {
        let _why = br_testwhy::why!("S19 Optiplex batch 1: turning Windows Animation effects off changed nothing until restart; refresh now re-reads it on WM_SETTINGCHANGE, applies only real changes, --motion full/limited still wins");
        assert_eq!(refreshed_reduced(MotionMode::System, false, false), Some(true));
        assert_eq!(refreshed_reduced(MotionMode::System, true, true), Some(false));
        assert_eq!(refreshed_reduced(MotionMode::System, true, false), None);
        assert_eq!(refreshed_reduced(MotionMode::Full, false, false), None);
        assert_eq!(refreshed_reduced(MotionMode::Limited, true, true), None);
    }

    #[test]
    fn expander_reveals_and_hides_with_motion_unless_reduced() {
        let _why = br_testwhy::why!("S19 Optiplex batch 1: Gate rule and Models Precision expanders snapped open/closed; reveal_frame eases in over EXPAND_ENTER, out over shorter EXPAND_EXIT, jumps under reduced motion");
        assert!(EXPAND_EXIT < EXPAND_ENTER);
        let mid_in = reveal_frame(true, 0.0, Some(EXPAND_ENTER / 2), false);
        assert!(matches!(mid_in, RevealFrame::Moving(v) if v > 0.5 && v < 1.0), "{mid_in:?}");
        let mid_out = reveal_frame(false, 1.0, Some(EXPAND_EXIT / 2), false);
        assert!(matches!(mid_out, RevealFrame::Moving(v) if v > 0.5 && v < 1.0), "{mid_out:?}");
        assert_eq!(reveal_frame(true, 0.0, Some(EXPAND_ENTER), false), RevealFrame::Shown);
        assert_eq!(reveal_frame(false, 1.0, Some(EXPAND_EXIT), false), RevealFrame::Hidden);
        assert_eq!(reveal_frame(true, 0.0, Some(Duration::ZERO), true), RevealFrame::Shown);
        assert_eq!(reveal_frame(false, 1.0, Some(Duration::ZERO), true), RevealFrame::Hidden);
        assert_eq!(reveal_frame(false, 0.0, None, false), RevealFrame::Hidden);
    }

    #[test]
    fn tween_jumps_under_reduced_motion() {
        let _why = br_testwhy::why!("documented: reduced motion (--motion limited or Windows Animation effects off) must jump tweens straight to end state (agents.md 3.12)");
        let mut tw = Tween::new(12.0, FASTER);
        assert_eq!(tw.step(14.0, Instant::now(), true), (14.0, false));
    }
}
