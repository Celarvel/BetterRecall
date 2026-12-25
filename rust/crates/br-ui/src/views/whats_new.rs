// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! "What's new in BetterRecall": a window of its own with the notes of this release and up to 10 before (0.8.0).

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, FocusHandle, Global, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    WindowBounds, WindowHandle, WindowsWindowBackground, Window, div, px, size,
};
use gpui_component::{Root, TitleBar, h_flex, v_flex};

use crate::fluent::controls::{FluentButton, dialog_error, keyboard_target, list_step};
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{self, tr, trf, trn};
use crate::mock::AgentApi;
use crate::views::onboarding::parse_version;
use crate::views::release_notes::{Release, releases};
use crate::{motion, platform, theme};

pub const FULL_CHANGELOG_URL: &str = "https://celarvel.com/BetterRecall/Changelogs";
pub const SEEN_KEY: &str = "ui.whatsNewSeen";
const TWO_PANES_FROM: f32 = 720.0;
const PER_GROUP: usize = 6;

#[derive(Default)]
struct OpenGlobal(Option<WindowHandle<Root>>);

impl Global for OpenGlobal {}

pub fn due(seen: &str, onboarded: &str, current: &str) -> bool {
    let Some(now) = parse_version(current) else {
        return false;
    };
    if seen.is_empty() {
        return parse_version(onboarded).is_none_or(|v| v < now);
    }
    parse_version(seen).is_none_or(|v| v < now || (v == now && seen != current))
}

pub fn open(agent: Arc<dyn AgentApi>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<OpenGlobal>().and_then(|g| g.0)
        && handle.update(cx, |_, window, _| window.activate()).is_ok()
    {
        return;
    }
    let capturable = !agent.settings().security.exclude_own_windows;
    let (w, h) = platform::clamp_initial_size_on_cursor_monitor(960.0, 680.0, 420.0, 360.0);
    let mut opts = TitleBar::window_options();
    opts.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx)));
    opts.window_min_size = Some(size(px(420.0), px(360.0)));
    opts.windows_window_background = WindowsWindowBackground::MicaBackdrop;
    if let Some(ref mut tb) = opts.titlebar {
        tb.title = Some(tr("What's new in BetterRecall").to_string().into());
    }
    let res = cx.open_window(opts, |window, cx| {
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::apply_display_affinity(hwnd, capturable);
            platform::clamp_hwnd_to_work_area(hwnd);
            platform::sync_layout_size(window, cx);
        }
        motion::apply_to_window(window, cx);
        theme::follow_app_theme(window, cx);
        let view = cx.new(|cx| WhatsNewView::new(agent.clone(), cx));
        let focus = view.read(cx).list_focus.clone();
        window.focus(&focus, cx);
        window.on_window_should_close(cx, |_, cx| {
            cx.set_global(OpenGlobal(None));
            true
        });
        cx.new(|cx| Root::new(view, window, cx))
    });
    match res {
        Ok(handle) => cx.set_global(OpenGlobal(Some(handle))),
        Err(e) => br_core::Log::warn(&format!("what's new window: create failed | {e}")),
    }
}

pub fn apply_capturable(capturable: bool, cx: &mut App) {
    let Some(handle) = cx.try_global::<OpenGlobal>().and_then(|g| g.0) else {
        return;
    };
    let _ = handle.update(cx, |_, window, _| {
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::apply_display_affinity(hwnd, capturable);
        }
    });
}

struct WhatsNewView {
    releases: Vec<Release>,
    selected: usize,
    no_shell: bool,
    error: Option<String>,
    list_focus: FocusHandle,
    scroll: ScrollHandle,
}

impl WhatsNewView {
    fn new(agent: Arc<dyn AgentApi>, cx: &mut Context<Self>) -> Self {
        Self {
            releases: releases(agent.ui_exe_dir().as_deref(), env!("CARGO_PKG_VERSION")),
            selected: 0,
            no_shell: !agent.is_live(),
            error: None,
            list_focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
        }
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        if i != self.selected && i < self.releases.len() {
            self.selected = i;
            self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    // PRIVACY: BetterRecall fetches nothing here; the address goes to the user's browser after a click.
    fn open_full(&mut self, cx: &mut Context<Self>) {
        self.error = crate::links::open_url(FULL_CHANGELOG_URL, self.no_shell)
            .err()
            .map(|e| trf("Could not open the changelog: {0}", &[&e]));
        cx.notify();
    }

    fn release_list(&self, two_panes: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let items = self.releases.iter().enumerate().map(|(i, r)| {
            let on = i == self.selected;
            let hover = t.subtle_fill_secondary;
            v_flex()
                .id(("whats-new-release", i))
                .role(gpui::Role::ListBoxOption)
                .aria_label(r.version.to_string())
                .aria_selected(on)
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .when(on, |d| d.bg(t.subtle_fill_secondary))
                .hover(move |s| s.bg(hover))
                .when_some(r.date, |d, date| d.child(caption(i18n::month_year(date)).text_color(t.text_secondary)))
                .child(if on { body_strong(r.version.to_string()) } else { body(r.version.to_string()) }.text_color(t.text_primary))
                .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
        });
        let list = keyboard_target(
            div().id("whats-new-releases").flex().gap(px(2.0)).p(px(8.0)),
            &self.list_focus,
            gpui::Role::ListBox,
            tr("Releases"),
            t,
        )
        .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
            let key = match ev.keystroke.key.as_str() {
                "left" if !two_panes => "up",
                "right" if !two_panes => "down",
                k => k,
            };
            if !ev.keystroke.modifiers.modified()
                && let Some(i) = list_step(key, Some(this.selected), this.releases.len(), 5)
            {
                this.select(i, cx);
                cx.stop_propagation();
            }
        }))
        .children(items);
        if two_panes {
            list.flex_col().w(px(220.0)).flex_shrink_0().h_full().overflow_y_scroll().into_any_element()
        } else {
            list.w_full().flex_shrink_0().overflow_x_scroll().into_any_element()
        }
    }

    fn release_page(&self, r: &Release, t: &FluentTheme) -> AnyElement {
        let banner = v_flex()
            .w_full()
            .p(px(24.0))
            .gap(px(4.0))
            .rounded(px(8.0))
            .bg(t.accent_fill_default)
            .text_color(t.text_on_accent_primary)
            .child(title(trf("What's new in {0}", &[&r.version])));
        let mut page = v_flex()
            .w_full()
            .gap(px(12.0))
            .child(banner)
            .child(subtitle(r.title.clone()).text_color(t.text_primary))
            .when_some(r.date, |d, date| d.child(caption(i18n::long_date(date)).text_color(t.text_secondary)))
            .when(!r.summary.is_empty(), |d| d.child(body(r.summary.clone()).text_color(t.text_primary)));
        for g in &r.groups {
            let more = g.items.len().saturating_sub(PER_GROUP);
            page = page.child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .child(body_strong(g.name.clone()).text_color(t.text_primary))
                    .children(g.items.iter().take(PER_GROUP).map(|text| {
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(6.0))
                            .pl(px(8.0))
                            .child(body("\u{2022}").text_color(t.text_primary))
                            .child(body(text.clone()).text_color(t.text_primary).flex_1().min_w_0())
                    }))
                    .when(more > 0, |d| {
                        d.child(
                            caption(trn(more as i64, "{0} more in the complete changelog", "{0} more in the complete changelog"))
                                .pl(px(8.0))
                                .text_color(t.text_secondary),
                        )
                    }),
            );
        }
        page.into_any_element()
    }
}

impl Render for WhatsNewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let two_panes = f32::from(window.viewport_size().width) >= TWO_PANES_FROM;
        let page = self.releases.get(self.selected).map(|r| self.release_page(r, &t));
        let list = self.release_list(two_panes, &t, cx);
        let content = div()
            .id("whats-new-page")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .p(px(24.0))
            .children(page);
        let main = if two_panes { h_flex().items_stretch() } else { v_flex() };
        v_flex()
            .id("whats-new-root")
            .size_full()
            .font(i18n::ui_font())
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    cx.set_global(OpenGlobal(None));
                    window.remove_window();
                }
            }))
            .child(FluentTitleBar::new(tr("What's new in BetterRecall").to_string()))
            .child(main.flex_1().min_h_0().w_full().child(list).child(content))
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(12.0))
                    .px(px(24.0))
                    .py(px(12.0))
                    .bg(t.layer_fill_default)
                    .border_t_1()
                    .border_color(t.card_stroke_default)
                    .children(self.error.as_ref().map(|e| dialog_error(e.clone(), &t).flex_1().min_w_0()))
                    .child(
                        FluentButton::new("whats-new-full")
                            .label(tr("For complete changelog"))
                            .on_click(cx.listener(|this, _, _, cx| this.open_full(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_once_after_an_update_and_not_on_a_first_install() {
        let _why = br_testwhy::why!("0.8.0 What's new window: it opens once for each newer version, also when the version before did not know the setting; a first install has just finished the walkthrough of this version, so nothing opens");
        assert!(!due("", "0.8.0-beta", "0.8.0-beta"), "first install");
        assert!(due("", "0.4.6", "0.8.0-beta"), "update from a version without the setting");
        assert!(due("0.8.0-beta", "0.8.0-beta", "0.8.1-beta"));
        assert!(!due("0.8.1-beta", "0.8.0-beta", "0.8.1-beta"), "shown");
        assert!(due("0.8.0-beta", "0.8.0-beta", "0.8.0-beta.hotfix1"));
        assert!(!due("0.8.0-beta", "0.8.0-beta", "0.7.1-beta"), "an older version again");
    }
}
