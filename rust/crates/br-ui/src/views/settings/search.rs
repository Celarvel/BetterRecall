// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Search in the settings.

use super::*;

impl SettingsShellView {
    pub(super) fn search_typed(&mut self, cx: &mut Context<Self>) {
        self.searched = self.search_input.read(cx).value();
        let typed = short_search::typed(&self.searched);
        let found = typed.settings();
        self.search_open = found.is_some();
        self.search_found = found.unwrap_or_default();
        self.search_all = false;
        self.search_complete = self.search_found.len() > SHOWN && typed.is_complete();
        self.search_sel = 0;
        self.meaning.update(cx, |m, cx| m.typed(typed.for_meaning(), cx));
        self.join_near_hits(cx);
    }

    pub(super) fn show_all_hits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_all = true;
        self.join_near_hits(cx);
        self.search_sel = SHOWN;
        self.reveal_search_hit();
        window.focus(&input_of(&self.search_input, cx), cx);
    }

    pub(super) fn hidden_hits(&self) -> usize {
        self.search_found.len() - self.search_words
    }

    pub(super) fn near_hits_came(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.join_near_hits(cx);
        if !self.search_hits.is_empty() && self.search_feedback_focus.is_focused(window) {
            window.focus(&self.search_guide_focus, cx);
        }
    }

    pub(super) fn search_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.search_input.read(cx).value().trim().to_string();
        self.leave_search_for(format!("search={words}"), window, cx);
    }

    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_found.clear();
        self.search_hits.clear();
        self.search_words = 0;
        self.search_sel = 0;
        self.search_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.meaning.update(cx, |m, cx| m.typed("", cx));
        self.search_hint.update(cx, |h, cx| h.stop(cx));
    }

    pub(super) fn leave_search_for(&mut self, target: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search_narrow_open = false;
        self.clear_search(window, cx);
        if let Some(open) = cx.try_global::<crate::wiki::WikiOpener>().map(|o| o.0.clone()) {
            window.defer(cx, move |window, cx| open(&target, window, cx));
        }
        cx.notify();
    }

    pub(super) fn with_search_tab<E: gpui::InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        let weak = cx.entity().downgrade();
        crate::fluent::controls::trap_tab(el, cx, move |back, window, cx| {
            if !weak.update(cx, |this, cx| this.search_tab(back, window, cx)).unwrap_or(false) {
                cx.propagate();
            }
        })
    }

    pub(super) fn search_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.search_shown(cx) {
            return false;
        }
        let input = input_of(&self.search_input, cx);
        let mut stops = vec![input];
        stops.extend((self.hidden_hits() > 0 && self.search_complete).then(|| self.search_all_focus.clone()));
        stops.push(self.search_guide_focus.clone());
        stops.extend(self.search_hits.is_empty().then(|| self.search_feedback_focus.clone()));
        let at = stops.iter().position(|stop| stop.is_focused(window)).unwrap_or(0);
        let next = if back { at.checked_sub(1) } else { Some(at + 1) }.and_then(|to| stops.get(to).cloned());
        match &next {
            Some(next) => window.focus(next, cx),
            None => {
                window.focus(&input_of(&self.search_input, cx), cx);
                self.search_open = false;
            }
        }
        cx.notify();
        next.is_some()
    }

    pub(super) fn search_shown(&self, cx: &App) -> bool {
        self.search_open && (!self.search_hits.is_empty() || self.meaning.read(cx).settled())
    }

    pub(super) fn join_near_hits(&mut self, cx: &mut Context<Self>) {
        self.search_words = if self.search_all { self.search_found.len() } else { self.search_found.len().min(SHOWN) };
        self.search_hits = self.search_found[..self.search_words].to_vec();
        let near = self.meaning.read(cx).found().iter().filter_map(|t| match t {
            Target::Setting(route) => Some(*route),
            _ => None,
        });
        let new: Vec<SearchHit> = near
            .filter(|route| !self.search_found.iter().any(|h| h.route == *route))
            .take(MAX_NEAR)
            .filter_map(crate::views::settings_schema::hit_of)
            .collect();
        self.search_hits.extend(new);
        self.search_sel = self.search_sel.min(self.search_hits.len().saturating_sub(1));
        cx.notify();
    }

    pub(super) fn open_search_hit(&mut self, idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.read(cx).value().trim().is_empty() {
            return;
        }
        let Some(hit) = self
            .search_hits
            .get(idx.unwrap_or(self.search_sel))
            .or_else(|| self.search_hits.first())
            .cloned()
        else {
            return;
        };
        self.search_narrow_open = false;
        self.clear_search(window, cx);
        self.go(hit.route, true, window, cx);
        window.focus(&self.header_focus, cx);
    }

    pub(super) fn reveal_search_hit(&self) {
        let near = self.search_sel >= self.search_words;
        let above = usize::from(near) + usize::from(near && self.hidden_hits() > 0);
        self.search_scroll.scroll_to_item(self.search_sel + above);
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_narrow_open = true;
        self.search_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    pub(super) fn render_search_box(&self, window: &Window, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.search_bounds.clone();
        Self::with_search_tab(div(), cx)
            .relative()
            .w_full()
            .min_w_0()
            .child(
                render_fluent_text_box("settings-search", &self.search_input, false, false, None, window, cx)
                    .w_full()
                    .child(
                        div()
                            .flex_none()
                            .pr(px(7.0))
                            .child(search_icon("settings-search-icon", self.meaning.read(cx).ready(), t.text_secondary)),
                    )
                    .children(self.search_hint.read(cx).render(33.0, window, cx)),
            )
            .child(
                gpui::canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .into_any_element()
    }

    pub(super) fn render_search_flyout(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_open {
            return None;
        }
        let anchor = self.search_bounds.get()?;
        let room = f32::from(window.viewport_size().height) - f32::from(anchor.size.height) - 140.0;
        let surface_bg = match t.variant {
            ThemeVariant::Dark => t.solid_bg_quarternary,
            _ => t.solid_bg_tertiary,
        };
        let hover_bg = t.subtle_fill_secondary;
        let count = self.search_hits.len();
        if !self.search_shown(cx) {
            return None;
        }
        let live = self.agent.settings_known().then(|| self.agent.settings());
        let dev_active = self.dev_mode_active();
        let mut rows: Vec<AnyElement> = if count == 0 {
            vec![
                div()
                    .h(px(40.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .child(body(tr("No results found")).text_color(t.text_secondary))
                    .into_any_element(),
            ]
        } else {
            self.search_hits
                .iter()
                .enumerate()
                .map(|(i, hit)| {
                    let sel = i == self.search_sel;
                    let state = live.as_ref().and_then(|s| state_text(hit.route, s, |key| self.mode_settings(key).cloned(), dev_active));
                    let name = match &state {
                        Some(state) => format!("{}, {state}, {}", hit.label, hit.path),
                        None => format!("{}, {}", hit.label, hit.path),
                    };
                    v_flex()
                        .id(("settings-search-hit", i))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(sel)
                        .aria_label(SharedString::from(name))
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(count)
                        .min_h(px(40.0))
                        .px(px(12.0))
                        .py(px(3.0))
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .painted(t.fill(if sel { hover_bg } else { crate::motion::clear_of(hover_bg) }, t.text_primary))
                        .hover(move |s| s.painted(t.fill(hover_bg, t.text_primary)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_search_hit(Some(i), window, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(12.0))
                                .child(
                                    body(hit.label.clone())
                                        .text_in_fill(t, t.text_primary)
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .children(state.map(|state| {
                                    caption(state)
                                        .text_in_fill(t, t.text_secondary)
                                        .flex_none()
                                        .max_w(px(140.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                })),
                        )
                        .child(
                            caption(hit.path.clone())
                                .text_in_fill(t, t.text_secondary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .into_any_element()
                })
                .collect()
        };
        if count > self.search_words {
            let heading = div()
                .id("settings-search-near")
                .role(gpui::Role::Heading)
                .aria_level(3)
                .aria_label(tr("What you might want"))
                .px(px(12.0))
                .pt(px(if self.search_words > 0 { 10.0 } else { 6.0 }))
                .pb(px(2.0))
                .child(crate::fluent::typography::body_strong(tr("What you might want")).text_color(t.text_primary));
            rows.insert(self.search_words, heading.into_any_element());
        }
        let hidden = self.hidden_hits();
        if hidden > 0 {
            let line = short_search::more_line(
                "settings-search-all",
                self.search_found.len(),
                self.search_complete,
                self.search_all_focus.clone(),
                t,
                cx.listener(|this, _, window, cx| this.show_all_hits(window, cx)),
            );
            rows.insert(self.search_words, line);
        }
        let width = f32::from(anchor.size.width).max(320.0);
        let list = v_flex()
            .id("settings-search-list")
            .role(gpui::Role::ListBox)
            .aria_label(tr("Find a setting"))
            .w_full()
            .max_h(px((room - f32::from(anchor.top())).clamp(96.0, 10.0 * 44.0 + 48.0)))
            .scroll_y()
            .track_scroll(&self.search_scroll)
            .p(px(4.0))
            .gap(px(2.0))
            .children(rows)
            .child(
                div()
                    .id("settings-search-count")
                    .aria_live(gpui::accesskit::Live::Polite)
                    .aria_label(SharedString::from(short_search::count_text(count, hidden, self.search_complete)))
                    .w(px(0.0))
                    .h(px(0.0))
                    .overflow_hidden(),
            );
        let more = v_flex()
            .id("settings-search-more")
            .role(gpui::Role::Group)
            .w_full()
            .flex_none()
            .border_t_1()
            .border_color(t.divider_stroke_default)
            .p(px(8.0))
            .gap(px(8.0))
            .child(
                FluentSettingsCard::new("settings-search-guide", DOCUMENT, tr("Search the user guide"))
                    .description(tr("Don't see what you need? Find it in the user guide."))
                    .focus_handle(self.search_guide_focus.clone())
                    .on_click(cx.listener(|this, _, window, cx| this.search_guide(window, cx))),
            )
            .when(count == 0, |d| {
                d.child(div().px(px(8.0)).child(feedback_line(
                    "settings-search-feedback",
                    self.search_feedback_focus.clone(),
                    t.text_primary,
                    cx.listener(|this, _, window, cx| this.leave_search_for(FEEDBACK_PAGE.to_string(), window, cx)),
                )))
            });
        let list = Self::with_search_tab(v_flex(), cx)
            .w(px(width))
            .bg(surface_bg)
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .rounded(px(8.0))
            .shadow(crate::fluent::controls::flyout_shadows(t))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(list)
            .child(more);
        let list = crate::motion::enter(
            list,
            "settings-search-flyout-enter",
            crate::motion::FLYOUT_ENTER_DY,
            crate::motion::FAST,
        );
        Some(crate::fluent::controls::render_popup_layer(
            "settings-search-backdrop",
            None,
            crate::fluent::controls::below_anchor(Some(anchor), 4.0, list),
            cx.listener(|this, _, _, cx| {
                this.search_open = false;
                cx.notify();
            }),
        ))
    }
}
