// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `AuditPage.xaml(.cs)` port:
//! Full-width audit log table (`Time`, `Pipe`, `Request`, `Results`, `Client` + query hash, `PID`),
//! dropping `Results` and `PID` columns below the narrow width threshold.

use std::sync::Arc;

use gpui::AppContext as _;
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, uniform_list, UniformListScrollHandle,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::{ScrollLines as _, scroll_lines};
use crate::fluent::controls::{
    FluentButton, FluentInfoBar, InfoBarSeverity, focus_visual_shadows_inset, list_step,
};
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AuditEntry, format_date_time_upper_g};
use crate::views::detail_pane::breakable;

fn audit_narrow_widths(narrow: bool) -> (f32, f32) {
    if narrow { (80.0, 0.0) } else { (104.0, 120.0) }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).unwrap_or(path)
}

pub struct AuditView {
    agent: Arc<dyn AgentApi>,
    entries: Vec<AuditEntry>,
    selected_idx: Option<usize>,
    error: Option<String>,
    focus_handle: FocusHandle,
    list_focus: FocusHandle,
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
            list_focus: cx.focus_handle().tab_stop(true),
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

impl AuditView {
    fn render_row(&self, i: usize, t: &FluentTheme, narrow: bool, ring: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.entries.get(i)?;
        let (verb_w, client_min_w) = audit_narrow_widths(narrow);
        let hover_bg = t.subtle_fill_secondary;
        let hover = t.fill(hover_bg, t.text_primary);
        let is_sel = self.selected_idx == Some(i);
        let hash_line = (!e.query_sha256.is_empty()).then(|| {
            let prefix: String = e.query_sha256.chars().take(16).collect();
            trf("Query hash {0}…", &[&prefix])
        });

        let full: SharedString = breakable(&e.client_image).into();

        h_flex()
            .id(("audit-row", i))
            .role(gpui::Role::ListBoxOption)
            .aria_label(format!("{}, {}, {}", format_date_time_upper_g(e.ts), e.verb, e.client_image))
            .aria_selected(is_sel)
            .when(is_sel && ring, |r| r.shadow(focus_visual_shadows_inset(t)))
            .painted(t.fill(crate::motion::clear_of(hover_bg), t.text_primary))
            .relative()
            .w_full()
            .h(px(43.0))
            .px(px(16.0))
            .py(px(4.0))
            .gap(px(12.0))
            .items_start()
            .rounded(px(4.0))
            .cursor_pointer()
            .when(is_sel, |r| r.painted(hover))
            .transitions(crate::motion::brushes)
            .hover(move |s| s.painted(hover))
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
                    .text_in_fill(t, t.text_primary),
            )
            .child(
                body(e.pipe.clone())
                    .w(px(44.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_in_fill(t, t.text_primary),
            )
            .child(
                body(e.verb.clone())
                    .w(px(verb_w))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_in_fill(t, t.text_primary),
            )
            .when(!narrow, |r| {
                r.child(
                    body(e.result_count.to_string())
                        .w(px(72.0))
                        .flex_shrink_0()
                        .text_in_fill(t, t.text_primary),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(client_min_w))
                    .child(
                        body(file_name(&e.client_image).to_string())
                            .id(("audit-client", i))
                            .tooltip(move |_, cx| cx.new(|_| crate::views::help::FullName(full.clone())).into())
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_in_fill(t, t.text_primary),
                    )
                    .child(
                        caption(hash_line.unwrap_or_default())
                            .w_full()
                            .min_w_0()
                            .h(px(16.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_in_fill(t, t.text_secondary),
                    ),
            )
            .when(!narrow, |r| {
                r.child(
                    body(e.client_pid.to_string())
                        .w(px(60.0))
                        .flex_shrink_0()
                        .text_in_fill(t, t.text_primary),
                )
            })
            .into_any_element()
            .into()
    }
}

impl Render for AuditView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let narrow = viewport_w < 840.0;
        let (verb_w, client_min_w) = audit_narrow_widths(narrow);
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
                    .bg(t.passive_fill(t.subtle_fill_secondary))
                    .child(caption(tr("Time")).w(px(150.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .child(caption(tr("Pipe")).w(px(44.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .child(caption(tr("Request")).w(px(verb_w)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    .when(!narrow, |r| {
                        r.child(caption(tr("Results")).w(px(72.0)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.text_primary))
                    })
                    .child(caption(tr("Client")).flex_1().min_w(px(client_min_w)).text_color(t.text_primary))
                    .when(!narrow, |r| r.child(caption("PID").w(px(60.0)).flex_shrink_0().text_color(t.text_primary))),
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
                let scroll = window
                    .use_keyed_state("audit-list-position", cx, |_, _| UniformListScrollHandle::new())
                    .read(cx)
                    .clone();
                let lines = scroll.0.borrow().base_handle.clone();
                crate::motion::enter(
                    v_flex()
                        .id("audit-list")
                        .role(gpui::Role::ListBox)
                        .aria_label(tr("Audit log"))
                        .track_focus(&self.list_focus)
                        .on_key_down(cx.listener({
                            let scroll = scroll.clone();
                            move |this, ev: &gpui::KeyDownEvent, _, cx| {
                                if ev.keystroke.modifiers.modified() {
                                    return;
                                }
                                let page = 10;
                                if let Some(i) = list_step(&ev.keystroke.key, this.selected_idx, this.entries.len(), page) {
                                    this.selected_idx = Some(i);
                                    scroll.scroll_to_item(i, gpui::ScrollStrategy::Nearest);
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                            }
                        }))
                        .flex_1().min_h_0().w_full().child(
                        scroll_lines("audit-list-lines", &lines,
                        uniform_list(
                            "audit-list-scroll",
                            self.entries.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                                let t = FluentTheme::of(cx);
                                let ring = this.list_focus.is_focused(window) && window.last_input_was_keyboard();
                                range.filter_map(|i| this.render_row(i, &t, narrow, ring, cx)).collect()
                            }),
                        )
                        .track_scroll(&scroll)
                        .flex_1()
                        .min_h_0()
                        .w_full()),
                    ),
                    ("audit-list-enter", self.entries.len()),
                    crate::motion::LIST_ITEM_DY,
                    crate::motion::FAST,
                )
                .into_any_element()
            })
            .when_some(self.selected_idx.and_then(|i| self.entries.get(i)), |d, e| {
                d.child(
                    v_flex()
                        .id("audit-selected")
                        .w_full()
                        .flex_shrink_0()
                        .max_h(px(120.0))
                        .scroll_y()
                        .px(px(16.0))
                        .py(px(8.0))
                        .gap(px(2.0))
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .child(body(breakable(&e.verb)).text_color(t.text_primary))
                        .child(caption(breakable(&e.client_image)).text_color(t.text_secondary)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn the_client_column_shows_the_program() {
        let _why = br_testwhy::why!("0.8.0 F8: every row of the audit log showed only the start of its path, so all programs looked the same");
        assert_eq!("claude.exe", file_name(r"C:\Program Files\Claude\claude.exe"));
        assert_eq!("tool.exe", file_name("D:/bin/tool.exe"));
        assert_eq!("claude.exe", file_name("claude.exe"));
        assert_eq!("", file_name(""));
        assert_eq!(r"C:\dir\", file_name(r"C:\dir\"));
    }
}
