// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `AuditPage.xaml(.cs)` port:
//! Full-width audit log table (`Time`, `Pipe`, `Request`, `Results`, `PID`, `Client` + query hash),
//! dropping `Results` and `PID` columns below the narrow width threshold.

use std::sync::Arc;

use gpui::AppContext as _;
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AuditEntry, format_date_time_upper_g};

fn audit_narrow_widths(narrow: bool) -> (f32, f32) {
    if narrow { (80.0, 0.0) } else { (120.0, 120.0) }
}

pub struct AuditView {
    agent: Arc<dyn AgentApi>,
    entries: Vec<AuditEntry>,
    selected_idx: Option<usize>,
    error: Option<String>,
    focus_handle: FocusHandle,
    lock_gen: u64,
}

impl AuditView {
    pub fn new(agent: Arc<dyn AgentApi>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            entries: Vec::new(),
            selected_idx: None,
            error: None,
            focus_handle,
            lock_gen: 0,
        };
        view.reload(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn on_lock(&mut self, cx: &mut Context<Self>) {
        self.lock_gen = self.lock_gen.wrapping_add(1);
        self.entries.clear();
        self.selected_idx = None;
        self.error = None;
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            match self.agent.audit(500) {
                Ok(list) => {
                    self.entries = list;
                    self.error = None;
                }
                Err(e) => {
                    self.entries.clear();
                    self.error = Some(e.message);
                }
            }
            cx.notify();
            return;
        }
        let agent = self.agent.clone();
        let gen_at_start = self.lock_gen;
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.audit(500) }).await;
            let _ = weak.update(cx, |this, cx| {
                if this.lock_gen != gen_at_start {
                    return;
                }
                match res {
                    Ok(list) => {
                        this.entries = list;
                        this.error = None;
                    }
                    Err(e) => {
                        this.entries.clear();
                        this.error = Some(e.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for AuditView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let narrow = viewport_w < 840.0;
        let (verb_w, client_min_w) = audit_narrow_widths(narrow);
        let hover_bg = t.subtle_fill_secondary;
        let sel_bg = t.subtle_fill_secondary;

        let rows: Vec<AnyElement> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let is_sel = self.selected_idx == Some(i);
                let hash_line = (!e.query_sha256.is_empty()).then(|| {
                    let prefix: String = e.query_sha256.chars().take(16).collect();
                    trf("Query hash {0}…", &[&prefix])
                });

                h_flex()
                    .id(("audit-row", i))
                    .bg(crate::motion::clear_of(hover_bg))
                    .relative()
                    .w_full()
                    .h(px(43.0))
                    .px(px(16.0))
                    .py(px(4.0))
                    .gap(px(12.0))
                    .items_start()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(is_sel, |r| r.bg(sel_bg))
                    .transitions(crate::motion::brushes)
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_idx = Some(i);
                        cx.notify();
                    }))
                    .when(is_sel, |r| {
                        r.child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(10.0))
                                .w(px(3.0))
                                .h(px(18.0))
                                .rounded(px(1.5))
                                .bg(t.accent_fill_default),
                        )
                    })
                    .child(
                        body(format_date_time_upper_g(e.ts))
                            .w(px(150.0))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(t.text_primary),
                    )
                    .child(
                        body(e.pipe.clone())
                            .w(px(44.0))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(t.text_primary),
                    )
                    .child(
                        body(e.verb.clone())
                            .w(px(verb_w))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(t.text_primary),
                    )
                    .when(!narrow, |r| {
                        r.child(
                            body(e.result_count.to_string())
                                .w(px(52.0))
                                .flex_shrink_0()
                                .text_color(t.text_primary),
                        )
                        .child(
                            body(e.client_pid.to_string())
                                .w(px(60.0))
                                .flex_shrink_0()
                                .text_color(t.text_primary),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(client_min_w))
                            .child(
                                body(e.client_image.clone())
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(t.text_primary),
                            )
                            .child(
                                caption(hash_line.unwrap_or_default())
                                    .w_full()
                                    .min_w_0()
                                    .h(px(16.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(t.text_secondary),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("audit-page-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .pt(px(9.0))
            .px(px(24.0))
            .pb(px(24.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        body(tr("Every connection and data request from this app, scripts and AI assistants. Search text is kept only as a hash."))
                            .flex_1()
                            .min_w_0()
                            .text_color(t.text_secondary),
                    )
                    .child(
                        FluentButton::new("audit-refresh-btn")
                            .label(tr("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload(cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.0))
                    .py(px(4.0))
                    .gap(px(12.0))
                    .rounded(px(4.0))
                    .bg(t.subtle_fill_secondary)
                    .child(caption(tr("Time")).w(px(150.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .child(caption(tr("Pipe")).w(px(44.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .child(caption(tr("Request")).w(px(verb_w)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .when(!narrow, |r| {
                        r.child(caption(tr("Results")).w(px(52.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                            .child(caption("PID").w(px(60.0)).flex_shrink_0().text_color(t.text_primary))
                    })
                    .child(caption(tr("Client")).flex_1().min_w(px(client_min_w)).text_color(t.text_primary)),
            )
            .when_some(self.error.clone(), |col, err| {
                col.child(
                    FluentInfoBar::new("audit-err-bar", InfoBarSeverity::Error, "", err)
                        .closable(false),
                )
            })
            .child(if self.entries.is_empty() && self.error.is_none() {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(body(tr("No requests logged yet.")).text_color(t.text_secondary))
                    .into_any_element()
            } else {
                div()
                    .id("audit-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(crate::motion::enter(
                        v_flex().w_full().children(rows),
                        ("audit-list-enter", self.entries.len()),
                        crate::motion::LIST_ITEM_DY,
                        crate::motion::FAST,
                    ))
                    .into_any_element()
            })
    }
}
