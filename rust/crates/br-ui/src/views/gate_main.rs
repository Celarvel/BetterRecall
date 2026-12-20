// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate main page: rules list, editor and import/export (shared GateView), link to the Recall Gate settings.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::fluent_card;
use crate::fluent::icons::{CHEVRON_RIGHT, SETTINGS, glyph_icon};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, title};
use crate::i18n::tr;
use crate::views::gate_page::GateView;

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
            .hover(|d| d.bg(t.subtle_fill_secondary))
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
                            .child(body(tr("Recall Gate settings")))
                            .child(
                                caption(tr("Block system changes, other programs, folders and websites rules can use"))
                                    .text_color(t.text_secondary),
                            ),
                    )
                    .child(glyph_icon(CHEVRON_RIGHT, 12.0)),
            )
            .into_any_element()
    }
}

impl Render for GateMainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let link = self.settings_link(&t);
        let dialog = self.gate.update(cx, |v, cx| {
            v.set_on_page(true);
            v.render_dialog(&t, window, cx)
        });
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("gate-main-scroll")
                    .track_focus(&self.focus)
                    .size_full()
                    .overflow_y_scroll()
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.key == "escape" && this.gate.read(cx).has_dialog() {
                            this.gate.update(cx, |v, cx| v.close_dialog(window, cx));
                        }
                    }))
                    .child(
                        page_column()
                            .gap(px(12.0))
                            .child(title(tr("Recall Gate")).text_color(t.text_primary).min_h(px(38.0)))
                            .child(self.gate.clone())
                            .child(link),
                    ),
            )
            .children(dialog)
    }
}
