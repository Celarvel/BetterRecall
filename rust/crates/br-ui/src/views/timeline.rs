// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `TimelinePage` port (`src/BetterRecall.UI/Views/TimelinePage.xaml(.cs)`):
//! Day picker toolbar, 24-hour activity histogram + slider + "Whole day" toggle,
//! CaptureTileTemplate grid, right-hand `DetailPane` with responsive breakpoints
//! (380px wide, 280px medium, overlay with close button below 720px), keyboard navigation,
//! context menu, Describe & Delete dialogs, and locked state.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Datelike as _, Local, NaiveDate, TimeZone as _, Timelike as _, Utc};
use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ObjectFit, ParentElement as _, Point, Render, StatefulInteractiveElement as _,
    Styled as _, Window, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentCalendarDatePicker, FluentDropdownButton, FluentInfoBar, FluentSlider,
    FluentToggleButton, InfoBarSeverity, MenuFlyoutEntry, menu_action, render_calendar_popup,
    render_content_dialog, render_dropdown_popup, render_fluent_text_box, render_menu_flyout,
};
use crate::views::timeline_filter::{
    TimelineFilter, TypeFilter, facet_options, filtered_count_text,
};
use gpui_component::input::{InputEvent, InputState};
use crate::fluent::icons::{
    CHEVRON_LEFT, CHEVRON_RIGHT, COPY, DELETE, DISMISS, GLOBE, SAVE_AS, glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, CaptureItem, DescribePreview, FreshPurge, PURGE_CONFIRM_ROUNDS,
    PurgeScope, app_name, purge_confirm_fresh,
    format_hour_label, format_int_commas, format_short_naive_date, provider_display_name,
};
use crate::platform::clipboard;
use crate::views::detail_pane::{DescribeBanner, DetailCallbacks, DetailState, render_detail_pane};
use crate::views::templates::{
    CaptureImageSource, LiveImage, SharedImage, ThumbnailCache, capture_png_bytes,
    decode_wire_image, flush_retired_images_later, render_capture_tile, spawn_live_image_fetch,
    wire_image_to_png,
};
use crate::views::tile_window::{ScrollVelocity, TileWindows, row_items, scroll_to_row, tile_windows};
use crate::views::viewer::{
    ViewerCallbacks, ViewerInput, ViewerKey, ViewerState, opens_viewer, render_capture_viewer,
    viewer_key, viewer_step,
};

pub type TimelineNavigateCb = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;
pub type FullWindowCb = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Captures fetched per request (the agent's cap).
const PAGE_ITEMS: usize = 5000;
/// 0.4.5 part 2: a day loads page after page, newest first, up to this many captures (it was
/// one page: on a busy day the morning was missing from the grid and the hour bars).
const MAX_DAY_ITEMS: usize = 50_000;
/// Thumbnail fetches in flight at once; the tiles nearest the viewport go first.
const MAX_THUMB_FETCHES: usize = 12;
/// `CaptureTileTemplate` height.
const TILE_H: f32 = 180.0;
const DETAIL_WIDE_BREAKPOINT: f32 = 900.0;
const DETAIL_OVERLAY_BREAKPOINT: f32 = 720.0;
/// `CaptureTileTemplate` height (180) plus the grid gap (4).
const TILE_ROW_H: f32 = 184.0;

#[derive(Debug, Clone)]
struct CardMenuState {
    item_idx: usize,
    anchor: Point<gpui::Pixels>,
    highlighted: usize,
    keyboard: bool,
}

#[derive(Debug, Clone)]
enum TimelineDialog {
    DeleteConfirm {
        title: String,
        body: String,
        scope: PurgeScope,
        label: String,
        /// Rows the dialog shows; Delete purges with a fresh token only if no more match now.
        rows: usize,
        round: u8,
    },
    DescribeConfirm {
        preview: DescribePreview,
        /// A1: decoded once when the dialog opens; dropping the dialog frees its atlas tiles.
        image: Option<SharedImage>,
    },
}

/// Pure hour-histogram and filtering helper (matches `TimelineViewModel` in `ViewModels.cs`).
pub(crate) fn compute_hour_counts(items: &[CaptureItem]) -> [usize; 24] {
    let mut counts = [0usize; 24];
    for item in items {
        let h = item.ts.with_timezone(&Local).hour() as usize;
        if h < 24 {
            counts[h] += 1;
        }
    }
    counts
}

/// Pure: how many of `items` fall in `selected_hour` (local), or all of them.
pub(crate) fn count_items_in_hour(items: &[CaptureItem], selected_hour: Option<u32>) -> usize {
    match selected_hour {
        None => items.len(),
        Some(h) => items
            .iter()
            .filter(|i| i.ts.with_timezone(&Local).hour() == h)
            .count(),
    }
}

/// Pure: appends a page of `incoming` (newest first, older than everything in `items` except
/// captures at `items`' oldest time, which a page boundary can return again) to `items`.
pub(crate) fn append_page(items: &mut Vec<CaptureItem>, incoming: Vec<CaptureItem>) {
    let Some(oldest) = items.last().map(|i| i.ts) else {
        items.extend(incoming);
        return;
    };
    let seen: std::collections::HashSet<String> = items
        .iter()
        .rev()
        .take_while(|i| i.ts <= oldest)
        .map(|i| i.id.clone())
        .collect();
    items.extend(incoming.into_iter().filter(|i| !(i.ts >= oldest && seen.contains(&i.id))));
}

pub(crate) fn filter_items_by_hour(
    items: &[CaptureItem],
    selected_hour: Option<u32>,
) -> Vec<CaptureItem> {
    match selected_hour {
        None => items.to_vec(),
        Some(h) => items
            .iter()
            .filter(|i| i.ts.with_timezone(&Local).hour() == h)
            .cloned()
            .collect(),
    }
}

fn save_display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub(crate) fn local_day_utc_bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let start_naive = day.and_hms_opt(0, 0, 0).expect("valid midnight");
    let next_naive = (day + chrono::Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("valid next midnight");
    let start = Local
        .from_local_datetime(&start_naive)
        .earliest()
        .unwrap_or_else(Local::now)
        .with_timezone(&Utc);
    let end = Local
        .from_local_datetime(&next_naive)
        .earliest()
        .unwrap_or_else(|| start.with_timezone(&Local) + chrono::Duration::days(1))
        .with_timezone(&Utc);
    (start, end)
}

pub struct TimelineView {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    thumbs: ThumbnailCache,
    on_navigate: TimelineNavigateCb,
    day: NaiveDate,
    cal_open: bool,
    cal_year: i32,
    cal_month: u32,
    all_items: Vec<CaptureItem>,
    visible: Vec<CaptureItem>,
    hour_counts: [usize; 24],
    selected_hour: Option<u32>,
    slider_hour: u32,
    selected_id: Option<String>,
    detail: DetailState,
    locked: bool,
    busy: bool,
    error_message: Option<String>,
    pending_count: i64,
    truncated: bool,
    card_menu: Option<CardMenuState>,
    dialog: Option<TimelineDialog>,
    /// Bumped when the page's data is dropped (leave, Lock): a Describe preview that finishes
    /// after it is discarded, not shown (sweep 9 review 2).
    describe_seq: u64,
    last_grid_cols: usize,
    day_seq: u64,
    detail_seq: u64,
    grid_scroll: gpui::ScrollHandle,
    /// A5: save dialog open (a second Ctrl+S waits for it).
    save_picker_open: bool,
    /// A5: result of the last Save as, shown in an InfoBar above the grid.
    save_result: Option<(InfoBarSeverity, String)>,
    /// 0.4.2 item 7.4: MCP capture pauses of the day, marked above the grid.
    pauses: Vec<br_contracts::PauseSpan>,
    focus_handle: FocusHandle,
    /// 0.4.4 item 6: type, app, website and text filters (kept when the day changes).
    filter: TimelineFilter,
    /// The filter ComboBox whose list is open.
    filter_open: Option<FilterBox>,
    /// Window bounds of the filter ComboBoxes (recorded at prepaint) to anchor their lists.
    filter_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<FilterBox, gpui::Bounds<gpui::Pixels>>>>,
    /// The text filter box, made on the first render (it needs the window).
    filter_input: Option<(gpui::Entity<InputState>, gpui::Subscription)>,
    /// Language the filter placeholder was set in; it is set again when it changes.
    last_lang: &'static str,
    /// 0.4.5 part 2: scroll speed for the thumbnail look-ahead.
    scroll_velocity: ScrollVelocity,
    /// Grid columns in the last frame (windowing and arrow keys).
    grid_cols: usize,
    /// Bumped whenever `all_items` changes; keys `facet_cache`.
    items_rev: u64,
    /// Older pages of the day are still loading.
    loading_more: bool,
    /// A7: a page 2+ load failed; keep what arrived and show an error instead of the 50,000 cap.
    load_more_failed: bool,
    /// Captures of the period (hour or day) before the filters, for "x of y".
    period_total: usize,
    /// App and website ComboBox choices: counting every capture each frame made scrolling a
    /// big day stutter.
    facet_cache: std::cell::RefCell<std::collections::HashMap<FilterBox, FacetEntry>>,
    viewer: Option<ViewerState>,
    on_full_window: Option<FullWindowCb>,
}

/// What the cached filter choices were built from.
type FacetKey = (u64, String, String, &'static str);
/// Cached (label, value) choices of one filter ComboBox.
type FacetEntry = (FacetKey, Vec<(String, String)>);

/// 0.4.4 item 6: the Timeline's filter ComboBoxes.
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
            day: today,
            cal_open: false,
            cal_year: today.year(),
            cal_month: today.month(),
            all_items: Vec::new(),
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
            filter: TimelineFilter::default(),
            filter_open: None,
            filter_bounds: Default::default(),
            filter_input: None,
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
        self.fetch_viewer_info(cx);
        cx.notify();
    }

    fn fetch_viewer_info(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.detail.item.as_ref().map(|i| i.id.clone()) else {
            return;
        };
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        v.info_seq = v.info_seq.wrapping_add(1);
        v.info = None;
        let seq = v.info_seq;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.capture_info(&id) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(v) = this.viewer.as_mut()
                    && v.info_seq == seq
                {
                    v.info = res.ok().flatten();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
        if let Some(idx) = self.selected_index() {
            self.scroll_index_into_view(idx);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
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
            .and_then(|i| self.visible.get(i))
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
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
        if let Some(v) = self.viewer.as_mut() {
            v.prefetched = prefetch;
            v.last_index = next;
            v.result = None;
            window.focus(&v.focus, cx);
        }
        self.fetch_viewer_info(cx);
        cx.notify();
    }

    fn viewer_toggle_full(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        let on = !v.full_window;
        v.set_full_window(on);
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

    fn viewer_item(&self) -> Option<CaptureItem> {
        self.selected_index().and_then(|i| self.visible.get(i).cloned())
    }

    fn viewer_key_action(&mut self, k: ViewerKey, window: &mut Window, cx: &mut Context<Self>) {
        match k {
            ViewerKey::Escape => {
                let leave_fullscreen = self
                    .viewer
                    .as_ref()
                    .is_some_and(|v| v.os_fullscreen_by_viewer)
                    && window.is_fullscreen();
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
            ViewerKey::Step(key) => self.viewer_go(key, window, cx),
            ViewerKey::ToggleFull => self.viewer_toggle_full(window, cx),
            ViewerKey::OsFullscreen => self.viewer_os_fullscreen(window, cx),
            ViewerKey::ToggleDetails => {
                if let Some(v) = self.viewer.as_mut() {
                    v.details_open = !v.details_open;
                    cx.notify();
                }
            }
            ViewerKey::CopyImage => {
                if let Some(item) = self.viewer_item() {
                    self.copy_item(&item, cx);
                }
            }
            ViewerKey::CopyText => self.viewer_copy_text(cx),
            ViewerKey::Save => {
                if let Some(item) = self.viewer_item().filter(|i| i.has_image()) {
                    self.save_item_copy(&item, cx);
                }
            }
            ViewerKey::Delete => {
                if let Some(item) = self.viewer_item() {
                    self.open_delete_dialog(PurgeScope::Id(item.id), String::new(), cx);
                }
            }
            ViewerKey::Swallow => {}
        }
    }

    fn viewer_copy_text(&mut self, cx: &mut Context<Self>) {
        let text = self.detail.detail_text.clone();
        if text.trim().is_empty() {
            return;
        }
        let res = clipboard::copy_text_excluded(&text);
        if let Some(v) = self.viewer.as_mut() {
            v.result = Some(match res {
                Ok(()) => (
                    InfoBarSeverity::Success,
                    tr("Copied. It stays out of clipboard history.").to_string(),
                ),
                Err(e) => (InfoBarSeverity::Error, trf("Copy failed: {0}", &[&e])),
            });
        }
        cx.notify();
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
                    self.fetch_viewer_info(cx);
                }
                None => self.close_viewer(window, cx),
            }
        } else if let Some(idx) = self.selected_index()
            && let Some(v) = self.viewer.as_mut()
        {
            v.last_index = idx;
        }
    }

    fn render_viewer(&mut self, vp: (f32, f32), window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.viewer.as_ref()?;
        let t = FluentTheme::of(cx);
        let is_live = self.agent.is_live();
        let image = self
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
        let pos = (
            self.selected_index().map(|i| i + 1).unwrap_or(0),
            self.visible.len(),
        );
        let weak = cx.entity().downgrade();
        let act = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| -> crate::views::viewer::ViewerAction {
            let weak = weak.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| f(this, window, cx));
            })
        };
        let on_nav = self.on_navigate.clone();
        let weak_replay = weak.clone();
        let weak_desc = weak.clone();
        let weak_close_desc = weak.clone();
        let cb = ViewerCallbacks {
            on_close: act(|this, window, cx| this.close_viewer(window, cx)),
            on_prev: act(|this, window, cx| this.viewer_go("left", window, cx)),
            on_next: act(|this, window, cx| this.viewer_go("right", window, cx)),
            on_toggle_full: act(|this, window, cx| this.viewer_toggle_full(window, cx)),
            on_toggle_details: act(|this, window, cx| {
                this.viewer_key_action(ViewerKey::ToggleDetails, window, cx)
            }),
            on_toggle_actual: act(|this, _window, cx| {
                if let Some(v) = this.viewer.as_mut() {
                    v.actual_size = !v.actual_size;
                    cx.notify();
                }
            }),
            on_copy_image: act(|this, window, cx| this.viewer_key_action(ViewerKey::CopyImage, window, cx)),
            on_copy_text: act(|this, window, cx| this.viewer_key_action(ViewerKey::CopyText, window, cx)),
            on_save: act(|this, window, cx| this.viewer_key_action(ViewerKey::Save, window, cx)),
            on_delete: act(|this, window, cx| this.viewer_key_action(ViewerKey::Delete, window, cx)),
            on_close_result: act(|this, _window, cx| {
                if let Some(v) = this.viewer.as_mut() {
                    v.result = None;
                    cx.notify();
                }
            }),
            detail: DetailCallbacks {
                on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                    let _ = weak_replay.update(cx, |this, cx| this.close_viewer(window, cx));
                    on_nav(Page::Replays, Some(format!("{replay_id}@{offset_ms}")), window, cx);
                }),
                on_describe: Rc::new(move |capture_id, _window, cx| {
                    let _ = weak_desc.update(cx, |this, cx| this.open_describe_dialog(&capture_id, cx));
                }),
                on_close_describe: Rc::new(move |_, _window, cx| {
                    let _ = weak_close_desc.update(cx, |this, cx| {
                        this.detail.describe_banner = None;
                        cx.notify();
                    });
                }),
            },
        };
        let input = ViewerInput {
            state,
            detail: &self.detail,
            image,
            pos,
            ai_enabled: self.agent.settings().ai.enabled,
            viewport: vp,
            scale: window.scale_factor(),
            can_save: true,
        };
        Some(render_capture_viewer(input, &t, cb))
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.close_dialog();
        self.thumbs.clear_live();
        flush_retired_images_later(cx);
        self.load_day(cx);
        cx.notify();
    }

    /// Close any dialog; a Describe dialog closed without Send ends its agent session (A4).
    fn close_dialog(&mut self) {
        if let Some(TimelineDialog::DescribeConfirm { preview, .. }) = self.dialog.take() {
            self.agent.describe_cancel(&preview.token);
        }
    }

    /// WinUI `TimelinePage.Unloaded` (`_vm.Clear(); _detail.Clear()`) and `UpdateLock` dropping the
    /// page: the day's items, the detail, decoded thumbnails/keyframes and any open dialog leave
    /// memory, and loads still in flight are discarded. The day picked stays.
    pub fn drop_data(&mut self, cx: &mut Context<Self>) {
        self.close_dialog();
        self.describe_seq = self.describe_seq.wrapping_add(1);
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        self.day_seq = self.day_seq.wrapping_add(1);
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.busy = false;
        self.loading_more = false;
        self.load_more_failed = false;
        self.truncated = false;
        self.all_items = Vec::new();
        self.items_rev = self.items_rev.wrapping_add(1);
        self.visible = Vec::new();
        self.period_total = 0;
        self.hour_counts = [0; 24];
        self.selected_id = None;
        self.detail.clear();
        self.error_message = None;
        self.save_result = None;
        self.viewer = None;
        self.thumbs.clear();
        flush_retired_images_later(cx);
        cx.notify();
    }

    /// Page left (navigation or window hidden).
    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.drop_data(cx);
    }

    /// B3/A3: BetterRecall locked (Lock, Panic, session lock): drop everything decrypted.
    pub fn on_lock(&mut self, cx: &mut Context<Self>) {
        self.drop_data(cx);
        self.locked = true;
    }

    pub fn on_removed(&mut self, ev: &br_contracts::RemovedEvent, cx: &mut Context<Self>) {
        // WinUI TimelinePage.OnRemoved: too many to list reloads the day.
        if ev.truncated {
            if let Some(v) = self.viewer.as_mut() {
                v.close_requested = true;
            }
            self.reload(cx);
            return;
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
        self.all_items.retain(|it| !matches(&it.id, it.ts));
        self.items_rev = self.items_rev.wrapping_add(1);
        self.hour_counts = compute_hour_counts(&self.filter.apply(&self.all_items));
        self.apply_hour_filter(cx);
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
        self.cal_year = day.year();
        self.cal_month = day.month();
        clear_timeline_popups(&mut self.cal_open, &mut self.filter_open, &mut self.card_menu);
        self.selected_hour = None;
        self.selected_id = None;
        self.detail.clear();
        self.grid_scroll.set_offset(point(px(0.0), px(0.0)));
        self.scroll_velocity.reset();
        self.load_day(cx);
        cx.notify();
    }

    fn load_day(&mut self, cx: &mut Context<Self>) {
        self.day_seq = self.day_seq.wrapping_add(1);
        let seq = self.day_seq;
        self.error_message = None;
        self.card_menu = None;
        let st = self.agent.status();
        self.pending_count = i64::from(st.queue.pending);
        if st.locked {
            self.busy = false;
            self.locked = true;
            self.all_items.clear();
            self.visible.clear();
            self.pauses.clear();
            self.hour_counts = [0; 24];
            self.selected_id = None;
            self.detail.clear();
            return;
        }
        self.locked = false;
        self.busy = true;
        self.loading_more = false;
        self.load_more_failed = false;
        self.truncated = false;

        // 0.4.5 part 2: page after page, newest first, until the day is complete (or
        // MAX_DAY_ITEMS); each page shows as it arrives.
        let (from, to) = local_day_utc_bounds(self.day);
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let mut page_to = to;
            let mut first = true;
            loop {
                let a = agent.clone();
                let with_pauses = first;
                let (res, pauses) = cx
                    .background_spawn(async move {
                        let items = a.timeline(from, page_to, PAGE_ITEMS);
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

    /// One page of the day arrived; returns where the next page ends, if one is due.
    fn take_page(
        &mut self,
        res: Result<Vec<crate::mock::CaptureMeta>, crate::mock::AgentError>,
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
            Ok(metas) => {
                let now = self.agent.now();
                let full = metas.len() >= PAGE_ITEMS;
                let page: Vec<CaptureItem> =
                    metas.iter().map(|m| CaptureItem::from_meta(m, now)).collect();
                if first {
                    self.all_items = page;
                } else {
                    append_page(&mut self.all_items, page);
                }
                self.items_rev = self.items_rev.wrapping_add(1);
                // The next page ends just after the oldest capture so far (`to` is exclusive),
                // so captures sharing that millisecond are not skipped; `append_page` drops the
                // ones already shown.
                let next_to = self
                    .all_items
                    .last()
                    .map(|i| i.ts + chrono::Duration::milliseconds(1));
                let more = full
                    && self.all_items.len() < MAX_DAY_ITEMS
                    && next_to.is_some_and(|t| t < page_to);
                self.truncated = full && !more;
                self.loading_more = more;
                self.load_more_failed = false;
                self.hour_counts = compute_hour_counts(&self.filter.apply(&self.all_items));
                if first {
                    self.apply_hour_filter(cx);
                } else {
                    self.refresh_visible();
                }
                if more { next_to } else { None }
            }
            Err(err) => {
                self.loading_more = false;
                if !first {
                    // A7: keep what arrived, but report the load failure rather than the 50,000 cap.
                    self.load_more_failed = true;
                    return None;
                }
                if err.kind == AgentErrorKind::Locked {
                    self.locked = true;
                } else {
                    self.error_message = Some(err.message);
                }
                self.all_items.clear();
                self.items_rev = self.items_rev.wrapping_add(1);
                self.visible.clear();
                self.period_total = 0;
                self.hour_counts = [0; 24];
                self.selected_id = None;
                self.detail.clear();
                None
            }
        }
    }

    /// `visible` again after more of the day arrived; the open detail stays as it is.
    fn refresh_visible(&mut self) {
        self.visible = filter_items_by_hour(&self.filter.apply(&self.all_items), self.selected_hour);
        self.period_total = count_items_in_hour(&self.all_items, self.selected_hour);
        if let Some(ref sel) = self.selected_id
            && !self.visible.iter().any(|i| &i.id == sel)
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

    fn apply_hour_filter(&mut self, cx: &mut Context<Self>) {
        self.visible = filter_items_by_hour(&self.filter.apply(&self.all_items), self.selected_hour);
        self.period_total = count_items_in_hour(&self.all_items, self.selected_hour);
        if let Some(ref sel_id) = self.selected_id.clone() {
            if let Some(item) = self.visible.iter().find(|i| &i.id == sel_id).cloned() {
                self.load_detail_for(item, cx);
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
        self.apply_hour_filter(cx);
        cx.notify();
    }

    fn select_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.visible.get(idx).cloned() {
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
        self.visible.iter().position(|i| i.id == id)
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
                        this.detail.detail_text = detail.text;
                        this.detail.fg_app = detail.fg_app;
                        this.detail.error_message = None;
                    }
                    Err(err) => {
                        this.detail.detail_text.clear();
                        this.detail.error_message = Some(err.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_item(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        let is_live = self.agent.is_live();
        let is_audio = item.is_audio();
        let id = item.id.clone();
        let app = item.app.clone();
        let title = item.title.clone();
        let fallback_snippet = item.snippet.clone();
        let cached_detail = (self.detail.item.as_ref().is_some_and(|cur| cur.id == id)
            && !self.detail.detail_text.is_empty())
        .then(|| self.detail.detail_text.clone());
        let assets_dir = self.assets_dir.clone();
        let agent = self.agent.clone();

        cx.spawn(async move |weak, cx| {
            enum Payload {
                Text(String),
                Png(Option<Vec<u8>>),
            }
            let payload = cx
                .background_spawn(async move {
                    if is_audio {
                        let text = if let Some(t) = cached_detail {
                            t
                        } else if let Ok(det) = agent.get_capture(&id) {
                            det.text
                        } else {
                            fallback_snippet
                        };
                        Payload::Text(text)
                    } else if is_live {
                        let png = agent
                            .keyframe(&id)
                            .ok()
                            .flatten()
                            .and_then(|raw| wire_image_to_png(&raw));
                        Payload::Png(png)
                    } else {
                        Payload::Png(Some(capture_png_bytes(
                            assets_dir.as_deref(),
                            &id,
                            &app,
                            &title,
                        )))
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let res = match payload {
                    Payload::Text(text) => clipboard::copy_text_excluded(&text),
                    Payload::Png(Some(png)) => clipboard::copy_png_excluded(&png),
                    Payload::Png(None) => {
                        this.error_message =
                            Some(tr("No image available for this capture.").to_string());
                        Err(tr("No image available for this capture.").to_string())
                    }
                };
                if let Some(v) = this.viewer.as_mut() {
                    v.result = Some(match res {
                        Ok(()) => (
                            InfoBarSeverity::Success,
                            tr("Copied. It stays out of clipboard history.").to_string(),
                        ),
                        Err(e) => (InfoBarSeverity::Error, trf("Copy failed: {0}", &[&e])),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A5: "Save as..." / Ctrl+S opens the save dialog (suggested name, the shell's Pictures
    /// folder; the dialog asks before replacing a file). Cancel writes nothing. The result shows
    /// in an InfoBar, with the launcher's "not encrypted" notice on success.
    fn save_item_copy(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        if self.save_picker_open {
            return;
        }
        let is_live = self.agent.is_live();
        let id = item.id.clone();
        let app = item.app.clone();
        let title = item.title.clone();
        let assets_dir = self.assets_dir.clone();
        let agent = self.agent.clone();
        let filename = format!("betterrecall-{id}.png");
        // No Pictures folder: Downloads, then the profile folder (sweep 9 review 8: never an
        // empty folder; never a silent %TEMP% write).
        let dir = crate::platform::save_dialog_dir();
        let picked = cx.prompt_for_new_path(&dir, Some(&filename));
        self.save_picker_open = true;

        cx.spawn(async move |weak, cx| {
            let picked = picked.await;
            let _ = weak.update(cx, |this, _| this.save_picker_open = false);
            let mut path = match picked {
                Ok(Ok(Some(p))) => p,
                Ok(Err(e)) => {
                    let msg = trf("Could not open the save dialog: {0}", &[&e]);
                    let _ = weak.update(cx, |this, cx| {
                        this.save_result = Some((InfoBarSeverity::Error, msg));
                        cx.notify();
                    });
                    return;
                }
                // Cancelled: nothing is written.
                _ => return,
            };
            // The dialog's overwrite prompt saw the name typed; an added extension is checked here.
            if path.extension().is_none() {
                path.set_extension("png");
                if path.exists() {
                    let shown = save_display_name(&path);
                    let _ = weak.update(cx, |this, cx| {
                        this.save_result = Some((
                            InfoBarSeverity::Error,
                            trf("{0} already exists. Nothing was saved.", &[&shown]),
                        ));
                        cx.notify();
                    });
                    return;
                }
            }
            let shown = save_display_name(&path);
            let res: Result<(), String> = cx
                .background_spawn(async move {
                    let png = if is_live {
                        match agent.keyframe(&id) {
                            Ok(Some(raw)) => wire_image_to_png(&raw)
                                .ok_or_else(|| tr("Could not decode image.").to_string())?,
                            Ok(None) => return Err(tr("Image unavailable.").to_string()),
                            Err(e) => return Err(e.message),
                        }
                    } else {
                        capture_png_bytes(assets_dir.as_deref(), &id, &app, &title)
                    };
                    std::fs::write(&path, png).map_err(|e| e.to_string())
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.save_result = Some(match res {
                    Ok(()) => (
                        InfoBarSeverity::Success,
                        trf("Saved {0}. The file is not encrypted.", &[&shown]),
                    ),
                    Err(e) => (
                        InfoBarSeverity::Error,
                        trf("Could not save {0}: {1}", &[&shown, &e]),
                    ),
                });
                if let Some(v) = this.viewer.as_mut() {
                    v.result = this.save_result.clone();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_delete_dialog(&mut self, scope: PurgeScope, label: String, cx: &mut Context<Self>) {
        self.card_menu = None;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.purge_preview(scope.clone()).map(|p| (scope, p)) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((scope, preview)) => {
                        let count = preview.rows.unwrap_or(1);
                        let (title_s, body_s) = delete_texts(&scope, &label, count);
                        // Sweep 12 Dc11: the 30 s preview token is not kept; Delete asks a fresh one.
                        this.dialog = Some(TimelineDialog::DeleteConfirm {
                            title: title_s,
                            body: body_s,
                            scope,
                            label: label.clone(),
                            rows: count,
                            round: 1,
                        });
                    }
                    Err(err) => {
                        this.error_message = Some(err.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_delete(
        &mut self,
        scope: PurgeScope,
        label: String,
        rows: usize,
        round: u8,
        cx: &mut Context<Self>,
    ) {
        self.dialog = None;
        let agent = self.agent.clone();
        let api_scope = scope.clone();
        cx.spawn(async move |weak, cx| {
            let fresh = cx
                .background_spawn(async move { purge_confirm_fresh(&*agent, api_scope, rows) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let res = match fresh {
                    FreshPurge::Done(r) => r,
                    FreshPurge::More(more) => {
                        // More captures match now: confirm that count before anything is deleted.
                        if round < PURGE_CONFIRM_ROUNDS {
                            let (title, body) = delete_texts(&scope, &label, more);
                            this.dialog = Some(TimelineDialog::DeleteConfirm {
                                title,
                                body,
                                scope,
                                label,
                                rows: more,
                                round: round + 1,
                            });
                        }
                        cx.notify();
                        return;
                    }
                };
                if let Err(err) = res {
                    this.error_message = Some(err.message);
                }
                this.load_day(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_describe_dialog(&mut self, capture_id: &str, cx: &mut Context<Self>) {
        self.card_menu = None;
        let id = capture_id.to_string();
        let agent = self.agent.clone();
        let seq = self.describe_seq;
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent
                        .describe_preview(&id)
                        .map_err(|e| (e, id))
                        .map(|preview| {
                            let image = preview
                                .bytes
                                .as_deref()
                                .and_then(decode_wire_image)
                                .map(|(img, _)| img);
                            (preview, image)
                        })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((preview, image)) => {
                        // Sweep 9 review 2: page dropped or locked while the preview ran: drop
                        // the screenshot and end the agent session instead of showing it.
                        if seq != this.describe_seq || this.locked || this.agent.status().locked {
                            this.agent.describe_cancel(&preview.token);
                            return;
                        }
                        // A newer preview already replaced the old agent session; nothing to cancel.
                        this.dialog = Some(TimelineDialog::DescribeConfirm { preview, image });
                    }
                    Err((err, id)) => {
                        this.detail.describe_banner = Some(DescribeBanner {
                            capture_id: id,
                            severity: InfoBarSeverity::Error,
                            title: tr("Describe failed").to_string(),
                            message: err.message,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_describe(&mut self, preview: &DescribePreview, cx: &mut Context<Self>) {
        // Send uses the session (closed after the reply), so this is not a cancel.
        self.dialog = None;
        flush_retired_images_later(cx);
        self.detail.describe_busy = true;
        cx.notify();
        let capture_id = preview.capture_id.clone();
        let token = preview.token.clone();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.describe_send(&token) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.detail.describe_busy = false;
                match res {
                    Ok(res) => {
                        this.detail.describe_banner = Some(DescribeBanner {
                            capture_id,
                            severity: InfoBarSeverity::Informational,
                            title: format!(
                                "{} ({})",
                                provider_display_name(&res.provider),
                                res.model
                            ),
                            message: res.text,
                        });
                    }
                    Err(err) => {
                        this.detail.describe_banner = Some(DescribeBanner {
                            capture_id,
                            severity: InfoBarSeverity::Error,
                            title: tr("Describe failed").to_string(),
                            message: err.message,
                        });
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
        self.cal_open = false;
        self.select_index(idx, cx);
        self.card_menu = Some(CardMenuState {
            item_idx: idx,
            anchor,
            highlighted: 0,
            keyboard,
        });
        cx.notify();
    }

    fn card_menu_item_count(&self, idx: usize) -> usize {
        let Some(item) = self.visible.get(idx) else {
            return 0;
        };
        let mut n = 1; // Copy
        if item.has_image() {
            n += 1; // Save as
        }
        n += 1; // Delete
        if !item.app.is_empty() {
            n += 1; // Delete all from app
        }
        if item.has_site() {
            n += 1; // Delete all from site
        }
        n
    }

    fn trigger_card_menu_action(&mut self, idx: usize, action_idx: usize, cx: &mut Context<Self>) {
        let Some(item) = self.visible.get(idx).cloned() else {
            self.card_menu = None;
            return;
        };
        let mut cursor = 0usize;
        if action_idx == cursor {
            self.card_menu = None;
            self.copy_item(&item, cx);
            cx.notify();
            return;
        }
        cursor += 1;
        if item.has_image() {
            if action_idx == cursor {
                self.card_menu = None;
                self.save_item_copy(&item, cx);
                cx.notify();
                return;
            }
            cursor += 1;
        }
        if action_idx == cursor {
            self.open_delete_dialog(PurgeScope::Id(item.id.clone()), String::new(), cx);
            return;
        }
        cursor += 1;
        if !item.app.is_empty() {
            if action_idx == cursor {
                let name = app_name(&item.app).to_string();
                self.open_delete_dialog(PurgeScope::App(item.app.clone()), name, cx);
                return;
            }
            cursor += 1;
        }
        if item.has_site() && action_idx == cursor {
            let site = item.site.clone();
            self.open_delete_dialog(PurgeScope::Site(site.clone()), site, cx);
        }
    }

    // ---------------- 0.4.4 item 6: filters ----------------

    /// Filters changed: recount the hours and refill the grid.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.hour_counts = compute_hour_counts(&self.filter.apply(&self.all_items));
        self.apply_hour_filter(cx);
        cx.notify();
    }

    fn filter_choices(&self, which: FilterBox) -> Vec<(String, String)> {
        match which {
            FilterBox::Type => TypeFilter::ALL
                .iter()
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
                        |a| app_name(a).to_string(),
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
            FilterBox::Type => TypeFilter::ALL
                .iter()
                .position(|&k| k == self.filter.kind)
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
            FilterBox::Type => self.filter.kind = TypeFilter::from_index(idx),
            FilterBox::App => self.filter.app = value,
            FilterBox::Site => self.filter.site = value,
        }
        self.filter_open = None;
        self.refilter(cx);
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
                InputState::new(window, cx).placeholder(tr("Filter by title, app or text"))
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
                    st.set_placeholder(tr("Filter by title, app or text"), window, cx)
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.filter_open = if this.filter_open == Some(which) {
                                None
                            } else {
                                Some(which)
                            };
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
                        .w(px(240.0))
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
            None,
            anchor.map(|b| f32::from(b.size.width)).unwrap_or(160.0),
            t,
            move |idx, _window, cx| {
                let _ = entity.update(cx, |this, cx| this.select_filter(which, idx, cx));
            },
        );
        let backdrop = div()
            .id("timeline-filter-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.filter_open = None;
                    cx.notify();
                }),
            );
        Some(match anchor {
            Some(b) => backdrop
                .child(
                    gpui::anchored()
                        .position(point(b.left(), b.bottom()))
                        .offset(point(px(0.0), px(4.0)))
                        .child(popup),
                )
                .into_any_element(),
            None => backdrop
                .flex()
                .items_center()
                .justify_center()
                .child(popup)
                .into_any_element(),
        })
    }

    fn message_text(&self) -> String {
        if let Some(ref err) = self.error_message {
            return err.clone();
        }
        // 0.4.4 item 6: with filters on, how many of the period's captures they keep.
        if self.filter.is_active() && !self.all_items.is_empty() {
            let text = filtered_count_text(self.visible.len(), self.period_total);
            return match self.selected_hour {
                Some(h) => format!("{text} · {}", format_hour_label(h)),
                None => text,
            };
        }
        let count = self.visible.len();
        if count == 0 {
            if self.pending_count > 0 {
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
        let item = self.visible.get(menu.item_idx)?.clone();
        let idx = menu.item_idx;

        let mut entries: Vec<MenuFlyoutEntry> = Vec::new();
        let copy_label = if item.is_audio() {
            tr("Copy text")
        } else {
            tr("Copy image")
        };
        let item_copy = item.clone();
        entries.push(MenuFlyoutEntry::Item {
            id: "tl-menu-copy",
            label: copy_label.into(),
            glyph: COPY,
            accelerator: Some("Ctrl+C"),
            on_click: menu_action(cx, move |this, cx| {
                this.card_menu = None;
                this.copy_item(&item_copy, cx);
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
                    this.save_item_copy(&item_save, cx);
                    cx.notify();
                }),
            });
        }

        entries.push(MenuFlyoutEntry::Separator);

        let del_id = item.id.clone();
        entries.push(MenuFlyoutEntry::DangerItem {
            id: "tl-menu-delete",
            label: tr("Delete").into(),
            glyph: DELETE,
            accelerator: Some("Del"),
            on_click: menu_action(cx, move |this, cx| {
                this.open_delete_dialog(PurgeScope::Id(del_id.clone()), String::new(), cx);
            }),
        });

        if !item.app.is_empty() {
            let raw_app = item.app.clone();
            let clean_app = app_name(&item.app).to_string();
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "tl-menu-del-app",
                label: trf("Delete all from {0}", &[&clean_app]).into(),
                glyph: DELETE,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    this.open_delete_dialog(
                        PurgeScope::App(raw_app.clone()),
                        clean_app.clone(),
                        cx,
                    );
                }),
            });
        }

        if item.has_site() {
            let site = item.site.clone();
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "tl-menu-del-site",
                label: trf("Delete all from {0}", &[&site]).into(),
                glyph: GLOBE,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    this.open_delete_dialog(PurgeScope::Site(site.clone()), site.clone(), cx);
                }),
            });
        }

        let _ = idx;
        let flyout = render_menu_flyout(
            entries,
            menu.keyboard.then_some(menu.highlighted),
            menu.keyboard,
            menu.keyboard,
            t,
        );
        let left_x = f32::from(menu.anchor.x).max(8.0);
        let top_y = f32::from(menu.anchor.y).max(8.0);

        Some(
            div()
                .id("timeline-menu-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.card_menu = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left_x))
                        .top(px(top_y))
                        .child(flyout),
                )
                .into_any_element(),
        )
    }

    fn render_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            TimelineDialog::DeleteConfirm {
                title: dlg_title,
                body: dlg_body,
                scope,
                label,
                rows,
                round,
            } => {
                let (scope, label, rows, round) = (scope.clone(), label.clone(), *rows, *round);
                Some(render_content_dialog(
                    "tl-del-dlg",
                    dlg_title.clone(),
                    body(dlg_body.clone())
                        .text_color(t.text_primary)
                        .into_any_element(),
                    tr("Delete"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_delete(scope.clone(), label.clone(), rows, round, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            TimelineDialog::DescribeConfirm { preview, image } => {
                let preview_clone = preview.clone();
                let provider_name = provider_display_name(&preview.provider).to_string();
                let mut info = v_flex().gap(px(8.0)).child(
                    body(trf(
                        "Send this screenshot to {0} ({1})? It will leave this PC.",
                        &[&provider_name, &preview.model],
                    ))
                    .text_color(t.text_primary),
                );
                if let Some(img) = image.clone() {
                    let src = CaptureImageSource::Fallback(img);
                    info = info.child(
                        div()
                            .w_full()
                            .h(px(180.0))
                            .rounded(px(6.0))
                            .bg(t.subtle_fill_secondary)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(src.into_img_element(ObjectFit::Contain).size_full()),
                    );
                }
                info = info.child(
                    caption(trf("Endpoint: {0}", &[&preview.endpoint])).text_color(t.text_secondary),
                );
                Some(render_content_dialog(
                    "tl-desc-dlg",
                    tr("Describe this capture with cloud AI?"),
                    info.into_any_element(),
                    tr("Send"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_describe(&preview_clone, cx);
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

    /// Grid columns from the last layout (before the first one, the estimate from the window).
    fn measured_grid_cols(&self) -> usize {
        let width = f32::from(self.grid_scroll.bounds().size.width);
        // Tiles are 232 wide with a 4 px gap inside 8 px right padding.
        if width > 0.0 {
            (((width - 8.0 + 4.0) / 236.0).floor() as usize).max(1)
        } else {
            self.last_grid_cols.max(1)
        }
    }

    /// Scrolls the grid so tile `idx` is fully shown (arrow keys, Home, End).
    fn scroll_index_into_view(&mut self, idx: usize) {
        let cols = self.grid_cols.max(1);
        let y = -f32::from(self.grid_scroll.offset().y);
        let h = f32::from(self.grid_scroll.bounds().size.height);
        if let Some(ny) = scroll_to_row(idx / cols, y, h, TILE_ROW_H, TILE_H) {
            self.grid_scroll.set_offset(point(px(0.0), px(-ny)));
        }
    }

    /// A2 / 0.4.5 part 2: thumbnails for the fetch window are pinned and fetched, nearest the
    /// viewport first, at most MAX_THUMB_FETCHES at once; decoded ones outside the keep window
    /// are dropped (scrolled far away) and fetched again when they come back.
    fn update_thumb_windows(&mut self, win: &TileWindows, cols: usize, cx: &mut Context<Self>) {
        let len = self.visible.len();
        let fetch = row_items(&win.fetch, cols, len);
        let keep = row_items(&win.keep, cols, len);
        let centre = (win.render.start + win.render.end) / 2;
        let mut pinned = std::collections::HashSet::new();
        let mut missing: Vec<(usize, String)> = Vec::new();
        for idx in fetch {
            let item = &self.visible[idx];
            if !item.has_image() {
                continue;
            }
            pinned.insert(ThumbnailCache::thumb_key(&item.id));
            if self
                .thumbs
                .resolve_thumb_nonblocking(true, None, &item.id, &item.app, &item.title)
                .is_none()
            {
                missing.push(((idx / cols).abs_diff(centre), item.id.clone()));
            }
        }
        let mut kept: std::collections::HashSet<String> = self.visible[keep]
            .iter()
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
                self.viewer_key_action(k, window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if let Some(menu) = self.card_menu.clone() {
            let count = self.card_menu_item_count(menu.item_idx);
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
                    self.trigger_card_menu_action(menu.item_idx, menu.highlighted, cx);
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

        if ctrl && key.eq_ignore_ascii_case("c") {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.visible.get(idx).cloned()
            {
                self.copy_item(&item, cx);
                cx.stop_propagation();
            }
            return;
        }

        if ctrl && key.eq_ignore_ascii_case("s") {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.visible.get(idx).cloned()
                && item.has_image()
            {
                self.save_item_copy(&item, cx);
                cx.stop_propagation();
            }
            return;
        }

        if key == "delete" {
            if let Some(idx) = self.selected_index()
                && let Some(item) = self.visible.get(idx).cloned()
            {
                self.open_delete_dialog(PurgeScope::Id(item.id), String::new(), cx);
                cx.stop_propagation();
            }
            return;
        }

        if (shift && key == "f10") || key == "menu" || key == "contextmenu" {
            if let Some(idx) = self.selected_index() {
                let cols = self.grid_cols.max(1);
                let col = idx % cols;
                let row = idx / cols;
                let anchor = point(
                    px(32.0 + col as f32 * 236.0),
                    px(220.0 + (row.min(2)) as f32 * 184.0),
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

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reconcile_viewer(window, cx);
        let t = FluentTheme::of(cx);
        let today = self.agent.now().with_timezone(&Local).date_naive();

        let ai_enabled = self.agent.settings().ai.enabled;
        let models_missing = self.agent.models_list().search_models_missing();
        let index_queue_text = {
            let st = self.agent.status();
            crate::mock::types::index_queue_banner_visible(&st)
                .then(|| crate::mock::types::index_queue_banner_text(&st))
        };

        // Estimate available page content width (from viewport minus expanded/compact nav pane).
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

        // Locked view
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
                    title(tr("Timeline"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(12.0)),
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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let agent = this.agent.clone();
                                    cx.spawn(async move |weak, cx| {
                                        let res = cx
                                            .background_spawn(
                                                async move { agent.unlock(Some("mock")) },
                                            )
                                            .await;
                                        let _ = weak.update(cx, |this, cx| {
                                            if res.is_ok() {
                                                this.load_day(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                )
                .into_any_element();
        }

        // Row 1: Day toolbar (PrevDay, DayPicker, NextDay, Today, Busy, MessageText)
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
                    .content(glyph_icon(CHEVRON_LEFT, 14.0).text_color(t.text_primary))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_day(prev_day, cx);
                    })),
            )
            .child(
                FluentCalendarDatePicker::new(
                    "timeline-day-picker",
                    format_short_naive_date(self.day),
                )
                .open(self.cal_open)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cal_open = !this.cal_open;
                    this.cal_year = this.day.year();
                    this.cal_month = this.day.month();
                    this.card_menu = None;
                    this.filter_open = None;
                    cx.notify();
                })),
            )
            .child(
                // Match WinUI TimelinePage: NextDay stays enabled on today (clicking is a safe no-op).
                FluentButton::new("timeline-next-day")
                    .accessible_name(tr("Next day"))
                    .size(px(38.0), px(27.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(CHEVRON_RIGHT, 14.0).text_color(t.text_primary))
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
                // WinUI Grid.Column="4" reserves 20x20 for ProgressRing even while inactive.
                div()
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex_shrink_0()
                    .when(self.busy || self.loading_more, |d| {
                        d.child(
                            crate::fluent::controls::FluentProgressRing::new("timeline-busy")
                                .size(20.0),
                        )
                    }),
            )
            .child(
                // Sweep 13 Part D: one line cut "Nothing indexed in this period yet. 1 capt..."
                // short next to the date controls. Three lines fit every message down to a
                // 1000 px window (Part E: two lines still cut off there).
                body(self.message_text())
                    .text_color(t.text_secondary)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .line_clamp(3)
                    .text_ellipsis(),
            );

        // Row 2: 24-hour histogram + Whole day toggle + 24-step slider with bottom ticks
        let max_count = self.hour_counts.iter().copied().max().unwrap_or(1).max(1);
        let selected_hour = self.selected_hour;
        let hour_bars = h_flex()
            .w_full()
            .h(px(56.0))
            .gap(px(2.0))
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
        let all_day_checked = self.selected_hour.is_none();
        let scrubber = v_flex()
            .w_full()
            .mt(px(4.0))
            .pr(px(24.0))
            .gap(px(2.0))
            .child(hour_bars)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child({
                        let weak_all = cx.entity().downgrade();
                        FluentToggleButton::new("timeline-all-day", all_day_checked)
                            .label(tr("Whole day"))
                            .on_toggle(move |checked, _, cx| {
                                let _ = weak_all.update(cx, |this, cx| {
                                    if checked {
                                        this.select_hour(None, cx);
                                    } else {
                                        this.select_hour(Some(this.slider_hour), cx);
                                    }
                                });
                            })
                    })
                    .child(div().flex_1().min_w_0().child({
                        let weak_sl = cx.entity().downgrade();
                        FluentSlider::new("timeline-hour-slider", 0.0, 23.0, slider_hour as f32)
                            .step(1.0)
                            .ticks(24)
                            .height(32.0)
                            .on_change(move |val, _, cx| {
                                let h = (val.round() as i32).clamp(0, 23) as u32;
                                let _ = weak_sl.update(cx, |this, cx| {
                                    if this.selected_hour != Some(h) || this.slider_hour != h {
                                        this.select_hour(Some(h), cx);
                                    }
                                });
                            })
                    })),
            );

        // Row 3: the CaptureTileTemplate grid. 0.4.5 part 2: only the rows near the viewport
        // are built (more ahead the faster it scrolls); the rest of the grid is two spacers,
        // so a day of 50,000 captures lays out like one screen.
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
            let item = &self.visible[idx];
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
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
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
                title(tr("Timeline"))
                    .text_color(t.text_primary)
                    .min_h(px(38.0))
                    .mb(px(12.0)),
            )
            .child(toolbar)
            .child(self.render_filter_row(window, cx))
            .child(scrubber)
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
            .when(models_missing, |d| {
                let on_nav = self.on_navigate.clone();
                d.child(
                    div().pr(px(24.0)).child(
                        FluentInfoBar::new(
                            "timeline-models-bar",
                            InfoBarSeverity::Warning,
                            tr(crate::mock::SEARCH_MODELS_MISSING_TITLE),
                            tr(crate::mock::SEARCH_MODELS_MISSING_TEXT),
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
                        .closable(false)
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

        // Right-hand DetailPane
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
                        this.open_describe_dialog(&capture_id, cx);
                    });
                }
            }),
            on_close_describe: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, _window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.detail.describe_banner = None;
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

        // Calendar popup overlay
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
                &t,
                cx.listener(move |this, _, _, cx| {
                    this.cal_year = prev_ym.0;
                    this.cal_month = prev_ym.1;
                    cx.notify();
                }),
                cx.listener(move |this, _, _, cx| {
                    this.cal_year = next_ym.0;
                    this.cal_month = next_ym.1;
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
            div()
                .id("timeline-cal-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cal_open = false;
                        cx.notify();
                    }),
                )
                .child(div().absolute().left(px(70.0)).top(px(94.0)).child(popup))
        });

        let menu_overlay = self.render_card_menu(&t, cx);
        let filter_overlay = self.render_filter_popup(&t, cx);
        let viewer_vp = if self.viewer.as_ref().is_some_and(|v| v.full_window) {
            (viewport_w, f32::from(window.viewport_size().height))
        } else {
            (content_w, f32::from(window.viewport_size().height))
        };
        let viewer_overlay = self.render_viewer(viewer_vp, window, cx);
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
                // Re-render detail inside narrow overlay with top-right CloseDetail button.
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
                                this.open_describe_dialog(&capture_id, cx);
                            });
                        }
                    }),
                    on_close_describe: Rc::new({
                        let weak = cx.entity().downgrade();
                        move |_, _window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.detail.describe_banner = None;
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
                                            glyph_icon(DISMISS, 12.0).text_color(t.text_primary),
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

/// Header count for a whole day. The status bar counts every capture kept, so this one says it
/// counts one day (sweep 12 V23: "113 captures" here beside "115 captures" there).
fn day_count_text(count: usize, is_today: bool) -> String {
    let n = count as i64;
    if is_today {
        trn(n, "{0} capture today", "{0} captures today")
    } else {
        trn(n, "{0} capture this day", "{0} captures this day")
    }
}

/// A4: close calendar, filter dropdown and card menu together on day change, leave or lock.
fn clear_timeline_popups(
    cal_open: &mut bool,
    filter_open: &mut Option<FilterBox>,
    card_menu: &mut Option<CardMenuState>,
) {
    *cal_open = false;
    *filter_open = None;
    *card_menu = None;
}

/// A7: toolbar count text distinguishing a failed page 2+ load from the 50,000 cap and in-progress paging.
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

/// Title and text of the Delete dialog for `count` captures of `scope`.
fn delete_texts(scope: &PurgeScope, label: &str, count: usize) -> (String, String) {
    match scope {
        PurgeScope::Id(_) => (
            tr("Delete this capture?").to_string(),
            tr("This capture will be permanently removed from your history.").to_string(),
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

    #[test]
    fn append_page_drops_captures_repeated_at_the_page_boundary() {
        let agent = MockAgent::new(MockOptions::default());
        // Any mock capture serves as a template; early in the local day "today" may have none yet.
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
        // Page 1 ends with two captures at the same time; page 2 repeats one of them.
        let mut items = vec![mk("a", 1), mk("b", 5), mk("c", 5)];
        append_page(&mut items, vec![mk("c", 5), mk("d", 5), mk("e", 9)]);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c", "d", "e"]);
        let mut empty = Vec::new();
        append_page(&mut empty, vec![mk("x", 1)]);
        assert_eq!(empty.len(), 1);
        assert_eq!(count_items_in_hour(&items, None), 5);
    }

    #[test]
    fn day_count_says_it_counts_one_day() {
        assert_eq!("113 captures today", day_count_text(113, true));
        assert_eq!("1 capture this day", day_count_text(1, false));
    }

    #[test]
    fn day_summary_separates_load_more_error_from_cap_and_loading() {
        let failed = day_summary_text(5_000, false, None, false, true, false);
        assert!(failed.contains("Could not load more of this day. Try again."), "{failed}");
        assert!(!failed.contains("50,000"), "{failed}");

        let capped = day_summary_text(50_000, false, None, true, false, false);
        assert!(capped.contains("50,000"), "{capped}");

        let loading = day_summary_text(5_000, true, None, false, false, true);
        assert!(loading.contains("loading more"), "{loading}");
    }

    #[test]
    fn clear_timeline_popups_resets_filter_calendar_and_menu() {
        let mut cal_open = true;
        let mut filter_open = Some(FilterBox::App);
        let mut card_menu = Some(CardMenuState {
            item_idx: 0,
            anchor: point(px(10.0), px(20.0)),
            highlighted: 0,
            keyboard: false,
        });
        clear_timeline_popups(&mut cal_open, &mut filter_open, &mut card_menu);
        assert!(!cal_open);
        assert_eq!(filter_open, None);
        assert!(card_menu.is_none());
    }

    #[test]
    fn hour_counts_and_filter_match_local_hours() {
        let agent = MockAgent::new(MockOptions::default());
        let today = agent.now().with_timezone(&Local).date_naive();
        let (from, to) = local_day_utc_bounds(today);
        let metas = agent.timeline(from, to, PAGE_ITEMS).unwrap();
        let now = agent.now();
        let items: Vec<CaptureItem> = metas
            .iter()
            .map(|m| CaptureItem::from_meta(m, now))
            .collect();
        let counts = compute_hour_counts(&items);
        let sum: usize = counts.iter().sum();
        assert_eq!(sum, items.len());
        if let Some((h, &c)) = counts.iter().enumerate().find(|(_, c)| **c > 0) {
            let filtered = filter_items_by_hour(&items, Some(h as u32));
            assert_eq!(filtered.len(), c);
        }
        assert_eq!(filter_items_by_hour(&items, None).len(), items.len());
    }
}

/// "by Claude Desktop, 14:05 to 14:35; by Cursor, 16:00 to 16:10" for the spans that overlap the
/// shown day (and hour, when one is picked); `None` when none do.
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
