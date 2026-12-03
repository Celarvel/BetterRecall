// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `NavigationView` layout & behavior:
//! - `PaneDisplayMode="Auto"` breakpoints: `< 641` Minimal, `641..1008` Compact, `>= 1008` Expanded
//! - `OpenPaneLength = 260`, `CompactPaneLength = 48`
//! - `TogglePaneButton`: `40x36` at `(4, 6)` inside NavigationView
//! - `NavigationViewItem`: `h=36`, horizontal margin `4`, vertical spacing `4` (margin `2` top/bottom),
//!   icon `16px` centered in `40px` left slot, `3x16` animated selection pill (`CornerRadius = 1.5`)
//! - Footer `Settings` item pinned to bottom (`mb=6`)
//! - Content grid: `LayerFillColorDefault`, `1px` top & left border (`CardStrokeColorDefault`),
//!   `CornerRadius = 8,0,0,0` in Expanded/Compact (`0` and top border only in Minimal)

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, BoxShadow, ClickEvent, ElementId, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, ease_out_quint,
    point, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::motion;

use super::controls::{focus_visual_shadows, modal_smoke_layer};
use super::icons::{GLOBAL_NAV, glyph_icon};
use super::tokens::FluentTheme;
use super::typography::body;

pub const COMPACT_MODE_THRESHOLD: f32 = 641.0;
pub const EXPANDED_MODE_THRESHOLD: f32 = 1008.0;
pub const OPEN_PANE_LENGTH: f32 = 260.0;
pub const COMPACT_PANE_LENGTH: f32 = 48.0;
/// `MainWindow.xaml.cs`: menu button width (40) + margin (4) - page padding (24) + gap (8) = 28.
pub const MINIMAL_CONTENT_INDENT: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDisplayMode {
    Minimal,
    Compact,
    Expanded,
}

impl NavDisplayMode {
    /// WinUI 3 `NavigationView` `PaneDisplayMode="Auto"` thresholds (`641` / `1008` DIPs).
    pub fn from_width(width_px: f32) -> Self {
        if width_px >= EXPANDED_MODE_THRESHOLD {
            Self::Expanded
        } else if width_px >= COMPACT_MODE_THRESHOLD {
            Self::Compact
        } else {
            Self::Minimal
        }
    }
}

#[derive(Debug, Clone)]
pub struct NavItemSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub glyph: &'static str,
    pub selected: bool,
}

type SelectCallback = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;
type TogglePaneCallback = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

struct PillAnimState {
    last_index: Option<usize>,
    /// Sweep 12 Dc16: where the running pill slide started and when, kept for all its frames.
    from_index: Option<usize>,
    started: Option<std::time::Instant>,
    generation: u64,
}

const PILL_SLIDE: Duration = Duration::from_millis(180);

#[derive(IntoElement)]
pub struct FluentNavigationView {
    display_mode: NavDisplayMode,
    pane_visible: bool,
    pane_open: bool,
    items: Vec<NavItemSpec>,
    footer_item: Option<NavItemSpec>,
    content: AnyElement,
    toggle_focus: Option<FocusHandle>,
    show_toggle_focus_ring: bool,
    on_select: Option<SelectCallback>,
    on_toggle_pane: Option<TogglePaneCallback>,
}

impl FluentNavigationView {
    pub fn new(
        display_mode: NavDisplayMode,
        pane_visible: bool,
        pane_open: bool,
        items: Vec<NavItemSpec>,
        footer_item: Option<NavItemSpec>,
        content: impl IntoElement,
    ) -> Self {
        Self {
            display_mode,
            pane_visible,
            pane_open,
            items,
            footer_item,
            content: content.into_any_element(),
            toggle_focus: None,
            show_toggle_focus_ring: false,
            on_select: None,
            on_toggle_pane: None,
        }
    }

    pub fn toggle_focus(mut self, handle: FocusHandle, show_ring_when_focused: bool) -> Self {
        self.toggle_focus = Some(handle);
        self.show_toggle_focus_ring = show_ring_when_focused;
        self
    }

    pub fn on_select(
        mut self,
        f: impl Fn(&'static str, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    pub fn on_toggle_pane(
        mut self,
        f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle_pane = Some(Rc::new(f));
        self
    }
}

fn render_toggle_button(
    id: &'static str,
    t: &FluentTheme,
    explicit_focus: Option<FocusHandle>,
    show_ring_when_focused: bool,
    on_toggle: Option<TogglePaneCallback>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let focus_handle = match explicit_focus {
        Some(h) => h,
        None => window
            .use_keyed_state(
                gpui::ElementId::Name(format!("fluent-nav-toggle-focus-{id}").into()),
                cx,
                |_, cx| cx.focus_handle().tab_stop(true),
            )
            .read(cx)
            .clone(),
    };
    let force_ring = show_ring_when_focused
        && window.is_window_active()
        && focus_handle.is_focused(window);
    let shadows = focus_visual_shadows(t);
    let shadows_now = shadows.clone();
    let hover_bg = t.nav_item_hover_bg;
    let active_bg = t.nav_item_pressed_bg;
    let fg = t.text_primary;
    let hover_fg = if t.is_high_contrast() {
        t.text_on_accent_primary
    } else {
        t.text_primary
    };
    let on_toggle_key = on_toggle.clone();

    div()
        .id(id)
        .bg(motion::clear_of(hover_bg))
        .role(gpui::Role::Button)
        .aria_label(crate::i18n::tr("Open Navigation"))
        .w(px(40.0))
        .h(px(36.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(fg)
        .track_focus(&focus_handle)
        .when(force_ring, |d| d.shadow(shadows_now))
        .focus_visible(move |s| s.shadow(shadows.clone()))
        .transitions(motion::brushes)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .active(move |s| s.bg(active_bg).text_color(hover_fg))
        .when_some(on_toggle, |d, cb| {
            d.on_click(move |ev, window, cx| {
                if !ev.is_keyboard() {
                    cb(ev, window, cx);
                }
            })
        })
        .when_some(on_toggle_key, |d, cb| {
            d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cb(&ClickEvent::default(), window, cx);
                    cx.stop_propagation();
                }
            })
        })
        .child(glyph_icon(GLOBAL_NAV, 16.0))
}

#[allow(clippy::too_many_arguments)]
fn render_nav_item(
    item: &NavItemSpec,
    expanded: bool,
    show_pill: bool,
    t: &FluentTheme,
    on_select: Option<SelectCallback>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let focus_handle = window
        .use_keyed_state(gpui::ElementId::Name(format!("fluent-nav-focus-{}", item.id).into()), cx, |_, cx| {
            cx.focus_handle().tab_stop(true)
        })
        .read(cx)
        .clone();

    let selected = item.selected;
    let id = item.id;
    let shadows = focus_visual_shadows(t);
    let rest_bg = if selected {
        t.nav_item_selected_bg
    } else {
        t.subtle_fill_transparent
    };
    let hover_bg = if selected {
        t.nav_item_pressed_bg
    } else {
        t.nav_item_hover_bg
    };
    let active_bg = t.nav_item_pressed_bg;
    let rest_fg = if selected {
        t.nav_item_selected_fg
    } else {
        t.text_primary
    };
    let hover_fg = if t.is_high_contrast() {
        t.text_on_accent_primary
    } else {
        t.text_primary
    };
    let active_fg = if t.is_high_contrast() {
        t.text_on_accent_primary
    } else {
        t.text_secondary
    };
    let pill_color = t.nav_selection_indicator;

    let on_select_key = on_select.clone();

    h_flex()
        .id(ElementId::Name(SharedString::new_static(id)))
        .role(gpui::Role::Tab)
        .aria_label(item.label)
        .aria_selected(selected)
        .relative()
        .w_full()
        .h(px(36.0))
        .rounded(px(4.0))
        .items_center()
        .cursor_pointer()
        .bg(rest_bg)
        .text_color(rest_fg)
        .track_focus(&focus_handle)
        .focus_visible(move |s| s.shadow(shadows.clone()))
        .transitions(motion::brushes)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .active(move |s| s.bg(active_bg).text_color(active_fg))
        .when_some(on_select, |d, cb| {
            d.on_click(move |ev, window, cx| {
                if !ev.is_keyboard() {
                    cb(id, window, cx);
                }
            })
        })
        .when_some(on_select_key, |d, cb| {
            d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cb(id, window, cx);
                    cx.stop_propagation();
                }
            })
        })
        .when(selected && show_pill, |d| {
            d.child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(10.0))
                    .w(px(3.0))
                    .h(px(16.0))
                    .rounded(px(1.5))
                    .bg(pill_color),
            )
        })
        .child(
            div()
                .w(px(40.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(glyph_icon(item.glyph, 16.0)),
        )
        .when(expanded, |d| {
            d.child(
                body(item.label)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .pr(px(12.0)),
            )
        })
}

impl RenderOnce for FluentNavigationView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let reduced = motion::is_reduced(cx);
        let mode = self.display_mode;
        let pane_visible = self.pane_visible;
        let pane_open = self.pane_open;

        // Track selected top-item index for smooth 3x16 pill slide animation.
        let selected_idx = self.items.iter().position(|it| it.selected);
        let pill_state = window.use_keyed_state("fluent-nav-pill-anim", cx, |_, _| PillAnimState {
            last_index: selected_idx,
            from_index: selected_idx,
            started: None,
            generation: 0,
        });
        let (prev_idx, pill_gen, sliding) = pill_state.update(cx, |st, _| {
            if st.last_index != selected_idx {
                st.from_index = st.last_index;
                st.last_index = selected_idx;
                st.started = Some(std::time::Instant::now());
                st.generation = st.generation.wrapping_add(1);
            }
            let sliding = st.started.is_some_and(|t| t.elapsed() < PILL_SLIDE);
            (st.from_index, st.generation, sliding)
        });

        let animate_top_pill = !reduced
            && sliding
            && pill_gen > 0
            && prev_idx.is_some()
            && selected_idx.is_some()
            && prev_idx != selected_idx;

        let build_pane_contents = |expanded: bool,
                                   toggle_id: &'static str,
                                   items: &[NavItemSpec],
                                   footer: &Option<NavItemSpec>,
                                   window: &mut Window,
                                   cx: &mut App| {
            let pill_color = t.nav_selection_indicator;

            let animated_pill: Option<AnyElement> = if animate_top_pill {
                let from_y = (prev_idx.unwrap() as f32) * 40.0 + 10.0;
                let to_y = (selected_idx.unwrap() as f32) * 40.0 + 10.0;
                Some(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .w(px(3.0))
                        .h(px(16.0))
                        .rounded(px(1.5))
                        .bg(pill_color)
                        .with_animation(
                            ("fluent-nav-pill", pill_gen),
                            Animation::new(PILL_SLIDE).with_easing(ease_out_quint()),
                            move |el, delta| el.top(px(from_y + (to_y - from_y) * delta)),
                        )
                        .into_any_element(),
                )
            } else {
                None
            };

            v_flex()
                .size_full()
                .pt(px(6.0))
                .pb(px(6.0))
                .px(px(4.0))
                .child(render_toggle_button(
                    toggle_id,
                    &t,
                    self.toggle_focus.clone(),
                    self.show_toggle_focus_ring,
                    self.on_toggle_pane.clone(),
                    window,
                    cx,
                ))
                .child(
                    // 6 + 36 = 42, plus 4px gap -> menu items start at y = 46 inside Nav (y=94 client, exact match to home.json!)
                    div()
                        .id(("nav-items-scroll", if expanded { 1usize } else { 0usize }))
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .mt(px(4.0))
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .relative()
                                .w_full()
                                .gap(px(4.0))
                                .children(items.iter().map(|it| {
                                    render_nav_item(
                                        it,
                                        expanded,
                                        !animate_top_pill,
                                        &t,
                                        self.on_select.clone(),
                                        window,
                                        cx,
                                    )
                                }))
                                .when_some(animated_pill, |d, pill| d.child(pill)),
                        ),
                )
                .when_some(footer.as_ref(), |d, f| {
                    d.child(div().pt(px(4.0)).child(render_nav_item(
                        f,
                        expanded,
                        true,
                        &t,
                        self.on_select.clone(),
                        window,
                        cx,
                    )))
                })
        };

        // Determine inline pane width and whether an overlay pane is open.
        let inline_width: f32 = if !pane_visible {
            0.0
        } else {
            match mode {
                NavDisplayMode::Expanded => {
                    if pane_open {
                        OPEN_PANE_LENGTH
                    } else {
                        COMPACT_PANE_LENGTH
                    }
                }
                NavDisplayMode::Compact => COMPACT_PANE_LENGTH,
                NavDisplayMode::Minimal => 0.0,
            }
        };

        let show_overlay = pane_visible
            && pane_open
            && matches!(mode, NavDisplayMode::Compact | NavDisplayMode::Minimal);
        let is_minimal = mode == NavDisplayMode::Minimal && pane_visible;

        let inline_pane = if inline_width > 0.0 {
            let expanded = inline_width >= OPEN_PANE_LENGTH;
            Some(
                div()
                    .id("fluent-nav-pane")
                    .relative()
                    .w(px(inline_width))
                    .h_full()
                    .flex_shrink_0()
                    .when(t.paints_window_bg(), |d| d.bg(t.window_bg))
                    .child(build_pane_contents(
                        expanded,
                        "nav-toggle-inline",
                        &self.items,
                        &self.footer_item,
                        window,
                        cx,
                    ))
                    // V5: a page's modal dialog dims and blocks the pane too (WinUI ContentDialog
                    // smoke covers the whole window).
                    .child(modal_smoke_layer(&t)),
            )
        } else {
            None
        };

        // Content container (NavigationViewContentGrid):
        // Expanded/Compact: BorderThickness="1,1,0,0", CornerRadius="8,0,0,0"
        // Minimal / pane hidden: BorderThickness="0,1,0,0", CornerRadius="0"
        let page_key = selected_idx.unwrap_or_else(|| {
            if self.footer_item.as_ref().is_some_and(|f| f.selected) {
                usize::MAX - 1
            } else {
                usize::MAX
            }
        });
        let content_grid = div()
            .id("fluent-nav-content")
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(t.nav_content_bg)
            .border_t_1()
            .when(inline_width > 0.0, |d| {
                d.border_l_1().rounded_tl(px(8.0))
            })
            .border_color(t.nav_content_border)
            .child(motion::rise_in(
                div()
                    .size_full()
                    .when(is_minimal, |d| d.pl(px(MINIMAL_CONTENT_INDENT)))
                    .child(self.content),
                // 0.4.3: a new page fades in and rises 28 px (WinUI entrance navigation). B1: the
                // fade starts part-way, so the first frame shows the new page, not a blank area.
                ("fluent-nav-page", page_key),
                28.0,
                motion::NORMAL,
                motion::PAGE_ENTER_FROM_OPACITY,
            ));

        let overlay_layer = if show_overlay {
            let on_dismiss = self.on_toggle_pane.clone();
            Some(
                h_flex()
                    .id("fluent-nav-overlay-root")
                    .absolute()
                    .inset_0()
                    .child(motion::slide_in_solid(
                        div()
                            .id("fluent-nav-overlay-pane")
                            .w(px(OPEN_PANE_LENGTH))
                            .h_full()
                            .flex_shrink_0()
                            .bg(t.nav_pane_overlay_bg)
                            .border_r_1()
                            .border_t_1()
                            .border_color(t.surface_stroke_flyout)
                            .rounded_tr(px(8.0))
                            .rounded_br(px(8.0))
                            .shadow(vec![BoxShadow {
                                color: gpui::hsla(0.0, 0.0, 0.0, 0.28).into(),
                                offset: point(px(4.0), px(0.0)),
                                blur_radius: px(16.0),
                                spread_radius: px(0.0),
                                inset: false,
                            }])
                            .child(build_pane_contents(
                                true,
                                "nav-toggle-overlay",
                                &self.items,
                                &self.footer_item,
                                window,
                                cx,
                            )),
                        // U30: the overlay pane slides in its full width from the left, no fade
                        // (WinUI NavigationView overlay).
                        "fluent-nav-overlay-enter",
                        -OPEN_PANE_LENGTH,
                        motion::NORMAL,
                    ))
                    .child(
                        div()
                            .id("fluent-nav-overlay-scrim")
                            .flex_1()
                            .h_full()
                            .when_some(on_dismiss, |d, cb| {
                                d.on_click(move |ev, window, cx| cb(ev, window, cx))
                            }),
                    ),
            )
        } else {
            None
        };

        // Floating toggle button when in Minimal mode and pane is closed
        let minimal_toggle = if is_minimal && !pane_open {
            Some(
                div()
                    .absolute()
                    .left(px(4.0))
                    .top(px(6.0))
                    .child(render_toggle_button(
                        "nav-toggle-minimal",
                        &t,
                        self.toggle_focus.clone(),
                        self.show_toggle_focus_ring,
                        self.on_toggle_pane,
                        window,
                        cx,
                    ))
                    .child(modal_smoke_layer(&t)),
            )
        } else {
            None
        };

        h_flex()
            .id("fluent-nav-root")
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .when_some(inline_pane, |d, p| d.child(p))
            .child(content_grid)
            .when_some(minimal_toggle, |d, b| d.child(b))
            .when_some(overlay_layer, |d, o| d.child(o))
    }
}
