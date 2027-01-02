// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! "What's new in BetterRecall": a window of its own with the notes of this release and up to 10 before (0.8.0).

use std::cell::RefCell;
use std::io::Cursor;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Div, FocusHandle, FontWeight, Global,
    HighlightStyle, InteractiveElement as _, InteractiveText, IntoElement,
    KeyDownEvent, ObjectFit, ParentElement as _, Render, RenderImage, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, StyledText, UnderlineStyle,
    Window, WindowBounds, WindowHandle, WindowsWindowBackground, combine_highlights, div, img,
    linear_color_stop, linear_gradient, px, size,
};
use gpui_component::{Root, TitleBar, h_flex, v_flex};
use image::{Frame, imageops::FilterType};
use smallvec::smallvec;

use br_core::release_notes::{CHANGELOG_URL, PER_GROUP};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentHyperlinkButton, dialog_error, keyboard_target, list_step};
use crate::fluent::icons::{CHECKLIST, LIGHTBULB, REPAIR, STAR, SWITCH, WARNING, glyph_icon};
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, caption, subtitle, title};
use crate::i18n::{self, tr, trf, trn};
use crate::mock::AgentApi;
use crate::views::onboarding::parse_version;
use crate::views::release_notes::{Banner, NewsText, Release, releases};
use crate::views::templates::{AtlasImage, SharedImage};
use crate::{motion, platform, theme};

pub const SEEN_KEY: &str = "ui.whatsNewSeen";
const TWO_PANES_FROM: f32 = 720.0;
const LIST_W: f32 = 200.0;
const COLUMN_MAX_W: f32 = 1000.0;
const COLUMN_MARGIN: f32 = 24.0;
const BANNER_RATIO: f32 = 0.186;
const SHOT_BANNER_RATIO: f32 = 0.295;
const SHOT_W: f32 = 0.64;
const SHOT_ASPECT: f32 = 760.0 / 1920.0;
const SHOT_FROM: f32 = 700.0;
const APP_ICON: &[u8] = include_bytes!("../../../../../assets/icons/app.png");
const PUBLISHER: Banner = Banner {
    dark: include_bytes!("../../assets/whats-new/celarvel-dark.png"),
    light: include_bytes!("../../assets/whats-new/celarvel-light.png"),
};
const BANNER_SINCE: (u32, u32) = (0, 7);
const BANNER_MIN_H: f32 = 164.0;

#[derive(Default)]
struct OpenGlobal(Option<WindowHandle<Root>>);

impl Global for OpenGlobal {}

pub fn due(seen: &str, onboarded: &str, current: &str) -> bool {
    let Some(now) = parse_version(current) else {
        return false;
    };
    if seen.is_empty() {
        return !onboarded.is_empty() && parse_version(onboarded).is_none_or(|v| v < now);
    }
    parse_version(seen).is_none_or(|v| v < now || (v == now && seen != current))
}

pub fn unseen<'a>(versions: impl Iterator<Item = &'a str>, seen: &str, onboarded: &str) -> usize {
    let last = if seen.is_empty() { onboarded } else { seen };
    let Some(last_seen) = parse_version(last) else {
        return 1;
    };
    versions.take_while(|v| *v != last && parse_version(v).is_some_and(|n| n >= last_seen)).count().max(1)
}

pub fn open(agent: Arc<dyn AgentApi>, cx: &mut App) {
    open_since(agent, None, cx);
}

pub fn open_since(agent: Arc<dyn AgentApi>, last_seen: Option<(String, String)>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<OpenGlobal>().and_then(|g| g.0)
        && handle.update(cx, |_, window, _| window.activate()).is_ok()
    {
        return;
    }
    let capturable = !agent.settings().security.exclude_own_windows;
    let (w, h) = platform::clamp_initial_size_on_cursor_monitor(960.0, 680.0, 420.0, 360.0);
    let mut opts = TitleBar::window_options();
    opts.display_id = platform::display_for_cursor(cx);
    opts.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(opts.display_id, size(px(w), px(h)), cx)));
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
        let view = cx.new(|cx| WhatsNewView::new(agent.clone(), last_seen, cx));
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

struct Smooth {
    png: &'static [u8],
    full_width: u32,
    sizes: RefCell<Vec<(u32, SharedImage)>>,
}

impl Smooth {
    fn new(png: &'static [u8]) -> Self {
        let full_width = image::ImageReader::new(Cursor::new(png))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .map_or(0, |(w, _)| w);
        Self { png, full_width, sizes: RefCell::default() }
    }

    fn at(&self, shown: f32) -> Option<Arc<RenderImage>> {
        let width = smooth_width(self.full_width, shown);
        let mut sizes = self.sizes.borrow_mut();
        if let Some((_, image)) = sizes.iter().find(|(w, _)| *w == width) {
            return Some(image.render_image());
        }
        let mut full = image::load_from_memory(self.png).ok()?.into_rgba8();
        for px in full.pixels_mut() {
            let [r, g, b, a] = px.0;
            let mul = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
            px.0 = [mul(b), mul(g), mul(r), a];
        }
        let height = (full.height() * width / full.width().max(1)).max(1);
        let mut small = image::imageops::resize(&full, width, height, FilterType::Triangle);
        for px in small.pixels_mut() {
            let a = u32::from(px.0[3]);
            for c in &mut px.0[..3] {
                *c = (u32::from(*c) * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
            }
        }
        let image = AtlasImage::new(Arc::new(RenderImage::new(smallvec![Frame::new(small)])));
        let shared = image.render_image();
        sizes.push((width, image));
        Some(shared)
    }
}

fn smooth_width(full: u32, shown: f32) -> u32 {
    let mut width = full;
    while width > 4 && (width * 3 / 4) as f32 >= shown {
        width = width * 3 / 4;
    }
    width
}

struct Themed {
    dark: Smooth,
    light: Smooth,
}

impl Themed {
    fn new(b: Banner) -> Self {
        Self { dark: Smooth::new(b.dark), light: Smooth::new(b.light) }
    }

    fn at(&self, dark: bool, shown: f32) -> Option<Arc<RenderImage>> {
        if dark { self.dark.at(shown) } else { self.light.at(shown) }
    }
}

struct WhatsNewView {
    releases: Vec<Release>,
    banners: Vec<Option<Themed>>,
    app_icon: Smooth,
    publisher: Themed,
    selected: usize,
    unseen: usize,
    no_shell: bool,
    error: Option<String>,
    list_focus: FocusHandle,
    scroll: ScrollHandle,
}

impl WhatsNewView {
    fn new(agent: Arc<dyn AgentApi>, last_seen: Option<(String, String)>, cx: &mut Context<Self>) -> Self {
        let releases = releases(agent.ui_exe_dir().as_deref(), env!("CARGO_PKG_VERSION"));
        let versions = releases.iter().map(|r| r.version.as_str());
        let unseen = last_seen.map_or(1, |(seen, onboarded)| unseen(versions, &seen, &onboarded));
        Self {
            app_icon: Smooth::new(APP_ICON),
            publisher: Themed::new(PUBLISHER),
            banners: releases.iter().map(|r| r.banner.map(Themed::new)).collect(),
            releases,
            selected: 0,
            unseen,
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

    fn shown(&self) -> std::ops::Range<usize> {
        let count = if self.selected == 0 { self.unseen } else { 1 };
        self.selected..(self.selected + count).min(self.releases.len())
    }

    // PRIVACY: BetterRecall fetches nothing here; the address goes to the user's browser after a click.
    fn open_full(&mut self, version: &str, cx: &mut Context<Self>) {
        self.open_link(&format!("{CHANGELOG_URL}{version}"), cx);
    }

    fn open_link(&mut self, url: &str, cx: &mut Context<Self>) {
        self.error = crate::links::open_url(url, self.no_shell)
            .err()
            .map(|e| trf("Could not open the changelog: {0}", &[&e]));
        cx.notify();
    }

    fn release_list(&self, two_panes: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let items = self.releases.iter().enumerate().map(|(i, r)| {
            let on = i == self.selected;
            let hover = t.fill(t.subtle_fill_secondary, t.text_primary);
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
                .text_color(t.text_primary)
                .when(on, |d| d.painted(hover))
                .hover(move |s| s.painted(hover))
                .relative()
                .when(on, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(10.0))
                            .w(px(3.0))
                            .h(px(16.0))
                            .rounded(px(2.0))
                            .bg(t.accent_fill_default),
                    )
                })
                .child(body(r.version.clone()).text_color(t.text_primary))
                .children(r.date.map(|d| caption(i18n::day_month_year(d)).text_color(t.text_secondary)))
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
            list.flex_col().w_full().flex_1().min_h_0().scroll_y().into_any_element()
        } else {
            list.w_full().flex_shrink_0().scroll_x().into_any_element()
        }
    }

    fn banner(&self, at: usize, r: &Release, width: f32, scale: f32, dark: bool) -> AnyElement {
        let (ink, line_color, from, to) = if dark {
            (gpui::rgb(0xffffff), gpui::rgba(0xffffff59), gpui::rgb(0x1f4a63), gpui::rgb(0x12121f))
        } else {
            (gpui::rgb(0x211c24), gpui::rgba(0x211c2459), gpui::rgb(0xe8f4fb), gpui::rgb(0xa3c4da))
        };
        let shot = self.banners.get(at).and_then(|b| b.as_ref()).filter(|_| width >= SHOT_FROM).and_then(|b| b.at(dark, width * SHOT_W * scale));
        let version = r.version.clone();
        let heading = tr("What's new in {0}");
        let (before, after) = heading.split_once("{0}").unwrap_or((heading, ""));
        let line = |text: &str| (!text.trim().is_empty()).then(|| title(text.trim().to_string()).text_size(px(26.0)).line_height(px(34.0)).text_color(ink));
        let ratio = if shot.is_some() { SHOT_BANNER_RATIO } else { BANNER_RATIO };
        let height = (width * ratio).max(BANNER_MIN_H);
        let size = if version.len() > 12 { 26.0 } else { 36.0 };
        let shot_w = width * SHOT_W;
        let left_w = if shot.is_some() { width - shot_w - COLUMN_MARGIN } else { width };
        div()
            .relative()
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded_t(px(8.0))
            .bg(linear_gradient(
                100.0,
                linear_color_stop(from, 0.0),
                linear_color_stop(to, 0.75),
            ))
            .when_some(shot, |d, shot| {
                d.child(
                    img(shot)
                        .absolute()
                        .left(px(left_w))
                        .top(px((height - shot_w * SHOT_ASPECT).round()))
                        .w(px(shot_w))
                        .h(px(shot_w * SHOT_ASPECT))
                        .rounded_t(px(10.0))
                        .object_fit(ObjectFit::Fill),
                )
            })
            .child(
                v_flex()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h_full()
                    .w(px(left_w))
                    .justify_center()
                    .px(px(COLUMN_MARGIN))
                    .children(line(before))
                    .child(title(version).text_size(px(size)).line_height(px(size + 8.0)).text_color(ink))
                    .children(line(after))
                    .child(
                        h_flex()
                            .mt(px(14.0))
                            .items_center()
                            .gap(px(12.0))
                            .children(self.app_icon.at(32.0 * scale).map(|i| img(i).size(px(32.0))))
                            .child(div().w(px(1.0)).h(px(22.0)).bg(line_color))
                            .children(self.publisher.at(dark, 104.0 * scale).map(|i| img(i).w(px(104.0)).h(px(21.0)))),
                    ),
            )
            .into_any_element()
    }

    fn release_page(&self, at: usize, r: &Release, width: f32, scale: f32, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let version = r.version.clone();
        let link = FluentHyperlinkButton::new("whats-new-full", tr("Full changelog"))
            .padding(px(2.0), px(4.0), px(2.0), px(4.0))
            .on_click(cx.listener(move |this, _, _, cx| this.open_full(&version, cx)));
        let mut page = v_flex()
            .w_full()
            .p(px(COLUMN_MARGIN))
            .gap(px(12.0))
            .child(title(trf("Release {0}", &[&r.version])).text_color(t.text_primary))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .when_some(r.date, |d, date| {
                        d.child(body(i18n::long_date(date)).text_color(t.text_primary))
                            .child(body("\u{2022}").text_color(t.text_primary))
                    })
                    .child(div().when(r.date.is_none(), |d| d.ml(px(-5.0))).child(link)),
            )
            .when(i18n::current() != "en", |d| {
                d.child(caption(tr("Release notes are in English only.")).text_color(t.text_secondary))
            })
            .children(self.error.as_ref().map(|e| dialog_error(e.clone(), t)))
            .when(!r.summary.text.is_empty(), |d| {
                d.child(section(STAR, tr("Highlights").to_string(), t).mt(px(12.0)))
                    .child(rich(("whats-new-summary", 0), &r.summary, t, cx))
            });
        for (group, g) in r.groups.iter().enumerate() {
            let more = g.items.len().saturating_sub(PER_GROUP);
            page = page.child(
                v_flex()
                    .w_full()
                    .mt(px(8.0))
                    .gap(px(6.0))
                    .child(section(section_icon(&g.name), g.name.clone(), t))
                    .children(g.items.iter().take(PER_GROUP).enumerate().map(|(i, text)| {
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(6.0))
                            .child(body("\u{2022}").text_color(t.text_primary))
                            .child(rich(("whats-new-text", group * PER_GROUP + i), text, t, cx).flex_1().min_w_0())
                    }))
                    .when(more > 0, |d| {
                        d.child(
                            caption(trn(more as i64, "{0} more in the complete changelog", "{0} more in the complete changelog"))
                                .text_color(t.text_secondary),
                        )
                    }),
            );
        }
        v_flex()
            .id(("whats-new-release-page", at))
            .w(px(width))
            .when(self.shown().len() == 1, |d| d.min_h_full())
            .flex_shrink_0()
            .rounded_t(px(8.0))
            .bg(t.card_bg_default)
            .when(has_banner(&r.version), |d| d.child(self.banner(at, r, width, scale, crate::theme::app_is_dark(cx))))
            .child(page)
            .into_any_element()
    }
}

fn has_banner(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= BANNER_SINCE
}

fn section_icon(name: &str) -> &'static str {
    match name.split([':', ' ']).next().unwrap_or("").to_lowercase().as_str() {
        "new" | "features" | "added" => LIGHTBULB,
        "changed" | "changes" | "improved" | "improvements" | "other" => SWITCH,
        "fixed" | "fixes" => REPAIR,
        "upgrade" | "important" | "before" | "known" => WARNING,
        _ => CHECKLIST,
    }
}

fn section(icon: &'static str, name: String, t: &FluentTheme) -> Div {
    h_flex()
        .items_center()
        .gap(px(10.0))
        .child(glyph_icon(icon, 18.0).text_color(t.accent_text_primary))
        .child(subtitle(name).text_color(t.text_primary))
}

fn rich(id: (&'static str, usize), text: &NewsText, t: &FluentTheme, cx: &mut Context<WhatsNewView>) -> Div {
    let strong = HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let link = HighlightStyle {
        color: Some(t.accent_text_primary),
        underline: Some(UnderlineStyle { thickness: px(1.0), ..Default::default() }),
        ..Default::default()
    };
    let highlights = combine_highlights(
        text.bold.iter().map(|r| (r.clone(), strong)),
        text.links.iter().map(|(r, _)| (r.clone(), link)),
    );
    let styled = StyledText::new(text.text.clone()).with_highlights(highlights);
    let line = body("").text_color(t.text_primary);
    if text.links.is_empty() {
        return line.child(styled);
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = text.links.iter().cloned().unzip();
    let view = cx.weak_entity();
    line.child(InteractiveText::new(id, styled).on_click(ranges, move |i, _, cx| {
        let _ = view.update(cx, |this, cx| this.open_link(&urls[i], cx));
    }))
}

fn column_width(viewport_w: f32) -> f32 {
    let room = if viewport_w >= TWO_PANES_FROM { viewport_w - LIST_W } else { viewport_w };
    (room - 2.0 * COLUMN_MARGIN).clamp(0.0, COLUMN_MAX_W)
}

impl Render for WhatsNewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width);
        let two_panes = viewport_w >= TWO_PANES_FROM;
        let width = column_width(viewport_w);
        let pages: Vec<_> = self
            .shown()
            .map(|i| self.release_page(i, &self.releases[i], width, window.scale_factor(), &t, cx))
            .collect();
        let list = self.release_list(two_panes, &t, cx);
        let content = v_flex()
            .id("whats-new-page")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .items_center()
            .scroll_y().page_line()
            .track_scroll(&self.scroll)
            .gap(px(COLUMN_MARGIN))
            .children(pages);
        let main = if two_panes {
            h_flex()
                .items_stretch()
                .child(v_flex().w(px(LIST_W)).flex_shrink_0().h_full().child(list))
                .child(content)
        } else {
            v_flex().child(list).child(content)
        };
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
            .child(main.flex_1().w_full().min_h_0())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_once_after_an_update_and_not_on_a_first_install() {
        let _why = br_testwhy::why!("0.8.0 What's new window: it opens once for each newer version, also when the version before did not know the setting; a first install has just finished the walkthrough of this version, so nothing opens");
        assert!(!due("", "0.8.0-beta", "0.8.0-beta"), "first install");
        assert!(!due("", "", "0.8.0-beta"), "the guide of a first install is not finished");
        assert!(due("", "0.4.6", "0.8.0-beta"), "update from a version without the setting");
        assert!(due("0.8.0-beta", "0.8.0-beta", "0.8.1-beta"));
        assert!(!due("0.8.1-beta", "0.8.0-beta", "0.8.1-beta"), "shown");
        assert!(due("0.8.0-beta", "0.8.0-beta", "0.8.0-beta.hotfix1"));
        assert!(!due("0.8.0-beta", "0.8.0-beta", "0.7.1-beta"), "an older version again");
    }
    #[test]
    fn every_version_since_the_last_look_is_shown() {
        let _why = br_testwhy::why!("0.8.0, verified 2026-12-28: updates are silent, so several can pass before the window opens; it shows all of them, not only the newest");
        let list = ["0.8.1-beta", "0.8.0-beta", "0.7.1-beta", "0.7.0-beta"];
        let count = |seen, onboarded| unseen(list.into_iter(), seen, onboarded);
        assert_eq!(3, count("0.7.0-beta", "0.6.0-beta"));
        assert_eq!(1, count("0.8.0-beta", ""));
        assert_eq!(2, count("", "0.7.1-beta"), "from the walkthrough when the window never opened");
        assert_eq!(4, count("0.6.1-beta", ""));
        assert_eq!(1, count("0.8.1-beta", ""), "opened by hand");
        assert_eq!(1, count("", ""));
    }
}
