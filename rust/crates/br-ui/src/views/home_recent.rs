// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Top of Home: the search box, the recent searches and, when switched on, the latest captures.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui::{
    App, AppContext as _, Context, IntoElement, ObjectFit, ParentElement as _, Render, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{FluentButton, FluentHyperlinkButton, fluent_keycap};
use crate::fluent::icons::{HISTORY, INFO, SEARCH, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::tr;
use crate::mock::{AgentApi, CaptureItem};
use crate::views::home::NavigateFn;
use crate::views::templates::{
    LiveImage, ThumbnailCache, flush_retired_images_later, spawn_live_image_fetch,
};

pub const LATEST_KEY: &str = "ui.homeLatest";

const SEARCHES: usize = 4;
const TILES: usize = 6;
const TILE_MIN_W: f32 = 170.0;
const TILE_GAP: f32 = 10.0;
const LOOK_BACK_DAYS: i64 = 30;
const LOAD_ITEMS: usize = 24;
const RELOAD_AFTER: Duration = Duration::from_secs(15);

pub type SearchFn = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
pub type ShowCaptureFn = Rc<dyn Fn(String, DateTime<Utc>, &mut Window, &mut App)>;
pub type SwitchFn = Rc<dyn Fn(bool, &mut Window, &mut App)>;

pub struct HomeRecentCallbacks {
    pub on_search: SearchFn,
    pub on_show_capture: ShowCaptureFn,
    pub on_navigate: NavigateFn,
    pub on_switch_latest: SwitchFn,
}

pub struct HomeRecent {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    callbacks: HomeRecentCallbacks,
    width: f32,
    searches: Vec<String>,
    captures: Vec<CaptureItem>,
    thumbs: ThumbnailCache,
    seq: u64,
    rows: i64,
    loaded: Option<Instant>,
}

impl HomeRecent {
    pub fn new(agent: Arc<dyn AgentApi>, assets_dir: Option<PathBuf>, callbacks: HomeRecentCallbacks) -> Self {
        Self {
            agent,
            assets_dir,
            callbacks,
            width: 0.0,
            searches: Vec::new(),
            captures: Vec::new(),
            thumbs: ThumbnailCache::default(),
            seq: 0,
            rows: 0,
            loaded: None,
        }
    }

    pub fn set_width(&mut self, width: f32) {
        self.width = width;
    }

    pub fn drop_data(&mut self, cx: &mut Context<Self>) {
        self.seq = self.seq.wrapping_add(1);
        self.searches.clear();
        self.captures.clear();
        self.thumbs.clear();
        self.loaded = None;
        flush_retired_images_later(cx);
        cx.notify();
    }

    pub fn follow_status(&mut self, cx: &mut Context<Self>) {
        let st = self.agent.status();
        if st.locked {
            if self.loaded.is_some() {
                self.drop_data(cx);
            }
            return;
        }
        if self.loaded.is_none_or(|at| self.rows != st.store.rows && at.elapsed() >= RELOAD_AFTER) {
            self.reload(cx);
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let st = self.agent.status();
        if st.locked || !self.agent.has_status() {
            self.drop_data(cx);
            return;
        }
        self.seq = self.seq.wrapping_add(1);
        self.rows = st.store.rows;
        self.loaded = Some(Instant::now());
        let seq = self.seq;
        let agent = self.agent.clone();
        let latest = agent.settings().ui.home_latest;
        cx.spawn(async move |weak, cx| {
            let (searches, captures) = cx
                .background_spawn(async move {
                    let searches: Vec<String> =
                        agent.history().unwrap_or_default().into_iter().map(|h| h.q).take(SEARCHES).collect();
                    let now = agent.now();
                    let captures: Vec<CaptureItem> = if latest {
                        agent
                            .timeline(now - chrono::Duration::days(LOOK_BACK_DAYS), now, LOAD_ITEMS)
                            .unwrap_or_default()
                            .iter()
                            .map(|m| CaptureItem::from_meta(m, now))
                            .filter(CaptureItem::has_image)
                            .take(TILES)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (searches, captures)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.seq != seq || this.agent.status().locked {
                    return;
                }
                this.searches = searches;
                this.captures = captures;
                let keep: HashSet<String> = this.captures.iter().map(|c| ThumbnailCache::thumb_key(&c.id)).collect();
                if this.thumbs.release_thumbs_outside(&keep) {
                    flush_retired_images_later(cx);
                }
                this.fetch_thumbs(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn fetch_thumbs(&mut self, cx: &mut Context<Self>) {
        for id in self.captures.iter().map(|c| c.id.clone()).collect::<Vec<_>>() {
            spawn_live_image_fetch(&self.agent, &mut self.thumbs, LiveImage::Thumb, id, cx, |v| &mut v.thumbs);
        }
    }

    // PRIVACY: a reindex can cover private text in images that are already shown.
    pub fn on_pictures_changed(&mut self, cx: &mut Context<Self>) {
        self.thumbs.clear_live();
        flush_retired_images_later(cx);
        self.fetch_thumbs(cx);
        cx.notify();
    }

    fn render_search_box(&self, keys: &str, t: &FluentTheme) -> impl IntoElement {
        let on_search = self.callbacks.on_search.clone();
        let hint = tr("Search everything you have seen or heard");
        FluentButton::new("home-search")
            .accessible_name(hint)
            .size(px(self.width), px(48.0))
            .padding(px(0.0), px(12.0), px(0.0), px(14.0))
            .content(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(12.0))
                    .items_center()
                    .child(glyph_icon(SEARCH, 16.0).flex_shrink_0())
                    .child(
                        body(hint)
                            .text_size(px(16.0))
                            .text_color(t.text_secondary)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .when(!keys.is_empty() && self.width >= 480.0, |d| {
                        d.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(4.0))
                                .children(keys.split('+').map(|part| fluent_keycap(part.to_string(), t))),
                        )
                    }),
            )
            .on_click(move |_, window, cx| on_search(None, window, cx))
    }

    fn render_searches(&self, t: &FluentTheme) -> impl IntoElement {
        h_flex().w_full().flex_wrap().gap(px(8.0)).children(self.searches.iter().enumerate().map(|(i, q)| {
            let on_search = self.callbacks.on_search.clone();
            let query = q.clone();
            FluentButton::new(("home-recent-search", i))
                .accessible_name(q.clone())
                .content(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(glyph_icon(HISTORY, 14.0).flex_shrink_0().text_color(t.text_secondary))
                        .child(
                            body(q.clone())
                                .max_w(px(220.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        ),
                )
                .on_click(move |_, window, cx| on_search(Some(query.clone()), window, cx))
        }))
    }

    fn render_latest(&mut self, on: bool, t: &FluentTheme) -> impl IntoElement {
        let on_switch = self.callbacks.on_switch_latest.clone();
        let nav = self.callbacks.on_navigate.clone();
        let heading = h_flex()
            .w_full()
            .items_center()
            .gap(px(4.0))
            .child(body_strong(tr("Latest captures")).text_color(t.text_primary).flex_1().min_w_0())
            .child(
                FluentHyperlinkButton::new("home-latest-switch", if on { tr("Hide") } else { tr("Show") })
                    .on_click(move |_, window, cx| on_switch(!on, window, cx)),
            )
            .when(on, |d| {
                d.child(
                    FluentHyperlinkButton::new("home-open-timeline", tr("Open timeline"))
                        .on_click(move |_, window, cx| nav(Page::Timeline, None, window, cx)),
                )
            });
        let cols = (((self.width + TILE_GAP) / (TILE_MIN_W + TILE_GAP)) as usize).clamp(2, TILES);
        let tile_w = ((self.width - TILE_GAP * (cols - 1) as f32) / cols as f32).floor();
        let is_live = self.agent.is_live();
        let mut tiles = Vec::new();
        for (i, item) in self.captures.iter().take(cols).enumerate() {
            let today = item.ts.with_timezone(&chrono::Local).date_naive()
                == self.agent.now().with_timezone(&chrono::Local).date_naive();
            let thumb = self.thumbs.resolve_thumb_nonblocking(
                is_live,
                self.assets_dir.as_deref(),
                &item.id,
                &item.app,
                &item.title,
            );
            let show = self.callbacks.on_show_capture.clone();
            let (id, ts) = (item.id.clone(), item.ts);
            tiles.push(
                FluentButton::new(("home-latest", i))
                    .accessible_name(item.name_lines().replace('\n', ", "))
                    .size(px(tile_w), px(160.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(
                        v_flex()
                            .w_full()
                            .h_full()
                            .min_w_0()
                            .overflow_hidden()
                            .rounded(px(4.0))
                            .child(
                                div()
                                    .w_full()
                                    .h(px(108.0))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .bg(t.passive_fill(t.subtle_fill_secondary))
                                    .when_some(thumb, |d, src| {
                                        d.child(src.into_img_element(ObjectFit::Cover).size_full())
                                    }),
                            )
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .child(
                                        body_strong(item.display_title().to_string())
                                            .w_full()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis(),
                                    )
                                    .child(
                                        caption(item.subtitle(today))
                                            .w_full()
                                            .text_color(t.text_secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis(),
                                    ),
                            ),
                    )
                    .on_click(move |_, window, cx| show(id.clone(), ts, window, cx)),
            );
        }
        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(heading)
            .when(!tiles.is_empty(), |d| d.child(h_flex().w_full().gap(px(TILE_GAP)).children(tiles)))
    }
}

impl Render for HomeRecent {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let st = self.agent.status();
        let settings = self.agent.settings();
        let ready = self.agent.has_status() && !st.locked;
        let has_captures = st.store.rows > 0;
        v_flex()
            .w_full()
            .gap(px(12.0))
            .child(self.render_search_box(settings.hotkeys.get("search"), &t))
            .when(ready && !self.searches.is_empty(), |d| d.child(self.render_searches(&t)))
            .when(ready && !has_captures && st.capturing, |d| {
                d.child(
                    h_flex()
                        .w_full()
                        .gap(px(8.0))
                        .child(glyph_icon(INFO, 16.0).flex_shrink_0().text_color(t.accent_text_primary))
                        .child(
                            body(tr("BetterRecall has started. Work for a few minutes, then search for a word you saw."))
                                .text_color(t.text_secondary)
                                .flex_1()
                                .min_w_0(),
                        ),
                )
            })
            .when(ready && has_captures, |d| {
                let on = settings.ui.home_latest;
                d.child(self.render_latest(on, &t))
            })
    }
}
