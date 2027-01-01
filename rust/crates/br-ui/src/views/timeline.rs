// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `TimelinePage` port (`src/BetterRecall.UI/Views/TimelinePage.xaml(.cs)`):
//! Day picker toolbar, 24-hour activity histogram + slider + "Whole day" toggle,
//! CaptureTileTemplate grid, right-hand `DetailPane` with responsive breakpoints

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Datelike as _, Local, NaiveDate, TimeZone as _, Utc};
use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, FocusHandle, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ObjectFit, ParentElement as _, Point, Render, StatefulInteractiveElement as _,
    Styled as _, Window, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use crate::fluent::controls::{
    DropdownNav, FluentButton, FluentCalendarDatePicker, FluentDropdownButton, FluentInfoBar, FluentSlider,
    FluentToggleButton, InfoBarSeverity, MenuFlyoutEntry, measure_text_px, menu_action, render_calendar_popup,
    render_content_dialog, render_dropdown_popup, render_fluent_text_box, render_context_menu, render_menu_flyout,
};
use crate::views::timeline_filter::{
    ItemKey, TimelineFilter, TypeFilter, facet_options, filtered_count_text,
};
use gpui_component::input::{InputEvent, InputState};
use crate::fluent::icons::{
    CHEVRON_LEFT, CHEVRON_RIGHT, COPY, DELETE, DISMISS, GLOBE, SAVE_AS, glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentError, AgentErrorKind, CaptureItem, DescribePreview, PurgeScope, app_name,
    format_hour_label, format_int_commas, format_short_naive_date,
};
use crate::views::capture_actions::{
    CaptureHost, DeleteAsk, HostParts, confirm_delete, confirm_describe, copy_item, fetch_viewer_info,
    render_viewer, request_delete, request_describe, save_item, viewer_key_action,
};
use crate::views::detail_pane::{DetailCallbacks, DetailState, render_detail_pane};
use crate::views::templates::{
    CaptureImageSource, LiveImage, SharedImage, ThumbnailCache, flush_retired_images_later, render_capture_tile, spawn_live_image_fetch,
};
use crate::views::tile_window::{ScrollVelocity, TileWindows, row_items, scroll_to_row, tile_windows};
use crate::views::viewer::{
    ViewerKey, ViewerState, opens_viewer, viewer_key, viewer_step,
};

pub type TimelineNavigateCb = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;
pub type FullWindowCb = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type UnlockRequestCb = Rc<dyn Fn(&mut Window, &mut App)>;

const PAGE_ITEMS: usize = 5000;
const SEARCH_ITEMS: usize = 100;
const TYPING_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
const MAX_DAY_ITEMS: usize = 50_000;
const MAX_THUMB_FETCHES: usize = 12;
const TILE_H: f32 = 180.0;
const DETAIL_WIDE_BREAKPOINT: f32 = 900.0;
const DETAIL_OVERLAY_BREAKPOINT: f32 = 720.0;
const TILE_ROW_H: f32 = 184.0;
const HOUR_GAP: f32 = 2.0;
const TEXT_BOX_PAD: f32 = 26.0;

#[derive(Debug, Clone)]
struct CardMenuState {
    item: CaptureItem,
    anchor: Point<gpui::Pixels>,
    highlighted: usize,
    keyboard: bool,
}

#[derive(Debug, Clone)]
enum TimelineDialog {
    DeleteConfirm(DeleteAsk),
    DescribeConfirm {
        preview: DescribePreview,
        image: Option<SharedImage>,
    },
}

pub(crate) fn drop_removed(page: &mut Vec<CaptureItem>, removed: &[br_contracts::RemovedEvent]) {
    for e in removed {
        let matches = crate::agent::removed_match(e);
        page.retain(|i| !matches(&i.id, i.ts));
    }
}

pub(crate) fn append_page(items: &mut Vec<CaptureItem>, incoming: Vec<CaptureItem>) -> Vec<bool> {
    let Some(oldest) = items.last().map(|i| i.ts) else {
        let kept = vec![true; incoming.len()];
        items.extend(incoming);
        return kept;
    };
    let seen: std::collections::HashSet<String> = items
        .iter()
        .rev()
        .take_while(|i| i.ts <= oldest)
        .map(|i| i.id.clone())
        .collect();
    let kept: Vec<bool> = incoming.iter().map(|i| !(i.ts >= oldest && seen.contains(&i.id))).collect();
    items.extend(incoming.into_iter().zip(&kept).filter(|(_, keep)| **keep).map(|(i, _)| i));
    kept
}

fn day_on_enter(shown: NaiveDate, last_today: NaiveDate, today: NaiveDate) -> NaiveDate {
    if shown == last_today { today } else { shown }
}

fn first_valid_day_start(
    day: NaiveDate,
    resolve: impl Fn(chrono::NaiveDateTime) -> Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    br_contracts::first_valid_local(day.and_hms_opt(0, 0, 0)?, resolve)
}

const WAITING_REACH_SECS: i64 = 600;

fn waiting_may_be_from(period_end: DateTime<Utc>, now: DateTime<Utc>, wait_secs: Option<i64>) -> bool {
    wait_secs.is_none_or(|wait| (now - period_end).num_seconds() < wait.max(WAITING_REACH_SECS))
}

fn month_day_starts(year: i32, month: u32) -> Vec<DateTime<Utc>> {
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or_default();
    let days = first.num_days_in_month();
    first.iter_days().take(usize::from(days) + 1).map(|d| local_day_utc_bounds(d).0).collect()
}

pub(crate) fn local_day_utc_bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let resolve = |t: chrono::NaiveDateTime| {
        Local
            .from_local_datetime(&t)
            .earliest()
            .map(|d| d.with_timezone(&Utc))
    };
    let start = first_valid_day_start(day, resolve)
        .unwrap_or_else(|| day.and_time(chrono::NaiveTime::MIN).and_utc());
    let end = first_valid_day_start(day + chrono::Duration::days(1), resolve)
        .unwrap_or_else(|| start + chrono::Duration::days(1));
    (start, end)
}

pub struct TimelineView {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    thumbs: ThumbnailCache,
    on_navigate: TimelineNavigateCb,
    on_unlock: Option<UnlockRequestCb>,
    day: NaiveDate,
    last_today: NaiveDate,
    cal_open: bool,
    cal_year: i32,
    cal_month: u32,
    cal_counts: HashMap<(i32, u32), Rc<Vec<i64>>>,
    cal_seq: u64,
    all_items: Vec<CaptureItem>,
    item_keys: Vec<ItemKey>,
    loaded_bounds: Option<(DateTime<Utc>, DateTime<Utc>)>,
    visible: Vec<usize>,
    hour_counts: [usize; 24],
    selected_hour: Option<u32>,
    slider_hour: u32,
    selected_id: Option<String>,
    detail: DetailState,
    locked: bool,
    busy: bool,
    error_message: Option<String>,
    pending_count: i64,
    pending_wait: Option<i64>,
    truncated: bool,
    card_menu: Option<CardMenuState>,
    dialog: Option<TimelineDialog>,
    describe_seq: u64,
    last_grid_cols: usize,
    day_seq: u64,
    detail_seq: u64,
    grid_scroll: gpui::ScrollHandle,
    removed_while_loading: Vec<br_contracts::RemovedEvent>,
    save_picker_open: bool,
    save_result: Option<(InfoBarSeverity, String)>,
    pauses: Vec<br_contracts::PauseSpan>,
    focus_handle: FocusHandle,
    filter: TimelineFilter,
    filter_open: Option<FilterBox>,
    filter_hi: Option<usize>,
    filter_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<FilterBox, gpui::Bounds<gpui::Pixels>>>>,
    cal_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    filter_input: Option<(gpui::Entity<InputState>, gpui::Subscription)>,
    search: String,
    search_hint: &'static str,
    search_input: Option<(gpui::Entity<InputState>, gpui::Subscription)>,
    last_lang: &'static str,
    scroll_velocity: ScrollVelocity,
    grid_cols: usize,
    items_rev: u64,
    loading_more: bool,
    load_more_failed: bool,
    period_total: usize,
    facet_cache: std::cell::RefCell<std::collections::HashMap<FilterBox, FacetEntry>>,
    viewer: Option<ViewerState>,
    on_full_window: Option<FullWindowCb>,
}

type FacetKey = (u64, String, String, &'static str);
type FacetEntry = (FacetKey, Vec<(String, String)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FilterBox {
    Type,
    App,
    Site,
}

impl TimelineView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        assets_dir: Option<PathBuf>,
        on_navigate: TimelineNavigateCb,
        cx: &mut Context<Self>,
    ) -> Self {
        let today = agent.now().with_timezone(&Local).date_naive();
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            assets_dir,
            thumbs: ThumbnailCache::default(),
            on_navigate,
            on_unlock: None,
            day: today,
            last_today: today,
            cal_open: false,
            cal_year: today.year(),
            cal_month: today.month(),
            cal_counts: HashMap::new(),
            cal_seq: 0,
            all_items: Vec::new(),
            item_keys: Vec::new(),
            loaded_bounds: None,
            visible: Vec::new(),
            hour_counts: [0; 24],
            selected_hour: None,
            slider_hour: 0,
            selected_id: None,
            detail: DetailState::default(),
            locked: false,
            busy: false,
            error_message: None,
            pending_count: 0,
            pending_wait: None,
            filter: TimelineFilter::default(),
            filter_open: None,
            filter_hi: None,
            filter_bounds: Default::default(),
            cal_bounds: Default::default(),
            filter_input: None,
            search: String::new(),
            search_hint: "",
            search_input: None,
            last_lang: crate::i18n::current(),
            scroll_velocity: ScrollVelocity::default(),
            grid_cols: 3,
            items_rev: 0,
            loading_more: false,
            load_more_failed: false,
            period_total: 0,
            facet_cache: Default::default(),
            truncated: false,
            card_menu: None,
            dialog: None,
            describe_seq: 0,
            last_grid_cols: 3,
            pauses: Vec::new(),
            day_seq: 0,
            detail_seq: 0,
            grid_scroll: gpui::ScrollHandle::new(),
            removed_while_loading: Vec::new(),
            save_picker_open: false,
            save_result: None,
            focus_handle,
            viewer: None,
            on_full_window: None,
        };
        view.load_day(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn set_on_unlock(&mut self, cb: UnlockRequestCb) {
        self.on_unlock = Some(cb);
    }

    pub fn set_on_full_window(&mut self, cb: FullWindowCb) {
        self.on_full_window = Some(cb);
    }

    fn report_full_window(&self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = self.on_full_window.clone() {
            cb(on, window, cx);
        }
    }

    fn open_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked
            || self.viewer.is_some()
            || matches!(
                self.agent.connection_state(),
                AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
            )
        {
            return;
        }
        let Some(idx) = self.selected_index() else {
            return;
        };
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        let mut state = ViewerState::new(cx.focus_handle().tab_stop(true));
        state.last_index = idx;
        window.focus(&state.focus, cx);
        self.viewer = Some(state);
        fetch_viewer_info(self, cx);
        cx.notify();
    }

    fn clear_result(&mut self) {
        self.save_result = None;
        if let Some(v) = self.viewer.as_mut() {
            v.result = None;
        }
    }

    fn reconcile_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        if self.locked || v.close_requested || self.visible.is_empty() {
            self.close_viewer(window, cx);
            return;
        }
        if self.selected_id.is_none() {
            let last = v.last_index;
            match crate::views::viewer::next_after_removal(last, self.visible.len()) {
                Some(idx) => {
                    self.select_index(idx, cx);
                    if let Some(v) = self.viewer.as_mut() {
                        v.last_index = idx;
                    }
                    fetch_viewer_info(self, cx);
                }
                None => self.close_viewer(window, cx),
            }
        } else if let Some(idx) = self.selected_index()
            && let Some(v) = self.viewer.as_mut()
        {
            v.last_index = idx;
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let today = self.agent.now().with_timezone(&Local).date_naive();
        let day = day_on_enter(self.day, self.last_today, today);
        self.last_today = today;
        if day != self.day {
            self.day = day;
            self.cal_year = day.year();
            self.cal_month = day.month();
            self.selected_hour = None;
        }
        self.reload_day(cx);
    }

    fn reload_day(&mut self, cx: &mut Context<Self>) {
        self.close_dialog();
        self.thumbs.clear_live();
        flush_retired_images_later(cx);
        self.load_day(cx);
        cx.notify();
    }

    pub fn on_pictures_changed(&mut self, cx: &mut Context<Self>) {
        self.thumbs.clear_live();
        flush_retired_images_later(cx);
        cx.notify();
    }

    fn close_dialog(&mut self) {
        if let Some(TimelineDialog::DescribeConfirm { preview, .. }) = self.dialog.take() {
            self.agent.describe_cancel(&preview.token);
        }
    }

    pub fn drop_data(&mut self, cx: &mut Context<Self>) {
        self.close_dialog();
        self.describe_seq = self.describe_seq.wrapping_add(1);
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        self.drop_day_counts();
        self.day_seq = self.day_seq.wrapping_add(1);
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.busy = false;
        self.loading_more = false;
        self.load_more_failed = false;
        self.truncated = false;
        self.clear_items();
        self.selected_id = None;
        self.detail.clear();
        self.error_message = None;
        self.save_result = None;
        self.viewer = None;
        self.thumbs.clear();
        flush_retired_images_later(cx);
        cx.notify();
    }

    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.drop_data(cx);
    }

    // PRIVACY: drop cached timeline items, detail, and thumbnails on lock so locked history cannot remain visible.
    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_data(cx);
        self.search.clear();
        self.filter = TimelineFilter::default();
        self.filter_open = None;
        for input in [&self.filter_input, &self.search_input].into_iter().flatten() {
            input.0.update(cx, |i, cx| i.set_value("", window, cx));
        }
        self.locked = true;
    }

    // PRIVACY: evict purged captures and cached thumbnails from memory as soon as the agent reports a removal.
    pub fn on_removed(&mut self, ev: &br_contracts::RemovedEvent, cx: &mut Context<Self>) {
        self.detail.forget_removed(ev);
        self.drop_day_counts();
        self.load_day_counts_soon(cx);
        if matches!(&self.dialog, Some(TimelineDialog::DescribeConfirm { preview, .. }) if crate::agent::removal_may_hold(ev, &preview.capture_id))
        {
            self.close_dialog();
            flush_retired_images_later(cx);
        }
        if ev.truncated {
            if let Some(v) = self.viewer.as_mut() {
                v.close_requested = true;
            }
            self.reload_day(cx);
            return;
        }
        if self.busy || self.loading_more {
            self.removed_while_loading.push(ev.clone());
        }
        let matches = crate::agent::removed_match(ev);
        for id in &ev.ids {
            self.thumbs.invalidate_capture(id);
        }
        flush_retired_images_later(cx);
        if self.detail.item.as_ref().is_some_and(|d| matches(&d.id, d.ts)) {
            self.selected_id = None;
        }
        if self
            .detail
            .item
            .as_ref()
            .is_some_and(|d| matches(&d.id, d.ts))
        {
            self.detail.clear();
        }
        if self.card_menu.as_ref().is_some_and(|m| matches(&m.item.id, m.item.ts)) {
            self.card_menu = None;
        }
        let mut kept = self.all_items.iter().map(|it| !matches(&it.id, it.ts)).collect::<Vec<_>>().into_iter();
        self.item_keys.retain(|_| kept.next().unwrap_or(false));
        self.all_items.retain(|it| !matches(&it.id, it.ts));
        self.items_rev = self.items_rev.wrapping_add(1);
        self.apply_hour_filter(false, cx);
        cx.notify();
    }

    fn schedule_thumb_fetch(&mut self, id: String, cx: &mut Context<Self>) {
        spawn_live_image_fetch(
            &self.agent,
            &mut self.thumbs,
            LiveImage::Thumb,
            id,
            cx,
            |v| &mut v.thumbs,
        );
    }

    fn schedule_keyframe_fetch(&mut self, id: String, cx: &mut Context<Self>) {
        spawn_live_image_fetch(
            &self.agent,
            &mut self.thumbs,
            LiveImage::Keyframe,
            id,
            cx,
            |v| &mut v.thumbs,
        );
    }

    fn set_day(&mut self, day: NaiveDate, cx: &mut Context<Self>) {
        let today = self.agent.now().with_timezone(&Local).date_naive();
        if day > today {
            return;
        }
        self.day = day;
        self.search.clear();
        self.last_today = today;
        self.cal_year = day.year();
        self.cal_month = day.month();
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        self.selected_hour = None;
        self.selected_id = None;
        self.detail.clear();
        self.grid_scroll.set_offset(point(px(0.0), px(0.0)));
        self.scroll_velocity.reset();
        self.clear_items();
        self.pauses.clear();
        self.load_day(cx);
        cx.notify();
    }

    pub fn toggle_calendar(&mut self, cx: &mut Context<Self>) {
        self.cal_open = !self.cal_open;
        self.cal_year = self.day.year();
        self.cal_month = self.day.month();
        self.drop_day_counts();
        self.load_day_counts(cx);
    }

    fn drop_day_counts(&mut self) {
        self.cal_counts.clear();
        self.cal_seq = self.cal_seq.wrapping_add(1);
    }

    fn load_day_counts_soon(&mut self, cx: &mut Context<Self>) {
        if !self.cal_open {
            return;
        }
        let seq = self.cal_seq;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let _ = weak.update(cx, |this, cx| {
                if seq == this.cal_seq {
                    this.load_day_counts(cx);
                }
            });
        })
        .detach();
    }

    fn load_day_counts(&mut self, cx: &mut Context<Self>) {
        let month = (self.cal_year, self.cal_month);
        if !self.cal_open || self.locked || self.agent.status().locked || self.cal_counts.contains_key(&month) {
            return;
        }
        let starts = month_day_starts(month.0, month.1);
        let (seq, agent) = (self.cal_seq, self.agent.clone());
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.timeline_days(&starts) }).await;
            let _ = weak.update(cx, |this, cx| {
                if seq != this.cal_seq || this.locked {
                    return;
                }
                match res {
                    Ok(counts) => {
                        this.cal_counts.insert(month, Rc::new(counts));
                        cx.notify();
                    }
                    Err(e) => br_core::Log::warn(&format!("timeline calendar: no counts | {}", e.message)),
                }
            });
        })
        .detach();
    }

    fn load_day(&mut self, cx: &mut Context<Self>) {
        self.day_seq = self.day_seq.wrapping_add(1);
        self.removed_while_loading.clear();
        let seq = self.day_seq;
        self.error_message = None;
        self.card_menu = None;
        let st = self.agent.status();
        self.pending_count = i64::from(st.queue.pending);
        self.pending_wait = st.index_queue.as_ref().and_then(|q| q.wait_secs);
        if st.locked {
            self.busy = false;
            self.locked = true;
            self.clear_items();
            self.pauses.clear();
            self.selected_id = None;
            self.detail.clear();
            return;
        }
        self.locked = false;
        self.busy = true;
        self.loading_more = false;
        self.load_more_failed = false;
        self.truncated = false;

        if !self.search.is_empty() {
            self.load_search(cx);
            return;
        }
        let (from, to) = local_day_utc_bounds(self.day);
        self.loaded_bounds = Some((from, to));
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let mut page_to = to;
            let mut first = true;
            loop {
                let a = agent.clone();
                let with_pauses = first;
                let (res, pauses) = cx
                    .background_spawn(async move {
                        let items = a.timeline(from, page_to, PAGE_ITEMS).map(|metas| {
                            let now = a.now();
                            let page: Vec<CaptureItem> =
                                metas.iter().map(|m| CaptureItem::from_meta(m, now)).collect();
                            let keys: Vec<ItemKey> = page.iter().map(ItemKey::of).collect();
                            (page, keys)
                        });
                        let pauses = if with_pauses {
                            a.pauses(from, to).unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        (items, pauses)
                    })
                    .await;
                let next = weak
                    .update(cx, |this, cx| {
                        if seq != this.day_seq {
                            return None;
                        }
                        let next = this.take_page(res, pauses, first, page_to, cx);
                        cx.notify();
                        next
                    })
                    .ok()
                    .flatten();
                match next {
                    Some(t) => {
                        page_to = t;
                        first = false;
                    }
                    None => break,
                }
            }
        })
        .detach();
    }

    fn load_search(&mut self, cx: &mut Context<Self>) {
        self.loaded_bounds = None;
        let seq = self.day_seq;
        let agent = self.agent.clone();
        let query = crate::mock::SearchQuery {
            q: self.search.clone(),
            limit: SEARCH_ITEMS,
            from: None,
            to: None,
            app: None,
            site: None,
            kinds: None,
            mode: crate::mock::SearchMode::Hybrid,
        };
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent.search(&query).map(|r| {
                        let now = agent.now();
                        let page: Vec<CaptureItem> =
                            r.results.iter().map(|h| CaptureItem::from_hit(h, &query.q, now)).collect();
                        let keys: Vec<ItemKey> = page.iter().map(ItemKey::of).collect();
                        (page, keys)
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if seq == this.day_seq {
                    let _ = this.take_page(res, Vec::new(), true, Utc::now(), cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_search(&mut self, text: String, cx: &mut Context<Self>) {
        if text == self.search {
            return;
        }
        self.search = text;
        self.selected_hour = None;
        self.selected_id = None;
        self.detail.clear();
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        self.grid_scroll.set_offset(point(px(0.0), px(0.0)));
        self.scroll_velocity.reset();
        self.clear_items();
        self.pauses.clear();
        self.busy = !self.locked;
        self.day_seq = self.day_seq.wrapping_add(1);
        let seq = self.day_seq;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = weak.update(cx, |this, cx| {
                if seq == this.day_seq {
                    this.load_day(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn search_box(&mut self, room: f32, window: &mut Window, cx: &mut Context<Self>) -> gpui::Entity<InputState> {
        let hint = crate::views::edition::search_hint(&self.agent.settings());
        let hint = if measure_text_px(&hint.into(), FontWeight::NORMAL, window) + TEXT_BOX_PAD > room { tr("Search") } else { hint };
        if self.search_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            let sub = cx.subscribe_in(&input, window, |this, state, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = state.read(cx).value().trim().to_string();
                    this.set_search(text, cx);
                }
            });
            self.search_input = Some((input, sub));
            self.search_hint = hint;
        }
        let input = self.search_input.as_ref().expect("search box").0.clone();
        if self.search_hint != hint {
            self.search_hint = hint;
            input.update(cx, |st, cx| st.set_placeholder(hint, window, cx));
        }
        if self.search.is_empty() && !input.read(cx).value().trim().is_empty() {
            input.update(cx, |st, cx| st.set_value("", window, cx));
        }
        input
    }

    fn take_page(
        &mut self,
        res: Result<(Vec<CaptureItem>, Vec<ItemKey>), AgentError>,
        pauses: Vec<br_contracts::PauseSpan>,
        first: bool,
        page_to: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> Option<DateTime<Utc>> {
        if first {
            self.busy = false;
            self.pauses = pauses;
        }
        match res {
            Ok((mut page, mut keys)) => {
                let full = page.len() >= PAGE_ITEMS;
                let next_to = page.last().map(|i| i.ts + chrono::Duration::milliseconds(1));
                if !self.removed_while_loading.is_empty() {
                    drop_removed(&mut page, &self.removed_while_loading);
                    keys = page.iter().map(ItemKey::of).collect();
                }
                if first {
                    self.all_items = page;
                    self.item_keys = keys;
                } else {
                    let kept = append_page(&mut self.all_items, page);
                    self.item_keys.extend(keys.into_iter().zip(kept).filter_map(|(k, keep)| keep.then_some(k)));
                }
                self.items_rev = self.items_rev.wrapping_add(1);
                let more = full
                    && self.all_items.len() < MAX_DAY_ITEMS
                    && next_to.is_some_and(|t| t < page_to);
                self.truncated = full && !more;
                self.loading_more = more;
                self.load_more_failed = false;
                if first {
                    self.apply_hour_filter(true, cx);
                } else {
                    self.refresh_visible();
                }
                if more { next_to } else { None }
            }
            Err(err) => {
                self.loading_more = false;
                if !first {
                    self.load_more_failed = true;
                    return None;
                }
                if err.kind == AgentErrorKind::Locked {
                    self.locked = true;
                } else {
                    self.error_message = Some(err.message);
                }
                self.clear_items();
                self.selected_id = None;
                self.detail.clear();
                None
            }
        }
    }

    fn clear_items(&mut self) {
        self.all_items = Vec::new();
        self.item_keys = Vec::new();
        self.visible = Vec::new();
        self.items_rev = self.items_rev.wrapping_add(1);
        self.period_total = 0;
        self.hour_counts = [0; 24];
    }

    fn scan_items(&mut self) {
        let scan = self.filter.scan(&self.all_items, &self.item_keys, self.selected_hour);
        self.visible = scan.visible;
        self.hour_counts = scan.hour_counts;
        self.period_total = scan.period_total;
    }

    fn shown(&self, idx: usize) -> Option<&CaptureItem> {
        self.visible.get(idx).and_then(|&i| self.all_items.get(i))
    }

    fn shown_items(&self) -> impl Iterator<Item = &CaptureItem> {
        self.visible.iter().filter_map(|&i| self.all_items.get(i))
    }

    fn refresh_visible(&mut self) {
        self.scan_items();
        if let Some(ref sel) = self.selected_id
            && !self.shown_items().any(|i| &i.id == sel)
        {
            self.selected_id = None;
            self.detail.clear();
        }
    }

    fn pause_marker(&self) -> Option<String> {
        if self.locked {
            return None;
        }
        pause_marker_text(&self.pauses, self.day, self.selected_hour)
    }

    fn apply_hour_filter(&mut self, reload: bool, cx: &mut Context<Self>) {
        self.scan_items();
        if let Some(ref sel_id) = self.selected_id.clone() {
            let item = self.shown_items().find(|i| &i.id == sel_id).cloned();
            if let Some(item) = item {
                if reload || self.detail.item.as_ref().is_none_or(|d| d.id != item.id) {
                    self.load_detail_for(item, cx);
                }
            } else {
                self.selected_id = None;
                self.detail.clear();
            }
        }
    }

    fn select_hour(&mut self, hour: Option<u32>, cx: &mut Context<Self>) {
        self.selected_hour = hour;
        if let Some(h) = hour {
            self.slider_hour = h.min(23);
        }
        self.card_menu = None;
        self.apply_hour_filter(false, cx);
        cx.notify();
    }

    fn select_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.shown(idx).cloned() {
            self.selected_id = Some(item.id.clone());
            self.load_detail_for(item, cx);
            self.card_menu = None;
            cx.notify();
        }
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected_id = None;
        self.detail.clear();
        self.card_menu = None;
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let id = self.selected_id.as_deref()?;
        self.shown_items().position(|i| i.id == id)
    }

    fn load_detail_for(&mut self, item: CaptureItem, cx: &mut Context<Self>) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        let seq = self.detail_seq;
        if self.agent.is_live() && item.has_image() {
            self.schedule_keyframe_fetch(item.id.clone(), cx);
        }
        let id = item.id.clone();
        self.detail.set_item(Some(item), String::new(), None);
        self.detail.is_busy = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.get_capture(&id) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if seq != this.detail_seq {
                    return;
                }
                this.detail.is_busy = false;
                match res {
                    Ok(detail) => {
                        this.detail.set_text(detail.text);
                        this.detail.set_places(&detail.places);
                        this.detail.fg_app = detail.fg_app;
                        this.detail.error_message = None;
                    }
                    Err(err) => {
                        this.detail.set_text(String::new());
                        this.detail.error_message = Some(err.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_card_menu(
        &mut self,
        idx: usize,
        anchor: Point<gpui::Pixels>,
        keyboard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.shown(idx).cloned() else {
            return;
        };
        self.cal_open = false;
        self.select_index(idx, cx);
        self.card_menu = Some(CardMenuState {
            item,
            anchor,
            highlighted: 0,
            keyboard,
        });
        cx.notify();
    }

    fn card_menu_item_count(item: &CaptureItem) -> usize {
        let mut n = 1;
        if item.has_image() {
            n += 1;
        }
        n += 1;
        if !item.app.is_empty() {
            n += 1;
        }
        if item.has_site() {
            n += 1;
        }
        n
    }

    fn trigger_card_menu_action(&mut self, item: CaptureItem, action_idx: usize, cx: &mut Context<Self>) {
        let mut cursor = 0usize;
        if action_idx == cursor {
            self.card_menu = None;
            copy_item(self, &item, cx);
            cx.notify();
            return;
        }
        cursor += 1;
        if item.has_image() {
            if action_idx == cursor {
                self.card_menu = None;
                save_item(self, &item, cx);
                cx.notify();
                return;
            }
            cursor += 1;
        }
        if action_idx == cursor {
            request_delete(self, DeleteAsk::one(&item), cx);
            return;
        }
        cursor += 1;
        if !item.app.is_empty() {
            if action_idx == cursor {
                request_delete(self, DeleteAsk::app(&item), cx);
                return;
            }
            cursor += 1;
        }
        if item.has_site() && action_idx == cursor {
            request_delete(self, DeleteAsk::site(&item), cx);
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.apply_hour_filter(false, cx);
        cx.notify();
    }

    fn type_choices(&self) -> Vec<TypeFilter> {
        let s = self.agent.settings();
        TypeFilter::offered(self.filter.kind, &self.all_items, |f| crate::views::edition::is_on(f, &s))
    }

    fn filter_choices(&self, which: FilterBox) -> Vec<(String, String)> {
        match which {
            FilterBox::Type => self
                .type_choices()
                .into_iter()
                .map(|k| (k.label().to_string(), String::new()))
                .collect(),
            FilterBox::App | FilterBox::Site => {
                let key: FacetKey = (
                    self.items_rev,
                    self.filter.app.clone(),
                    self.filter.site.clone(),
                    crate::i18n::current(),
                );
                if let Some((k, v)) = self.facet_cache.borrow().get(&which)
                    && *k == key
                {
                    return v.clone();
                }
                let v = if which == FilterBox::App {
                    facet_options(
                        &self.all_items,
                        |i| i.app.as_str(),
                        tr("All apps"),
                        &self.filter.app,
                        |a| br_contracts::app_names::label(a).to_string(),
                    )
                } else {
                    facet_options(
                        &self.all_items,
                        |i| i.site.as_str(),
                        tr("All websites"),
                        &self.filter.site,
                        |s| s.to_string(),
                    )
                };
                self.facet_cache.borrow_mut().insert(which, (key, v.clone()));
                v
            }
        }
    }

    fn filter_selected(&self, which: FilterBox, choices: &[(String, String)]) -> usize {
        match which {
            FilterBox::Type => self
                .type_choices()
                .into_iter()
                .position(|k| k == self.filter.kind)
                .unwrap_or(0),
            FilterBox::App => choices
                .iter()
                .position(|(_, v)| v.eq_ignore_ascii_case(&self.filter.app))
                .unwrap_or(0),
            FilterBox::Site => choices
                .iter()
                .position(|(_, v)| v.eq_ignore_ascii_case(&self.filter.site))
                .unwrap_or(0),
        }
    }

    fn select_filter(&mut self, which: FilterBox, idx: usize, cx: &mut Context<Self>) {
        let choices = self.filter_choices(which);
        let value = choices.get(idx).map(|(_, v)| v.clone()).unwrap_or_default();
        match which {
            FilterBox::Type => {
                self.filter.kind = self.type_choices().get(idx).copied().unwrap_or_default();
            }
            FilterBox::App => self.filter.app = value,
            FilterBox::Site => self.filter.site = value,
        }
        self.filter_open = None;
        self.refilter(cx);
    }

    fn filter_nav(&mut self, which: FilterBox, nav: DropdownNav, cx: &mut Context<Self>) {
        let open = self.filter_open == Some(which);
        match nav {
            DropdownNav::Open(hi) => {
                self.filter_open = Some(which);
                self.filter_hi = hi;
                self.cal_open = false;
                self.card_menu = None;
            }
            DropdownNav::Move(i) if open => self.filter_hi = Some(i),
            DropdownNav::Pick(i) => {
                self.select_filter(which, i, cx);
                return;
            }
            DropdownNav::Close if open => self.filter_open = None,
            _ => return,
        }
        cx.notify();
    }

    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = TimelineFilter::default();
        self.filter_open = None;
        if let Some((input, _)) = &self.filter_input {
            input.update(cx, |st, cx| st.set_value("", window, cx));
        }
        self.refilter(cx);
    }

    fn render_filter_row(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.filter_input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("Filter by title, app or website"))
            });
            let sub = cx.subscribe_in(&input, window, |this, state, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = state.read(cx).value().to_string();
                    if text != this.filter.text {
                        this.filter.text = text;
                        this.refilter(cx);
                    }
                }
            });
            self.filter_input = Some((input, sub));
            self.last_lang = crate::i18n::current();
        }
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            if let Some((input, _)) = &self.filter_input {
                input.update(cx, |st, cx| {
                    st.set_placeholder(tr("Filter by title, app or website"), window, cx)
                });
            }
        }
        let input = self.filter_input.as_ref().map(|(i, _)| i.clone());
        let combo = |this: &Self, which: FilterBox, id: &'static str, min_w: f32, cx: &mut Context<Self>| {
            let choices = this.filter_choices(which);
            let sel = this.filter_selected(which, &choices);
            let label = choices.get(sel).map(|(l, _)| l.clone()).unwrap_or_default();
            let bounds = this.filter_bounds.clone();
            div()
                .relative()
                .child(
                    FluentDropdownButton::new(id, label)
                        .min_w(px(min_w))
                        .max_w(px(240.0))
                        .disabled(which != FilterBox::Type && choices.len() <= 1)
                        .open(this.filter_open == Some(which))
                        .keyboard(
                            choices.len(),
                            Some(sel),
                            this.filter_hi.filter(|_| this.filter_open == Some(which)),
                            cx.listener(move |this, nav: &DropdownNav, _, cx| this.filter_nav(which, *nav, cx)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.filter_open = if this.filter_open == Some(which) {
                                None
                            } else {
                                Some(which)
                            };
                            this.filter_hi = None;
                            this.cal_open = false;
                            this.card_menu = None;
                            cx.notify();
                        })),
                )
                .child(
                    gpui::canvas(
                        move |b, _, _| {
                            bounds.borrow_mut().insert(which, b);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
        };
        let active = self.filter.is_active();
        let text_secondary = FluentTheme::of(cx).text_secondary;
        h_flex()
            .w_full()
            .pr(px(24.0))
            .pt(px(8.0))
            .gap(px(8.0))
            .items_center()
            .flex_wrap()
            .child(combo(self, FilterBox::Type, "timeline-filter-type", 130.0, cx))
            .child(combo(self, FilterBox::App, "timeline-filter-app", 150.0, cx))
            .child(combo(self, FilterBox::Site, "timeline-filter-site", 150.0, cx))
            .when_some(input, |d, input| {
                d.child(
                    div()
                        .flex_basis(px(200.0))
                        .flex_grow_1()
                        .max_w(px(240.0))
                        .child(render_fluent_text_box("timeline-filter-text", &input, false, false, Some(200.0), window, cx)),
                )
            })
            .when(active, |d| {
                d.child(
                    FluentButton::new("timeline-filter-clear")
                        .label(tr("Clear filters"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_filters(window, cx);
                        })),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(230.0))
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        body(self.message_text())
                            .text_color(text_secondary)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .line_clamp(3)
                            .text_ellipsis(),
                    )
                    .when(self.search.is_empty(), |d| {
                        let weak = cx.entity().downgrade();
                        d.child(
                            FluentToggleButton::new("timeline-all-day", self.selected_hour.is_none())
                                .label(tr("Whole day"))
                                .on_toggle(move |checked, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        let hour = (!checked).then_some(this.slider_hour);
                                        this.select_hour(hour, cx);
                                    });
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_filter_popup(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let which = self.filter_open?;
        let choices = self.filter_choices(which);
        let labels: Vec<gpui::SharedString> =
            choices.iter().map(|(l, _)| gpui::SharedString::from(l.clone())).collect();
        let sel = self.filter_selected(which, &choices);
        let anchor = self.filter_bounds.borrow().get(&which).copied();
        let entity = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "timeline-filter-popup",
            &labels,
            sel,
            self.filter_hi,
            anchor.map(|b| f32::from(b.size.width)).unwrap_or(160.0),
            t,
            move |idx, _window, cx| {
                let _ = entity.update(cx, |this, cx| this.select_filter(which, idx, cx));
            },
        );
        Some(crate::fluent::controls::render_popup_layer(
            "timeline-filter-backdrop",
            anchor,
            crate::fluent::controls::below_anchor(anchor, 4.0, popup),
            cx.listener(|this, _, _, cx| {
                this.filter_open = None;
                cx.notify();
            }),
        ))
    }

    fn message_text(&self) -> String {
        if let Some(ref err) = self.error_message {
            return err.clone();
        }
        if self.filter.is_active() && !self.all_items.is_empty() {
            let text = filtered_count_text(self.visible.len(), self.period_total);
            return match self.selected_hour {
                Some(h) => format!("{text} · {}", format_hour_label(h)),
                None => text,
            };
        }
        let count = self.visible.len();
        if count == 0 && self.busy {
            return String::new();
        }
        if !self.search.is_empty() {
            return match count {
                0 => tr("No results found").to_string(),
                n => crate::i18n::trn(n as i64, "1 result", "{0} results"),
            };
        }
        if count == 0 {
            let (day_start, day_end) = local_day_utc_bounds(self.day);
            let end = self.selected_hour.map_or(day_end, |h| day_start + chrono::Duration::hours(i64::from(h) + 1));
            if self.pending_count > 0 && waiting_may_be_from(end, self.agent.now(), self.pending_wait) {
                trf(
                    "Nothing indexed in this period yet. {0} captures are waiting to be indexed.",
                    &[&format_int_commas(self.pending_count)],
                )
            } else {
                tr("Nothing captured in this period.").to_string()
            }
        } else {
            let today = self.agent.now().with_timezone(&Local).date_naive();
            day_summary_text(
                count,
                self.day == today,
                self.selected_hour,
                self.truncated,
                self.load_more_failed,
                self.loading_more,
            )
        }
    }

    fn render_card_menu(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.card_menu.as_ref()?;
        let item = menu.item.clone();

        let mut entries: Vec<MenuFlyoutEntry> = Vec::new();
        let copy_label = if item.has_image() {
            tr("Copy image")
        } else {
            tr("Copy text")
        };
        let item_copy = item.clone();
        entries.push(MenuFlyoutEntry::Item {
            id: "tl-menu-copy",
            label: copy_label.into(),
            glyph: COPY,
            accelerator: Some("Ctrl+C"),
            on_click: menu_action(cx, move |this, cx| {
                this.card_menu = None;
                copy_item(this, &item_copy, cx);
                cx.notify();
            }),
        });

        if item.has_image() {
            let item_save = item.clone();
            entries.push(MenuFlyoutEntry::Item {
                id: "tl-menu-save",
                label: tr("Save as…").into(),
                glyph: SAVE_AS,
                accelerator: Some("Ctrl+S"),
                on_click: menu_action(cx, move |this, cx| {
                    this.card_menu = None;
                    save_item(this, &item_save, cx);
                    cx.notify();
                }),
            });
        }

        entries.push(MenuFlyoutEntry::Separator);

        let item_del = item.clone();
        entries.push(MenuFlyoutEntry::DangerItem {
            id: "tl-menu-delete",
            label: tr("Delete").into(),
            glyph: DELETE,
            accelerator: Some("Del"),
            on_click: menu_action(cx, move |this, cx| {
                request_delete(this, DeleteAsk::one(&item_del), cx);
            }),
        });

        if !item.app.is_empty() {
            let item_app = item.clone();
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "tl-menu-del-app",
                label: trf("Delete all from {0}", &[&app_name(&item.app)]).into(),
                glyph: DELETE,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    request_delete(this, DeleteAsk::app(&item_app), cx);
                }),
            });
        }

        if item.has_site() {
            let item_site = item.clone();
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "tl-menu-del-site",
                label: trf("Delete all from {0}", &[&item.site]).into(),
                glyph: GLOBE,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    request_delete(this, DeleteAsk::site(&item_site), cx);
                }),
            });
        }

        let flyout = render_menu_flyout(
            entries,
            menu.keyboard.then_some(menu.highlighted),
            menu.keyboard,
            menu.keyboard,
            t,
        );
        let weak = cx.entity().downgrade();
        Some(render_context_menu("timeline-menu-backdrop", menu.anchor, flyout, move |cx| {
            let _ = weak.update(cx, |this, cx| {
                this.card_menu = None;
                cx.notify();
            });
        }))
    }

    fn render_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            TimelineDialog::DeleteConfirm(ask) => {
                let (dlg_title, dlg_body) = delete_texts(&ask.scope, &ask.label, ask.rows);
                let ask = ask.clone();
                Some(render_content_dialog(
                    "tl-del-dlg",
                    dlg_title,
                    body(dlg_body)
                        .text_color(t.text_primary)
                        .into_any_element(),
                    tr("Delete"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.clear_result();
                        confirm_delete(this, ask.clone(), window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            TimelineDialog::DescribeConfirm { preview, image } => {
                let preview_clone = preview.clone();
                let (title, question) = crate::views::detail_pane::describe_question(&preview.provider, &preview.model, &self.agent.settings().ai);
                let mut info = v_flex().gap(px(8.0)).child(
                    body(question).text_color(t.text_primary),
                );
                info = info
                    .child(
                        caption(crate::views::detail_pane::redaction_note(preview.redacted, preview.redaction))
                            .text_color(t.text_secondary),
                    )
                    .child(
                        caption(trf("Endpoint: {0}", &[&preview.endpoint])).text_color(t.text_secondary),
                    );
                if let Some(img) = image.clone() {
                    let src = CaptureImageSource::Fallback(img);
                    info = info.child(
                        div()
                            .w_full()
                            .h(px(180.0))
                            .rounded(px(6.0))
                            .bg(t.passive_fill(t.subtle_fill_secondary))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(src.into_img_element(ObjectFit::Contain).size_full()),
                    );
                }
                Some(render_content_dialog(
                    "tl-desc-dlg",
                    title,
                    info.into_any_element(),
                    tr("Send"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.dialog = None;
                        confirm_describe(this, &preview_clone, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.close_dialog();
                        flush_retired_images_later(cx);
                        cx.notify();
                    }),
                ))
            }
        }
    }

    fn measured_grid_cols(&self) -> usize {
        let width = f32::from(self.grid_scroll.bounds().size.width);
        if width > 0.0 {
            (((width - 8.0 + 4.0) / 236.0).floor() as usize).max(1)
        } else {
            self.last_grid_cols.max(1)
        }
    }

    fn scroll_index_into_view(&mut self, idx: usize) {
        let cols = self.grid_cols.max(1);
        let y = -f32::from(self.grid_scroll.offset().y);
        let h = f32::from(self.grid_scroll.bounds().size.height);
        if let Some(ny) = scroll_to_row(idx / cols, y, h, TILE_ROW_H, TILE_H) {
            self.grid_scroll.set_offset(point(px(0.0), px(-ny)));
        }
    }

    fn update_thumb_windows(&mut self, win: &TileWindows, cols: usize, cx: &mut Context<Self>) {
        let len = self.visible.len();
        let fetch = row_items(&win.fetch, cols, len);
        let keep = row_items(&win.keep, cols, len);
        let centre = (win.render.start + win.render.end) / 2;
        let mut pinned = std::collections::HashSet::new();
        let mut missing: Vec<(usize, String)> = Vec::new();
        for idx in fetch {
            let item = &self.all_items[self.visible[idx]];
            if !item.has_image() {
                continue;
            }
            pinned.insert(ThumbnailCache::thumb_key(&item.id));
            if self
                .thumbs
                .resolve_thumb_nonblocking(true, None, &item.id, &item.app, &item.title)
                .is_none()
                && !self.thumbs.thumb_failed(&item.id)
            {
                missing.push(((idx / cols).abs_diff(centre), item.id.clone()));
            }
        }
        let mut kept: std::collections::HashSet<String> = self.visible[keep]
            .iter()
            .map(|&i| &self.all_items[i])
            .filter(|i| i.has_image())
            .map(|i| ThumbnailCache::thumb_key(&i.id))
            .collect();
        if let Some(ref item) = self.detail.item
            && item.has_image()
        {
            pinned.insert(ThumbnailCache::thumb_key(&item.id));
            pinned.insert(ThumbnailCache::keyframe_key(&item.id));
            kept.insert(ThumbnailCache::thumb_key(&item.id));
        }
        if let Some(id) = self.viewer.as_ref().and_then(|v| v.prefetched.as_ref()) {
            pinned.insert(ThumbnailCache::keyframe_key(id));
        }
        self.thumbs.set_pinned(pinned);
        if self.thumbs.release_thumbs_outside(&kept) {
            flush_retired_images_later(cx);
        }
        missing.sort_by_key(|(d, _)| *d);
        let room = MAX_THUMB_FETCHES.saturating_sub(self.thumbs.pending_count());
        for (_, id) in missing.into_iter().take(room) {
            self.schedule_thumb_fetch(id, cx);
        }
        if let Some(ref item) = self.detail.item
            && item.has_image()
        {
            self.schedule_keyframe_fetch(item.id.clone(), cx);
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        let shift = ev.keystroke.modifiers.shift;

        if self.dialog.is_some() {
            if key == "escape" {
                self.close_dialog();
                flush_retired_images_later(cx);
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }

        if self.viewer.is_some() {
            if let Some(k) = viewer_key(key, ctrl, shift, ev.keystroke.modifiers.alt) {
                if !(ev.is_held && k == ViewerKey::Save) {
                    viewer_key_action(self, k, window, cx);
                }
                cx.stop_propagation();
            }
            return;
        }

        if let Some(menu) = self.card_menu.clone() {
            let count = Self::card_menu_item_count(&menu.item);
            match key {
                "escape" => {
                    self.card_menu = None;
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" if count > 0 => {
                    if let Some(ref mut m) = self.card_menu {
                        m.highlighted = (m.highlighted + 1) % count;
                        m.keyboard = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" if count > 0 => {
                    if let Some(ref mut m) = self.card_menu {
                        m.highlighted = (m.highlighted + count - 1) % count;
                        m.keyboard = true;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    self.trigger_card_menu_action(menu.item, menu.highlighted, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if self.cal_open && key == "escape" {
            self.cal_open = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if self.filter_open.is_some() && key == "escape" {
            self.filter_open = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if key == "escape" && self.selected_id.is_some() {
            self.clear_selection(cx);
            cx.stop_propagation();
            return;
        }

        if key == "escape" && !self.search.is_empty() {
            self.set_search(String::new(), cx);
            cx.stop_propagation();
            return;
        }

        if ctrl && key.eq_ignore_ascii_case("c") {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.shown(idx).cloned()
            {
                copy_item(self, &item, cx);
                cx.stop_propagation();
            }
            return;
        }

        if ctrl && key.eq_ignore_ascii_case("s") {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.shown(idx).cloned()
                && item.has_image()
            {
                if !ev.is_held {
                    save_item(self, &item, cx);
                }
                cx.stop_propagation();
            }
            return;
        }

        if key == "delete" {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.shown(idx).cloned()
            {
                request_delete(self, DeleteAsk::one(&item), cx);
                cx.stop_propagation();
            }
            return;
        }

        if (shift && key == "f10") || key == "menu" || key == "contextmenu" {
            if let Some(idx) = self.selected_index() {
                let cols = self.grid_cols.max(1);
                let col = idx % cols;
                let row = idx / cols;
                let grid = self.grid_scroll.bounds().origin;
                let anchor = point(
                    grid.x + px(8.0 + col as f32 * 236.0),
                    grid.y + self.grid_scroll.offset().y + px(40.0 + row as f32 * TILE_ROW_H),
                );
                self.open_card_menu(idx, anchor, true, cx);
                cx.stop_propagation();
            }
            return;
        }

        if key == "enter" && !ctrl && self.selected_index().is_some() {
            self.open_viewer(window, cx);
            cx.stop_propagation();
            return;
        }

        if self.visible.is_empty() {
            return;
        }
        let len = self.visible.len();
        let cols = self.grid_cols.max(1);
        let cur = self.selected_index();
        let next = match key {
            "right" => Some(cur.map(|i| (i + 1).min(len - 1)).unwrap_or(0)),
            "left" => Some(cur.map(|i| i.saturating_sub(1)).unwrap_or(0)),
            "down" => Some(cur.map(|i| (i + cols).min(len - 1)).unwrap_or(0)),
            "up" => Some(cur.map(|i| i.saturating_sub(cols)).unwrap_or(0)),
            "home" => Some(0),
            "end" => Some(len - 1),
            _ => None,
        };
        if let Some(idx) = next {
            self.select_index(idx, cx);
            self.scroll_index_into_view(idx);
            window.focus(&self.focus_handle, cx);
            cx.stop_propagation();
        }
    }
}

impl CaptureHost for TimelineView {
    fn parts(&mut self) -> HostParts<'_> {
        HostParts {
            agent: &self.agent,
            assets_dir: &self.assets_dir,
            detail: &mut self.detail,
            viewer: &mut self.viewer,
            thumbs: &mut self.thumbs,
            save_picker_open: &mut self.save_picker_open,
            epoch: self.describe_seq,
        }
    }

    fn show_result(&mut self, severity: InfoBarSeverity, message: String) {
        self.save_result = Some((severity, message));
        if let Some(v) = self.viewer.as_mut() {
            v.result = self.save_result.clone();
        }
    }

    fn save_target(&self, item: &CaptureItem) -> (PathBuf, String) {
        let ext = if item.has_image() { "png" } else { "txt" };
        (crate::platform::save_dialog_dir(None), format!("betterrecall-{}.{ext}", item.id))
    }

    fn moved_off(&self, id: &str) -> bool {
        self.selected_id.as_deref() != Some(id)
    }

    fn before_delete(&mut self) {
        self.card_menu = None;
        self.clear_result();
    }

    fn ask_delete(&mut self, ask: DeleteAsk) {
        self.close_dialog();
        self.dialog = Some(TimelineDialog::DeleteConfirm(ask));
    }

    fn after_delete(
        &mut self,
        _ask: &DeleteAsk,
        res: Result<usize, AgentError>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = res {
            self.show_result(InfoBarSeverity::Error, err.message);
        }
        self.load_day(cx);
    }

    fn ask_describe(&mut self, preview: DescribePreview, image: Option<SharedImage>) {
        self.close_dialog();
        self.dialog = Some(TimelineDialog::DescribeConfirm { preview, image });
    }

    fn viewer_item(&self) -> Option<CaptureItem> {
        self.selected_index().and_then(|i| self.shown(i).cloned())
    }

    fn viewer_pos(&self) -> (usize, usize) {
        (self.selected_index().map_or(0, |i| i + 1), self.visible.len())
    }

    fn viewer_can_save(&self, item: &CaptureItem) -> bool {
        item.has_image()
    }

    fn viewer_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let leave_fullscreen =
            self.viewer.as_ref().is_some_and(|v| v.os_fullscreen_by_viewer) && window.is_fullscreen();
        if leave_fullscreen {
            window.toggle_fullscreen();
            if let Some(v) = self.viewer.as_mut() {
                v.os_fullscreen_by_viewer = false;
            }
            cx.notify();
        } else {
            self.close_viewer(window, cx);
        }
    }

    fn viewer_go(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.visible.len();
        let Some(cur) = self.selected_index() else {
            return;
        };
        let Some(next) = viewer_step(cur, len, key) else {
            return;
        };
        self.select_index(next, cx);
        self.scroll_index_into_view(next);
        let ahead = match key {
            "left" | "end" => next.checked_sub(1),
            _ => (next + 1 < len).then_some(next + 1),
        };
        let prefetch = ahead
            .and_then(|i| self.shown(i))
            .filter(|i| i.has_image())
            .map(|i| i.id.clone());
        if let Some(ref id) = prefetch {
            self.schedule_keyframe_fetch(id.clone(), cx);
        }
        let mut keep = std::collections::HashSet::new();
        if let Some(id) = self.selected_id.as_ref() {
            keep.insert(ThumbnailCache::keyframe_key(id));
        }
        if let Some(id) = prefetch.as_ref() {
            keep.insert(ThumbnailCache::keyframe_key(id));
        }
        self.thumbs.unpin_keyframes_outside(&keep);
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
        if let Some(v) = self.viewer.as_mut() {
            v.prefetched = prefetch;
            v.last_index = next;
            v.result = None;
            window.focus(&v.focus, cx);
        }
        fetch_viewer_info(self, cx);
        cx.notify();
    }

    fn viewer_toggle_full(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        let on = !v.full_window;
        v.set_full_window(on);
        if !on && v.os_fullscreen_by_viewer {
            v.os_fullscreen_by_viewer = false;
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        self.report_full_window(on, window, cx);
        cx.notify();
    }

    fn viewer_os_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
            v.os_fullscreen_by_viewer = true;
            if !v.full_window {
                v.set_full_window(true);
                self.report_full_window(true, window, cx);
            }
        } else if v.os_fullscreen_by_viewer {
            window.toggle_fullscreen();
            v.os_fullscreen_by_viewer = false;
        }
        cx.notify();
    }

    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.take() else {
            return;
        };
        if v.os_fullscreen_by_viewer && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        if v.full_window {
            self.report_full_window(false, window, cx);
        }
        let keep: std::collections::HashSet<String> = self
            .selected_id
            .iter()
            .map(|id| ThumbnailCache::keyframe_key(id.as_str()))
            .collect();
        self.thumbs.unpin_keyframes_outside(&keep);
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
        if let Some(idx) = self.selected_index() {
            self.scroll_index_into_view(idx);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn open_replay_at(this: &gpui::WeakEntity<Self>, target: String, window: &mut Window, cx: &mut App) {
        if let Ok(on_nav) = this.read_with(cx, |this, _| this.on_navigate.clone()) {
            on_nav(Page::Replays, Some(target), window, cx);
        }
    }
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reconcile_viewer(window, cx);
        if !self.busy && self.loaded_bounds.is_some_and(|b| b != local_day_utc_bounds(self.day)) {
            self.loaded_bounds = None;
            cx.defer_in(window, |this, _, cx| this.reload_day(cx));
        }
        let t = FluentTheme::of(cx);
        let today = self.agent.now().with_timezone(&Local).date_naive();

        let ai_enabled = self.agent.settings().ai.enabled;
        let models_notice = crate::mock::types::search_model_notice(&self.agent.models_list(), &self.agent.status());
        let index_queue_text = {
            let st = self.agent.status();
            let offline = matches!(
                self.agent.connection_state(),
                AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
            );
            (!offline && crate::mock::types::index_queue_banner_open(&st, cx))
                .then(|| crate::mock::types::index_queue_banner_text(&st))
        };

        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let content_w = if viewport_w >= 1008.0 {
            (viewport_w - 261.0).max(320.0)
        } else if viewport_w >= 641.0 {
            (viewport_w - 49.0).max(320.0)
        } else {
            (viewport_w - 48.0).max(320.0)
        };

        let is_overlay_detail = content_w < DETAIL_OVERLAY_BREAKPOINT;
        let side_detail_w = if is_overlay_detail {
            0.0
        } else if content_w < DETAIL_WIDE_BREAKPOINT {
            280.0
        } else {
            380.0
        };
        let overlay_detail_w = (content_w - 24.0).clamp(260.0, 380.0);
        let left_w = (content_w - side_detail_w - 32.0).max(232.0);
        self.last_grid_cols = ((left_w + 4.0) / 236.0).floor().max(1.0) as usize;

        if self.locked {
            return v_flex()
                .id("timeline-locked")
                .size_full()
                .pt(px(8.0))
                .pl(px(24.0))
                .pr(px(24.0))
                .pb(px(24.0))
                .track_focus(&self.focus_handle)
                .child(
                    crate::wiki::titled(title(tr("Timeline"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(12.0)), "timeline", cx),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(12.0))
                        .child(body_strong(tr("BetterRecall is locked")).text_color(t.text_primary))
                        .child(
                            body(tr("Unlock BetterRecall to browse your timeline."))
                                .text_color(t.text_secondary),
                        )
                        .child(
                            FluentButton::new("timeline-unlock-btn")
                                .accent()
                                .label(tr("Unlock"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(cb) = this.on_unlock.clone() {
                                        cb(window, cx);
                                    }
                                })),
                        ),
                )
                .into_any_element();
        }

        let prev_day = self.day - chrono::Duration::days(1);
        let next_day = self.day + chrono::Duration::days(1);
        let toolbar = h_flex()
            .w_full()
            .pr(px(24.0))
            .gap(px(8.0))
            .items_center()
            .child(
                FluentButton::new("timeline-prev-day")
                    .accessible_name(tr("Previous day"))
                    .size(px(38.0), px(27.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(CHEVRON_LEFT, 14.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_day(prev_day, cx);
                    })),
            )
            .child(
                div()
                    .relative()
                    .child(
                        FluentCalendarDatePicker::new(
                            "timeline-day-picker",
                            format_short_naive_date(self.day),
                        )
                        .open(self.cal_open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_calendar(cx);
                            this.card_menu = None;
                            this.filter_open = None;
                            cx.notify();
                        })),
                    )
                    .child(crate::fluent::controls::bounds_probe(&self.cal_bounds)),
            )
            .child(
                FluentButton::new("timeline-next-day")
                    .accessible_name(tr("Next day"))
                    .size(px(38.0), px(27.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(CHEVRON_RIGHT, 14.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_day(next_day, cx);
                    })),
            )
            .child(
                FluentButton::new("timeline-today")
                    .label(tr("Today"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_day(today, cx);
                    })),
            )
            .child(
                div()
                    .relative()
                    .w(px(8.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .when(self.busy || self.loading_more, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left(px(-4.0))
                                .child(crate::fluent::controls::FluentProgressRing::new("timeline-busy").size(16.0)),
                        )
                    }),
            )
            .child({
                let date_w = measure_text_px(&format_short_naive_date(self.day).into(), FontWeight::NORMAL, window) + 52.0;
                let today_w = measure_text_px(&tr("Today").into(), FontWeight::NORMAL, window) + 24.0;
                let room = left_w - 16.0 - (2.0 * 38.0 + 8.0 + 5.0 * 8.0) - date_w - today_w;
                let input = self.search_box(room, window, cx);
                div()
                    .flex_1()
                    .min_w(px(120.0))
                    .child(render_fluent_text_box("timeline-search", &input, false, false, Some(120.0), window, cx))
            });

        let max_count = self.hour_counts.iter().copied().max().unwrap_or(1).max(1);
        let selected_hour = self.selected_hour;
        let hour_bars = h_flex()
            .w_full()
            .h(px(56.0))
            .gap(px(HOUR_GAP))
            .items_end()
            .children((0u32..24).map(|h| {
                let count = self.hour_counts[h as usize];
                let bar_h = if count == 0 {
                    2.0
                } else {
                    6.0 + 46.0 * (count as f32 / max_count as f32)
                };
                let bar_color = if selected_hour == Some(h) || count > 0 {
                    t.accent_fill_default
                } else {
                    t.control_strong_fill_disabled
                };
                let bar_opacity = if selected_hour.is_none() || selected_hour == Some(h) {
                    1.0
                } else {
                    0.45
                };
                div()
                    .id(("timeline-hbar", h))
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_end()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_hour(Some(h), cx);
                    }))
                    .child(
                        div()
                            .w_full()
                            .h(px(bar_h))
                            .rounded(px(2.0))
                            .bg(bar_color)
                            .opacity(bar_opacity),
                    )
            }));

        let slider_hour = self.slider_hour;
        let scrubber = v_flex()
            .w_full()
            .mt(px(4.0))
            .pr(px(24.0))
            .gap(px(2.0))
            .child(hour_bars)
            .child(
                div().w_full().child({
                    let weak_sl = cx.entity().downgrade();
                    FluentSlider::new("timeline-hour-slider", 0.0, 23.0, slider_hour as f32)
                        .step(1.0)
                        .cells(24, HOUR_GAP)
                        .height(24.0)
                        .on_change(move |val, _, cx| {
                            let h = (val.round() as i32).clamp(0, 23) as u32;
                            let _ = weak_sl.update(cx, |this, cx| {
                                if this.selected_hour != Some(h) || this.slider_hour != h {
                                    this.select_hour(Some(h), cx);
                                }
                            });
                        })
                }),
            )
            .child(hour_marks(&t));

        let is_live = self.agent.is_live();
        let cols = self.measured_grid_cols();
        self.grid_cols = cols;
        let total_rows = self.visible.len().div_ceil(cols);
        let scroll_y = -f32::from(self.grid_scroll.offset().y);
        let speed = self
            .scroll_velocity
            .update(scroll_y, TILE_ROW_H, std::time::Instant::now());
        let win = tile_windows(
            scroll_y,
            f32::from(self.grid_scroll.bounds().size.height),
            TILE_ROW_H,
            total_rows,
            speed,
        );
        if is_live {
            self.update_thumb_windows(&win, cols, cx);
        }
        let selected_id = self.selected_id.clone();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(win.render.len());
        for row in win.render.clone() {
          let mut tiles: Vec<AnyElement> = Vec::with_capacity(cols);
          for idx in row_items(&(row..row + 1), cols, self.visible.len()) {
            let item = &self.all_items[self.visible[idx]];
            let thumb = if item.has_image() {
                self.thumbs.resolve_thumb_nonblocking(
                    is_live,
                    self.assets_dir.as_deref(),
                    &item.id,
                    &item.app,
                    &item.title,
                )
            } else {
                None
            };
            let is_sel = selected_id.as_deref() == Some(item.id.as_str());
            let tile = render_capture_tile(
                idx,
                item,
                thumb,
                is_sel,
                self.search.is_empty(),
                &t,
                cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                    this.select_index(idx, cx);
                    if opens_viewer(ev.click_count(), ev.is_right_click()) {
                        this.open_viewer(window, cx);
                    } else {
                        window.focus(&this.focus_handle, cx);
                    }
                }),
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    this.open_card_menu(idx, ev.position, false, cx);
                }),
            );
            tiles.push(tile);
          }
          rows.push(
              div()
                  .flex()
                  .flex_none()
                  .gap(px(4.0))
                  .h(px(TILE_ROW_H))
                  .children(tiles)
                  .into_any_element(),
          );
        }
        let top_h = win.render.start as f32 * TILE_ROW_H;
        let bottom_h = total_rows.saturating_sub(win.render.end) as f32 * TILE_ROW_H;

        let grid_scroll = div()
            .id("timeline-grid-scroll")
            .role(gpui::Role::ListBox)
            .aria_label(tr("Timeline"))
            .flex_1()
            .min_h_0()
            .w_full()
            .scroll_y().page_line()
            .track_scroll(&self.grid_scroll)
            .child(
                div()
                    .w_full()
                    .pr(px(8.0))
                    .pb(px(24.0))
                    .flex()
                    .flex_col()
                    .child(div().flex_none().h(px(top_h)))
                    .children(rows)
                    .child(div().flex_none().h(px(bottom_h))),
            );

        let left_column = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pt(px(8.0))
            .pl(px(24.0))
            .gap(px(8.0))
            .child(
                crate::wiki::titled(title(tr("Timeline"))
                    .text_color(t.text_primary)
                    .min_h(px(38.0))
                    .mb(px(12.0)), "timeline", cx),
            )
            .child(toolbar)
            .child(self.render_filter_row(window, cx))
            .when(self.search.is_empty(), |d| d.child(scrubber))
            .when_some(self.pause_marker(), |d, msg| {
                d.child(
                    div().pr(px(24.0)).child(
                        FluentInfoBar::new(
                            "timeline-pause-bar",
                            InfoBarSeverity::Informational,
                            tr("Capture paused"),
                            msg,
                        )
                        .available_width((left_w - 24.0).max(200.0)),
                    ),
                )
            })
            .when_some(models_notice, |d, (title, text)| {
                let on_nav = self.on_navigate.clone();
                d.child(
                    div().pr(px(24.0)).child(
                        FluentInfoBar::new(
                            "timeline-models-bar",
                            InfoBarSeverity::Warning,
                            tr(title),
                            tr(text),
                        )
                        .closable(false)
                        .available_width((left_w - 24.0).max(200.0))
                        .action(tr("Open Models"), move |_, window, cx| {
                            on_nav(Page::Settings, Some("models".to_string()), window, cx)
                        }),
                    ),
                )
            })
            .when_some(index_queue_text, |d, msg| {
                let on_capture = self.on_navigate.clone();
                let on_perf = self.on_navigate.clone();
                d.child(
                    div().pr(px(24.0)).child(
                        FluentInfoBar::new(
                            "timeline-index-queue-bar",
                            InfoBarSeverity::Warning,
                            tr("Long index queue"),
                            msg,
                        )
                        .closable(true)
                        .on_close(|_, _, cx| crate::mock::types::close_index_queue_banner(cx))
                        .available_width((left_w - 24.0).max(200.0))
                        .action(tr("Capture settings"), move |_, window, cx| {
                            on_capture(Page::Settings, Some("capture".to_string()), window, cx)
                        })
                        .secondary_action(tr("Performance mode"), move |_, window, cx| {
                            on_perf(Page::Settings, Some("performance".to_string()), window, cx)
                        }),
                    ),
                )
            })
            .when_some(self.save_result.clone(), |d, (sev, msg)| {
                d.child(
                    div().pr(px(24.0)).child(
                        FluentInfoBar::new("timeline-save-bar", sev, "", msg)

                            .closable(true)
                            .available_width((left_w - 24.0).max(200.0))
                            .on_close(cx.listener(|this, _, _, cx| {
                                this.save_result = None;
                                cx.notify();
                            })),
                    ),
                )
            })
            .child(grid_scroll);

        let detail_img = self
            .detail
            .item
            .as_ref()
            .filter(|i| i.has_image())
            .and_then(|i| {
                self.thumbs.resolve_keyframe_nonblocking(
                    is_live,
                    self.assets_dir.as_deref(),
                    &i.id,
                    &i.app,
                    &i.title,
                )
            });
        let detail_w = if is_overlay_detail {
            overlay_detail_w
        } else {
            side_detail_w
        };
        let on_nav = self.on_navigate.clone();
        let detail_callbacks = DetailCallbacks {
            on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                on_nav(
                    Page::Replays,
                    Some(format!("{replay_id}@{offset_ms}")),
                    window,
                    cx,
                );
            }),
            on_describe: Rc::new({
                let weak = cx.entity().downgrade();
                move |capture_id, _window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.card_menu = None;
                        request_describe(this, capture_id, cx);
                    });
                }
            }),
            on_close_describe: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, _window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.detail.close_describe();
                        cx.notify();
                    });
                }
            }),
        };
        let detail_body = render_detail_pane(
            &self.detail,
            detail_img,
            ai_enabled,
            detail_w,
            &t,
            detail_callbacks,
        );

        let show_overlay_detail = is_overlay_detail && self.selected_id.is_some();

        let cal_overlay = self.cal_open.then(|| {
            let cy = self.cal_year;
            let cm = self.cal_month;
            let prev_ym = if cm <= 1 { (cy - 1, 12) } else { (cy, cm - 1) };
            let next_ym = if cm >= 12 { (cy + 1, 1) } else { (cy, cm + 1) };
            let popup = render_calendar_popup(
                "timeline-cal-popup",
                cy,
                cm,
                self.day,
                today,
                Some(self.cal_counts.get(&(cy, cm)).cloned().unwrap_or_default()),
                &t,
                cx.listener(move |this, _, _, cx| {
                    this.cal_year = prev_ym.0;
                    this.cal_month = prev_ym.1;
                    this.load_day_counts(cx);
                    cx.notify();
                }),
                cx.listener(move |this, _, _, cx| {
                    this.cal_year = next_ym.0;
                    this.cal_month = next_ym.1;
                    this.load_day_counts(cx);
                    cx.notify();
                }),
                {
                    let weak_cal = cx.entity().downgrade();
                    move |picked, _, cx| {
                        let _ = weak_cal.update(cx, |this, cx| {
                            this.set_day(picked, cx);
                        });
                    }
                },
            );
            crate::fluent::controls::render_popup_layer(
                "timeline-cal-backdrop",
                self.cal_bounds.get(),
                div().absolute().left(px(70.0)).top(px(94.0)).occlude().child(popup),
                cx.listener(|this, _, _, cx| {
                    this.cal_open = false;
                    cx.notify();
                }),
            )
        });

        let menu_overlay = self.render_card_menu(&t, cx);
        let filter_overlay = self.render_filter_popup(&t, cx);
        let viewer_vp = if self.viewer.as_ref().is_some_and(|v| v.full_window) {
            (viewport_w, f32::from(window.viewport_size().height))
        } else {
            (content_w, f32::from(window.viewport_size().height))
        };
        let viewer_overlay = render_viewer(self, viewer_vp, window, cx);
        let dialog_overlay = self.render_dialog(&t, cx);

        div()
            .id("timeline-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                h_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(left_column)
                    .when(!is_overlay_detail, |d| {
                        d.child(
                            div()
                                .w(px(side_detail_w))
                                .h_full()
                                .flex_shrink_0()
                                .bg(t.layer_fill_default)
                                .border_l_1()
                                .border_color(t.card_stroke_default)
                                .child(detail_body),
                        )
                    }),
            )
            .when(show_overlay_detail, |d| {
                let overlay_img = self
                    .detail
                    .item
                    .as_ref()
                    .filter(|i| i.has_image())
                    .and_then(|i| {
                        self.thumbs.resolve_keyframe_nonblocking(
                            is_live,
                            self.assets_dir.as_deref(),
                            &i.id,
                            &i.app,
                            &i.title,
                        )
                    });
                let on_nav_ov = self.on_navigate.clone();
                let ov_callbacks = DetailCallbacks {
                    on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                        on_nav_ov(
                            Page::Replays,
                            Some(format!("{replay_id}@{offset_ms}")),
                            window,
                            cx,
                        );
                    }),
                    on_describe: Rc::new({
                        let weak = cx.entity().downgrade();
                        move |capture_id, _window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.card_menu = None;
                                request_describe(this, capture_id, cx);
                            });
                        }
                    }),
                    on_close_describe: Rc::new({
                        let weak = cx.entity().downgrade();
                        move |_, _window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.detail.close_describe();
                                cx.notify();
                            });
                        }
                    }),
                };
                let ov_detail = render_detail_pane(
                    &self.detail,
                    overlay_img,
                    ai_enabled,
                    overlay_detail_w,
                    &t,
                    ov_callbacks,
                );
                d.child(
                    v_flex()
                        .id("timeline-detail-overlay")
                        .absolute()
                        .top(px(0.0))
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .w(px(overlay_detail_w))
                        .bg(t.solid_bg_secondary)
                        .border_l_1()
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .pt(px(8.0))
                                .pr(px(8.0))
                                .child(
                                    FluentButton::new("timeline-close-detail")
                                        .accessible_name(tr("Close detail"))
                                        .subtle()
                                        .size(px(32.0), px(28.0))
                                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                        .content(
                                            glyph_icon(DISMISS, 12.0),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_selection(cx);
                                        })),
                                ),
                        )
                        .child(div().flex_1().min_h_0().w_full().child(ov_detail)),
                )
            })
            .when_some(cal_overlay, |d, el| d.child(el))
            .when_some(menu_overlay, |d, el| d.child(el))
            .when_some(filter_overlay, |d, el| d.child(el))
            .when_some(viewer_overlay, |d, el| d.child(el))
            .when_some(dialog_overlay, |d, el| d.child(el))
            .into_any_element()

    }
}

fn hour_marks(t: &FluentTheme) -> gpui::Div {
    const LABEL_W: f32 = 40.0;
    div().relative().w_full().h(px(20.0)).children([0u32, 6, 12, 18, 24].map(|h| {
        let at = h as f32 / 24.0;
        let (shift, tick) = match h {
            0 => (0.0, 0.0),
            24 => (-LABEL_W, LABEL_W - 1.0),
            _ => (-LABEL_W / 2.0 - HOUR_GAP / 2.0, LABEL_W / 2.0),
        };
        div()
            .absolute()
            .top_0()
            .left(gpui::relative(at))
            .ml(px(shift))
            .w(px(LABEL_W))
            .child(div().ml(px(tick)).w(px(1.0)).h(px(4.0)).bg(t.control_strong_fill_default))
            .child(
                caption(format!("{h:02}"))
                    .text_color(t.text_secondary)
                    .when(h == 24, |d| d.text_right())
                    .when(h != 0 && h != 24, |d| d.text_center()),
            )
    }))
}

fn day_count_text(count: usize, is_today: bool) -> String {
    let n = count as i64;
    if is_today {
        trn(n, "{0} capture today", "{0} captures today")
    } else {
        trn(n, "{0} capture this day", "{0} captures this day")
    }
}

fn clear_timeline_popups(
    cal_open: &mut bool,
    filter_open: &mut Option<FilterBox>,
    card_menu: &mut Option<CardMenuState>,
) {
    *cal_open = false;
    *filter_open = None;
    *card_menu = None;
}

fn day_summary_text(
    count: usize,
    is_today: bool,
    selected_hour: Option<u32>,
    truncated: bool,
    load_more_failed: bool,
    loading_more: bool,
) -> String {
    if load_more_failed {
        let base = match selected_hour {
            Some(h) => trf(
                "{0} captures · {1}",
                &[&format_int_commas(count as i64), &format_hour_label(h)],
            ),
            None => day_count_text(count, is_today),
        };
        return trf(
            "{0}. Could not load more of this day. Try again.",
            &[&base],
        );
    }
    if truncated && selected_hour.is_none() {
        trf(
            "{0} captures (the newest 50,000 of the day)",
            &[&format_int_commas(count as i64)],
        )
    } else if let Some(h) = selected_hour {
        trf(
            "{0} captures · {1}",
            &[&format_int_commas(count as i64), &format_hour_label(h)],
        )
    } else if loading_more {
        trf(
            "{0} captures (loading more...)",
            &[&format_int_commas(count as i64)],
        )
    } else {
        day_count_text(count, is_today)
    }
}

fn delete_texts(scope: &PurgeScope, label: &str, count: usize) -> (String, String) {
    match scope {
        PurgeScope::Id(_) => (
            tr("Delete this capture?").to_string(),
            format!("{label}\n\n{}", tr("This capture will be permanently removed from your history.")),
        ),
        PurgeScope::App(_) | PurgeScope::Site(_) => (
            trf("Delete all captures from {0}?", &[&label]),
            trf(
                "This will permanently delete {0} captures from {1}. This cannot be undone.",
                &[&format_int_commas(count as i64), &label],
            ),
        ),
        _ => (
            tr("Delete captures?").to_string(),
            trf("This will permanently delete {0} captures.", &[&format_int_commas(count as i64)]),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    fn mock_item() -> CaptureItem {
        let agent = MockAgent::new(MockOptions::default());
        let now = agent.now();
        let meta = agent.timeline(now - chrono::Duration::days(7), now, 1).unwrap().remove(0);
        CaptureItem::from_meta(&meta, now)
    }

    #[test]
    fn a_past_day_does_not_claim_the_captures_that_wait_now() {
        let _why = br_testwhy::why!("0.8.0 text review: a past day without captures said 'Nothing indexed in this period yet' because of captures from the last minutes; only a period they can be from says so");
        let now = Utc::now();
        let ago = |h: i64| now - chrono::Duration::hours(h);
        assert!(waiting_may_be_from(ago(-3), now, Some(20)), "today");
        assert!(!waiting_may_be_from(ago(30), now, Some(20)), "a past day, short queue");
        assert!(waiting_may_be_from(ago(1), now, Some(7200)), "a long queue reaches back");
        assert!(waiting_may_be_from(ago(30), now, None), "nothing is being indexed: the age is unknown");
    }

    #[test]
    fn today_follows_the_calendar_and_a_picked_day_stays() {
        let _why = br_testwhy::why!("D16: Timeline kept the day the UI was started on; day_on_enter moves a page that showed today to the new today");
        let d = |n| NaiveDate::from_ymd_opt(2026, 12, n).unwrap();
        assert_eq!(day_on_enter(d(21), d(21), d(22)), d(22));
        assert_eq!(day_on_enter(d(15), d(21), d(22)), d(15));
        assert_eq!(day_on_enter(d(21), d(22), d(22)), d(21));
    }

    #[test]
    fn day_reply_leaves_out_captures_removed_while_it_loaded_s21_g6() {
        let _why = br_testwhy::why!("s21 G6: a capture removed while the day was loading came back with the reply; take_page filters the page by the removals that arrived meanwhile");
        let kept = mock_item();
        let mut gone = mock_item();
        gone.id = "gone".into();
        let ev = br_contracts::RemovedEvent {
            event: "removed".into(),
            reason: "purge".into(),
            ids: vec!["gone".into()],
            from: None,
            to: None,
            truncated: false,
        };
        let mut page = vec![gone, kept.clone()];
        drop_removed(&mut page, &[ev]);
        assert_eq!(vec![kept.id], page.into_iter().map(|i| i.id).collect::<Vec<_>>());
    }

    #[test]
    fn delete_question_names_the_capture_s20_h36() {
        let _why = br_testwhy::why!("s20 H36: 'Delete this capture?' named nothing, so a late dialog over another picture deleted the wrong capture; the text shows title, app and time");
        let mut item = mock_item();
        item.title = "Acme  invoice\n4471".to_string();
        item.app = "chrome.exe".to_string();
        let when = crate::mock::format_date_time_upper_g(item.ts);
        let (_, body) = delete_texts(&PurgeScope::Id(item.id.clone()), &item.name_lines(), 1);
        assert!(body.starts_with(&format!("Acme invoice 4471\nGoogle Chrome · {when}\n\n")), "{body}");
        item.title = "x".repeat(300);
        assert!(item.name_lines().starts_with(&format!("{}…\n", "x".repeat(120))));
        item.title.clear();
        item.app.clear();
        assert_eq!(item.name_lines(), when);
    }

    #[test]
    fn skipped_midnight_starts_the_day_at_the_first_valid_local_time() {
        let _why = br_testwhy::why!("S19-B-06: a DST-skipped local midnight made the day window start at now; first_valid_day_start walks forward to the first valid local minute");
        let day = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
        let one_am = day.and_hms_opt(1, 0, 0).unwrap();
        let resolve = |t: chrono::NaiveDateTime| (t >= one_am).then(|| t.and_utc());
        assert_eq!(first_valid_day_start(day, resolve), Some(one_am.and_utc()));
        let plain = |t: chrono::NaiveDateTime| Some(t.and_utc());
        assert_eq!(
            first_valid_day_start(day, plain),
            Some(day.and_hms_opt(0, 0, 0).unwrap().and_utc())
        );
    }

    #[test]
    fn append_page_drops_captures_repeated_at_the_page_boundary() {
        let _why = br_testwhy::why!("89b7b9c: multi-page day loading could duplicate captures sharing the page-boundary timestamp; append_page must deduplicate across boundaries");
        let agent = MockAgent::new(MockOptions::default());
        let today = agent.now().with_timezone(&Local).date_naive();
        let (_, to) = local_day_utc_bounds(today);
        let from = to - chrono::Duration::days(7);
        let meta = agent.timeline(from, to, 1).unwrap().remove(0);
        let now = agent.now();
        let mk = |id: &str, secs: i64| {
            let mut it = CaptureItem::from_meta(&meta, now);
            it.id = id.to_string();
            it.ts = now - chrono::Duration::seconds(secs);
            it
        };
        let mut items = vec![mk("a", 1), mk("b", 5), mk("c", 5)];
        append_page(&mut items, vec![mk("c", 5), mk("d", 5), mk("e", 9)]);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c", "d", "e"]);
        let mut empty = Vec::new();
        append_page(&mut empty, vec![mk("x", 1)]);
        assert_eq!(empty.len(), 1);
    }

    #[test]
    fn day_count_says_it_counts_one_day() {
        let _why = br_testwhy::why!("2b8a7df: Timeline count looked like total store count instead of one day; day_count_text must label single-day counts");
        assert_eq!("113 captures today", day_count_text(113, true));
        assert_eq!("1 capture this day", day_count_text(1, false));
    }

    #[test]
    fn day_summary_separates_load_more_error_from_cap_and_loading() {
        let _why = br_testwhy::why!("34a9d96: page 2+ load failure misreported the 50,000 day cap; day_summary_text must separate load errors from the 50,000 cap and loading state");
        let failed = day_summary_text(5_000, false, None, false, true, false);
        assert!(failed.contains("The rest of this day did not load. Try again."), "{failed}");
        assert!(!failed.contains("50,000"), "{failed}");

        let capped = day_summary_text(50_000, false, None, true, false, false);
        assert!(capped.contains("50,000"), "{capped}");

        let loading = day_summary_text(5_000, true, None, false, false, true);
        assert!(loading.contains("loading more"), "{loading}");
    }

    #[test]
    fn clear_timeline_popups_resets_filter_calendar_and_menu() {
        let _why = br_testwhy::why!("34a9d96: filter, calendar or card-menu popups stayed open across view state changes; clear_timeline_popups must close all three");
        let mut cal_open = true;
        let mut filter_open = Some(FilterBox::App);
        let mut card_menu = Some(CardMenuState {
            item: mock_item(),
            anchor: point(px(10.0), px(20.0)),
            highlighted: 0,
            keyboard: false,
        });
        clear_timeline_popups(&mut cal_open, &mut filter_open, &mut card_menu);
        assert!(!cal_open);
        assert_eq!(filter_open, None);
        assert!(card_menu.is_none());
    }
}

pub(crate) fn pause_marker_text(
    spans: &[br_contracts::PauseSpan],
    day: NaiveDate,
    hour: Option<u32>,
) -> Option<String> {
    let (day_from, day_to) = local_day_utc_bounds(day);
    let (from, to) = match hour {
        Some(h) => {
            let start = day_from + chrono::Duration::hours(i64::from(h));
            (start, start + chrono::Duration::hours(1))
        }
        None => (day_from, day_to),
    };
    let parts: Vec<String> = spans
        .iter()
        .filter(|p| p.from < to && p.to > from)
        .map(|p| {
            let a = crate::i18n::local_short_time(p.from);
            let b = crate::i18n::local_short_time(p.to);
            let by = if p.by.is_empty() {
                tr("an AI client")
            } else {
                p.by.as_str()
            };
            trf("by {0}, {1} to {2}", &[&by, &a, &b])
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

#[cfg(test)]
mod pause_marker_tests {
    use super::*;

    fn span(day: NaiveDate, h: u32, m: u32, mins: i64, by: &str) -> br_contracts::PauseSpan {
        let from = Local
            .from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap())
            .earliest()
            .unwrap()
            .with_timezone(&Utc);
        br_contracts::PauseSpan {
            from,
            to: from + chrono::Duration::minutes(mins),
            by: by.to_string(),
        }
    }

    #[test]
    fn marker_lists_spans_of_the_day_and_hour() {
        let _why = br_testwhy::why!("documented: Timeline pause gap markers format overlapping MCP pause spans by day/hour and fall back to 'an AI client' when label is empty (agents.md 3.4)");
        let day = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let spans = vec![
            span(day, 14, 5, 30, "Claude Desktop"),
            span(day, 16, 0, 10, ""),
        ];
        assert_eq!(
            Some("by Claude Desktop, 2:05 PM to 2:35 PM; by an AI client, 4:00 PM to 4:10 PM".to_string()),
            pause_marker_text(&spans, day, None)
        );
        assert_eq!(
            Some("by an AI client, 4:00 PM to 4:10 PM".to_string()),
            pause_marker_text(&spans, day, Some(16))
        );
        assert_eq!(None, pause_marker_text(&spans, day, Some(9)));
        assert_eq!(
            None,
            pause_marker_text(&spans, day.succ_opt().unwrap(), None)
        );
    }
}
