// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Dropdowns, menus and their popups.

use super::*;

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

pub(super) type NavHandler = Rc<dyn Fn(&DropdownNav, &mut Window, &mut App)>;
pub(super) type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

#[derive(Clone)]
pub(super) struct DropdownKeys {
    len: usize,
    selected: Option<usize>,
    highlighted: Option<usize>,
    arrows_open: bool,
    on_nav: NavHandler,
}

pub(super) struct DropdownBlurWatch(std::cell::RefCell<Option<gpui::Subscription>>);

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

pub(super) const COMBO_CHROME_W: f32 = 50.0;

pub const COMBO_MAX_W: f32 = 300.0;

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
                .truncate()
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

pub(super) fn dropdown_popup_div(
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
        .max_w(px(COMBO_MAX_W))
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

pub(super) struct DropdownScrollFollow {
    handle: gpui::ScrollHandle,
    shown: Cell<Option<usize>>,
}

#[derive(IntoElement)]
pub(super) struct DropdownList {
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
            .scroll_y()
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
                    .min_h(px(32.0))
                    .py(px(5.0))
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
                    .child(body(label).flex_1().min_w_0())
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

pub(super) type DismissHandler = Rc<dyn Fn(&(), &mut Window, &mut App)>;

#[derive(IntoElement)]
pub(super) struct PopupLayer {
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

pub fn below_anchor_end(anchor: Bounds<Pixels>, gap: f32, popup: impl IntoElement) -> AnyElement {
    anchored()
        .anchor(gpui::Anchor::TopRight)
        .position(point(anchor.right(), anchor.bottom()))
        .offset(point(px(0.0), px(gap)))
        .child(div().occlude().child(popup))
        .into_any_element()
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

pub(super) fn menu_flyout_div(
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
