// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate main page: rules list, editor and import/export (shared GateView), link to the Recall Gate settings.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use crate::fluent::controls::{FluentButton, flyout_shadows, fluent_card};
use crate::fluent::icons::{CHEVRON_RIGHT, SETTINGS, glyph_icon};
use crate::fluent::page::{PAGE_PAD_TOP, PAGE_PAD_X, page_column, row_width};
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::tr;
use crate::views::gate_page::GateView;
use crate::views::settings::settings_page_width;

pub type GateNavigateFn = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut gpui::App)>;

pub struct GateMainView {
    gate: Entity<GateView>,
    focus: FocusHandle,
    on_navigate: GateNavigateFn,
}

impl GateMainView {
    pub fn new(gate: Entity<GateView>, on_navigate: GateNavigateFn, cx: &mut Context<Self>) -> Self {
        Self {
            gate,
            focus: cx.focus_handle(),
            on_navigate,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.gate.update(cx, |v, cx| v.reload(cx));
    }

    pub fn reload_after_unlock(&mut self, cx: &mut Context<Self>) {
        self.gate.update(cx, |v, cx| v.reload_after_change(cx));
    }

    pub fn set_active(&mut self, on: bool, cx: &mut Context<Self>) {
        self.gate.update(cx, |v, _| v.set_on_page(on));
    }

    fn settings_link(&self, t: &FluentTheme) -> AnyElement {
        let nav = self.on_navigate.clone();
        fluent_card(t)
            .id("gate-main-settings-link")
            .px(px(16.0))
            .py(px(12.0))
            .cursor_pointer()
            .text_color(t.text_primary)
            .hover(|d| d.painted(t.fill(t.subtle_fill_secondary, t.text_primary)))
            .on_click(move |_, window, cx| nav(Page::Settings, Some("gate".to_string()), window, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(glyph_icon(SETTINGS, 16.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(tr("Recall Gate settings")))
                            .child(
                                caption(tr("Block system changes, other programs, folders and websites rules can use"))
                                    .text_in_fill(t, t.text_secondary),
                            ),
                    )
                    .child(glyph_icon(CHEVRON_RIGHT, 12.0)),
            )
            .into_any_element()
    }

    fn off_message(&self, t: &FluentTheme, cx: &Context<Self>) -> AnyElement {
        let turn_on = self.gate.read(cx).turn_on_action();
        div()
            .id("gate-off-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .child(
                fluent_card(t)
                    .bg(t.solid_bg_tertiary)
                    .w_auto()
                    .max_w(px(440.0))
                    .p(px(24.0))
                    .shadow(flyout_shadows(t))
                    .child(
                        v_flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(body_strong(tr("Recall Gate is off")).text_color(t.text_primary))
                            .child(
                                body(tr("No rule runs and no trigger fires. Turn on Recall Gate to use this page."))
                                    .text_color(t.text_secondary)
                                    .text_center(),
                            )
                            .when_some(turn_on, |d, turn_on| {
                                d.child(
                                    FluentButton::new("gate-off-turn-on")
                                        .label(tr("Turn on Recall Gate"))
                                        .accent()
                                        .on_click(move |_, window, cx| turn_on(window, cx)),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}

const OFF_OPACITY: f32 = 0.4;

impl Render for GateMainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let link = self.settings_link(&t);
        let dialog = self.gate.update(cx, |v, cx| {
            v.set_on_page(true);
            v.render_dialog(&t, window, cx)
        });
        let off = self.gate.read(cx).is_off();
        let off_message = off.then(|| self.off_message(&t, cx));
        let page_title = crate::wiki::titled(title(tr("Recall Gate")).text_color(t.text_primary).min_h(px(38.0)), "gate", cx);
        let bar_w = row_width(settings_page_width(f32::from(window.viewport_size().width).max(360.0)));
        let notices = off.then(|| {
            self.gate.update(cx, |v, cx| [v.render_rejected(bar_w, cx), v.render_result(bar_w, cx)])
        });
        let (fixed, scrolled) = if off {
            let top = v_flex()
                .w_full()
                .flex_shrink_0()
                .pt(px(PAGE_PAD_TOP))
                .px(px(PAGE_PAD_X))
                .gap(px(12.0))
                .child(page_title)
                .children(notices.into_iter().flatten().flatten());
            (Some(top), None)
        } else {
            (None, Some(page_title))
        };
        div()
            .relative()
            .size_full()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && this.gate.read(cx).has_dialog() {
                    this.gate.update(cx, |v, cx| v.close_dialog(window, cx));
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .children(fixed)
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(div()
                    .id("gate-main-scroll")
                    .track_focus(&self.focus)
                    .size_full()
                    .scroll_y().page_line()
                    .child(
                        page_column()
                            .gap(px(12.0))
                            .children(scrolled)
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap(px(12.0))
                                    .when(off, |d| d.opacity(OFF_OPACITY))
                                    .child(self.gate.clone())
                                    .child(link),
                            ),
                    ))
                    .children(off_message),
            )
            .children(dialog)
    }
}
