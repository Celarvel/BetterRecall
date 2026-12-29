// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The info bar.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoBarSeverity {
    Informational,
    Success,
    Warning,
    Error,
}

#[derive(IntoElement)]
pub struct FluentInfoBar {
    id: ElementId,
    severity: InfoBarSeverity,
    title: SharedString,
    message: SharedString,
    closable: bool,
    available_width_px: Option<f32>,
    action_label: Option<SharedString>,
    on_action: Option<ClickHandler>,
    action2_label: Option<SharedString>,
    on_action2: Option<ClickHandler>,
    more_actions: Vec<(SharedString, ClickHandler)>,
    on_close: Option<ClickHandler>,
    compact: bool,
}

impl FluentInfoBar {
    pub fn new(
        id: impl Into<ElementId>,
        severity: InfoBarSeverity,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            severity,
            title: title.into(),
            message: message.into(),
            closable: true,
            available_width_px: None,
            action_label: None,
            action2_label: None,
            on_action2: None,
            more_actions: Vec::new(),
            on_action: None,
            on_close: None,
            compact: false,
        }
    }

    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    pub fn available_width(mut self, width_px: f32) -> Self {
        self.available_width_px = Some(width_px);
        self
    }

    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action_label = Some(label.into());
        self.on_action = Some(Rc::new(on_click));
        self
    }

    pub fn secondary_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action2_label = Some(label.into());
        self.on_action2 = Some(Rc::new(on_click));
        self
    }

    pub fn more_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.more_actions.push((label.into(), Rc::new(on_click)));
        self
    }

    pub fn on_close(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

pub(crate) fn measure_text_px(text: &SharedString, weight: FontWeight, window: &Window) -> f32 {
    measure_font_px(text, FONT_TEXT, 14.0, weight, window)
}

pub(crate) fn measure_font_px(
    text: &SharedString,
    family: &'static str,
    size: f32,
    weight: FontWeight,
    window: &Window,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let font = Font {
        family: SharedString::new_static(family),
        weight,
        fallbacks: Some(crate::i18n::font_fallbacks()),
        ..Default::default()
    };
    let run = TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    };
    let shaped = window
        .text_system()
        .shape_line(text.clone(), px(size), &[run]);
    f32::from(shaped.width)
}

impl RenderOnce for FluentInfoBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let (bg, icon_bg, glyph) = match self.severity {
            InfoBarSeverity::Informational => (t.system_attention_bg, t.system_attention, STATUS_CIRCLE_INFO),
            InfoBarSeverity::Success => (t.system_success_bg, t.system_success, STATUS_CIRCLE_CHECKMARK),
            InfoBarSeverity::Warning => (t.system_caution_bg, t.system_caution, STATUS_CIRCLE_EXCLAMATION),
            InfoBarSeverity::Error => (t.system_critical_bg, t.system_critical, STATUS_CIRCLE_ERROR_X),
        };

        let badge = div()
            .relative()
            .w(px(16.0))
            .h(px(16.0))
            .flex_shrink_0()
            .child(glyph_icon(STATUS_CIRCLE_OUTER, 16.0).absolute().top_0().left_0().text_color(icon_bg))
            .child(glyph_icon(glyph, 16.0).absolute().top_0().left_0().text_color(t.text_inverse));

        let has_title = !self.title.is_empty();
        let has_msg = !self.message.is_empty();
        let has_action =
            self.action_label.is_some() || self.action2_label.is_some() || !self.more_actions.is_empty();

        let title_w = measure_text_px(&self.title, FontWeight::SEMIBOLD, window);
        let msg_w = measure_text_px(&self.message, FontWeight::NORMAL, window);
        let action_labels: Vec<&SharedString> = [self.action_label.as_ref(), self.action2_label.as_ref()]
            .into_iter()
            .flatten()
            .chain(self.more_actions.iter().map(|(l, _)| l))
            .collect();
        let action_w = action_labels
            .iter()
            .map(|lbl| measure_text_px(lbl, FontWeight::NORMAL, window) + 24.0)
            .sum::<f32>()
            + 8.0 * action_labels.len().saturating_sub(1) as f32;

        let chrome_w = 2.0
            + 16.0
            + 16.0
            + 14.0
            + if self.closable { 14.0 + 38.0 + 5.0 } else { 16.0 };
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let has_explicit_w = self.available_width_px.is_some();
        let bar_w = self
            .available_width_px
            .unwrap_or_else(|| {
                let nav_w = if viewport_w >= 1008.0 {
                    261.0
                } else if viewport_w >= 641.0 {
                    49.0
                } else {
                    28.0
                };
                (viewport_w - nav_w - 48.0).max(240.0)
            });
        let content_avail_w = (bar_w - chrome_w).max(80.0);
        let inline_needed_w = title_w
            + if has_title && has_msg { 12.0 } else { 0.0 }
            + msg_w
            + if has_action { 16.0 + action_w } else { 0.0 };
        let single_row = inline_needed_w <= content_avail_w;

        let single_row_min_h = if has_action { 50.0 } else { 53.0 };

        let a11y_text: SharedString = match (self.title.is_empty(), self.message.is_empty()) {
            (false, false) => format!("{}. {}", self.title, self.message).into(),
            (false, true) => self.title.clone(),
            _ => self.message.clone(),
        };

        let first_btn = self.action_label.map(|label| {
            let on_action = self.on_action;
            let mut btn = FluentButton::new((self.id.clone(), "action")).label(label);
            if let Some(cb) = on_action {
                btn = btn.on_click(move |ev, window, cx| cb(ev, window, cx));
            }
            btn
        });
        let second_btn = self.action2_label.map(|label| {
            let on_action = self.on_action2;
            let mut btn = FluentButton::new((self.id.clone(), "action2")).label(label);
            if let Some(cb) = on_action {
                btn = btn.on_click(move |ev, window, cx| cb(ev, window, cx));
            }
            btn
        });
        let more_btns: Vec<FluentButton> = self
            .more_actions
            .into_iter()
            .enumerate()
            .map(|(i, (label, cb))| {
                FluentButton::new(ElementId::NamedChild(
                    std::sync::Arc::new(self.id.clone()),
                    format!("action-more-{i}").into(),
                ))
                    .label(label)
                    .on_click(move |ev, window, cx| cb(ev, window, cx))
            })
            .collect();
        let action_btn = has_action.then(|| {
            h_flex()
                .flex_wrap()
                .gap(px(8.0))
                .children(first_btn)
                .children(second_btn)
                .children(more_btns)
        });

        if self.compact {
            let on_close = self.on_close;
            return h_flex()
                .id(self.id.clone())
                .role(Role::Status)
                .aria_label(a11y_text)
                .w_full()
                .min_w_0()
                .min_h(px(32.0))
                .pl(px(12.0))
                .pr(if self.closable { px(1.0) } else { px(12.0) })
                .gap(px(10.0))
                .items_center()
                .bg(bg)
                .border_1()
                .border_color(t.card_stroke_default)
                .rounded(px(4.0))
                .child(badge)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_x(px(12.0))
                        .py(px(5.0))
                        .when(has_title, |d| {
                            d.child(body_strong(self.title).text_color(t.text_primary).flex_shrink_0())
                        })
                        .when(has_msg, |d| {
                            d.child(body(self.message).text_color(t.text_primary).flex_1().min_w_0())
                        })
                        .when_some(action_btn, |d, btn| d.child(h_flex().flex_shrink_0().child(btn))),
                )
                .when(self.closable, |d| {
                    let mut close_btn = FluentButton::new((self.id.clone(), "close"))
                        .accessible_name(crate::i18n::tr("Close"))
                        .subtle()
                        .size(px(28.0), px(28.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(DISMISS, 12.0));
                    if let Some(cb) = on_close {
                        close_btn = close_btn.on_click(move |ev, window, cx| cb(ev, window, cx));
                    }
                    d.child(div().flex_shrink_0().child(close_btn))
                })
                .into_any_element();
        }

        let content_el: AnyElement = if single_row {
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_x(px(12.0))
                .when(has_title, |d| {
                    d.child(
                        body_strong(self.title)
                            .text_color(t.text_primary)
                            .flex_shrink_0(),
                    )
                })
                .when(has_msg, |d| {
                    d.child(
                        body(self.message)
                            .text_color(t.text_primary)
                            .when(has_explicit_w, |el| el.flex_shrink_0())
                            .when(!has_explicit_w, |el| el.min_w_0()),
                    )
                })
                .when_some(action_btn, |d, btn| {
                    d.child(h_flex().ml(px(4.0)).flex_shrink_0().child(btn))
                })
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.0))
                .when(has_title, |d| {
                    d.child(
                        body_strong(self.title)
                            .w_full()
                            .when(has_explicit_w, |el| el.w(px(content_avail_w)))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                })
                .when(has_msg, |d| {
                    d.child(
                        body(self.message)
                            .w_full()
                            .when(has_explicit_w, |el| el.w(px(content_avail_w)))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                })
                .when_some(action_btn, |d, btn| {
                    d.child(btn.w_full().min_w_0().mt(px(8.0)))
                })
                .into_any_element()
        };

        let close_state = window.use_keyed_state(
            ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-infobar-close".into()),
            cx,
            |_, _| None::<std::time::Instant>,
        );
        let closing_start = *close_state.read(cx);
        let enter_id = ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "fluent-infobar-enter".into());
        let bar = h_flex()
            .id(self.id.clone())
            .role(Role::Status)
            .aria_label(a11y_text)
            .w_full()
            .min_w_0()
            .min_h(px(single_row_min_h))
            .pl(px(16.0))
            .pr(if self.closable { px(5.0) } else { px(16.0) })
            .gap(px(14.0))
            .when(single_row, |d| d.items_center())
            .when(!single_row, |d| d.items_start())
            .bg(bg)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(4.0))
            .child(if single_row { badge } else { badge.mt(px(16.0)) })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .when(single_row, |d| d.py(px(8.0)))
                    .when(!single_row, |d| d.pt(px(14.0)).pb(px(18.0)))
                    .child(content_el),
            )
            .when(self.closable, |d| {
                let on_close = self.on_close;
                let mut close_btn = FluentButton::new((self.id.clone(), "close"))
                .accessible_name(crate::i18n::tr("Close"))
                    .subtle()
                    .size(px(38.0), px(38.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(DISMISS, 12.0));
                if let Some(cb) = on_close {
                    let close_state_click = close_state.clone();
                    close_btn = close_btn.on_click(move |ev, window, cx| {
                        if close_state_click.read(cx).is_some() {
                            return;
                        }
                        if motion::is_reduced(cx) {
                            cb(ev, window, cx);
                            return;
                        }
                        close_state_click.update(cx, |s, _| *s = Some(std::time::Instant::now()));
                        window.refresh();
                        let ev = ev.clone();
                        let cb = cb.clone();
                        let close_state_done = close_state_click.clone();
                        window
                            .spawn(cx, async move |cx| {
                                cx.background_executor().timer(motion::EXIT_FAST).await;
                                let _ = cx.update(|window, cx| {
                                    close_state_done.update(cx, |s, _| *s = None);
                                    cb(&ev, window, cx);
                                    window.refresh();
                                });
                            })
                            .detach();
                    });
                }
                d.child(
                    div()
                        .when(!single_row, |c| c.mt(px(5.0)))
                        .flex_shrink_0()
                        .child(close_btn),
                )
            });
        if let Some(start) = closing_start {
            let (opacity, offset) =
                motion::exit_frame(start.elapsed(), motion::EXIT_FAST, motion::BANNER_ENTER_DY, false)
                    .unwrap_or((0.0, motion::BANNER_ENTER_DY));
            return bar
                .opacity(opacity)
                .top(px(offset))
                .child(
                    canvas(|_, _, _| {}, |_, _, window, _| window.request_animation_frame())
                        .absolute()
                        .size_0(),
                )
                .into_any_element();
        }
        motion::enter(bar, enter_id, motion::BANNER_ENTER_DY, motion::NORMAL).into_any_element()
    }
}
