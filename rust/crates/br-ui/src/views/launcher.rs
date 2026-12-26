// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `LauncherWindow` pixel-level port (`src/BetterRecall.UI/Views/LauncherWindow.xaml(.cs)`):
//! Borderless Mica search overlay (`1204×732` client DIPs), search box with IME & clear button,
//! Ask toggle & close button, 4 WinUI ComboBox filters + result summary line, grouped result grid

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

const SHOW_SETTLE: std::time::Duration = std::time::Duration::from_millis(600);
const START_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(20);
const TYPING_PAUSE: std::time::Duration = std::time::Duration::from_millis(120);
const VISUAL_RETRY_SECS: [u64; 3] = [4, 8, 16];

use chrono::Local;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ObjectFit, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::agent::AgentStart;
use crate::args::Page;
use crate::fluent::controls::{
    DropdownNav, FluentButton, FluentDropdownButton, FluentHyperlinkButton, FluentInfoBar, FluentProgressRing,
    FluentToggleButton, InfoBarSeverity, MenuActionHandler, MenuFlyoutEntry,
    focus_visual_shadows_inset, render_content_dialog, render_dropdown_popup, render_context_menu, render_menu_flyout,
};
use crate::fluent::icons::{
    CHAT, COPY, DELETE, DISMISS, GLOBE, HISTORY, SAVE_AS, SEARCH, glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{FONT_TEXT, body, body_strong, caption};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, CaptureItem, DescribePreview, FacetsReply, FreshPurge, KindFilter,
    PURGE_CONFIRM_ROUNDS, PurgeScope, purge_confirm_fresh,
    ResultGroup, ResultGroupKind, SearchQuery, TimeRange, app_name, friendly_error_text, provider_display_name,
    status_full_parts,
};
use crate::platform;
use crate::views::chat_view::ChatView;
use crate::views::detail_pane::{DescribeBanner, DetailCallbacks, DetailState, render_detail_pane};
use crate::mock::ReindexStatus;
use crate::views::reindex::pictures_may_have_changed;
use crate::views::templates::{
    CaptureImageSource, LiveImage, SharedImage, ThumbnailCache, capture_png_bytes,
    decode_wire_image, flush_retired_images, flush_retired_images_later, render_result_card,
    spawn_live_image_fetch, wire_image_to_png,
};
use crate::views::tile_window::scroll_to_row;
use crate::views::unlock::UnlockPanelView;
use crate::views::viewer::{
    ViewerCallbacks, ViewerInput, ViewerKey, ViewerState, opens_viewer,
    render_capture_viewer, viewer_key, viewer_step,
};

pub type ShowMainCallback = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;
pub type VisibilityChangedCb = Rc<dyn Fn(bool, &mut App)>;
type DropdownBounds = Rc<
    std::cell::RefCell<std::collections::HashMap<ActiveDropdown, gpui::Bounds<gpui::Pixels>>>,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ActiveDropdown {
    Range,
    Kind,
    App,
    Site,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeleteScope {
    One,
    App,
    Site,
}

#[derive(Debug, Clone)]
struct CardMenuState {
    item: CaptureItem,
    x: f32,
    y: f32,
    highlighted: Option<usize>,
    show_focus_ring: bool,
    compact: bool,
}

#[derive(Debug, Clone)]
enum ModalDialog {
    Delete {
        item: CaptureItem,
        scope: DeleteScope,
        rows: usize,
        round: u8,
    },
    Describe {
        preview: DescribePreview,
        image: Option<SharedImage>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusRegion {
    Search,
    Results,
    History,
}

#[derive(Default)]
struct SearchSlot {
    running: bool,
    again: bool,
}

impl SearchSlot {
    fn claim(&mut self) -> bool {
        self.again = self.running;
        !std::mem::replace(&mut self.running, true)
    }

    fn finish(&mut self) -> bool {
        self.running = false;
        std::mem::take(&mut self.again)
    }

    fn forget(&mut self) {
        self.again = false;
    }
}

fn visual_retry_wait(degraded: Option<&str>, tries: usize) -> Option<std::time::Duration> {
    let secs = VISUAL_RETRY_SECS.get(tries).filter(|_| degraded == Some("vector"))?;
    Some(std::time::Duration::from_secs(*secs))
}

fn search_wanted(query: &str, ask_mode: bool) -> bool {
    !ask_mode && !query.trim().is_empty()
}

pub struct LauncherView {
    agent: Arc<dyn AgentApi>,
    save_picker_open: bool,
    assets_dir: Option<PathBuf>,
    show_main_cb: ShowMainCallback,
    on_visibility_changed: Option<VisibilityChangedCb>,
    main_visible: Option<Rc<std::cell::Cell<bool>>>,
    capturable: bool,
    pending_open_menu: bool,
    search_seq: u64,
    search_key: Option<String>,
    search_slot: SearchSlot,
    visual_tries: usize,
    detail_seq: u64,
    facets_seq: u64,
    start_busy: bool,
    start_gen: u64,

    search_input: Entity<InputState>,
    root_focus: FocusHandle,
    results_focus: FocusHandle,
    results_scroll: gpui::ScrollHandle,
    history_focus: FocusHandle,

    is_shown: bool,
    shown_at: Option<std::time::Instant>,
    ask_mode: bool,
    chat_view: Entity<ChatView>,
    unlock_view: Entity<UnlockPanelView>,

    query_text: String,
    range: TimeRange,
    kind: KindFilter,
    app_filter: String,
    site_filter: String,
    facets: FacetsReply,
    history: Vec<String>,
    history_selected: Option<usize>,

    groups: Vec<ResultGroup>,
    flat_results: Vec<CaptureItem>,
    selected_index: Option<usize>,
    message_text: String,
    is_busy: bool,
    results_query: String,
    results_key: Option<String>,
    rerun_place: Option<ResultsPlace>,

    detail: DetailState,
    thumbs: ThumbnailCache,
    last_reindex: Option<ReindexStatus>,

    active_dropdown: Option<(ActiveDropdown, Option<usize>)>,
    dropdown_bounds: DropdownBounds,
    card_menu: Option<CardMenuState>,
    modal_dialog: Option<ModalDialog>,
    dialog_return_focus: Option<(Option<gpui::FocusHandle>, bool)>,
    describe_seq: u64,
    focus_region: FocusRegion,

    last_viewport_w: f32,
    last_viewport_h: f32,
    last_hint: &'static str,
    viewer: Option<ViewerState>,
    show_gen: u64,
    closing: Option<std::time::Instant>,
    close_seq: u64,

    _subscriptions: Vec<Subscription>,
}

#[derive(Debug, Default)]
struct ResultsPlace {
    selected: Option<String>,
    expanded: Vec<ResultGroupKind>,
}

fn expanded_kinds(groups: &[ResultGroup]) -> Vec<ResultGroupKind> {
    groups
        .iter()
        .filter(|g| g.visible().len() > ResultGroup::PREVIEW)
        .map(|g| g.kind)
        .collect()
}

fn regroup(items: Vec<CaptureItem>, expanded: &[ResultGroupKind]) -> Vec<ResultGroup> {
    let mut groups = ResultGroup::build(items);
    for g in groups.iter_mut().filter(|g| expanded.contains(&g.kind)) {
        g.show_all();
    }
    groups
}

fn show_selected(groups: &mut [ResultGroup], selected: Option<&str>) {
    let holds = |items: &[CaptureItem]| items.iter().any(|i| Some(i.id.as_str()) == selected);
    if let Some(g) = groups.iter_mut().find(|g| holds(&g.all) && !holds(g.visible())) {
        g.show_all();
    }
}

const CARD_H: f32 = 178.0;
const CARD_ROW_H: f32 = 182.0;
const GROUP_HEADER_H: f32 = 48.0;

fn card_place(groups: &[usize], cols: usize, flat_idx: usize) -> Option<(usize, usize, f32)> {
    let cols = cols.max(1);
    let mut first = 0usize;
    let mut y = 0.0f32;
    for &n in groups {
        y += GROUP_HEADER_H;
        if flat_idx < first + n {
            let local = flat_idx - first;
            let row = local / cols;
            return Some((row, local % cols, y + row as f32 * CARD_ROW_H));
        }
        y += n.div_ceil(cols) as f32 * CARD_ROW_H;
        first += n;
    }
    None
}

fn scroll_to_card(groups: &[usize], cols: usize, flat_idx: usize, scroll_y: f32, viewport_h: f32) -> Option<f32> {
    let (row, _, y) = card_place(groups, cols, flat_idx)?;
    let head = if row == 0 { GROUP_HEADER_H } else { 0.0 };
    scroll_to_row(1, scroll_y, viewport_h, y - head, CARD_H + head)
}

fn selection_after_change(before: &[String], at: usize, now: &[CaptureItem]) -> Option<usize> {
    let at = at.min(before.len());
    before[at..]
        .iter()
        .chain(before[..at].iter().rev())
        .find_map(|id| now.iter().position(|i| &i.id == id))
}

impl LauncherView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        agent: Arc<dyn AgentApi>,
        initial_query: Option<String>,
        assets_dir: Option<PathBuf>,
        capturable: bool,
        show_main_cb: ShowMainCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::presence::watch(crate::presence::Slot::Search, window, cx);
        let query_str = initial_query.clone().unwrap_or_default();
        let hint = crate::views::edition::search_hint(&agent.settings());
        let search_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder(hint);
            if !query_str.is_empty() {
                st.set_value(query_str.clone(), window, cx);
            }
            st
        });

        let root_focus = cx.focus_handle();
        let results_focus = cx.focus_handle().tab_stop(true);
        let history_focus = cx.focus_handle().tab_stop(true);

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe_in(
            &search_input,
            window,
            |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let next = state.read(cx).value().to_string();
                    if std::env::var_os("BR_UI_TRACE_INPUT").is_some() {
                        let cps: Vec<String> =
                            next.encode_utf16().map(|u| format!("{u:04X}")).collect();
                        eprintln!("input {} [{}]", next, cps.join(" "));
                    }
                    if this.ask_mode {
                        this.query_text = next;
                        cx.notify();
                        return;
                    }
                    if next != this.query_text {
                        this.query_text = next;
                        this.card_menu = None;
                        if !this.agent.status().locked {
                            this.search_after_typing(cx);
                        }
                    }
                }
                InputEvent::PressEnter { .. } => {
                    if this.ask_mode {
                        let q = this.query_text.trim().to_string();
                        if !q.is_empty()
                            && this.agent.settings().ai.enabled
                            && this.chat_view.update(cx, |v, cx| v.send_text(&q, window, cx))
                        {
                            this.query_text.clear();
                            this.search_input
                                .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        }
                        cx.notify();
                    } else if !this.agent.status().locked {
                        if !same_search(this.search_key.as_deref(), &this.current_search_key()) {
                            this.run_search(cx);
                        }
                        this.commit_history(cx);
                        cx.notify();
                    }
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.on_focus_lost(window, |this, window, cx| this.recover_focus(window, cx)));
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && this.is_shown
                && !this.has_modal_or_popup()
                && !this.agent.status().locked
            {
                if this.shown_at.is_some_and(|t| t.elapsed() < SHOW_SETTLE) {
                    br_core::Log::debug("search window: focus loss right after show ignored");
                } else {
                    br_core::Log::debug("search window: hidden after losing focus");
                    this.hide_launcher(window, cx);
                }
            }
            cx.notify();
        }));

        let show_main_for_chat = show_main_cb.clone();
        let weak_for_chat_hide = cx.entity().downgrade();
        let weak_for_chat_src = cx.entity().downgrade();
        let chat_view = cx.new(|cx| {
            ChatView::new(
                agent.clone(),
                Rc::new(move |window, cx| {
                    show_main_for_chat(Page::Settings, Some("ai".to_string()), window, cx);
                    let _ = weak_for_chat_hide.update(cx, |this, cx| {
                        this.hide_launcher(window, cx);
                    });
                }),
                Some(Rc::new(move |src, _window, cx| {
                    let _ = weak_for_chat_src.update(cx, |this, cx| {
                        let meta = crate::mock::CaptureMeta {
                            id: src.id.clone(),
                            ts: src.ts,
                            kind: src.kind,
                            app: src.app,
                            title: src.title,
                            monitor: 0,
                            duration_ms: 0,
                            has_thumb: true,
                            embedded: true,
                            site: src.site,
                            replay_id: src.replay_id,
                            replay_offset_ms: src.replay_offset_ms,
                        };
                        let item = CaptureItem::from_meta(&meta, this.agent.now());
                        this.load_detail(Some(item), cx);
                        cx.notify();
                    });
                })),
                None,
                window,
                cx,
            )
        });

        let weak_for_unlock = cx.entity().downgrade();
        let show_main_for_wipe = show_main_cb.clone();
        let weak_for_wipe_hide = cx.entity().downgrade();
        let unlock_view = cx.new(|cx| {
            UnlockPanelView::new(
                agent.clone(),
                Rc::new(move |window, cx| {
                    let _ = weak_for_unlock.update(cx, |this, cx| {
                        this.load_side_data(cx);
                        this.focus_search(window, cx);
                        if !this.query_text.trim().is_empty() {
                            this.run_search(cx);
                        }
                        cx.notify();
                    });
                }),
                Some(Rc::new(move |window, cx| {
                    show_main_for_wipe(Page::Danger, Some("wipe".to_string()), window, cx);
                    let _ = weak_for_wipe_hide.update(cx, |this, cx| {
                        this.hide_launcher(window, cx);
                    });
                })),
                window,
                cx,
            )
        });

        Self {
            agent,
            assets_dir,
            show_main_cb,
            on_visibility_changed: None,
            main_visible: None,
            capturable,
            pending_open_menu: false,
            search_seq: 0,
            search_key: None,
            search_slot: SearchSlot::default(),
            visual_tries: 0,
            detail_seq: 0,
            facets_seq: 0,
            start_busy: false,
            start_gen: 0,
            search_input,
            root_focus,
            results_focus,
            results_scroll: gpui::ScrollHandle::new(),
            history_focus,
            is_shown: false,
            shown_at: None,
            ask_mode: false,
            chat_view,
            unlock_view,
            query_text: query_str.clone(),
            range: TimeRange::Any,
            kind: KindFilter::All,
            app_filter: String::new(),
            site_filter: String::new(),
            facets: FacetsReply {
                apps: Vec::new(),
                sites: Vec::new(),
            },
            history: Vec::new(),
            history_selected: None,
            groups: Vec::new(),
            flat_results: Vec::new(),
            selected_index: None,
            message_text: String::new(),
            save_picker_open: false,
            is_busy: false,
            results_query: String::new(),
            results_key: None,
            rerun_place: None,
            detail: DetailState::default(),
            thumbs: ThumbnailCache::default(),
            last_reindex: None,
            active_dropdown: None,
            dropdown_bounds: Rc::default(),
            card_menu: None,
            modal_dialog: None,
            dialog_return_focus: None,
            describe_seq: 0,
            focus_region: FocusRegion::Search,
            last_viewport_w: 1204.0,
            last_viewport_h: 732.0,
            last_hint: hint,
            viewer: None,
            show_gen: 0,
            closing: None,
            close_seq: 0,
            _subscriptions: subscriptions,
        }
    }

    fn has_modal_or_popup(&self) -> bool {
        self.active_dropdown.is_some()
            || self.card_menu.is_some()
            || self.modal_dialog.is_some()
            || self.save_picker_open
            || self.viewer.is_some()
    }

    fn open_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.is_some()
            || self.ask_mode
            || self.agent.status().locked
            || matches!(
                self.agent.connection_state(),
                AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
            )
        {
            return;
        }
        let Some(idx) = self.selected_index.filter(|&i| i < self.flat_results.len()) else {
            return;
        };
        self.card_menu = None;
        self.active_dropdown = None;
        let mut state = ViewerState::new(cx.focus_handle().tab_stop(true));
        state.last_index = idx;
        window.focus(&state.focus, cx);
        self.viewer = Some(state);
        self.pin_viewer_keyframes(cx);
        self.fetch_viewer_info(cx);
        cx.notify();
    }

    fn pin_viewer_keyframes(&mut self, cx: &mut Context<Self>) {
        let mut keep = std::collections::HashSet::new();
        if let Some(item) = self.detail.item.as_ref() {
            keep.insert(ThumbnailCache::keyframe_key(&item.id));
        }
        if let Some(id) = self.viewer.as_ref().and_then(|v| v.prefetched.as_ref()) {
            keep.insert(ThumbnailCache::keyframe_key(id));
        }
        self.thumbs.set_pinned(keep.clone());
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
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

    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.take().is_none() {
            return;
        }
        let keep: std::collections::HashSet<String> = self
            .detail
            .item
            .iter()
            .map(|i| ThumbnailCache::keyframe_key(&i.id))
            .collect();
        self.thumbs.set_pinned(std::collections::HashSet::new());
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
        self.focus_region = FocusRegion::Results;
        window.focus(&self.results_focus, cx);
        cx.notify();
    }

    // PRIVACY: an open result that was removed lets go of its pinned keyframe too.
    fn drop_viewer(&mut self, cx: &mut Context<Self>) {
        if self.viewer.take().is_none() {
            return;
        }
        let keep = std::collections::HashSet::new();
        self.thumbs.set_pinned(keep.clone());
        if self.thumbs.release_keyframes_outside(&keep) {
            flush_retired_images_later(cx);
        }
    }

    fn recover_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_shown || self.modal_dialog.is_some() || self.agent.status().locked {
            return;
        }
        if let Some(v) = self.viewer.as_ref() {
            window.focus(&v.focus, cx);
        } else if self.ask_mode {
            window.focus(&self.root_focus, cx);
        } else if self.flat_results.is_empty() {
            self.focus_search(window, cx);
        } else {
            self.focus_region = FocusRegion::Results;
            window.focus(&self.results_focus, cx);
        }
    }

    fn viewer_go(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.flat_results.len();
        let Some(cur) = self.selected_index else {
            return;
        };
        let Some(next) = viewer_step(cur, len, key) else {
            return;
        };
        self.set_selected_index(Some(next), cx);
        self.scroll_selected_into_view();
        let ahead = match key {
            "left" | "end" => next.checked_sub(1),
            _ => (next + 1 < len).then_some(next + 1),
        };
        let prefetch = ahead
            .and_then(|i| self.flat_results.get(i))
            .filter(|i| i.has_image())
            .map(|i| i.id.clone());
        if let Some(ref id) = prefetch {
            self.schedule_keyframe_fetch(id.clone(), cx);
        }
        if let Some(v) = self.viewer.as_mut() {
            v.prefetched = prefetch;
            v.last_index = next;
            v.result = None;
            window.focus(&v.focus, cx);
        }
        self.pin_viewer_keyframes(cx);
        self.fetch_viewer_info(cx);
        cx.notify();
    }

    fn viewer_item(&self) -> Option<CaptureItem> {
        self.selected_index.and_then(|i| self.flat_results.get(i).cloned())
    }

    fn mirror_to_viewer(&mut self) {
        let msg = self.message_text.clone();
        if let Some(v) = self.viewer.as_mut()
            && !msg.is_empty()
        {
            v.result = Some((InfoBarSeverity::Informational, msg));
        }
    }

    fn viewer_key_action(&mut self, k: ViewerKey, window: &mut Window, cx: &mut Context<Self>) {
        match k {
            ViewerKey::Escape => self.close_viewer(window, cx),
            ViewerKey::Step(key) => self.viewer_go(key, window, cx),
            ViewerKey::ToggleFull => {
                if let Some(v) = self.viewer.as_mut() {
                    let on = !v.full_window;
                    v.set_full_window(on);
                    cx.notify();
                }
            }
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
            ViewerKey::CopyText => {
                let text = self.detail.detail_text.clone();
                if !text.trim().is_empty() {
                    self.message_text = match platform::clipboard::copy_text_excluded(&text) {
                        Ok(()) => tr("Copied. It stays out of clipboard history.").to_string(),
                        Err(e) => trf("Copy failed: {0}", &[&e]),
                    };
                    self.mirror_to_viewer();
                    cx.notify();
                }
            }
            ViewerKey::Save => {
                if let Some(item) = self.viewer_item() {
                    self.save_as_item(&item, cx);
                }
            }
            ViewerKey::Delete => {
                if let Some(item) = self.viewer_item() {
                    self.request_delete(item, DeleteScope::One, cx);
                }
            }
            ViewerKey::OsFullscreen | ViewerKey::Swallow => {}
        }
    }

    fn render_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let image_failed = image.is_none()
            && is_live
            && self
                .detail
                .item
                .as_ref()
                .is_some_and(|i| self.thumbs.keyframe_failed(&i.id));
        let pos = (
            self.selected_index.map(|i| i + 1).unwrap_or(0),
            self.flat_results.len(),
        );
        let weak = cx.entity().downgrade();
        let act = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| -> crate::views::viewer::ViewerAction {
            let weak = weak.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| f(this, window, cx));
            })
        };
        let show_main = self.show_main_cb.clone();
        let weak_replay = weak.clone();
        let weak_desc = weak.clone();
        let weak_close_desc = weak.clone();
        let cb = ViewerCallbacks {
            on_close: act(|this, window, cx| this.close_viewer(window, cx)),
            on_prev: act(|this, window, cx| this.viewer_go("left", window, cx)),
            on_next: act(|this, window, cx| this.viewer_go("right", window, cx)),
            on_toggle_full: act(|this, window, cx| this.viewer_key_action(ViewerKey::ToggleFull, window, cx)),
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
                    show_main(Page::Replays, Some(format!("{replay_id}@{offset_ms}")), window, cx);
                    let _ = weak_replay.update(cx, |this, cx| this.hide_launcher(window, cx));
                }),
                on_describe: Rc::new(move |capture_id, _window, cx| {
                    let _ = weak_desc.update(cx, |this, cx| this.request_describe(capture_id, cx));
                }),
                on_close_describe: Rc::new(move |_, _window, cx| {
                    let _ = weak_close_desc.update(cx, |this, cx| {
                        this.detail.close_describe();
                        cx.notify();
                    });
                }),
            },
        };
        let input = ViewerInput {
            state,
            detail: &self.detail,
            image,
            image_failed,
            pos,
            ai_enabled: self.agent.settings().ai.enabled,
            viewport: (self.last_viewport_w, self.last_viewport_h),
            scale: window.scale_factor(),
            can_save: true,
        };
        Some(render_capture_viewer(input, &t, cb))
    }

    pub fn set_main_visible_probe(&mut self, probe: Rc<std::cell::Cell<bool>>) {
        self.main_visible = Some(probe);
    }

    pub fn set_on_visibility_changed(&mut self, cb: VisibilityChangedCb) {
        self.on_visibility_changed = Some(cb);
    }

    pub fn set_capturable(&mut self, capturable: bool) {
        self.capturable = capturable;
    }

    pub fn on_status_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_shown && self.agent.status().locked {
            self.unlock_view.update(cx, |v, cx| v.follow_mode(window, cx));
        }
        let now = self.agent.status().reindex;
        if pictures_may_have_changed(self.last_reindex.as_ref(), now.as_ref()) {
            self.thumbs.clear_live();
            flush_retired_images_later(cx);
        }
        self.last_reindex = now;
        cx.notify();
    }

    pub fn on_connection_changed(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.agent.connection_state(),
            AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
        ) {
            self.start_busy = false;
        }
        cx.notify();
    }

    pub fn on_reconnected(&mut self, cx: &mut Context<Self>) {
        self.start_busy = false;
        if self.message_text == tr("Could not start BetterRecall.") {
            self.message_text.clear();
        }
        self.thumbs.clear_live();
        self.unlock_view.update(cx, |v, cx| v.load_code_status(cx));
        self.load_again(cx);
        cx.notify();
    }

    pub fn load_again(&mut self, cx: &mut Context<Self>) {
        if self.is_shown && !self.agent.status().locked {
            self.load_side_data(cx);
            if !self.query_text.trim().is_empty() {
                self.run_search(cx);
            }
        }
    }

    pub fn on_locked_changed(
        &mut self,
        locked: bool,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if locked {
            // PRIVACY: clear search results, query text, and thumbnails on lock and hide the launcher window. The first answer after a start is not a new lock: the window was just asked for, so it stays and shows the unlock page.
            self.drop_data();
            self.clear_query(window, cx);
            flush_retired_images_later(cx);
            if self.is_shown && first {
                self.unlock_view.update(cx, |v, cx| v.refresh(true, window, cx));
            } else if self.is_shown {
                br_core::Log::debug("search window: hidden by a lock");
                self.hide_launcher(window, cx);
            }
        } else {
            self.unlock_view.update(cx, |v, cx| v.wipe_inputs(window, cx));
        }
        if !locked && self.is_shown {
            self.load_side_data(cx);
            if !self.query_text.trim().is_empty() {
                self.run_search(cx);
            }
            self.focus_search_and_select_all(window, cx);
        }
        cx.notify();
    }

    // PRIVACY: evict purged captures from search results, detail pane, and thumbnails as soon as removal arrives.
    pub fn on_removed(&mut self, ev: &br_contracts::RemovedEvent, cx: &mut Context<Self>) {
        self.chat_view.update(cx, |v, cx| {
            v.apply_removed(ev, cx);
        });
        self.detail.forget_removed(ev);
        if matches!(&self.modal_dialog, Some(ModalDialog::Describe { preview, .. }) if crate::agent::removal_may_hold(ev, &preview.capture_id))
        {
            self.close_modal_dialog();
            flush_retired_images_later(cx);
        }
        if ev.truncated {
            self.drop_viewer(cx);
            if !self.flat_results.is_empty() && !self.query_text.trim().is_empty() {
                self.rerun_place = Some(self.results_place());
            }
            self.clear_results();
            self.card_menu = None;
            self.thumbs.clear_live();
            flush_retired_images_later(cx);
            self.detail.clear();
            if self.is_shown && !self.query_text.trim().is_empty() {
                self.run_search(cx);
            }
            cx.notify();
            return;
        }
        let matches = crate::agent::removed_match(ev);
        if self.card_menu.as_ref().is_some_and(|m| matches(&m.item.id, m.item.ts)) {
            self.card_menu = None;
        }
        for id in &ev.ids {
            self.thumbs.invalidate_capture(id);
        }
        let before: Vec<String> = self.flat_results.iter().map(|i| i.id.clone()).collect();
        for g in &mut self.groups {
            g.remove_where(|it| matches(&it.id, it.ts));
        }
        self.groups.retain(|g| g.total() > 0);
        self.rebuild_flat();
        let kept = self
            .selected_index
            .and_then(|i| selection_after_change(&before, i, &self.flat_results));
        if self.ask_mode {
            self.selected_index = kept;
            if self
                .detail
                .item
                .as_ref()
                .is_some_and(|d| ev.reason == "all" || matches(&d.id, d.ts))
            {
                self.load_detail(None, cx);
            }
            cx.notify();
            return;
        }
        let detail_removed = self
            .detail
            .item
            .as_ref()
            .is_some_and(|d| !self.flat_results.iter().any(|r| r.id == d.id));
        if detail_removed {
            self.set_selected_index(kept, cx);
            self.sync_viewer_after_removal(kept, cx);
        } else {
            self.selected_index = kept;
            if let (Some(v), Some(i)) = (self.viewer.as_mut(), kept) {
                v.last_index = i;
            }
        }
        if self.is_busy && !self.query_text.trim().is_empty() {
            self.run_search(cx);
        }
        cx.notify();
    }

    fn sync_viewer_after_removal(&mut self, next_sel: Option<usize>, cx: &mut Context<Self>) {
        if self.viewer.is_none() {
            return;
        }
        match next_sel {
            Some(i) => {
                if let Some(v) = self.viewer.as_mut() {
                    v.last_index = i;
                }
                self.pin_viewer_keyframes(cx);
                self.fetch_viewer_info(cx);
            }
            None => self.drop_viewer(cx),
        }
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

    pub fn on_settings_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.agent.settings();
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::set_launcher_topmost(hwnd, settings.ui.search_always_on_top);
        }
        self.chat_view.update(cx, |v, cx| v.refresh_ai_status(cx));
        cx.notify();
    }

    pub fn show_launcher(
        &mut self,
        query: Option<&str>,
        open_menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let always_on_top = self.agent.settings().ui.search_always_on_top;
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::configure_launcher_hwnd(hwnd);
            platform::center_launcher_on_cursor_monitor(
                hwnd,
                1204.0,
                732.0,
                window.scale_factor(),
            );
            platform::sync_layout_size(window, cx);
            platform::apply_display_affinity(hwnd, self.capturable);
            platform::set_launcher_topmost(hwnd, always_on_top);
            platform::show_hwnd(hwnd);
            // SAFETY: IsWindowVisible accepts any HWND and only reads window state.
            let visible = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() };
            br_core::Log::info(&format!("search window: shown, visible={visible}"));
        } else {
            br_core::Log::warn("search window: no window handle, cannot show");
        }
        window.activate();
        self.prepare_for_show(query, open_menu, window, cx);
    }

    pub fn prepare_for_show(
        &mut self,
        query: Option<&str>,
        open_menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_shown = true;
        self.closing = None;
        self.close_seq = self.close_seq.wrapping_add(1);
        self.show_gen = self.show_gen.wrapping_add(1);
        self.shown_at = Some(std::time::Instant::now());
        if let Some(ref cb) = self.on_visibility_changed {
            cb(true, cx);
        }
        self.active_dropdown = None;
        self.card_menu = None;
        self.close_modal_dialog();

        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                cx.background_spawn(async move {
                    agent.refresh_ai_status();
                    agent.refresh_status();
                })
                .await;
                let _ = weak.update(cx, |_this, cx| cx.notify());
            })
            .detach();
        }

        if self.agent.status().locked {
            self.drop_data();
            self.clear_query(window, cx);
            self.unlock_view.update(cx, |v, cx| v.refresh(true, window, cx));
            cx.notify();
            return;
        }

        self.load_side_data(cx);

        if let Some(q) = query {
            let trimmed_owned = q.to_string();
            self.query_text = trimmed_owned.clone();
            self.search_input.update(cx, |inp, cx| {
                inp.set_value(trimmed_owned, window, cx);
            });
        }

        if !self.query_text.trim().is_empty() {
            self.pending_open_menu = open_menu;
            self.run_search(cx);
        } else {
            self.pending_open_menu = false;
            self.forget_search();
            self.clear_results();
            self.detail.clear();
            self.message_text.clear();
        }

        if open_menu && let Some(first) = self.flat_results.first().cloned() {
            self.pending_open_menu = false;
            self.focus_region = FocusRegion::Results;
            window.focus(&self.root_focus, cx);
            self.card_menu = Some(CardMenuState {
                item: first,
                x: 282.0,
                y: 158.0,
                highlighted: None,
                show_focus_ring: false,
                compact: false,
            });
        } else if !open_menu {
            self.focus_search_and_select_all(window, cx);
        }

        cx.notify();
    }

    pub fn toggle_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match toggle_action(self.is_shown && self.closing.is_none(), window.is_window_active()) {
            ToggleAction::Hide => self.hide_launcher(window, cx),
            ToggleAction::Focus => self.focus_shown_launcher(window, cx),
            ToggleAction::Show => self.show_launcher(None, false, window, cx),
        }
    }

    fn focus_shown_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::apply_display_affinity(hwnd, self.capturable);
            platform::show_hwnd(hwnd);
        }
        window.activate();
        self.shown_at = Some(std::time::Instant::now());
        cx.notify();
    }

    pub fn hide_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_shown || crate::motion::is_reduced(cx) || self.agent.status().locked {
            self.finish_hide_launcher(window, cx);
            return;
        }
        if self.closing.is_some() {
            return;
        }
        self.closing = Some(std::time::Instant::now());
        self.close_seq = self.close_seq.wrapping_add(1);
        let seq = self.close_seq;
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(crate::motion::EXIT_FAST).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.close_seq == seq {
                    this.finish_hide_launcher(window, cx);
                }
            });
        })
        .detach();
    }

    fn finish_hide_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing = None;
        if !self.query_text.trim().is_empty() && !self.flat_results.is_empty() {
            self.commit_history(cx);
        }
        self.is_shown = false;
        self.pending_open_menu = false;
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::exclude_before_hide(hwnd);
        }
        window.set_visible(false);
        platform::schedule_hover_check(window, cx);
        self.chat_view.update(cx, |v, cx| v.reset(window, cx));
        self.unlock_view.update(cx, |v, cx| v.wipe_inputs(window, cx));
        self.drop_data();
        flush_retired_images_later(cx);
        if let Some(ref cb) = self.on_visibility_changed {
            cb(false, cx);
        }
        cx.notify();
    }

    fn close_modal_dialog(&mut self) {
        if let Some(ModalDialog::Describe { preview, .. }) = self.modal_dialog.take() {
            self.agent.describe_cancel(&preview.token);
        }
    }

    pub fn drop_data(&mut self) {
        self.viewer = None;
        self.ask_mode = false;
        self.active_dropdown = None;
        self.card_menu = None;
        self.close_modal_dialog();
        self.describe_seq = self.describe_seq.wrapping_add(1);
        self.forget_search();
        self.facets_seq = self.facets_seq.wrapping_add(1);
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.results_key = None;
        self.rerun_place = None;
        self.clear_results();
        self.history.clear();
        self.history_selected = None;
        self.facets = FacetsReply {
            apps: Vec::new(),
            sites: Vec::new(),
        };
        self.detail.clear();
        self.thumbs.clear();
        self.message_text.clear();
    }

    fn forget_search(&mut self) {
        self.search_seq = self.search_seq.wrapping_add(1);
        self.search_slot.forget();
        self.search_key = None;
        self.visual_tries = 0;
        self.is_busy = false;
    }

    fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_text.clear();
        self.search_input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_region = FocusRegion::Search;
        let handle = self.search_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    pub fn focus_search_and_select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_region = FocusRegion::Search;
        let has_query = !self.query_text.is_empty();
        self.search_input.update(cx, |inp, cx| {
            inp.focus(window, cx);
            if has_query {
                inp.select_all(window, cx);
            }
        });
    }

    fn load_side_data(&mut self, cx: &mut Context<Self>) {
        self.facets_seq = self.facets_seq.wrapping_add(1);
        let seq = self.facets_seq;
        let now = self.agent.now();
        let (from, to) = self.range.bounds(now);
        let to_eff = from.map(|_| to.unwrap_or_else(|| now + chrono::Duration::minutes(1)));
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let (hist, facets) = cx
                .background_spawn(async move {
                    let h = agent.history().unwrap_or_default();
                    let f = agent.facets(from, to_eff).unwrap_or(FacetsReply {
                        apps: Vec::new(),
                        sites: Vec::new(),
                    });
                    (h, f)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if seq != this.facets_seq {
                    return;
                }
                this.history = hist.into_iter().map(|h| h.q).collect();
                this.facets = facets;
                cx.notify();
            });
        })
        .detach();
    }

    fn load_facets(&mut self, cx: &mut Context<Self>) {
        self.facets_seq = self.facets_seq.wrapping_add(1);
        let seq = self.facets_seq;
        let now = self.agent.now();
        let (from, to) = self.range.bounds(now);
        let to_eff = from.map(|_| to.unwrap_or_else(|| now + chrono::Duration::minutes(1)));
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let facets = cx
                .background_spawn(async move {
                    agent.facets(from, to_eff).unwrap_or(FacetsReply {
                        apps: Vec::new(),
                        sites: Vec::new(),
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if seq != this.facets_seq {
                    return;
                }
                this.facets = facets;
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_results(&mut self) {
        self.groups.clear();
        self.flat_results.clear();
        self.selected_index = None;
    }

    fn rebuild_flat(&mut self) {
        self.flat_results.clear();
        for g in &self.groups {
            self.flat_results.extend(g.visible().iter().cloned());
        }
    }

    fn total_result_count(&self) -> usize {
        self.groups.iter().map(ResultGroup::total).sum()
    }

    fn current_search_key(&self) -> String {
        format!(
            "{:?}",
            (
                self.query_text.trim(),
                self.range,
                self.kind,
                self.app_filter.trim(),
                self.site_filter.trim(),
            )
        )
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        if self.expect_search(cx) {
            self.start_search(cx);
        }
    }

    fn search_after_typing(&mut self, cx: &mut Context<Self>) {
        if !self.expect_search(cx) {
            return;
        }
        self.search_key = None;
        let seq = self.search_seq;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = weak.update(cx, |this, cx| {
                if seq == this.search_seq {
                    this.start_search(cx);
                }
            });
        })
        .detach();
    }

    fn retry_visual_search(&mut self, degraded: Option<&str>, cx: &mut Context<Self>) {
        let Some(wait) = visual_retry_wait(degraded, self.visual_tries) else {
            return;
        };
        self.visual_tries += 1;
        let seq = self.search_seq;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(wait).await;
            let _ = weak.update(cx, |this, cx| {
                if seq != this.search_seq || !this.is_shown || this.agent.status().locked {
                    return;
                }
                if this.viewer.is_some() {
                    this.visual_tries -= 1;
                    this.retry_visual_search(Some("vector"), cx);
                } else {
                    this.start_search(cx);
                }
            });
        })
        .detach();
    }

    fn expect_search(&mut self, cx: &mut Context<Self>) -> bool {
        self.forget_search();
        let empty = self.query_text.trim().is_empty();
        if empty {
            self.results_key = None;
            self.clear_results();
            self.detail.clear();
            self.message_text = tr("Type to search. Arrow keys move, Esc hides.").to_string();
        }
        self.is_busy = search_wanted(&self.query_text, self.ask_mode);
        cx.notify();
        self.is_busy
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
        if !search_wanted(&self.query_text, self.ask_mode) {
            return;
        }
        self.search_key = Some(self.current_search_key());
        if !self.search_slot.claim() {
            return;
        }
        let seq = self.search_seq;
        let q_text: String = self.query_text.trim().chars().take(1024).collect();
        let now = self.agent.now();
        let (from, to) = self.range.bounds(now);
        let query = SearchQuery {
            q: q_text.clone(),
            limit: 60,
            from,
            to,
            app: (!self.app_filter.trim().is_empty()).then(|| self.app_filter.trim().to_string()),
            site: (!self.site_filter.trim().is_empty())
                .then(|| self.site_filter.trim().to_string()),
            kinds: self.kind.capture_kinds(),
            mode: crate::mock::SearchMode::Hybrid,
        };

        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.search(&query) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.search_slot.finish() {
                    this.start_search(cx);
                    return;
                }
                if seq != this.search_seq {
                    return;
                }
                let retry = this.visual_tries > 0;
                if retry && this.viewer.is_some() {
                    this.visual_tries -= 1;
                    this.retry_visual_search(Some("vector"), cx);
                    return;
                }
                let stored = this.rerun_place.take();
                let same = this.results_key == this.search_key;
                let place = if same {
                    stored.unwrap_or_else(|| this.results_place())
                } else {
                    ResultsPlace {
                        selected: this.viewer.as_ref().and_then(|_| this.viewer_item()).map(|i| i.id),
                        expanded: Vec::new(),
                    }
                };
                match res {
                    Ok(resp) => {
                        let items: Vec<CaptureItem> = resp
                            .results
                            .iter()
                            .map(|h| CaptureItem::from_hit(h, &q_text, now))
                            .collect();
                        this.groups = regroup(items, &place.expanded);
                        if retry && this.selected_index != Some(0) {
                            show_selected(&mut this.groups, place.selected.as_deref());
                        }
                        this.results_query = q_text.clone();
                        this.results_key = this.search_key.clone();
                        this.rebuild_flat();
                        let total = this.total_result_count();
                        let images = crate::views::edition::is_on(br_contracts::Feature::ImageSearch, &this.agent.settings());
                        let message = if images { result_message } else { result_message_without_images };
                        this.message_text = message(total, resp.degraded.as_deref());
                        let kept_at = place
                            .selected
                            .and_then(|id| this.flat_results.iter().position(|i| i.id == id));
                        if retry && kept_at.is_some() {
                            this.selected_index = kept_at;
                        } else {
                            this.set_selected_index(kept_at.or(Some(0)), cx);
                        }
                        this.sync_viewer_after_removal(kept_at, cx);
                        if !same || kept_at.is_none() {
                            this.results_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                            this.scroll_selected_into_view();
                        }
                        if this.pending_open_menu {
                            this.pending_open_menu = false;
                            if let Some(first) = this.flat_results.first().cloned() {
                                this.focus_region = FocusRegion::Results;
                                this.card_menu = Some(CardMenuState {
                                    item: first,
                                    x: 282.0,
                                    y: 158.0,
                                    highlighted: None,
                                    show_focus_ring: false,
                                    compact: false,
                                });
                            }
                        }
                        this.retry_visual_search(resp.degraded.as_deref(), cx);
                    }
                    Err(_) if retry => this.retry_visual_search(Some("vector"), cx),
                    Err(err) => {
                        this.pending_open_menu = false;
                        this.drop_viewer(cx);
                        this.clear_results();
                        this.detail.clear();
                        this.message_text = err.message;
                        this.search_key = None;
                        this.results_key = None;
                    }
                }
                this.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn set_selected_index(&mut self, next: Option<usize>, cx: &mut Context<Self>) {
        self.selected_index = next.filter(|&i| i < self.flat_results.len());
        let item = self
            .selected_index
            .and_then(|i| self.flat_results.get(i).cloned());
        self.load_detail(item, cx);
    }

    fn load_detail(&mut self, item: Option<CaptureItem>, cx: &mut Context<Self>) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        let seq = self.detail_seq;
        let Some(item) = item else {
            self.detail.clear();
            return;
        };
        if self.agent.is_live() && !item.is_audio() {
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
                    Ok(d) => {
                        this.detail.detail_text = d.text;
                        this.detail.fg_app = d.fg_app;
                        this.detail.error_message = None;
                    }
                    Err(e) => {
                        this.detail.detail_text.clear();
                        this.detail.error_message = Some(e.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn expand_group(&mut self, group_idx: usize, cx: &mut Context<Self>) {
        let selected_id = self
            .selected_index
            .and_then(|i| self.flat_results.get(i))
            .map(|it| it.id.clone());
        if let Some(g) = self.groups.get_mut(group_idx) {
            g.show_all();
        }
        self.rebuild_flat();
        let next_sel = selected_id.and_then(|id| self.flat_results.iter().position(|i| i.id == id));
        self.selected_index = next_sel;
        cx.notify();
    }

    fn commit_history(&mut self, cx: &mut Context<Self>) {
        let q = self.query_text.trim().to_string();
        if q.is_empty() || q.len() > 1024 {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let add = q.clone();
            let ok = cx.background_spawn(async move { agent.history_add(&add).is_ok() }).await;
            if ok {
                let _ = weak.update(cx, |this, cx| {
                    if this.is_shown && !this.agent.status().locked {
                        this.history.retain(|h| h != &q);
                        this.history.insert(0, q);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn show_history(&self) -> bool {
        !self.ask_mode
            && self.query_text.trim().is_empty()
            && !self.history.is_empty()
            && !self.agent.status().locked
    }

    fn app_options(&self) -> Vec<(String, String)> {
        let mut opts = vec![(tr("All apps").to_string(), String::new())];
        let mut found = self.app_filter.is_empty();
        for f in &self.facets.apps {
            let label = format!("{} ({})", app_name(&f.name), f.count);
            if f.name.eq_ignore_ascii_case(&self.app_filter) {
                found = true;
            }
            opts.push((label, f.name.clone()));
        }
        if !found && !self.app_filter.is_empty() {
            opts.push((app_name(&self.app_filter).to_string(), self.app_filter.clone()));
        }
        opts
    }

    fn site_options(&self) -> Vec<(String, String)> {
        let mut opts = vec![(tr("All websites").to_string(), String::new())];
        let mut found = self.site_filter.is_empty();
        let app = self.app_filter.trim();
        let narrowed = (!app.is_empty() && !self.groups.is_empty())
            .then(|| sites_seen_with_app(self.groups.iter().flat_map(|g| g.all.iter()), app));
        for f in narrowed.as_ref().unwrap_or(&self.facets.sites) {
            let label = format!("{} ({})", f.name, f.count);
            if f.name.eq_ignore_ascii_case(&self.site_filter) {
                found = true;
            }
            opts.push((label, f.name.clone()));
        }
        if !found && !self.site_filter.is_empty() {
            opts.push((self.site_filter.clone(), self.site_filter.clone()));
        }
        opts
    }

    fn dropdown_items(&self, which: ActiveDropdown) -> (Vec<SharedString>, usize) {
        match which {
            ActiveDropdown::Range => {
                let items = TimeRange::ALL
                    .iter()
                    .map(|r| SharedString::from(r.label()))
                    .collect();
                let sel = TimeRange::ALL
                    .iter()
                    .position(|&r| r == self.range)
                    .unwrap_or(0);
                (items, sel)
            }
            ActiveDropdown::Kind => {
                let items = KindFilter::ALL
                    .iter()
                    .map(|k| SharedString::from(k.label()))
                    .collect();
                let sel = KindFilter::ALL
                    .iter()
                    .position(|&k| k == self.kind)
                    .unwrap_or(0);
                (items, sel)
            }
            ActiveDropdown::App => {
                let opts = self.app_options();
                let sel = opts
                    .iter()
                    .position(|(_, tag)| tag.eq_ignore_ascii_case(&self.app_filter))
                    .unwrap_or(0);
                let items = opts.into_iter().map(|(l, _)| SharedString::from(l)).collect();
                (items, sel)
            }
            ActiveDropdown::Site => {
                let opts = self.site_options();
                let sel = opts
                    .iter()
                    .position(|(_, tag)| tag.eq_ignore_ascii_case(&self.site_filter))
                    .unwrap_or(0);
                let items = opts.into_iter().map(|(l, _)| SharedString::from(l)).collect();
                (items, sel)
            }
        }
    }

    fn keyed_dropdown(
        &self,
        button: FluentDropdownButton,
        which: ActiveDropdown,
        cx: &Context<Self>,
    ) -> FluentDropdownButton {
        let (items, sel) = self.dropdown_items(which);
        let hi = self.active_dropdown.filter(|(w, _)| *w == which).and_then(|(_, hi)| hi);
        button.keyboard(
            items.len(),
            Some(sel),
            hi,
            cx.listener(move |this, nav: &DropdownNav, _, cx| this.dropdown_nav(which, *nav, cx)),
        )
    }

    fn dropdown_nav(&mut self, which: ActiveDropdown, nav: DropdownNav, cx: &mut Context<Self>) {
        let open = self.active_dropdown.is_some_and(|(w, _)| w == which);
        match nav {
            DropdownNav::Open(hi) => {
                self.card_menu = None;
                self.active_dropdown = Some((which, hi));
            }
            DropdownNav::Move(i) if open => self.active_dropdown = Some((which, Some(i))),
            DropdownNav::Pick(i) => {
                self.select_dropdown_item(which, i, cx);
                return;
            }
            DropdownNav::Close if open => self.active_dropdown = None,
            _ => return,
        }
        cx.notify();
    }

    fn select_dropdown_item(&mut self, which: ActiveDropdown, idx: usize, cx: &mut Context<Self>) {
        match which {
            ActiveDropdown::Range => {
                let next = TimeRange::from_index(idx);
                if next != self.range {
                    self.range = next;
                    if !self.agent.status().locked {
                        self.load_facets(cx);
                    }
                }
            }
            ActiveDropdown::Kind => {
                self.kind = KindFilter::from_index(idx);
            }
            ActiveDropdown::App => {
                let opts = self.app_options();
                self.app_filter = opts.get(idx).map(|(_, t)| t.clone()).unwrap_or_default();
            }
            ActiveDropdown::Site => {
                let opts = self.site_options();
                self.site_filter = opts.get(idx).map(|(_, t)| t.clone()).unwrap_or_default();
            }
        }
        self.active_dropdown = None;
        if !self.query_text.trim().is_empty() && !self.agent.status().locked {
            self.run_search(cx);
        } else {
            cx.notify();
        }
    }

    fn copy_item(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        let is_live = self.agent.is_live();
        let has_image = item.has_image();
        let id = item.id.clone();
        let app = item.app.clone();
        let title = item.title.clone();
        let fallback_title = item.display_title().to_string();
        let assets_dir = self.assets_dir.clone();
        let agent = self.agent.clone();
        let copy_seq = self.search_seq;

        cx.spawn(async move |weak, cx| {
            enum CopyPayload {
                Image(Option<Vec<u8>>),
                Text(String),
            }
            let payload = cx
                .background_spawn(async move {
                    if has_image {
                        let png = if is_live {
                            agent
                                .keyframe(&id)
                                .ok()
                                .flatten()
                                .and_then(|raw| wire_image_to_png(&raw))
                        } else {
                            Some(capture_png_bytes(
                                assets_dir.as_deref(),
                                &id,
                                &app,
                                &title,
                            ))
                        };
                        CopyPayload::Image(png)
                    } else {
                        let text = agent
                            .get_capture(&id)
                            .ok()
                            .map(|d| d.text)
                            .filter(|t| !t.is_empty())
                            .unwrap_or(fallback_title);
                        CopyPayload::Text(text)
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.agent.status().locked || this.search_seq != copy_seq {
                    this.message_text = if this.agent.status().locked {
                        tr("BetterRecall locked before it was done, so nothing was written.")
                    } else {
                        tr("The results changed before the copy finished, so nothing was copied.")
                    }
                    .to_string();
                    this.mirror_to_viewer();
                    cx.notify();
                    return;
                }
                let res = match payload {
                    CopyPayload::Image(Some(png)) => platform::clipboard::copy_png_excluded(&png),
                    CopyPayload::Image(None) => {
                        Err(tr("No image available for this capture.").to_string())
                    }
                    CopyPayload::Text(text) => platform::clipboard::copy_text_excluded(&text),
                };
                this.message_text = match res {
                    Ok(()) => tr("Copied. It stays out of clipboard history.").to_string(),
                    Err(e) => trf("Copy failed: {0}", &[&e]),
                };
                this.mirror_to_viewer();
                cx.notify();
            });
        })
        .detach();
    }

    fn save_as_item(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        let stamp = item
            .ts
            .with_timezone(&Local)
            .format("%Y-%m-%d %H%M%S")
            .to_string();
        let ext = if item.has_image() { "png" } else { "txt" };
        let file_name = format!("BetterRecall {stamp}.{ext}");
        if self.agent.is_live() {
            self.save_as_item_live(item, file_name, ext, cx);
            return;
        }

        let target_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join("Downloads"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let full_path = target_dir.join(&file_name);

        let is_live = self.agent.is_live();
        let has_image = item.has_image();
        let id = item.id.clone();
        let app = item.app.clone();
        let title = item.title.clone();
        let fallback_title = item.display_title().to_string();
        let assets_dir = self.assets_dir.clone();
        let agent = self.agent.clone();

        cx.spawn(async move |weak, cx| {
            let write_res: Result<(), String> = cx
                .background_spawn(async move {
                    if agent.status().locked {
                        return Err(tr("BetterRecall locked before it was done, so nothing was written.").to_string());
                    }
                    if has_image {
                        let png = if is_live {
                            agent
                                .keyframe(&id)
                                .map_err(|e| e.message)?
                                .and_then(|raw| wire_image_to_png(&raw))
                                .ok_or_else(|| tr("Image unavailable.").to_string())?
                        } else {
                            capture_png_bytes(assets_dir.as_deref(), &id, &app, &title)
                        };
                        std::fs::write(&full_path, png).map_err(|e| e.to_string())
                    } else {
                        let text = agent
                            .get_capture(&id)
                            .map(|d| d.text)
                            .unwrap_or(fallback_title);
                        std::fs::write(&full_path, text).map_err(|e| e.to_string())
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.message_text = match write_res {
                    Ok(()) => trf("Saved {0}. The file is not encrypted.", &[&file_name]),
                    Err(e) if is_live => e,
                    Err(_) => tr("Something went wrong in the agent.").to_string(),
                };
                this.mirror_to_viewer();
                cx.notify();
            });
        })
        .detach();
    }

    fn save_as_item_live(
        &mut self,
        item: &CaptureItem,
        file_name: String,
        ext: &'static str,
        cx: &mut Context<Self>,
    ) {
        let start_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join("Downloads"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let Some(hold) = crate::platform::claim_file_dialog() else {
            return;
        };
        let picked = cx.prompt_for_new_path(&start_dir, Some(&file_name));
        self.save_picker_open = true;
        let has_image = item.has_image();
        let id = item.id.clone();
        let agent = self.agent.clone();

        cx.spawn(async move |weak, cx| {
            let picked = picked.await;
            drop(hold);
            let _ = weak.update(cx, |this, _| this.save_picker_open = false);
            let mut path = match picked {
                Ok(Ok(Some(p))) => p,
                _ => return,
            };
            if path.extension().is_none() {
                path.set_extension(ext);
            }
            let shown_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_name.clone());
            let write_res: Result<(), String> = cx
                .background_spawn(async move {
                    let unlocked = |agent: &Arc<dyn AgentApi>| {
                        if agent.status().locked {
                            Err(tr("BetterRecall locked before it was done, so nothing was written.").to_string())
                        } else {
                            Ok(())
                        }
                    };
                    if has_image {
                        let raw = agent
                            .keyframe(&id)
                            .map_err(|e| friendly_error_text(e.kind, Some(&e.message)))?;
                        let png = raw
                            .and_then(|raw| wire_image_to_png(&raw))
                            .ok_or_else(|| tr("Something went wrong in the agent.").to_string())?;
                        unlocked(&agent)?;
                        std::fs::write(&path, png).map_err(|e| e.to_string())
                    } else {
                        let detail = agent
                            .get_capture(&id)
                            .map_err(|e| friendly_error_text(e.kind, Some(&e.message)))?;
                        unlocked(&agent)?;
                        std::fs::write(&path, detail.text).map_err(|e| e.to_string())
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.message_text = match write_res {
                    Ok(()) => trf("Saved {0}. The file is not encrypted.", &[&shown_name]),
                    Err(e) => e,
                };
                this.mirror_to_viewer();
                cx.notify();
            });
        })
        .detach();
    }

    fn purge_scope_for(item: &CaptureItem, scope: DeleteScope) -> PurgeScope {
        match scope {
            DeleteScope::One => PurgeScope::Id(item.id.clone()),
            DeleteScope::App => PurgeScope::App(item.app.clone()),
            DeleteScope::Site => PurgeScope::Site(item.site.clone()),
        }
    }

    // PRIVACY: A delete question that arrives after a lock or hide, or after the user moved to another capture, is dropped.
    fn delete_reply_stale(&self, seq: u64, item: &CaptureItem, scope: DeleteScope) -> bool {
        seq != self.describe_seq
            || self.agent.status().locked
            || (scope == DeleteScope::One
                && self
                    .selected_index
                    .and_then(|i| self.flat_results.get(i))
                    .is_some_and(|cur| cur.id != item.id))
    }

    fn request_delete(&mut self, item: CaptureItem, scope: DeleteScope, cx: &mut Context<Self>) {
        let api_scope = Self::purge_scope_for(&item, scope);
        let agent = self.agent.clone();
        let seq = self.describe_seq;
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.purge_preview(api_scope) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.delete_reply_stale(seq, &item, scope) {
                    return;
                }
                match res {
                    Ok(reply) => {
                        let rows = reply.rows.unwrap_or(0);
                        if rows == 0 {
                            this.message_text = tr("That item no longer exists.").to_string();
                        } else {
                            this.close_modal_dialog();
                            this.modal_dialog = Some(ModalDialog::Delete {
                                item,
                                scope,
                                rows,
                                round: 1,
                            });
                        }
                    }
                    Err(e) => {
                        this.message_text = e.message;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalDialog::Delete {
            item,
            scope,
            rows,
            round,
        }) = self.modal_dialog.take()
        else {
            return;
        };

        let agent = self.agent.clone();
        let seq = self.describe_seq;
        let api_scope = Self::purge_scope_for(&item, scope);
        cx.spawn_in(window, async move |weak, cx| {
            let fresh = cx
                .background_spawn(async move { purge_confirm_fresh(&*agent, api_scope, rows) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let res = match fresh {
                    FreshPurge::Done(r) => r,
                    FreshPurge::More(_) if this.delete_reply_stale(seq, &item, scope) => return,
                    FreshPurge::More(more) => {
                        if round < PURGE_CONFIRM_ROUNDS {
                            this.close_modal_dialog();
                            this.modal_dialog = Some(ModalDialog::Delete {
                                item,
                                scope,
                                rows: more,
                                round: round + 1,
                            });
                        } else {
                            this.message_text = tr(
                                "More captures keep arriving. Pause capture and try again.",
                            )
                            .to_string();
                            this.mirror_to_viewer();
                        }
                        cx.notify();
                        return;
                    }
                };
                match res {
                    Ok(purged) => {
                        let selected_id = this
                            .selected_index
                            .and_then(|i| this.flat_results.get(i))
                            .map(|it| it.id.clone());
                        let prev_idx = this.selected_index.unwrap_or(0);

                        for g in &mut this.groups {
                            g.remove_where(|it| match scope {
                                DeleteScope::One => it.id == item.id,
                                DeleteScope::App => it.app.eq_ignore_ascii_case(&item.app),
                                DeleteScope::Site => it.site.eq_ignore_ascii_case(&item.site),
                            });
                        }
                        this.groups.retain(|g| g.total() > 0);
                        this.rebuild_flat();
                        this.thumbs.clear();

                        let next_sel = selected_id
                            .and_then(|id| this.flat_results.iter().position(|i| i.id == id))
                            .or_else(|| {
                                if this.flat_results.is_empty() {
                                    None
                                } else {
                                    Some(prev_idx.min(this.flat_results.len() - 1))
                                }
                            });
                        this.set_selected_index(next_sel, cx);
                        this.sync_viewer_after_removal(next_sel, cx);
                        this.load_facets(cx);
                        this.message_text = trf("Deleted {0} captures.", &[&purged]);

                        if let Some(v) = this.viewer.as_ref() {
                            window.focus(&v.focus, cx);
                        } else if this.flat_results.is_empty() {
                            this.focus_search(window, cx);
                        } else {
                            this.focus_region = FocusRegion::Results;
                            window.focus(&this.results_focus, cx);
                        }
                    }
                    Err(e) => {
                        this.message_text = e.message;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn request_describe(&mut self, capture_id: String, cx: &mut Context<Self>) {
        if !self.detail.start_describe(&capture_id) {
            return;
        }
        cx.notify();
        let asked = capture_id.clone();
        let agent = self.agent.clone();
        let seq = self.describe_seq;
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent
                        .describe_preview(&capture_id)
                        .map_err(|e| (e, capture_id))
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
                        let wanted = this.detail.end_describe(&asked, None);
                        if !wanted || seq != this.describe_seq || this.agent.status().locked {
                            this.agent.describe_cancel(&preview.token);
                            return;
                        }
                        this.close_modal_dialog();
                        this.modal_dialog = Some(ModalDialog::Describe { preview, image });
                    }
                    Err((err, id)) => {
                        let banner = DescribeBanner {
                            capture_id: id,
                            severity: InfoBarSeverity::Warning,
                            title: String::new(),
                            message: err.message,
                        };
                        this.detail.end_describe(&asked, Some(banner));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_describe(&mut self, cx: &mut Context<Self>) {
        let Some(ModalDialog::Describe { preview, .. }) = self.modal_dialog.take() else {
            return;
        };
        cx.notify();
        let agent = self.agent.clone();
        let capture_id = preview.capture_id.clone();
        let token = preview.token.clone();
        self.detail.start_describe(&capture_id);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.describe_send(&token) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let banner = match res {
                    Ok(res) => {
                        DescribeBanner {
                            capture_id: capture_id.clone(),
                            severity: InfoBarSeverity::Informational,
                            title: trf("Description ({0})", &[&res.model]),
                            message: res.text,
                        }
                    }
                    Err(err) => {
                        DescribeBanner {
                            capture_id: capture_id.clone(),
                            severity: InfoBarSeverity::Warning,
                            title: String::new(),
                            message: err.message,
                        }
                    }
                };
                this.detail.end_describe(&capture_id, Some(banner));
                cx.notify();
            });
        })
        .detach();
    }

    fn grid_columns(&self) -> usize {
        let detail_w = if self.last_viewport_w < 900.0 {
            280.0
        } else {
            380.0
        };
        let grid_w = (self.last_viewport_w - detail_w - 16.0).max(264.0);
        ((grid_w / 268.0).floor() as usize).max(1)
    }

    fn card_anchor_for_index(&self, flat_idx: usize) -> (f32, f32) {
        match card_place(&self.group_sizes(), self.grid_columns(), flat_idx) {
            Some((_, col, y)) => (
                12.0 + (col as f32) * 268.0,
                f32::from(self.results_scroll.bounds().origin.y + self.results_scroll.offset().y) + y,
            ),
            None => (280.0, 157.0),
        }
    }

    fn results_place(&self) -> ResultsPlace {
        ResultsPlace {
            selected: self.viewer_item().map(|i| i.id),
            expanded: expanded_kinds(&self.groups),
        }
    }

    fn back_to_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_search(window, cx);
        if self.agent.status().locked {
            return;
        }
        self.set_selected_index(self.selected_index, cx);
        if !self.query_text.trim().is_empty() {
            self.run_search(cx);
        }
    }

    fn group_sizes(&self) -> Vec<usize> {
        self.groups.iter().map(|g| g.visible().len()).collect()
    }

    fn scroll_selected_into_view(&self) {
        let Some(idx) = self.selected_index else {
            return;
        };
        let y = -f32::from(self.results_scroll.offset().y);
        let h = f32::from(self.results_scroll.bounds().size.height);
        if let Some(ny) = scroll_to_card(&self.group_sizes(), self.grid_columns(), idx, y, h) {
            self.results_scroll.set_offset(gpui::point(px(0.0), px(-ny)));
        }
    }

    fn open_card_menu(
        &mut self,
        flat_idx: usize,
        x: f32,
        y: f32,
        show_focus_ring: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.flat_results.get(flat_idx).cloned() else {
            return;
        };
        self.set_selected_index(Some(flat_idx), cx);
        self.active_dropdown = None;
        self.focus_region = FocusRegion::Results;
        window.focus(&self.root_focus, cx);
        self.card_menu = Some(CardMenuState {
            item,
            x,
            y,
            highlighted: show_focus_ring.then_some(0),
            show_focus_ring,
            compact: show_focus_ring,
        });
        cx.notify();
    }

    fn menu_item_count(item: &CaptureItem) -> usize {
        3 + usize::from(!item.app.is_empty()) + usize::from(item.has_site())
    }

    fn invoke_menu_action(&mut self, action_idx: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.card_menu.take() else {
            return;
        };
        let item = menu.item;
        match action_idx {
            0 => self.copy_item(&item, cx),
            1 => self.save_as_item(&item, cx),
            2 => self.request_delete(item, DeleteScope::One, cx),
            3 if !item.app.is_empty() => self.request_delete(item, DeleteScope::App, cx),
            3 | 4 if item.has_site() => self.request_delete(item, DeleteScope::Site, cx),
            _ => {}
        }
    }

    fn handle_root_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        let shift = ev.keystroke.modifiers.shift;
        let alt = ev.keystroke.modifiers.alt;

        if alt && key == "f4" {
            self.hide_launcher(window, cx);
            cx.stop_propagation();
            return;
        }

        if self.modal_dialog.is_some() {
            if key == "escape" {
                self.close_modal_dialog();
                flush_retired_images_later(cx);
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }

        if self.viewer.is_some() {
            if let Some(k) = viewer_key(key, ctrl, shift, alt) {
                if !(ev.is_held && k == ViewerKey::Save) {
                    self.viewer_key_action(k, window, cx);
                }
                cx.stop_propagation();
            }
            return;
        }

        if let Some(ref mut menu) = self.card_menu {
            let count = Self::menu_item_count(&menu.item);
            match key {
                "escape" => {
                    self.card_menu = None;
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" => {
                    menu.highlighted = Some(match menu.highlighted {
                        Some(idx) => (idx + 1) % count,
                        None => 0,
                    });
                    menu.show_focus_ring = true;
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" => {
                    menu.highlighted = Some(match menu.highlighted {
                        Some(idx) => (idx + count - 1) % count,
                        None => count.saturating_sub(1),
                    });
                    menu.show_focus_ring = true;
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    if let Some(idx) = menu.highlighted {
                        self.invoke_menu_action(idx, cx);
                    }
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if let Some((which, hi)) = self.active_dropdown {
            let (items, sel) = self.dropdown_items(which);
            let len = items.len();
            match key {
                "escape" => {
                    self.active_dropdown = None;
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" if len > 0 => {
                    let next = hi.map(|i| (i + 1) % len).unwrap_or((sel + 1) % len);
                    self.active_dropdown = Some((which, Some(next)));
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" if len > 0 => {
                    let next = hi
                        .map(|i| (i + len - 1) % len)
                        .unwrap_or((sel + len - 1) % len);
                    self.active_dropdown = Some((which, Some(next)));
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    let chosen = hi.unwrap_or(sel);
                    self.select_dropdown_item(which, chosen, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if key == "escape" {
            self.hide_launcher(window, cx);
            cx.stop_propagation();
            return;
        }
        if (ctrl && key == "f") || key == "f3" {
            if !self.agent.status().locked {
                self.focus_search_and_select_all(window, cx);
            }
            cx.stop_propagation();
            return;
        }

        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        if search_focused {
            if !self.ask_mode && key == "down" {
                if !self.flat_results.is_empty() {
                    if self.selected_index.is_none() {
                        self.set_selected_index(Some(0), cx);
                    }
                    self.scroll_selected_into_view();
                    self.focus_region = FocusRegion::Results;
                    window.focus(&self.results_focus, cx);
                    cx.notify();
                    cx.stop_propagation();
                } else if self.show_history() {
                    self.history_selected = Some(0);
                    self.focus_region = FocusRegion::History;
                    window.focus(&self.history_focus, cx);
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            return;
        }

        if self.results_focus.is_focused(window) || self.focus_region == FocusRegion::Results {
            let count = self.flat_results.len();
            if count == 0 {
                return;
            }
            let cur = self.selected_index.unwrap_or(0);
            let cols = self.grid_columns();
            match key {
                "right" => {
                    let next = (cur + 1).min(count - 1);
                    self.set_selected_index(Some(next), cx);
                    self.scroll_selected_into_view();
                    cx.notify();
                    cx.stop_propagation();
                }
                "left" => {
                    let next = cur.saturating_sub(1);
                    self.set_selected_index(Some(next), cx);
                    self.scroll_selected_into_view();
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" => {
                    let next = self.move_vertical(cur, 1, cols);
                    self.set_selected_index(Some(next), cx);
                    self.scroll_selected_into_view();
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" => {
                    let first_group_cols = self
                        .groups
                        .first()
                        .map(|g| g.visible().len().min(cols))
                        .unwrap_or(cols);
                    if cur < first_group_cols {
                        self.focus_search(window, cx);
                    } else {
                        let next = self.move_vertical(cur, -1, cols);
                        self.set_selected_index(Some(next), cx);
                        self.scroll_selected_into_view();
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" => {
                    self.commit_history(cx);
                    self.open_viewer(window, cx);
                    cx.notify();
                    cx.stop_propagation();
                }
                "delete" => {
                    if let Some(item) = self.flat_results.get(cur).cloned() {
                        self.request_delete(item, DeleteScope::One, cx);
                    }
                    cx.stop_propagation();
                }
                "c" if ctrl => {
                    if let Some(item) = self.flat_results.get(cur).cloned() {
                        self.copy_item(&item, cx);
                    }
                    cx.stop_propagation();
                }
                key if (shift && key == "f10") || key == "menu" || key == "contextmenu" => {
                    self.selected_index = Some(cur);
                    self.scroll_selected_into_view();
                    let (ax, ay) = self.card_anchor_for_index(cur);
                    self.open_card_menu(cur, ax + 268.0, ay, true, window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if self.history_focus.is_focused(window) || self.focus_region == FocusRegion::History {
            if self.history.is_empty() {
                return;
            }
            let cur = self.history_selected.unwrap_or(0);
            match key {
                "down" => {
                    self.history_selected = Some((cur + 1).min(self.history.len() - 1));
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" => {
                    if cur == 0 {
                        self.history_selected = None;
                        self.focus_search(window, cx);
                    } else {
                        self.history_selected = Some(cur - 1);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" => {
                    if let Some(q) = self.history.get(cur).cloned() {
                        self.apply_history_query(q, window, cx);
                    }
                    cx.stop_propagation();
                }
                _ => {}
            }
        }
    }

    fn move_vertical(&self, cur: usize, dir: i32, cols: usize) -> usize {
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(self.groups.len());
        let mut start = 0usize;
        for g in &self.groups {
            let len = g.visible().len();
            if len > 0 {
                ranges.push((start, len));
                start += len;
            }
        }
        for (gi, &(g_start, g_len)) in ranges.iter().enumerate() {
            if cur >= g_start && cur < g_start + g_len {
                let local = cur - g_start;
                let row = local / cols;
                let col = local % cols;
                if dir > 0 {
                    let next_local = (row + 1) * cols + col;
                    if next_local < g_len {
                        return g_start + next_local;
                    }
                    if let Some(&(ns, nlen)) = ranges.get(gi + 1) {
                        return ns + col.min(nlen - 1);
                    }
                    return g_start + g_len - 1;
                } else {
                    if row > 0 {
                        return g_start + (row - 1) * cols + col;
                    }
                    if gi > 0 {
                        let (ps, plen) = ranges[gi - 1];
                        let last_row = (plen - 1) / cols;
                        let target = (last_row * cols + col).min(plen - 1);
                        return ps + target;
                    }
                    return cur;
                }
            }
        }
        cur
    }

    fn apply_history_query(&mut self, q: String, window: &mut Window, cx: &mut Context<Self>) {
        self.query_text = q.clone();
        self.history_selected = None;
        self.search_input
            .update(cx, |inp, cx| inp.set_value(q, window, cx));
        self.focus_search(window, cx);
        self.run_search(cx);
        self.commit_history(cx);
        cx.notify();
    }

    fn render_search_row(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let locked = self.agent.status().locked;
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let has_query = !self.query_text.is_empty();
        let all_selected = has_query
            && self.search_input.read(cx).selected_range() == (0..self.query_text.len());

        let mut search_field = Input::new(&self.search_input)
            .appearance(false)
            .disabled(locked)
            .aria_label(tr("Search"))
            .py(px(0.0))
            .px(px(0.0))
            .font_family(SharedString::new_static(FONT_TEXT))
            .text_size(px(20.0))
            .line_height(px(28.0))
            .text_color(if locked {
                t.text_disabled
            } else if all_selected && search_focused {
                t.text_on_accent_selected
            } else {
                t.text_primary
            });
        search_field = gpui::Styled::h(search_field, px(42.0));

        let search_box = div()
            .id("launcher-search-box")
            .relative()
            .flex_1()
            .h(px(45.0))
            .rounded(px(4.0))
            .bg(if locked {
                t.control_fill_disabled
            } else if search_focused {
                t.control_fill_input_active
            } else {
                t.control_fill_default
            })
            .border_t_1()
            .border_l_1()
            .border_r_1()
            .border_color(t.text_control_border_default)
            .flex()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(43.0))
                    .pb(px(1.0))
                    .pl(px(12.0))
                    .pr(px(44.0))
                    .flex()
                    .items_center()
                    .child(search_field),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(if search_focused && !locked {
                        px(2.0)
                    } else {
                        px(1.0)
                    })
                    .bg(if locked {
                        t.control_stroke_default
                    } else if search_focused {
                        t.text_control_border_bottom_focused
                    } else {
                        t.text_control_border_bottom_rest
                    }),
            )
            .when(has_query && search_focused && !locked && !self.is_busy, |d| {
                d.child(
                    div().absolute().right(px(6.0)).child(
                        FluentButton::new("launcher-clear-query")
                .accessible_name(tr("Clear"))
                            .subtle()
                            .size(px(30.0), px(30.0))
                            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                            .content(glyph_icon(DISMISS, 11.0).text_color(t.text_secondary))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.forget_search();
                                this.clear_query(window, cx);
                                this.clear_results();
                                this.detail.clear();
                                this.message_text.clear();
                                this.focus_search(window, cx);
                                cx.notify();
                            })),
                    ),
                )
            })
            .when(self.is_busy, |d| {
                d.child(
                    div()
                        .absolute()
                        .right(px(14.0))
                        .child(FluentProgressRing::new("launcher-search-busy").size(20.0)),
                )
            });

        let entity_ask = cx.entity().downgrade();
        let ask_toggle = FluentToggleButton::new("launcher-ask-toggle", self.ask_mode)
            .disabled(locked)
            .size(px(44.0), px(45.0))
            .content(glyph_icon(CHAT, 16.0).text_color(if self.ask_mode {
                t.text_on_accent_primary
            } else if locked {
                t.text_disabled
            } else {
                t.text_primary
            }))
            .on_toggle(move |next, window, cx| {
                let _ = entity_ask.update(cx, |this, cx| {
                    this.ask_mode = next;
                    this.active_dropdown = None;
                    this.card_menu = None;
                    if next {
                        this.forget_search();
                        this.detail.clear();
                        let ai_on = this.agent.settings().ai.enabled;
                        let q = this.query_text.trim().to_string();
                        if ai_on && !q.is_empty() && this.chat_view.read(cx).chat_id().is_none() {
                            if this.chat_view.update(cx, |v, cx| v.send_text(&q, window, cx)) {
                                this.query_text.clear();
                                this.search_input
                                    .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                            }
                        } else {
                            if !q.is_empty() {
                                this.query_text.clear();
                                this.search_input
                                    .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                                this.chat_view
                                    .update(cx, |v, cx| v.prefill_input(&q, window, cx));
                            }
                            this.chat_view.update(cx, |v, cx| v.refresh_ai_status(cx));
                        }
                        this.chat_view.update(cx, |v, cx| v.focus_input(window, cx));
                    } else {
                        this.back_to_results(window, cx);
                    }
                    cx.notify();
                });
            });

        let close_btn = FluentButton::new("launcher-close-btn")
                .accessible_name(tr("Close (Esc)"))
            .subtle()
            .size(px(44.0), px(45.0))
            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
            .content(glyph_icon(DISMISS, 14.0).text_color(t.text_primary))
            .on_click(cx.listener(|this, _, window, cx| {
                this.hide_launcher(window, cx);
            }));

        h_flex()
            .w_full()
            .pt(px(16.0))
            .pl(px(16.0))
            .pr(px(16.0))
            .pb(px(8.0))
            .gap(px(8.0))
            .items_center()
            .flex_shrink_0()
            .child(search_box)
            .child(ask_toggle)
            .child(close_btn)
            .into_any_element()
    }

    fn render_filter_row(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let app_opts = self.app_options();
        let app_sel_label = app_opts
            .iter()
            .find(|(_, tag)| tag.eq_ignore_ascii_case(&self.app_filter))
            .map(|(l, _)| l.clone())
            .unwrap_or_else(|| tr("All apps").to_string());
        let app_enabled = !self.facets.apps.is_empty() || !self.app_filter.is_empty();
        let app_sel_label = if app_enabled {
            app_sel_label
        } else {
            tr("No apps").to_string()
        };

        let site_opts = self.site_options();
        let site_sel_label = site_opts
            .iter()
            .find(|(_, tag)| tag.eq_ignore_ascii_case(&self.site_filter))
            .map(|(l, _)| l.clone())
            .unwrap_or_else(|| tr("All websites").to_string());
        let site_enabled = !self.facets.sites.is_empty() || !self.site_filter.is_empty();
        let site_sel_label = if site_enabled {
            site_sel_label
        } else {
            tr("No websites").to_string()
        };

        let open_kind = self.active_dropdown.map(|(w, _)| w);

        let toggle = |which: ActiveDropdown| {
            cx.listener(move |this, _, _, cx| {
                this.card_menu = None;
                if this.active_dropdown.map(|(w, _)| w) == Some(which) {
                    this.active_dropdown = None;
                } else {
                    this.active_dropdown = Some((which, None));
                }
                cx.notify();
            })
        };

        h_flex()
            .w_full()
            .pl(px(16.0))
            .pr(px(16.0))
            .pb(px(8.0))
            .gap(px(8.0))
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .relative()
                    .child(
                        self.keyed_dropdown(FluentDropdownButton::new("filter-range", self.range.label()), ActiveDropdown::Range, cx)
                            .min_w(px(150.0))
                            .open(open_kind == Some(ActiveDropdown::Range))
                            .on_click(toggle(ActiveDropdown::Range)),
                    )
                    .child(self.dropdown_bounds_probe(ActiveDropdown::Range)),
            )
            .child(
                div()
                    .relative()
                    .child(
                        self.keyed_dropdown(FluentDropdownButton::new("filter-kind", self.kind.label()), ActiveDropdown::Kind, cx)
                            .min_w(px(130.0))
                            .open(open_kind == Some(ActiveDropdown::Kind))
                            .on_click(toggle(ActiveDropdown::Kind)),
                    )
                    .child(self.dropdown_bounds_probe(ActiveDropdown::Kind)),
            )
            .child(
                div()
                    .relative()
                    .child(
                        self.keyed_dropdown(FluentDropdownButton::new("filter-app", app_sel_label), ActiveDropdown::App, cx)
                            .min_w(px(150.0))
                            .max_w(px(240.0))
                            .disabled(!app_enabled)
                            .open(open_kind == Some(ActiveDropdown::App))
                            .on_click(toggle(ActiveDropdown::App)),
                    )
                    .child(self.dropdown_bounds_probe(ActiveDropdown::App)),
            )
            .child(
                div()
                    .relative()
                    .child(
                        self.keyed_dropdown(FluentDropdownButton::new("filter-site", site_sel_label), ActiveDropdown::Site, cx)
                            .min_w(px(150.0))
                            .max_w(px(240.0))
                            .disabled(!site_enabled)
                            .open(open_kind == Some(ActiveDropdown::Site))
                            .on_click(toggle(ActiveDropdown::Site)),
                    )
                    .child(self.dropdown_bounds_probe(ActiveDropdown::Site)),
            )
            .child(
                body(self.message_text.clone())
                    .text_color(t.text_secondary)
                    .flex_1()
                    .min_w_0()
                    .max_h(px(40.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .into_any_element()
    }

    fn render_results_area(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        if self.ask_mode {
            return crate::motion::rise_in(
                div()
                    .id("launcher-ask-pane")
                    .size_full()
                    .child(self.chat_view.clone()),
                "launcher-ask-enter",
                crate::motion::SUBPAGE_ENTER_DY,
                crate::motion::NORMAL,
                crate::motion::PAGE_ENTER_FROM_OPACITY,
            )
            .into_any_element();
        }

        if !self.flat_results.is_empty() {
            let mut flat_cursor = 0usize;
            let mut sections: Vec<AnyElement> = Vec::with_capacity(self.groups.len());

            let groups_snapshot: Vec<_> = self
                .groups
                .iter()
                .enumerate()
                .map(|(gi, g)| {
                    (
                        gi,
                        g.kind.header(),
                        g.total(),
                        g.has_more(),
                        g.visible().to_vec(),
                    )
                })
                .collect();

            for (gi, header_text, total, has_more, vis_items) in groups_snapshot {
                let header = h_flex()
                    .w_full()
                    .h(px(48.0))
                    .pl(px(12.0))
                    .pt(px(10.0))
                    .pb(px(12.0))
                    .gap(px(10.0))
                    .items_center()
                    .child(
                        div()
                            .font_family(SharedString::new_static(FONT_TEXT))
                            .text_size(px(16.0))
                            .line_height(px(22.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(header_text),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(1.0))
                            .rounded(px(10.0))
                            .bg(t.subtle_fill_secondary)
                            .child(caption(total.to_string()).text_color(t.text_primary)),
                    )
                    .when(has_more, |d| {
                        d.child(
                            FluentHyperlinkButton::new(
                                ("show-all", gi),
                                trf("Show all ({0})", &[&total]),
                            )
                            .padding(px(2.0), px(6.0), px(2.0), px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expand_group(gi, cx);
                            })),
                        )
                    });

                let is_live = self.agent.is_live();
                let mut cards: Vec<AnyElement> = Vec::with_capacity(vis_items.len());
                for item in &vis_items {
                    let flat_idx = flat_cursor;
                    flat_cursor += 1;
                    let selected = self.selected_index == Some(flat_idx);
                    let thumb = if !item.is_audio() {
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

                    let card = render_result_card(
                        flat_idx,
                        item,
                        thumb,
                        selected,
                        t,
                        cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                            this.set_selected_index(Some(flat_idx), cx);
                            this.commit_history(cx);
                            this.focus_region = FocusRegion::Results;
                            window.focus(&this.results_focus, cx);
                            if opens_viewer(ev.click_count(), ev.is_right_click()) {
                                this.open_viewer(window, cx);
                            }
                            cx.notify();
                        }),
                        cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                            let pos = ev.position();
                            let x = (f32::from(pos.x) - 270.0).max(8.0);
                            let y = f32::from(pos.y) + 14.0;
                            this.open_card_menu(flat_idx, x, y, false, window, cx);
                        }),
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                            let x = f32::from(ev.position.x);
                            let y = f32::from(ev.position.y);
                            this.open_card_menu(flat_idx, x, y, false, window, cx);
                        }),
                    );
                    cards.push(card);
                }

                sections.push(
                    v_flex()
                        .w_full()
                        .mb(px(4.0))
                        .child(header)
                        .child(h_flex().w_full().flex_wrap().gap(px(4.0)).children(cards))
                        .into_any_element(),
                );
            }

            return div()
                .id("launcher-results-grid")
                .track_focus(&self.results_focus)
                .track_scroll(&self.results_scroll)
                .focus_visible({
                    let ring = focus_visual_shadows_inset(t);
                    move |s| s.shadow(ring.clone()).rounded(px(4.0))
                })
                .size_full()
                .overflow_y_scroll()
                .pl(px(12.0))
                .pr(px(4.0))
                .pb(px(8.0))
                .child(crate::motion::enter(
                    v_flex().w_full().children(sections),
                    ("launcher-results-enter", self.search_seq),
                    crate::motion::LIST_ITEM_DY,
                    crate::motion::FAST,
                ))
                .into_any_element();
        }

        if self.is_busy && !self.query_text.trim().is_empty() {
            return div().id("launcher-searching").size_full().into_any_element();
        }

        if self.show_history() {
            let hover_bg = t.subtle_fill_secondary;
            let active_bg = t.subtle_fill_tertiary;
            let history_items: Vec<AnyElement> = self
                .history
                .iter()
                .enumerate()
                .map(|(idx, q)| {
                    let q_click = q.clone();
                    let q_del = q.clone();
                    let is_hi = self.history_selected == Some(idx);

                    h_flex()
                        .id(("history-row", idx))
                        .bg(crate::motion::clear_of(hover_bg))
                        .w(px(420.0))
                        .h(px(40.0))
                        .pl(px(16.0))
                        .pr(px(8.0))
                        .gap(px(12.0))
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .when(is_hi, |d| d.bg(hover_bg))
                        .transitions(crate::motion::brushes)
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(active_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.apply_history_query(q_click.clone(), window, cx);
                        }))
                        .child(glyph_icon(HISTORY, 14.0).text_color(t.text_secondary))
                        .child(
                            body(q.clone())
                                .text_color(t.text_primary)
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(
                            FluentButton::new(("history-del", idx))
                .accessible_name(tr("Remove from history"))
                                .subtle()
                                .size(px(32.0), px(28.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .content(glyph_icon(DISMISS, 11.0).text_color(t.text_primary))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let agent = this.agent.clone();
                                    let q = q_del.clone();
                                    cx.background_spawn(async move {
                                        let _ = agent.history_delete(&q);
                                    })
                                    .detach();
                                    this.history.retain(|h| h != &q_del);
                                    cx.notify();
                                    cx.stop_propagation();
                                })),
                        )
                        .into_any_element()
                })
                .collect();

            return div()
                .id("launcher-history-panel")
                .track_focus(&self.history_focus)
                .focus_visible({
                    let ring = focus_visual_shadows_inset(t);
                    move |s| s.shadow(ring.clone()).rounded(px(4.0))
                })
                .size_full()
                .overflow_y_scroll()
                .pl(px(24.0))
                .pt(px(4.0))
                .pr(px(24.0))
                .pb(px(8.0))
                .child(
                    v_flex()
                        .w(px(420.0))
                        .max_w(px(620.0))
                        .gap(px(4.0))
                        .child(
                            h_flex()
                                .w_full()
                                .pl(px(16.0))
                                .pr(px(8.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    body_strong(tr("Recent searches")).text_color(t.text_primary),
                                )
                                .child(
                                    FluentHyperlinkButton::new("history-clear", tr("Clear history"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let agent = this.agent.clone();
                                            cx.background_spawn(async move {
                                                let _ = agent.history_clear();
                                            })
                                            .detach();
                                            this.history.clear();
                                            this.history_selected = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(crate::motion::enter(
                            v_flex().w_full().children(history_items),
                            ("launcher-history-enter", self.history.len()),
                            crate::motion::LIST_ITEM_DY,
                            crate::motion::FAST,
                        )),
                )
                .into_any_element();
        }

        div()
            .id("launcher-empty-hint")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .child(
                v_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(glyph_icon(SEARCH, 32.0).text_color(t.text_tertiary))
                    .child(
                        body(tr("Type what you remember: words on screen, an app, something that was said."))
                            .text_color(t.text_secondary)
                            .max_w(px(360.0))
                            .text_center(),
                    ),
            )
            .into_any_element()
    }

    fn render_footer_bar(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let replays_on = crate::views::edition::is_on(
            br_contracts::Feature::InstantReplay,
            &self.agent.settings(),
        );
        let st = self.agent.status();
        let conn = self.agent.connection_state();
        let status_line = if matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted)
        {
            friendly_error_text(conn, None)
        } else if !self.agent.has_status() {
            tr("Connecting to BetterRecall…").to_string()
        } else {
            status_full_parts(&st, self.agent.now()).join("  ·  ")
        };

        let open_main = |page: Page, group: Option<&'static str>| {
            let show_main = self.show_main_cb.clone();
            cx.listener(move |this, _, window, cx| {
                show_main(page, group.map(str::to_string), window, cx);
                this.hide_launcher(window, cx);
            })
        };

        h_flex()
            .id("launcher-footer-bar")
            .w_full()
            .h(px(45.0))
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(6.0))
            .gap(px(8.0))
            .items_center()
            .bg(t.layer_fill_default)
            .border_t_1()
            .border_color(t.card_stroke_default)
            .child(
                caption(if self.main_visible.as_ref().is_some_and(|m| m.get()) {
                    String::new()
                } else {
                    status_line
                })
                .text_color(t.text_secondary)
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis(),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        FluentHyperlinkButton::new("launcher-link-timeline", tr("Timeline"))
                            .on_click(open_main(Page::Timeline, None)),
                    )
                    .when(replays_on, |d| {
                        d.child(
                            FluentHyperlinkButton::new("launcher-link-replays", tr("Replays"))
                                .on_click(open_main(Page::Replays, None)),
                        )
                    })
                    .child(
                        FluentHyperlinkButton::new("launcher-link-settings", tr("Settings"))
                            .on_click(open_main(Page::Settings, Some("capture"))),
                    ),
            )
            .into_any_element()
    }

    fn dropdown_bounds_probe(&self, which: ActiveDropdown) -> impl IntoElement {
        let map = self.dropdown_bounds.clone();
        gpui::canvas(
            move |bounds, _, _| {
                map.borrow_mut().insert(which, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn render_dropdown_overlay(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (which, hi) = self.active_dropdown?;
        let (items, sel) = self.dropdown_items(which);
        let (x, min_w) = match which {
            ActiveDropdown::Range => (16.0, 150.0f32),
            ActiveDropdown::Kind => (174.0, 158.0),
            ActiveDropdown::App => (340.0, 180.0),
            ActiveDropdown::Site => (498.0, 180.0),
        };
        let anchor = self.dropdown_bounds.borrow().get(&which).copied();
        let min_w = anchor.map_or(min_w, |b| min_w.max(f32::from(b.size.width)));
        let entity = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "launcher-filter-popup",
            &items,
            sel,
            hi,
            min_w,
            t,
            move |idx, _window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.select_dropdown_item(which, idx, cx);
                });
            },
        );

        Some(
            div()
                .id("launcher-dropdown-scrim")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.active_dropdown = None;
                        cx.notify();
                    }),
                )
                .map(|d| match anchor {
                    Some(b) => d.child(
                        gpui::anchored()
                            .position(gpui::point(b.left(), b.bottom() + px(4.0)))
                            .snap_to_window()
                            .child(popup),
                    ),
                    None => d.child(div().absolute().left(px(x)).top(px(105.0)).child(popup)),
                })
                .into_any_element(),
        )
    }

    fn render_card_menu_overlay(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.card_menu.as_ref()?;
        let item = menu.item.clone();

        let make_cb = |idx: usize| -> MenuActionHandler {
            let entity = cx.entity().downgrade();
            Rc::new(move |_window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.invoke_menu_action(idx, cx);
                });
            })
        };

        let mut entries = vec![
            MenuFlyoutEntry::Item {
                id: "menu-copy",
                label: if item.has_image() {
                    tr("Copy image").into()
                } else {
                    tr("Copy text").into()
                },
                glyph: COPY,
                accelerator: Some("Ctrl+C"),
                on_click: make_cb(0),
            },
            MenuFlyoutEntry::Item {
                id: "menu-save-as",
                label: tr("Save as…").into(),
                glyph: SAVE_AS,
                accelerator: None,
                on_click: make_cb(1),
            },
            MenuFlyoutEntry::Separator,
            MenuFlyoutEntry::DangerItem {
                id: "menu-delete",
                label: tr("Delete").into(),
                glyph: DELETE,
                accelerator: Some("Del"),
                on_click: make_cb(2),
            },
        ];

        let mut next_idx = 3usize;
        if !item.app.is_empty() {
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "menu-delete-app",
                label: trf("Delete all from {0}", &[&app_name(&item.app)]).into(),
                glyph: DELETE,
                accelerator: None,
                on_click: make_cb(next_idx),
            });
            next_idx += 1;
        }
        if item.has_site() {
            entries.push(MenuFlyoutEntry::DangerItem {
                id: "menu-delete-site",
                label: trf("Delete all from {0}", &[&item.site]).into(),
                glyph: GLOBE,
                accelerator: None,
                on_click: make_cb(next_idx),
            });
        }

        let flyout = render_menu_flyout(
            entries,
            menu.highlighted,
            menu.show_focus_ring,
            menu.compact,
            t,
        );

        let weak = cx.entity().downgrade();
        let at = gpui::point(px(menu.x), px(menu.y));
        Some(render_context_menu("launcher-menu-scrim", at, flyout, move |cx| {
            let _ = weak.update(cx, |this, cx| {
                this.card_menu = None;
                cx.notify();
            });
        }))
    }

    fn render_modal_overlay(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.modal_dialog.clone()?;
        match dialog {
            ModalDialog::Delete {
                item, scope, rows, ..
            } => {
                let (title_text, body_text) = match scope {
                    DeleteScope::One => (
                        tr("Delete this capture?"),
                        format!(
                            "{}\n\n{}",
                            item.name_lines(),
                            tr("It is removed from the store and from search. This cannot be undone."),
                        ),
                    ),
                    DeleteScope::App => (
                        tr("Delete all of them?"),
                        trf(
                            "{0} captures from {1} will be deleted from the store and from search. This cannot be undone.",
                            &[&rows, &app_name(&item.app)],
                        ),
                    ),
                    DeleteScope::Site => (
                        tr("Delete all of them?"),
                        trf(
                            "{0} captures from {1} will be deleted from the store and from search. This cannot be undone.",
                            &[&rows, &item.site],
                        ),
                    ),
                };

                Some(
                    render_content_dialog(
                        "launcher-delete-dialog",
                        title_text,
                        body(body_text).text_color(t.text_primary).into_any_element(),
                        tr("Delete"),
                        tr("Cancel"),
                        true,
                        false,
                        t,
                        cx.listener(|this, _, window, cx| {
                            this.confirm_delete(window, cx);
                        }),
                        cx.listener(|this, _, _, cx| {
                            this.modal_dialog = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                )
            }
            ModalDialog::Describe { preview, image } => {
                let src = if let Some(img) = image.clone() {
                    Some(CaptureImageSource::Fallback(img))
                } else {
                    self.thumbs.resolve_keyframe_nonblocking(
                        self.agent.is_live(),
                        self.assets_dir.as_deref(),
                        &preview.capture_id,
                        &preview.capture_app,
                        &preview.capture_title,
                    )
                };
                let intro = trf(
                    "This image will be sent to {0} (model {1}, {2}). The text that comes back is shown here and not saved.",
                    &[&provider_display_name(&preview.provider), &preview.model, &preview.endpoint],
                );
                let redact_note = crate::views::detail_pane::redaction_note(preview.redacted);

                let mut preview_box = div()
                    .w_full()
                    .h(px(220.0))
                    .rounded(px(6.0))
                    .bg(t.subtle_fill_secondary)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center();
                if let Some(src) = src {
                    preview_box =
                        preview_box.child(src.into_img_element(ObjectFit::Contain).size_full());
                }

                let body_el = v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(body(intro).text_color(t.text_primary))
                    .child(caption(redact_note).text_color(t.text_secondary))
                    .child(preview_box)
                    .into_any_element();

                Some(
                    render_content_dialog(
                        "launcher-describe-dialog",
                        tr("Send this image?"),
                        body_el,
                        tr("Send"),
                        tr("Cancel"),
                        false,
                        false,
                        t,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_describe(cx);
                        }),
                        cx.listener(|this, _, _, cx| {
                            this.close_modal_dialog();
                            flush_retired_images_later(cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                )
            }
        }
    }
}

impl Render for LauncherView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        flush_retired_images(Some(window), cx);
        crate::fluent::controls::begin_modal_frame(window);
        match (self.modal_dialog.is_some(), self.dialog_return_focus.is_some()) {
            (true, false) => {
                let deletes = matches!(self.modal_dialog, Some(ModalDialog::Delete { .. }));
                self.dialog_return_focus = Some((window.focused(cx), deletes));
            }
            (false, true) => {
                let saved = self.dialog_return_focus.take();
                if self.is_shown && self.viewer.is_none() {
                    match saved {
                        Some((Some(f), false)) => window.focus(&f, cx),
                        _ => self.focus_search(window, cx),
                    }
                }
            }
            _ => {}
        }
        let hint = crate::views::edition::search_hint(&self.agent.settings());
        if self.last_hint != hint {
            self.last_hint = hint;
            self.search_input.update(cx, |inp, cx| {
                inp.set_placeholder(hint, window, cx)
            });
        }
        if !window.is_window_hovered() {
            platform::schedule_hover_check(window, cx);
        }
        let t = FluentTheme::of(cx);
        let vp = window.viewport_size();
        self.last_viewport_w = f32::from(vp.width).max(1.0);
        self.last_viewport_h = f32::from(vp.height).max(1.0);

        let locked = self.agent.status().locked;
        let conn = self.agent.connection_state();
        let is_offline = matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
        let index_queue_text = {
            let st = self.agent.status();
            (!is_offline && crate::mock::types::index_queue_banner_visible(&st))
                .then(|| crate::mock::types::index_queue_banner_text(&st))
        };

        let ai_enabled = self.agent.settings().ai.enabled;
        let detail_w = if self.last_viewport_w < 900.0 {
            280.0
        } else {
            380.0
        };

        if self.agent.is_live() && !locked && !self.ask_mode {
            let mut missing = Vec::new();
            for g in &self.groups {
                for item in g.visible() {
                    if !item.is_audio()
                        && self
                            .thumbs
                            .resolve_thumb_nonblocking(true, None, &item.id, &item.app, &item.title)
                            .is_none()
                    {
                        missing.push(item.id.clone());
                    }
                }
            }
            for id in missing {
                self.schedule_thumb_fetch(id, cx);
            }
            if let Some(ref item) = self.detail.item
                && !item.is_audio()
            {
                self.schedule_keyframe_fetch(item.id.clone(), cx);
            }
        }

        let search_row = self.render_search_row(&t, window, cx);
        let show_filters = !locked && !self.ask_mode;
        let filter_row = show_filters.then(|| self.render_filter_row(&t, cx));

        let body_section = if locked {
            div()
                .id("launcher-locked-panel")
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.unlock_view.clone())
                .into_any_element()
        } else {
            let left_area = self.render_results_area(&t, cx);
            let is_live = self.agent.is_live();
            let detail_img = self.detail.item.as_ref().and_then(|item| {
                (!item.is_audio()).then(|| {
                    self.thumbs.resolve_keyframe_nonblocking(
                        is_live,
                        self.assets_dir.as_deref(),
                        &item.id,
                        &item.app,
                        &item.title,
                    )
                })?
            });

            let show_main_replay = self.show_main_cb.clone();
            let entity_replay = cx.entity().downgrade();
            let entity_desc = cx.entity().downgrade();
            let entity_close_desc = cx.entity().downgrade();

            let detail_callbacks = DetailCallbacks {
                on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                    show_main_replay(
                        Page::Replays,
                        Some(format!("{replay_id}@{offset_ms}")),
                        window,
                        cx,
                    );
                    let _ = entity_replay.update(cx, |this, cx| {
                        this.hide_launcher(window, cx);
                    });
                }),
                on_describe: Rc::new(move |capture_id, _window, cx| {
                    let _ = entity_desc.update(cx, |this, cx| {
                        this.request_describe(capture_id, cx);
                    });
                }),
                on_close_describe: Rc::new(move |_, _window, cx| {
                    let _ = entity_close_desc.update(cx, |this, cx| {
                        this.detail.close_describe();
                        cx.notify();
                    });
                }),
            };

            let detail_pane = render_detail_pane(
                &self.detail,
                detail_img,
                ai_enabled,
                detail_w,
                &t,
                detail_callbacks,
            );

            h_flex()
                .id("launcher-body-grid")
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .when(
                            results_are_stale(
                                self.is_busy,
                                &self.results_query,
                                self.query_text.trim(),
                            ),
                            |d| d.opacity(0.5),
                        )
                        .child(left_area),
                )
                .child(
                    div()
                        .w(px(detail_w))
                        .h_full()
                        .flex_shrink_0()
                        .border_l_1()
                        .border_color(t.card_stroke_default)
                        .bg(t.layer_fill_default)
                        .child(detail_pane),
                )
                .into_any_element()
        };

        let footer_bar = (!locked).then(|| self.render_footer_bar(&t, cx));
        let dropdown_overlay = self.render_dropdown_overlay(&t, cx);
        let menu_overlay = self.render_card_menu_overlay(&t, cx);
        if let Some(start) = self.closing {
            let left = crate::motion::exit_frame(start.elapsed(), crate::motion::EXIT_FAST, crate::motion::EXIT_DY, false);
            crate::fluent::controls::fade_prompts(left.map_or(0.0, |(opacity, _)| opacity));
        }
        let viewer_overlay = if locked { None } else { self.render_viewer(window, cx) };
        let modal_overlay = self.render_modal_overlay(&t, cx);

        let bar_avail_w = (self.last_viewport_w - 32.0).max(240.0);
        let root = v_flex()
            .id("launcher-root")
            .font(crate::i18n::ui_font())
            .relative()
            .track_focus(&self.root_focus)
            .on_mouse_move(|_, _, cx| crate::presence::input(cx))
            .on_scroll_wheel(|_, _, cx| crate::presence::input(cx))
            .capture_any_mouse_down(|_, _, cx| crate::presence::input(cx))
            .size_full()
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_root_key_down(ev, window, cx);
            }))
            .child(search_row)
            .when_some(filter_row, |d, row| d.child(row))
            .when(is_offline && !locked, |d| {
                let title = friendly_error_text(conn, None);
                let msg = if conn == AgentErrorKind::NotRunning {
                    tr("Start BetterRecall to search your history.")
                } else {
                    tr("BetterRecall on this pipe did not match the installed binary.")
                };
                let mut bar = FluentInfoBar::new(
                    "launcher-offline-bar",
                    InfoBarSeverity::Warning,
                    title,
                    msg,
                )
                .closable(false)
                .available_width(bar_avail_w);
                if conn == AgentErrorKind::NotRunning
                    && let Some(exe_dir) = self.agent.ui_exe_dir()
                    && !self.start_busy
                {
                    bar = bar.action(
                        tr("Start BetterRecall"),
                        cx.listener(move |this, _, _, cx| {
                            this.start_busy = true;
                            this.start_gen += 1;
                            let gen_at_start = this.start_gen;
                            cx.notify();
                            let dir = exe_dir.clone();
                            cx.spawn(async move |weak, cx| {
                                let ok = cx
                                    .background_spawn(async move { AgentStart::try_start(&dir) })
                                    .await;
                                let _ = weak.update(cx, |this, cx| {
                                    if !ok {
                                        this.start_busy = false;
                                        this.message_text =
                                            tr("Could not start BetterRecall.").to_string();
                                    }
                                    cx.notify();
                                });
                                if !ok {
                                    return;
                                }
                                cx.background_executor().timer(START_RETRY_AFTER).await;
                                let _ = weak.update(cx, |this, cx| {
                                    if this.start_busy && this.start_gen == gen_at_start {
                                        this.start_busy = false;
                                        if this.agent.connection_state() == AgentErrorKind::NotRunning {
                                            this.message_text =
                                                tr("Could not start BetterRecall.").to_string();
                                        }
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }),
                    );
                }
                d.child(div().px(px(16.0)).pb(px(6.0)).child(bar))
            })
            .when(
                !is_offline && !locked && self.agent.models_list().search_models_missing(),
                |d| {
                    let show_main = self.show_main_cb.clone();
                    d.child(
                        div().px(px(16.0)).pb(px(6.0)).child(
                            FluentInfoBar::new(
                                "launcher-models-bar",
                                InfoBarSeverity::Warning,
                                tr(crate::mock::SEARCH_MODELS_MISSING_TITLE),
                                tr(crate::mock::SEARCH_MODELS_MISSING_TEXT),
                            )
                            .closable(false)
                            .available_width(bar_avail_w)
                            .action(
                                tr("Open Models"),
                                cx.listener(move |this, _, window, cx| {
                                    show_main(
                                        Page::Settings,
                                        Some("models".to_string()),
                                        window,
                                        cx,
                                    );
                                    this.hide_launcher(window, cx);
                                }),
                            ),
                        ),
                    )
                },
            )
            .when_some(index_queue_text, |d, msg| {
                let show_capture = self.show_main_cb.clone();
                let show_perf = self.show_main_cb.clone();
                d.child(
                    div().px(px(16.0)).pb(px(6.0)).child(
                        FluentInfoBar::new(
                            "launcher-index-queue-bar",
                            InfoBarSeverity::Warning,
                            tr("Long index queue"),
                            msg,
                        )
                        .closable(false)
                        .available_width(bar_avail_w)
                        .action(
                            tr("Capture settings"),
                            cx.listener(move |this, _, window, cx| {
                                show_capture(Page::Settings, Some("capture".to_string()), window, cx);
                                this.hide_launcher(window, cx);
                            }),
                        )
                        .secondary_action(
                            tr("Performance mode"),
                            cx.listener(move |this, _, window, cx| {
                                show_perf(Page::Settings, Some("performance".to_string()), window, cx);
                                this.hide_launcher(window, cx);
                            }),
                        ),
                    ),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(is_offline && !locked, |d| d.opacity(0.5))
                    .child(body_section),
            )
            .when_some(footer_bar, |d, bar| d.child(bar))
            .when_some(dropdown_overlay, |d, ov| d.child(ov))
            .when_some(menu_overlay, |d, ov| d.child(ov))
            .when_some(viewer_overlay, |d, ov| d.child(ov))
            .when_some(modal_overlay, |d, ov| d.child(ov));
        if let Some(start) = self.closing {
            let (opacity, dy) = crate::motion::exit_frame(
                start.elapsed(),
                crate::motion::EXIT_FAST,
                crate::motion::EXIT_DY,
                false,
            )
            .unwrap_or((0.0, crate::motion::EXIT_DY));
            return root
                .opacity(opacity)
                .top(px(dy))
                .child(
                    gpui::canvas(|_, _, _| {}, |_, _, window, _| window.request_animation_frame())
                        .absolute()
                        .size_0(),
                )
                .into_any_element();
        }
        crate::motion::rise_in(
            root,
            ("launcher-open", self.show_gen),
            crate::motion::DIALOG_ENTER_DY,
            crate::motion::NORMAL,
            crate::motion::PAGE_ENTER_FROM_OPACITY,
        )
        .into_any_element()
    }
}

fn result_message(total: usize, degraded: Option<&str>) -> String {
    let count = trn(total as i64, "1 result", "{0} results");
    match (total, degraded) {
        (0, Some("vector")) => {
            tr("No text matches. Visual search is starting; try again in a few seconds.").to_string()
        }
        (0, Some("vector-unavailable")) => {
            tr("No text matches. Visual search is unavailable right now.").to_string()
        }
        (0, _) => tr("No matches.").to_string(),
        (_, Some("vector")) => trf(
            "{0}, text matches only: visual search is starting, try again in a few seconds",
            &[&count],
        ),
        (_, Some("vector-unavailable")) => {
            trf("{0}, text matches only: visual search is unavailable", &[&count])
        }
        _ => count,
    }
}

fn result_message_without_images(total: usize, degraded: Option<&str>) -> String {
    let count = trn(total as i64, "1 result", "{0} results");
    match (total, degraded) {
        (0, Some("vector")) => tr("No text matches. Search by meaning is starting; try again in a few seconds.").to_string(),
        (0, Some("vector-unavailable")) => tr("No text matches. Search by meaning is unavailable right now.").to_string(),
        (_, Some("vector")) => trf("{0}, text matches only: search by meaning is starting, try again in a few seconds", &[&count]),
        (_, Some("vector-unavailable")) => trf("{0}, text matches only: search by meaning is unavailable", &[&count]),
        _ => result_message(total, degraded),
    }
}

fn results_are_stale(busy: bool, results_query: &str, current: &str) -> bool {
    busy && !results_query.is_empty() && results_query != current
}

fn same_search(running_or_shown: Option<&str>, next: &str) -> bool {
    running_or_shown == Some(next)
}

#[derive(Debug, PartialEq, Eq)]
enum ToggleAction {
    Hide,
    Focus,
    Show,
}

fn toggle_action(shown: bool, active: bool) -> ToggleAction {
    match (shown, active) {
        (true, true) => ToggleAction::Hide,
        (true, false) => ToggleAction::Focus,
        (false, _) => ToggleAction::Show,
    }
}

fn sites_seen_with_app<'a>(
    items: impl Iterator<Item = &'a CaptureItem>,
    app: &str,
) -> Vec<crate::mock::types::FacetCount> {
    let mut out: Vec<crate::mock::types::FacetCount> = Vec::new();
    for item in items {
        let site = item.site.trim();
        if site.is_empty() || !item.app.trim().eq_ignore_ascii_case(app) {
            continue;
        }
        match out.iter_mut().find(|f| f.name.eq_ignore_ascii_case(site)) {
            Some(f) => f.count += 1,
            None => out.push(crate::mock::types::FacetCount {
                name: site.to_string(),
                count: 1,
            }),
        }
    }
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    out
}

#[cfg(test)]
mod search_key_tests {
    use super::same_search;

    #[test]
    fn old_results_are_stale_only_while_another_query_runs() {
        let _why = br_testwhy::why!("528a78e: search window must dim previous results only while a different query is in flight, not when idle or repeating the same query (agents.md 3.12)");
        use super::results_are_stale;
        assert!(results_are_stale(true, "settings", "BetterRecall"));
        assert!(!results_are_stale(false, "settings", "BetterRecall"));
        assert!(!results_are_stale(true, "BetterRecall", "BetterRecall"));
        assert!(!results_are_stale(true, "", "BetterRecall"));
    }

    #[test]
    fn lite_result_line_names_no_visual_search() {
        let _why = br_testwhy::why!("0.8.0 Optiplex, 0.7.1 too: without the search model the search window of Lite said that visual search is unavailable, but Lite has none");
        for total in [0, 1, 60] {
            for degraded in ["vector", "vector-unavailable"] {
                let text = super::result_message_without_images(total, Some(degraded));
                assert!(text.to_lowercase().contains("search by meaning") && !text.to_lowercase().contains("visual"), "{text}");
            }
            assert_eq!(super::result_message(total, None), super::result_message_without_images(total, None));
        }
    }

    #[test]
    fn result_line_has_no_timing() {
        let _why = br_testwhy::why!("78601f7: search result status line exposed developer ms timings; result_message must omit timings (agents.md 3.12, 5)");
        use super::result_message;
        assert_eq!("60 results", result_message(60, None));
        assert_eq!("1 result", result_message(1, None));
        assert_eq!("No matches.", result_message(0, None));
        assert!(!result_message(5, Some("vector")).contains(" ms"));
    }

    #[test]
    fn toggle_focuses_an_inactive_launcher() {
        let _why = br_testwhy::why!("S18-4-03: Start-menu launch or hotkey hid a shown but inactive search window; toggle hides only when shown and active, else focuses");
        use super::{ToggleAction, toggle_action};
        assert_eq!(ToggleAction::Hide, toggle_action(true, true));
        assert_eq!(ToggleAction::Focus, toggle_action(true, false));
        assert_eq!(ToggleAction::Show, toggle_action(false, false));
        assert_eq!(ToggleAction::Show, toggle_action(false, true));
    }

    #[test]
    fn website_list_narrows_to_chosen_app_s19_t07() {
        let _why = br_testwhy::why!("S19-T-07: Website filter listed every site while an App filter was chosen; sites_seen_with_app keeps only sites of that app from loaded results");
        use super::sites_seen_with_app;
        let item = |app: &str, site: &str| crate::mock::CaptureItem {
            id: String::new(),
            ts: chrono::Utc::now(),
            kind: crate::mock::types::CaptureKind::Screen,
            app: app.to_string(),
            title: String::new(),
            snippet: String::new(),
            has_thumb: false,
            duration_s: None,
            is_weak: false,
            site: site.to_string(),
            replay_id: None,
            replay_offset_ms: None,
            text_match: false,
            query: String::new(),
            ago: String::new(),
        };
        let items = [
            item("msedge", "github.com"),
            item("msedge", "GitHub.com"),
            item("msedge", "docs.rs"),
            item("chrome", "news.example"),
            item("MSEDGE", ""),
        ];
        let sites = sites_seen_with_app(items.iter(), "MSEdge");
        let names: Vec<(&str, usize)> = sites.iter().map(|f| (f.name.as_str(), f.count)).collect();
        assert_eq!(names, vec![("github.com", 2), ("docs.rs", 1)]);
    }

    #[test]
    fn one_search_runs_and_the_newest_text_follows_d36() {
        let _why = br_testwhy::why!("D36: every key press sent one more full search next to the running ones; one search runs at a time and the newest text starts when it returns");
        let mut slot = super::SearchSlot::default();
        assert!(slot.claim());
        assert!(!slot.claim());
        assert!(!slot.claim());
        assert!(slot.finish(), "the waiting text starts once");
        assert!(slot.claim());
        assert!(!slot.finish());
        assert!(slot.claim());
    }

    #[test]
    fn a_search_without_pictures_is_repeated_three_times_b19() {
        let _why = br_testwhy::why!("B19: behind a long worker job the query embedding timed out and the search window said 'try again in a few seconds' but never did; it repeats the search after 4, 8 and 16 s, and only while visual search is starting");
        let waits: Vec<u64> = (0..5).filter_map(|n| super::visual_retry_wait(Some("vector"), n)).map(|d| d.as_secs()).collect();
        assert_eq!(vec![4, 8, 16], waits);
        assert_eq!(None, super::visual_retry_wait(Some("vector-unavailable"), 0));
        assert_eq!(None, super::visual_retry_wait(None, 0));
    }

    #[test]
    fn a_cleared_box_starts_no_search_d36() {
        let _why = br_testwhy::why!("D36: the X button and Ask emptied the box while a newer text waited, so an empty search went to the agent and 'Invalid q.' showed; clearing forgets the waiting text, and an empty box or Ask mode never searches");
        let mut slot = super::SearchSlot::default();
        assert!(slot.claim());
        assert!(!slot.claim());
        slot.forget();
        assert!(!slot.finish());
        assert!(super::search_wanted("report", false));
        assert!(!super::search_wanted("  ", false));
        assert!(!super::search_wanted("report", true));
    }

    #[test]
    fn enter_repeats_only_a_changed_search() {
        let _why = br_testwhy::why!("86e9aac: pressing Enter in the search box re-ran an identical query; same_search must skip redundant queries");
        assert!(same_search(Some("a"), "a"));
        assert!(!same_search(Some("a"), "b"));
        assert!(!same_search(None, "a"));
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn a_repeated_search_keeps_a_selected_result_in_view_b19() {
        let _why = br_testwhy::why!("B19: the search window repeats a search by itself; a selected result that moved below the first few of its group must stay selected, so the group opens");
        let agent = MockAgent::new(MockOptions::default());
        let now = agent.now();
        let items: Vec<CaptureItem> = agent
            .timeline(now - chrono::Duration::days(7), now, 60)
            .unwrap()
            .iter()
            .map(|m| CaptureItem::from_meta(m, now))
            .collect();
        let mut groups = regroup(items, &[]);
        let big = groups.iter().position(ResultGroup::has_more).expect("a group with more than three");
        let first = groups[big].all[0].id.clone();
        show_selected(&mut groups, Some(&first));
        show_selected(&mut groups, None);
        assert!(groups[big].has_more(), "nothing hidden, nothing opened");
        let last = groups[big].all.last().unwrap().id.clone();
        show_selected(&mut groups, Some(&last));
        assert!(groups[big].visible().iter().any(|i| i.id == last));
    }

    #[test]
    fn rerun_of_the_same_search_keeps_expanded_groups_s21_g14() {
        let _why = br_testwhy::why!("s21 G14 review: a reconnect or a large removal ran the same search again and collapsed Show all, so selection and scroll went back to the top; regroup expands the same groups again");
        let agent = MockAgent::new(MockOptions::default());
        let now = agent.now();
        let items: Vec<CaptureItem> = agent
            .timeline(now - chrono::Duration::days(7), now, 60)
            .unwrap()
            .iter()
            .map(|m| CaptureItem::from_meta(m, now))
            .collect();
        let mut groups = regroup(items.clone(), &[]);
        assert!(expanded_kinds(&groups).is_empty());
        let big = groups.iter().position(ResultGroup::has_more).expect("a group with more than three");
        groups[big].show_all();
        let open = expanded_kinds(&groups);
        assert_eq!(vec![groups[big].kind], open);
        let again = regroup(items, &open);
        assert!(!again[big].has_more());
        assert_eq!(open, expanded_kinds(&again));
    }

    #[test]
    fn arrow_keys_scroll_the_selected_result_into_view_s21_g14() {
        let _why = br_testwhy::why!("s21 G14: arrow keys selected results below the visible part of the search window and Shift+F10 opened its menu at the unscrolled place; scroll_to_card and card_place use the real layout");
        let groups = [3, 3, 7];
        assert_eq!(Some((0, 0, 48.0)), card_place(&groups, 3, 0));
        assert_eq!(Some((0, 1, 278.0)), card_place(&groups, 3, 4));
        assert_eq!(Some((2, 0, 872.0)), card_place(&groups, 3, 12));
        assert_eq!(None, card_place(&groups, 3, 13));
        assert_eq!(None, scroll_to_card(&groups, 3, 1, 0.0, 500.0));
        assert_eq!(Some(550.0), scroll_to_card(&groups, 3, 12, 0.0, 500.0));
        assert_eq!(Some(230.0), scroll_to_card(&groups, 3, 4, 550.0, 500.0));
        assert_eq!(Some(0.0), scroll_to_card(&groups, 3, 0, 550.0, 500.0));
    }

    #[test]
    fn selection_follows_the_capture_when_others_are_removed_s21_g1() {
        let _why = br_testwhy::why!("s21 G1 G16: Delete and Copy in the search window hit another capture after an earlier result was removed, and an own delete jumped to result 1; selection_after_change finds the capture by id, else its neighbour");
        let agent = MockAgent::new(MockOptions::default());
        let now = agent.now();
        let items: Vec<CaptureItem> = agent
            .timeline(now - chrono::Duration::days(7), now, 4)
            .unwrap()
            .iter()
            .map(|m| CaptureItem::from_meta(m, now))
            .collect();
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(4, ids.len());
        let without = |gone: &[usize]| -> Vec<CaptureItem> {
            items
                .iter()
                .enumerate()
                .filter(|(i, _)| !gone.contains(i))
                .map(|(_, it)| it.clone())
                .collect()
        };
        assert_eq!(Some(1), selection_after_change(&ids, 2, &without(&[0])));
        assert_eq!(Some(2), selection_after_change(&ids, 2, &without(&[2])));
        assert_eq!(Some(1), selection_after_change(&ids, 2, &without(&[0, 2])));
        assert_eq!(Some(2), selection_after_change(&ids, 3, &without(&[3])));
        assert_eq!(None, selection_after_change(&ids, 2, &[]));
    }
}
