// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Dialogs: focus, scrolling, fading, layout.

use super::*;

pub(super) type DialogKey = (gpui::WindowId, &'static str);
pub(crate) type DialogHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub(super) struct ModalFrame {
    modal: bool,
    question: bool,
    pub(super) dialog: bool,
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
pub(super) struct ModalFrames {
    drawing: Option<gpui::WindowId>,
    height: f32,
    frames: std::collections::HashMap<gpui::WindowId, ModalFrame>,
    pub(super) closing: std::collections::HashMap<DialogKey, std::time::Instant>,
}

impl ModalFrames {
    pub(super) fn frame(&mut self, win: gpui::WindowId) -> &mut ModalFrame {
        self.frames.entry(win).or_default()
    }

    pub(super) fn drawn(&mut self) -> Option<&mut ModalFrame> {
        let win = self.drawing?;
        Some(self.frame(win))
    }

    pub(super) fn begin(&mut self, win: gpui::WindowId) {
        self.drawing = Some(win);
        let f = self.frame(win);
        f.modal = false;
        f.question = false;
        f.dialog = false;
        f.opacity = 1.0;
        f.serial += 1;
    }

    pub(super) fn is_closing(&self, win: gpui::WindowId) -> bool {
        self.closing.keys().any(|(w, _)| *w == win)
    }

    pub(super) fn forget(&mut self, win: gpui::WindowId) {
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

pub(super) type Span = (f32, f32);

#[derive(Default)]
pub(super) struct BodySeen {
    focus: Option<(gpui::WeakFocusHandle, Span)>,
    error: Option<(SharedString, Span)>,
}

#[derive(Default)]
pub(super) struct BodyReveal {
    serial: u64,
    focus: Option<gpui::WeakFocusHandle>,
    error: Option<SharedString>,
    want_focus: bool,
    want_error: bool,
}

pub(super) type TabActions = Rc<Vec<(Box<dyn gpui::Action>, bool)>>;

pub(super) fn modals<R>(f: impl FnOnce(&mut ModalFrames) -> R) -> R {
    MODALS.with(|m| f(&mut m.borrow_mut()))
}

pub(super) fn window_id(window: &Window) -> gpui::WindowId {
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

pub(super) fn dialog_return_focus(window: &Window) -> Option<Option<FocusHandle>> {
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

pub(super) fn may_restore_focus(dialog_shown: bool, dialog_closing: bool) -> bool {
    !dialog_shown || dialog_closing
}

pub(super) fn dialog_trap(id_prefix: &'static str) -> Option<(FocusHandle, TabActions)> {
    let focus = DIALOG_TRAPS.with(|m| m.borrow().get(id_prefix).cloned())?;
    let actions = TAB_ACTIONS.with(|a| a.borrow().clone())?;
    Some((focus, actions))
}

pub(super) fn dialog_default_focus(id_prefix: &'static str) -> Option<FocusHandle> {
    DIALOG_DEFAULT_FOCUS.with(|m| m.borrow().get(id_prefix).cloned())
}

pub(super) fn dialog_scroll(id_prefix: &'static str) -> gpui::ScrollHandle {
    DIALOG_SCROLLS.with(|m| m.borrow_mut().entry(id_prefix).or_default().clone())
}

pub fn dialog_list(dialog: &'static str, max_h: Pixels, content: Div) -> AnyElement {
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
                .scroll_y()
                .track_scroll(&scroll)
                .child(content),
        )
        .into_any_element()
}

pub(super) const DIALOG_SCROLL_LINE: f32 = 48.0;

pub(super) fn scrolled_by_key(key: &str, top: f32, view: f32, max: f32) -> Option<f32> {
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

pub(super) const DIALOG_REVEAL_PAD: f32 = 8.0;

pub(super) fn reveal_top(top: f32, view: f32, max: f32, must: Span, also: Option<Span>) -> f32 {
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

pub(super) fn span_of(bounds: Bounds<Pixels>) -> Span {
    (f32::from(bounds.top()), f32::from(bounds.bottom()))
}

pub(super) fn focus_mark(focus: &FocusHandle) -> impl IntoElement {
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

pub(super) fn want_reveal(id_prefix: &'static str, window: &Window, error: bool) {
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

pub(super) fn reveal_in_body(id_prefix: &'static str, scroll: &gpui::ScrollHandle, window: &Window) {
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

pub(super) fn ensure_dialog_trap(id_prefix: &'static str, use_default_btn: bool, window: &mut Window, cx: &mut App) {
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

pub(super) fn dialog_tab_step(trap: &FocusHandle, back: bool, window: &mut Window, cx: &mut App) {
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

pub(super) fn prompt_fade() -> f32 {
    modals(|m| m.drawn().map_or(1.0, |f| f.opacity))
}

pub fn fade_prompts(opacity: f32) {
    modals(|m| {
        if let Some(f) = m.drawn() {
            f.opacity = opacity;
        }
    });
}

pub(super) fn dialog_closing(id_prefix: &'static str, window: &Window) -> bool {
    modals(|m| m.closing.contains_key(&(window_id(window), id_prefix)))
}

pub(super) fn fade_then(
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

pub(super) fn closing_frame(id_prefix: &'static str) -> Option<(f32, f32)> {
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

pub(super) fn dialog_shown(window: &Window) -> bool {
    modals(|m| m.frame(window_id(window)).dialog)
}

pub(super) const PROMPT_LAYER: usize = 3;

pub fn window_smoke(t: &FluentTheme) -> impl IntoElement {
    let smoke = t.smoke_fill_default;
    gpui::canvas(
        |_, window, _cx| {
            let size = window.viewport_size();
            let bar = px(super::super::title_bar::FLUENT_TITLE_BAR_HEIGHT).min(size.height);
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

pub(super) fn window_shift(area: Bounds<Pixels>, window: gpui::Size<Pixels>, vertical: bool) -> Point<Pixels> {
    let mid = area.center();
    let x = window.width / 2.0 - mid.x;
    if !vertical {
        return point(x, px(0.0));
    }
    let margin = area.size.height * 0.025;
    let above = (area.top() - px(super::super::title_bar::FLUENT_TITLE_BAR_HEIGHT)).max(px(0.0));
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
pub(super) struct PageScrollState {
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
            child: self.area.scroll_y().page_line().track_scroll(&state.scroll).into_any_element(),
            state,
        }
    }
}

pub(super) struct PageArea {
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

pub(super) fn page_top_for(top: f32, view: f32, max: f32, focus: Span) -> f32 {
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

pub(super) fn is_page_key(ev: &KeyDownEvent) -> bool {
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

pub(super) const DIALOG_SCROLL_BELOW_H: f32 = 720.0;

pub(super) fn low_window() -> bool {
    modals(|m| m.drawing.is_some() && m.height < DIALOG_SCROLL_BELOW_H)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DialogSize {
    Content,
    Scroll,
    Wide,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_content_dialog_with(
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
            .scroll_y()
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
        .child(body_el);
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

pub(super) fn dialog_focus_trap_with<E: gpui::InteractiveElement + gpui::ParentElement>(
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
