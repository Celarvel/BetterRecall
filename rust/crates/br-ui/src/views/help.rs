// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The Help page: the introduction, the user guide with its search and page list, and the reading view.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::text::TextView;
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, FluentSettingsCard, InfoBarSeverity, fluent_card,
    render_fluent_text_box, scroll_dialog,
};
use crate::fluent::icons::{
    BACK, CODE_PROMPT, DOCUMENT, DOWNLOAD, HELP, HOME, INFO, LIGHTNING, MONITOR, OPEN_IN_NEW, ROBOT, SHIELD, glyph_icon,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle};
use crate::i18n::{tr, trf, trn};
use crate::links;
use crate::views::gate_editor::{docs_text_style, table_scrollbar};
use crate::wiki::{self, WikiPage};

const READING_WIDTH: f32 = 760.0;
const SEARCH_HITS: usize = 30;

pub enum HelpEvent {
    ShowIntroduction,
}

pub struct HelpView {
    no_shell: bool,
    status_message: Option<(bool, String)>,
    query: Entity<InputState>,
    open: Option<&'static WikiPage>,
    back: Vec<&'static WikiPage>,
    scroll: ScrollHandle,
    show_section: Option<usize>,
    focus: FocusHandle,
    last_lang: &'static str,
    _subs: Vec<Subscription>,
}

impl EventEmitter<HelpEvent> for HelpView {}

fn page_glyph(page: &WikiPage) -> &'static str {
    match page.id {
        "home" => return HOME,
        "install" => return DOWNLOAD,
        _ => {}
    }
    match page.group {
        "Start" => INFO,
        "Every day" => DOCUMENT,
        "Privacy and security" => SHIELD,
        "Capture and search" => MONITOR,
        "Speed and models" => LIGHTNING,
        "AI" => ROBOT,
        "Recall Gate" => CODE_PROMPT,
        _ => HELP,
    }
}

impl HelpView {
    pub fn new(no_shell: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search the user guide")));
        let subs = vec![cx.subscribe(&query, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                cx.notify();
            }
        })];
        Self {
            no_shell,
            status_message: None,
            query,
            open: None,
            back: Vec::new(),
            scroll: ScrollHandle::new(),
            show_section: None,
            focus: cx.focus_handle(),
            last_lang: crate::i18n::current(),
            _subs: subs,
        }
    }

    pub fn arrive(&mut self, param: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.status_message = None;
        self.back.clear();
        let param = param.unwrap_or_default();
        let query = match param.split_once('=') {
            Some(("search", words)) => words.to_string(),
            _ => String::new(),
        };
        self.query.update(cx, |i, cx| i.set_value(query, window, cx));
        match wiki::target(&param) {
            Some((page, section)) => self.show(page, section, window, cx),
            None => self.show_list(window, cx),
        }
    }

    fn show(&mut self, page: &'static WikiPage, section: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open = Some(page);
        self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        self.show_section = (section > 0).then_some(section);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        self.show_section = None;
        self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn follow(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((page, section)) = wiki::target(link) {
            if let Some(from) = self.open.filter(|p| p.id != page.id) {
                self.back.push(from);
            }
            self.show(page, section, window, cx);
        } else if link.starts_with("https://") {
            self.open_link(link, cx);
        }
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.back.pop() {
            Some(page) => self.show(page, 0, window, cx),
            None => self.show_list(window, cx),
        }
    }

    fn open_link(&mut self, link: &str, cx: &mut Context<Self>) {
        self.status_message = Some(match links::open_url(link, self.no_shell) {
            Ok(()) if self.no_shell => (false, trf("Link logged (--mock-no-shell): {0}", &[&link])),
            Ok(()) => (false, tr("Opened in your default browser.").to_string()),
            Err(e) => (true, trf("Could not open link: {0}", &[&e])),
        });
        cx.notify();
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (is_err, msg) = self.status_message.clone()?;
        let severity = if is_err { InfoBarSeverity::Error } else { InfoBarSeverity::Informational };
        Some(
            FluentInfoBar::new("help-status-bar", severity, "", msg)
                .closable(true)
                .on_close(cx.listener(|this, _, _, cx| {
                    this.status_message = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    fn render_intro_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(body_strong(tr("Introduction")).text_color(t.text_primary))
                            .child(
                                caption(tr(
                                    "Walk through capture, privacy controls, hotkeys, and initial setup again.",
                                ))
                                .text_color(t.text_secondary),
                            ),
                    )
                    .child(
                        FluentButton::new("help-show-intro")
                            .accent()
                            .label(tr("Set up BetterRecall again"))
                            .on_click(cx.listener(|_this, _, _, cx| {
                                cx.emit(HelpEvent::ShowIntroduction);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_page_card(
        &self,
        id: (&'static str, usize),
        page: &'static WikiPage,
        title: String,
        text: String,
        section: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        FluentSettingsCard::new(id, page_glyph(page), title)
            .description(text)
            .on_click(cx.listener(move |this, _, window, cx| this.show(page, section, window, cx)))
            .into_any_element()
    }

    fn render_list(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let query = self.query.read(cx).value().to_string();
        let searching = !query.trim().is_empty();
        let mut out = Vec::new();
        if !searching {
            out.push(self.render_intro_card(t, cx));
        }
        out.push(
            v_flex()
                .w_full()
                .gap(px(8.0))
                .pt(px(8.0))
                .child(body_strong(tr("User guide")).text_color(t.text_primary))
                .when(crate::i18n::current() != "en", |d| {
                    d.child(caption(tr("The user guide is in English only for now.")).text_color(t.text_secondary))
                })
                .child(render_fluent_text_box("help-search", &self.query, false, false, None, window, cx).w_full())
                .into_any_element(),
        );
        if searching {
            let hits = wiki::search(&query, SEARCH_HITS);
            let count = if hits.is_empty() {
                tr("No page of the user guide has these words.").to_string()
            } else {
                trn(hits.len() as i64, "1 result", "{0} results")
            };
            out.push(
                div()
                    .id("help-search-count")
                    .role(gpui::Role::Status)
                    .aria_live(gpui::accesskit::Live::Polite)
                    .aria_label(SharedString::from(count.clone()))
                    .child(caption(count).text_color(t.text_secondary))
                    .into_any_element(),
            );
            for (i, hit) in hits.into_iter().enumerate() {
                if let Some(page) = wiki::page(hit.page) {
                    out.push(self.render_page_card(("help-hit", i), page, hit.title, hit.text, hit.section, cx));
                }
            }
            return out;
        }
        let mut group = "";
        for (i, page) in wiki::pages().iter().enumerate() {
            if page.group != group {
                group = page.group;
                out.push(
                    div()
                        .id(("help-group", i))
                        .role(gpui::Role::Heading)
                        .aria_level(2)
                        .aria_label(tr(group))
                        .pt(px(12.0))
                        .child(body_strong(tr(group)).text_color(t.text_primary))
                        .into_any_element(),
                );
            }
            out.push(self.render_page_card(
                ("help-page", i),
                page,
                page.title.to_string(),
                page.summary.to_string(),
                0,
                cx,
            ));
        }
        let weak = cx.entity().downgrade();
        out.push(
            FluentSettingsCard::new("help-user-guide", DOCUMENT, tr("User guide"))
                .description(tr("Read the BetterRecall user guide on GitHub."))
                .action_glyph(OPEN_IN_NEW)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_link(links::USER_GUIDE, cx));
                })
                .into_any_element(),
        );
        out
    }

    fn render_section(&self, page: &'static WikiPage, ix: usize, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let section = &page.sections[ix];
        let weak = cx.entity().downgrade();
        v_flex()
            .id(("help-section", ix))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(px(6.0))
            .pt(px(if ix == 0 { 4.0 } else { 16.0 }))
            .when(ix > 0, |d| {
                d.child(
                    div()
                        .id(("help-heading", ix))
                        .role(gpui::Role::Heading)
                        .aria_level(3)
                        .aria_label(SharedString::from(section.heading.clone()))
                        .child(subtitle(section.heading.clone()).text_color(t.text_primary)),
                )
            })
            .child(
                div().w_full().min_w_0().text_color(t.text_primary).child(
                    TextView::markdown((page.id, ix), section.body.clone())
                        .style(docs_text_style(t))
                        .table_actions(table_scrollbar(t.control_strong_fill_default))
                        .selectable(true)
                        .on_link_click(move |url, _, window, cx| {
                            let _ = weak.update(cx, |this, cx| this.follow(url, window, cx));
                        }),
                ),
            )
            .into_any_element()
    }

    fn render_related(&self, page: &'static WikiPage, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let related: Vec<&'static WikiPage> = page.related.iter().filter_map(|id| wiki::page(id)).collect();
        (!related.is_empty()).then(|| {
            v_flex()
                .w_full()
                .flex_shrink_0()
                .pt(px(20.0))
                .gap(px(2.0))
                .child(body_strong(tr("See also")).text_color(t.text_primary))
                .child(h_flex().w_full().flex_wrap().ml(px(-12.0)).children(related.into_iter().enumerate().map(
                    |(i, p)| {
                        FluentHyperlinkButton::new(("help-related", i), p.title)
                            .on_click(cx.listener(move |this, _, window, cx| this.follow(p.id, window, cx)))
                    },
                )))
                .into_any_element()
        })
    }

    fn render_page(&self, page: &'static WikiPage, t: &FluentTheme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let back = match self.back.last() {
            Some(from) => trf("Back to {0}", &[&from.title]),
            None => tr("All pages of the user guide").to_string(),
        };
        let mut out = vec![
            v_flex()
                .w_full()
                .flex_shrink_0()
                .gap(px(4.0))
                .items_start()
                .child(
                    FluentButton::new("help-back")
                        .subtle()
                        .accessible_name(back.clone())
                        .content(
                            h_flex()
                                .gap(px(8.0))
                                .items_center()
                                .child(glyph_icon(BACK, 12.0).text_color(t.text_primary))
                                .child(body(back).text_color(t.text_primary)),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx))),
                )
                .child(
                    div()
                        .id("help-page-title")
                        .role(gpui::Role::Heading)
                        .aria_level(2)
                        .aria_label(page.title)
                        .pt(px(4.0))
                        .child(crate::fluent::typography::title(page.title).text_color(t.text_primary)),
                )
                .child(body(page.summary).text_color(t.text_secondary))
                .when(crate::i18n::current() != "en", |d| {
                    d.child(caption(tr("The user guide is in English only for now.")).text_color(t.text_secondary))
                })
                .into_any_element(),
        ];
        out.extend((0..page.sections.len()).map(|ix| self.render_section(page, ix, t, cx)));
        out.extend(self.render_related(page, t, cx));
        out
    }
}

impl Render for HelpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            self.query.update(cx, |i, cx| i.set_placeholder(tr("Search the user guide"), window, cx));
        }
        if let Some(section) = self.show_section.take() {
            self.scroll.scroll_to_top_of_item(section + 1);
        }
        let status = self.render_status(cx);
        let items = match self.open {
            Some(page) => self.render_page(page, &t, cx),
            None => self.render_list(&t, window, cx),
        };
        let reading = self.open.is_some();

        div()
            .id("help-scroll")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.focus.is_focused(window) && scroll_dialog(&this.scroll, &ev.keystroke.key) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .map(|d| {
                let last = items.len() - 1;
                d.children(items.into_iter().enumerate().map(|(i, item)| {
                    page_column()
                        .flex_shrink_0()
                        .pt(px(if i == 0 { crate::fluent::page::PAGE_PAD_TOP } else { 0.0 }))
                        .pb(px(if i == last { crate::fluent::page::PAGE_PAD_BOTTOM } else { 8.0 }))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .when(reading, |d| d.max_w(px(READING_WIDTH)))
                                .child(item),
                        )
                }))
            })
            .children(status.map(|bar| page_column().flex_shrink_0().pt(px(0.0)).child(bar)))
    }
}
