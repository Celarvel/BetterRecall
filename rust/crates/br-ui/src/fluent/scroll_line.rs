// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Scroll line: the scroll indicator of every scroll area. An accent line grows from the start
//! edge to the scroll position and ends in a round knob that can be dragged. The sizes are those
//! of the Celarvel website. Vertical lists and pop-ups show the knob only near
//! the mouse, or always after a touch. A touch on the line itself does nothing. When the content
//! gets longer or shorter, the line glides to its new place; scrolling moves it at once.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Div, ElementId, Hitbox, HitboxBehavior, Interactivity,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, RenderOnce,
    ScrollHandle, Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Window, point, prelude::*, px,
    size,
};

use crate::fluent::tokens::FluentTheme;
use crate::motion::{cubic_bezier, is_reduced};

pub const LANE: f32 = 20.0;
const CENTRE: f32 = 9.5;
const LINE: f32 = 3.0;
const KNOB: f32 = 14.0;
const KNOB_HELD: f32 = 17.5;
const RING: f32 = 3.0;
const GRAB: f32 = 28.0;
const CLICK: f32 = 10.0;
const HEAD_START: f32 = 24.0;
const MIN_TRAVEL: f32 = 8.0;
const GLIDE: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    Down,
    Across,
}

impl Way {
    fn of(self, p: Point<Pixels>) -> f32 {
        f32::from(match self {
            Way::Down => p.y,
            Way::Across => p.x,
        })
    }

    fn set(self, scroll: &ScrollHandle, to: f32) {
        let old = scroll.offset();
        let to = px(-to.clamp(0.0, self.of(scroll.max_offset()).max(0.0)));
        scroll.set_offset(match self {
            Way::Down => point(old.x, to),
            Way::Across => point(to, old.y),
        });
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Lane {
    way: Way,
    edge: f32,
    start: f32,
    travel: f32,
    cross: f32,
}

impl Lane {
    fn new(way: Way, view: Bounds<Pixels>, both: bool) -> Option<Lane> {
        let (from, len, edge) = match way {
            Way::Down => (view.top(), view.size.height, view.right()),
            Way::Across => (view.left(), view.size.width, view.bottom()),
        };
        let spare = if both { LANE } else { 0.0 };
        let travel = f32::from(len) - HEAD_START - KNOB - spare;
        (travel >= MIN_TRAVEL).then(|| Lane {
            way,
            edge: f32::from(from),
            start: f32::from(from) + HEAD_START + KNOB / 2.0,
            travel,
            cross: f32::from(edge) - CENTRE,
        })
    }

    fn knob_at(&self, shown: f32, max: f32) -> f32 {
        self.start + self.travel * (shown / max).clamp(0.0, 1.0)
    }

    fn shown_for(&self, knob: f32, max: f32) -> f32 {
        ((knob - self.start) / self.travel).clamp(0.0, 1.0) * max
    }

    fn span(&self, from: f32, to: f32, thick: f32) -> Bounds<Pixels> {
        let (at, len) = (px(self.cross - thick / 2.0), px((to - from).max(0.0)));
        match self.way {
            Way::Down => Bounds::new(point(at, px(from)), size(px(thick), len)),
            Way::Across => Bounds::new(point(px(from), at), size(len, px(thick))),
        }
    }

    fn end(&self) -> f32 {
        self.start + self.travel + KNOB / 2.0
    }

    fn around(&self, knob: f32, wide: f32) -> Bounds<Pixels> {
        self.span(knob - wide / 2.0, knob + wide / 2.0, wide)
    }
}

thread_local! {
    static TOUCHED: Cell<bool> = const { Cell::new(false) };
}

const FROM_TOUCH: isize = 0xFF51_5780;
const FROM_TOUCH_MASK: isize = 0xFFFF_FF80;

fn note_touch() -> bool {
    // SAFETY: takes no pointers; reads a value that belongs to this thread.
    let extra = unsafe { windows::Win32::UI::WindowsAndMessaging::GetMessageExtraInfo() };
    let touch = is_touch(extra.0);
    TOUCHED.with(|t| t.set(touch));
    touch
}

fn is_touch(extra: isize) -> bool {
    extra & FROM_TOUCH_MASK == FROM_TOUCH
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Place {
    travel: f32,
    max: f32,
    offset: f32,
    knob: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Glide {
    place: Place,
    from: f32,
    since: Option<Instant>,
}

impl Glide {
    fn step(before: Option<Glide>, place: Place, now: Instant, at_once: bool) -> Glide {
        let rest = Glide { place, from: place.knob, since: None };
        let Some(before) = before.filter(|b| !at_once && b.place.travel == place.travel) else {
            return rest;
        };
        let old = before.place;
        let cut_short = old.offset > place.max && (place.offset - place.max).abs() < 1.0;
        if place.offset != old.offset && !cut_short {
            return rest;
        }
        if (place.max - old.max).abs() > 1.0 {
            return Glide { place, from: before.shown(now), since: Some(now) };
        }
        if before.moving(now) { Glide { place, ..before } } else { rest }
    }

    fn moving(&self, now: Instant) -> bool {
        self.since.is_some_and(|at| now.saturating_duration_since(at) < GLIDE) && self.from != self.place.knob
    }

    fn shown(&self, now: Instant) -> f32 {
        let Some(at) = self.since.filter(|_| self.moving(now)) else {
            return self.place.knob;
        };
        let part = now.saturating_duration_since(at).as_secs_f32() / GLIDE.as_secs_f32();
        self.from + (self.place.knob - self.from) * cubic_bezier(0.42, 0.0, 0.58, 1.0)(part)
    }
}

#[derive(Clone, Default)]
struct Held {
    drag: Rc<Cell<Option<(Way, f32)>>>,
    over: Rc<Cell<Option<Way>>>,
    down: Rc<Cell<Option<Glide>>>,
    across: Rc<Cell<Option<Glide>>>,
}

impl Held {
    fn glide(&self, way: Way) -> &Cell<Option<Glide>> {
        match way {
            Way::Down => &self.down,
            Way::Across => &self.across,
        }
    }
}

pub trait ScrollLines {
    fn scroll_y(self) -> ScrollArea;
    fn scroll_x(self) -> ScrollArea;
    fn scroll_xy(self) -> ScrollArea;
}

impl ScrollLines for Stateful<Div> {
    fn scroll_y(self) -> ScrollArea {
        ScrollArea { area: self.overflow_y_scroll(), scroll: None, room: false, page: false }
    }

    fn scroll_x(self) -> ScrollArea {
        ScrollArea { area: self.overflow_x_scroll(), scroll: None, room: true, page: false }
    }

    fn scroll_xy(self) -> ScrollArea {
        ScrollArea { area: self.overflow_scroll(), scroll: None, room: false, page: false }
    }
}

#[derive(IntoElement)]
pub struct ScrollArea {
    area: Stateful<Div>,
    scroll: Option<ScrollHandle>,
    room: bool,
    page: bool,
}

impl ScrollArea {
    pub fn page_line(mut self) -> Self {
        self.page = true;
        self
    }

    pub fn track_scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }
}

impl Styled for ScrollArea {
    fn style(&mut self) -> &mut StyleRefinement {
        self.area.style()
    }
}

impl InteractiveElement for ScrollArea {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.area.interactivity()
    }
}

impl StatefulInteractiveElement for ScrollArea {}

impl ParentElement for ScrollArea {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.area.extend(elements);
    }
}

fn part_of(id: &ElementId, part: &'static str) -> ElementId {
    ElementId::NamedChild(Arc::new(id.clone()), part.into())
}

impl RenderOnce for ScrollArea {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self.area.interactivity().element_id.clone().unwrap_or_else(|| "scroll-area".into());
        let scroll = self.scroll.unwrap_or_else(|| {
            window.use_keyed_state(part_of(&id, "scroll-line-pos"), cx, |_, _| ScrollHandle::new()).read(cx).clone()
        });
        let roomy = self.room && scroll.max_offset().x > px(1.0);
        let area = self.area.track_scroll(&scroll).when(roomy, |d| d.pb(px(LANE)));
        let mut lines = scroll_lines(id, &scroll, area);
        lines.page = self.page;
        lines.roomy = self.room.then_some(roomy);
        lines
    }
}

pub fn scroll_lines(id: impl Into<ElementId>, scroll: &ScrollHandle, child: impl IntoElement) -> LinesOver {
    LinesOver { child: child.into_any_element(), id: id.into(), scroll: scroll.clone(), own_lane: false, page: false, roomy: None }
}

pub fn scroll_line_across(id: impl Into<ElementId>, scroll: &ScrollHandle) -> LinesOver {
    let mut lines = scroll_lines(id, scroll, gpui::div().w_full().h(px(LANE)));
    lines.own_lane = true;
    lines
}

#[derive(IntoElement)]
pub struct LinesOver {
    child: AnyElement,
    id: ElementId,
    scroll: ScrollHandle,
    own_lane: bool,
    page: bool,
    roomy: Option<bool>,
}

impl RenderOnce for LinesOver {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let held =
            window.use_keyed_state(part_of(&self.id, "scroll-line-held"), cx, |_, _| Held::default()).read(cx).clone();
        LinesElement { over: self, held }
    }
}

struct LinesElement {
    over: LinesOver,
    held: Held,
}

struct Shown {
    lane: Lane,
    knob: f32,
    rest: f32,
    click: Hitbox,
    grab: Hitbox,
}

fn paint(window: &mut Window, at: Bounds<Pixels>, color: gpui::Hsla, radius: Pixels) {
    window.paint_quad(gpui::PaintQuad::new(at).background(color).corner_radii(radius));
}

impl IntoElement for LinesElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for LinesElement {
    type RequestLayoutState = ();
    type PrepaintState = Vec<Shown>;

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
        (self.over.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<Shown> {
        self.over.child.prepaint(window, cx);
        let scroll = &self.over.scroll;
        let max = scroll.max_offset();
        let (down, across) = (max.y > px(1.0) && !self.over.own_lane, max.x > px(1.0));
        if self.over.roomy.is_some_and(|r| r != across) {
            window.request_animation_frame();
        }
        let view = if self.over.own_lane {
            bounds
        } else {
            scroll.bounds()
        };
        for (way, on) in [(Way::Down, down), (Way::Across, across)] {
            if !on {
                self.held.glide(way).set(None);
            }
        }
        let now = Instant::now();
        let mut moving = false;
        let shown = [(Way::Down, down), (Way::Across, across)]
            .into_iter()
            .filter(|(_, on)| *on)
            .filter_map(|(way, _)| {
                let lane = Lane::new(way, view, down && across)?;
                let (offset, max) = (-way.of(scroll.offset()), way.of(max));
                let rest = lane.knob_at(offset, max);
                let place = Place { travel: lane.travel, max, offset, knob: rest - lane.edge };
                let at_once = self.held.drag.get().is_some() || is_reduced(cx);
                let glide = Glide::step(self.held.glide(way).get(), place, now, at_once);
                self.held.glide(way).set(Some(glide));
                moving |= glide.moving(now);
                let knob = lane.edge + glide.shown(now);
                let whole = lane.span(lane.edge, lane.end(), CLICK);
                let click = window.insert_hitbox(whole, HitboxBehavior::BlockMouseExceptScroll);
                let grab = window.insert_hitbox(lane.around(knob, GRAB), HitboxBehavior::BlockMouseExceptScroll);
                Some(Shown { lane, knob, rest, click, grab })
            })
            .collect();
        if moving {
            window.request_animation_frame();
        }
        shown
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        shown: &mut Vec<Shown>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.over.child.paint(window, cx);
        let t = FluentTheme::of(cx);
        let color = t.accent_fill_default;
        let page = self.over.page;
        let ring = if page { t.solid_bg_base } else { t.solid_bg_tertiary };
        let track = t.divider_stroke_default;
        let view = window.current_view();
        for Shown { lane, knob, rest, click, grab } in shown.drain(..) {
            let way = lane.way;
            let held = self.held.drag.get().is_some_and(|(w, _)| w == way);
            let big = held || self.held.over.get() == Some(way);
            let wide = if big { KNOB_HELD } else { KNOB };
            if !page {
                paint(window, lane.span(lane.edge, lane.end(), LINE), track, px(LINE / 2.0));
            }
            paint(window, lane.span(lane.edge, knob, LINE), color, px(LINE / 2.0));
            if page || big || way == Way::Across || TOUCHED.with(Cell::get) {
                let round = wide + 2.0 * RING;
                paint(window, lane.around(knob, round), ring, px(round / 2.0));
                paint(window, lane.around(knob, wide), color, px(wide / 2.0));
            }
            window.set_cursor_style(CursorStyle::Arrow, &click);
            window.set_cursor_style(CursorStyle::Arrow, &grab);

            let (scroll, state) = (self.over.scroll.clone(), self.held.clone());
            let knob_box = grab.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                    return;
                }
                let touch = note_touch();
                let at = way.of(ev.position);
                if knob_box.is_hovered(window) {
                    state.drag.set(Some((way, at - rest)));
                } else if !touch && click.is_hovered(window) {
                    way.set(&scroll, lane.shown_for(at, way.of(scroll.max_offset())));
                    state.drag.set(Some((way, 0.0)));
                } else {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
                cx.notify(view);
            });

            let (scroll, state) = (self.over.scroll.clone(), self.held.clone());
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some((w, by)) = state.drag.get()
                    && w == way
                {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        way.set(&scroll, lane.shown_for(way.of(ev.position) - by, way.of(scroll.max_offset())));
                        cx.stop_propagation();
                    } else {
                        state.drag.set(None);
                    }
                    cx.notify(view);
                    return;
                }
                let touched = TOUCHED.with(Cell::get);
                if note_touch() != touched {
                    cx.notify(view);
                }
                let over = grab.is_hovered(window);
                if over != (state.over.get() == Some(way)) {
                    state.over.set(over.then_some(way));
                    cx.notify(view);
                }
            });

            let state = self.held.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && state.drag.get().is_some_and(|(w, _)| w == way) {
                    state.drag.set(None);
                    cx.stop_propagation();
                    cx.notify(view);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(max: f32, offset: f32) -> Place {
        Place { travel: 100.0, max, offset, knob: 100.0 * offset / max }
    }

    #[test]
    fn the_line_glides_only_when_the_content_changes_its_length() {
        let _why = br_testwhy::why!(
            "0.8.0 scroll line: a fold-out that opens moves the line over 0.8 s; scrolling, dragging, a list that loads more while it scrolls and a new window size move it at once"
        );
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        let first = Glide::step(None, place(200.0, 100.0), t, false);
        assert_eq!((50.0, false), (first.shown(t), first.moving(t)), "no glide when the line appears");

        let longer = Glide::step(Some(first), place(400.0, 100.0), t, false);
        assert_eq!(50.0, longer.shown(t));
        assert!((longer.shown(ms(400)) - 37.5).abs() < 0.2, "half way after half the time");
        assert_eq!((25.0, false), (longer.shown(ms(800)), longer.moving(ms(800))));

        let half = Glide::step(Some(longer), place(400.0, 100.0), ms(400), false);
        assert!(half.moving(ms(400)), "a frame without a change goes on with the glide");
        let again = Glide::step(Some(half), place(200.0, 100.0), ms(400), false);
        assert!((again.shown(ms(400)) - 37.5).abs() < 0.2, "a second change starts from what is shown");

        let scrolled = Glide::step(Some(half), place(400.0, 120.0), ms(410), false);
        assert_eq!((30.0, false), (scrolled.shown(ms(410)), scrolled.moving(ms(410))), "scrolling ends the glide");
        let loaded = Glide::step(Some(first), place(400.0, 120.0), t, false);
        assert!(!loaded.moving(t), "more content while scrolling");
        assert!(!Glide::step(Some(first), place(400.0, 100.0), t, true).moving(t), "dragging or reduced motion");
        let resized = Place { travel: 80.0, ..place(400.0, 100.0) };
        assert!(!Glide::step(Some(first), resized, t, false).moving(t), "a new window size");

        let cut = Glide::step(Some(Glide::step(None, place(400.0, 300.0), t, false)), place(200.0, 200.0), t, false);
        assert_eq!((75.0, true), (cut.shown(t), cut.moving(t)), "shorter content that also pulls the page up");
    }
}
