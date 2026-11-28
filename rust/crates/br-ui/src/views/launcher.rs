// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `LauncherWindow` pixel-level port (`src/BetterRecall.UI/Views/LauncherWindow.xaml(.cs)`):
//! Borderless Mica search overlay (`1204×732` client DIPs), search box with IME & clear button,
//! Ask toggle & close button, 4 WinUI ComboBox filters + result summary line, grouped result grid
//! (`Text matches`, `Visual matches`, `Audio matches`, `Replay matches`) with `Show all (N)`,
//! recent searches history panel & empty hint, card context `MenuFlyout` (`--mock-menu`),
//! delete & cloud-describe `ContentDialog`s, right `DetailPane`, and bottom status footer bar.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use chrono::{Local, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ObjectFit, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentDropdownButton, FluentHyperlinkButton, FluentProgressRing,
    FluentToggleButton, InfoBarSeverity, MenuActionHandler, MenuFlyoutEntry,
    render_content_dialog, render_dropdown_popup, render_menu_flyout,
};
use crate::fluent::icons::{
    CHAT, COPY, DELETE, DISMISS, GLOBE, HISTORY, SAVE_AS, SEARCH, glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{FONT_TEXT, body, body_strong, caption};
use crate::mock::{
    AgentApi, CaptureItem, DescribePreview, FacetsReply, KindFilter, PurgeScope, ResultGroup,
    SearchQuery, TimeRange, app_name, provider_display_name, status_full_parts,
};
use crate::platform;
use crate::views::detail_pane::{DescribeBanner, DetailCallbacks, DetailState, render_detail_pane};
use crate::views::templates::{ThumbnailCache, capture_png_bytes, render_result_card};

pub type ShowMainCallback = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    highlighted: usize,
    show_focus_ring: bool,
}

#[derive(Debug, Clone)]
enum ModalDialog {
    Delete {
        item: CaptureItem,
        scope: DeleteScope,
        rows: usize,
        token: String,
    },
    Describe {
        preview: DescribePreview,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusRegion {
    Search,
    Results,
    History,
}

pub struct LauncherView {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    show_main_cb: ShowMainCallback,
    capturable: bool,

    search_input: Entity<InputState>,
    root_focus: FocusHandle,
    results_focus: FocusHandle,
    history_focus: FocusHandle,

    is_shown: bool,
    ask_mode: bool,
    ask_messages: Vec<(String, String)>,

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

    detail: DetailState,
    thumbs: ThumbnailCache,

    active_dropdown: Option<(ActiveDropdown, Option<usize>)>,
    card_menu: Option<CardMenuState>,
    modal_dialog: Option<ModalDialog>,
    focus_region: FocusRegion,

    /// Remembered client width for arrow-key column math.
    last_viewport_w: f32,
    last_viewport_h: f32,

    _subscriptions: Vec<Subscription>,
}

impl LauncherView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        agent: Arc<dyn AgentApi>,
        initial_query: Option<String>,
        open_menu_on_start: bool,
        assets_dir: Option<PathBuf>,
        capturable: bool,
        show_main_cb: ShowMainCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_str = initial_query.clone().unwrap_or_default();
        let search_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("Search everything you have seen or heard");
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
                    // Keep BR_UI_TRACE_INPUT stderr trace of UTF-16 code points.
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
                            this.run_search(cx);
                        }
                    }
                }
                InputEvent::PressEnter { .. } => {
                    if this.ask_mode {
                        if !this.agent.settings().ai.enabled {
                            cx.notify();
                            return;
                        }
                        let q = this.query_text.trim().to_string();
                        if !q.is_empty() {
                            this.ask_messages.push((
                                q,
                                "Based on your recent activity, here is the information you requested."
                                    .to_string(),
                            ));
                            this.query_text.clear();
                            this.search_input
                                .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                            cx.notify();
                        }
                    } else if !this.agent.status().locked {
                        this.run_search(cx);
                        this.commit_history();
                        cx.notify();
                    }
                }
                _ => {}
            },
        ));

        // Hide the launcher on window deactivation unless a dropdown, card menu, dialog, or lock is active.
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && this.is_shown
                && !this.has_modal_or_popup()
                && !this.agent.status().locked
            {
                this.hide_launcher(window, cx);
            }
            cx.notify();
        }));

        let mut view = Self {
            agent,
            assets_dir,
            show_main_cb,
            capturable,
            search_input,
            root_focus,
            results_focus,
            history_focus,
            is_shown: false,
            ask_mode: false,
            ask_messages: Vec::new(),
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
            is_busy: false,
            detail: DetailState::default(),
            thumbs: ThumbnailCache::default(),
            active_dropdown: None,
            card_menu: None,
            modal_dialog: None,
            focus_region: FocusRegion::Search,
            last_viewport_w: 1204.0,
            last_viewport_h: 732.0,
            _subscriptions: subscriptions,
        };

        if initial_query.is_some() {
            view.prepare_for_show(initial_query.as_deref(), open_menu_on_start, window, cx);
        }

        view
    }

    fn has_modal_or_popup(&self) -> bool {
        self.active_dropdown.is_some() || self.card_menu.is_some() || self.modal_dialog.is_some()
    }

    /// S8-5: Live settings refresh (invoked from MainShell on Settings Save or toggle changes,
    /// even while the launcher window is hidden) so Ask mode & topmost stay immediately in sync.
    pub fn on_settings_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.agent.settings();
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::set_launcher_topmost(hwnd, settings.ui.search_always_on_top);
        }
        cx.notify();
    }

    /// Position, configure, populate, and show the warm launcher window (matches `ShowLauncher`).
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
            platform::apply_display_affinity(hwnd, self.capturable);
            platform::set_launcher_topmost(hwnd, always_on_top);
            platform::show_hwnd(hwnd);
        }
        window.activate();
        self.prepare_for_show(query, open_menu, window, cx);
    }

    /// Populate launcher state right before / after showing.
    pub fn prepare_for_show(
        &mut self,
        query: Option<&str>,
        open_menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_shown = true;
        self.active_dropdown = None;
        self.card_menu = None;
        self.modal_dialog = None;

        if self.agent.status().locked {
            self.drop_data();
            // S8-9: Focus root so Tab visits the top-right Close button first, then Unlock.
            window.focus(&self.root_focus, cx);
            cx.notify();
            return;
        }

        self.load_side_data();

        if let Some(q) = query {
            let trimmed_owned = q.to_string();
            self.query_text = trimmed_owned.clone();
            self.search_input.update(cx, |inp, cx| {
                inp.set_value(trimmed_owned, window, cx);
            });
        }

        if !self.query_text.trim().is_empty() {
            self.run_search(cx);
        } else {
            self.clear_results();
            self.detail.clear();
            self.message_text.clear();
        }

        self.focus_search_and_select_all(window, cx);

        if open_menu && let Some(first) = self.flat_results.first().cloned() {
            // Matches LauncherWindow.xaml.cs line 67: Placement = RightEdgeAlignedTop on first card
            // Card 0 is at client (12, 157), width 264 -> right edge at 276 + 4px gap = 280, y = 157.
            self.card_menu = Some(CardMenuState {
                item: first,
                x: 280.0,
                y: 157.0,
                highlighted: 0,
                show_focus_ring: true,
            });
        }

        cx.notify();
    }

    /// Hide the launcher and drop decrypted data from memory (matches `HideLauncher` + `DropData`).
    pub fn hide_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query_text.trim().is_empty() && !self.flat_results.is_empty() {
            self.commit_history();
        }
        self.is_shown = false;
        window.set_visible(false);
        self.drop_data();
        cx.notify();
    }

    pub fn drop_data(&mut self) {
        self.ask_mode = false;
        self.ask_messages.clear();
        self.active_dropdown = None;
        self.card_menu = None;
        self.modal_dialog = None;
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
        self.is_busy = false;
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

    fn load_side_data(&mut self) {
        if let Ok(hist) = self.agent.history() {
            self.history = hist.into_iter().map(|h| h.q).collect();
        } else {
            self.history.clear();
        }
        self.load_facets();
    }

    fn load_facets(&mut self) {
        let now = Utc::now();
        let (from, to) = self.range.bounds(now);
        let to_eff = from.map(|_| to.unwrap_or_else(|| now + chrono::Duration::minutes(1)));
        if let Ok(f) = self.agent.facets(from, to_eff) {
            self.facets = f;
        } else {
            self.facets = FacetsReply {
                apps: Vec::new(),
                sites: Vec::new(),
            };
        }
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

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let trimmed = self.query_text.trim();
        if trimmed.is_empty() {
            self.clear_results();
            self.detail.clear();
            self.message_text = "Type to search. Arrow keys move, Esc hides.".to_string();
            self.is_busy = false;
            cx.notify();
            return;
        }

        let q_text: String = trimmed.chars().take(1024).collect();
        let now = Utc::now();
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

        match self.agent.search(&query) {
            Ok(resp) => {
                let items: Vec<CaptureItem> = resp
                    .results
                    .iter()
                    .map(|h| CaptureItem::from_hit(h, &q_text, now))
                    .collect();
                self.groups = ResultGroup::build(items);
                self.rebuild_flat();
                let total = self.total_result_count();
                self.message_text = match (total, resp.degraded.as_deref()) {
                    (0, Some("vector")) => {
                        "No text matches. Visual search is starting; try again in a few seconds."
                            .to_string()
                    }
                    (0, Some("vector-unavailable")) => {
                        "No text matches. Visual search is unavailable right now.".to_string()
                    }
                    (0, _) => "No matches.".to_string(),
                    (n, Some("vector")) => format!(
                        "{n} results in {} ms, text matches only: visual search is starting, try again in a few seconds",
                        resp.took_ms
                    ),
                    (n, Some("vector-unavailable")) => format!(
                        "{n} results in {} ms, text matches only: visual search is unavailable",
                        resp.took_ms
                    ),
                    (n, _) => format!("{n} results in {} ms", resp.took_ms),
                };
                if self.flat_results.is_empty() {
                    self.set_selected_index(None);
                } else {
                    self.set_selected_index(Some(0));
                }
            }
            Err(err) => {
                self.clear_results();
                self.detail.clear();
                self.message_text = err.message;
            }
        }
        self.is_busy = false;
        cx.notify();
    }

    fn set_selected_index(&mut self, next: Option<usize>) {
        self.selected_index = next.filter(|&i| i < self.flat_results.len());
        let item = self
            .selected_index
            .and_then(|i| self.flat_results.get(i).cloned());
        self.load_detail(item);
    }

    fn load_detail(&mut self, item: Option<CaptureItem>) {
        let Some(item) = item else {
            self.detail.clear();
            return;
        };
        match self.agent.get_capture(&item.id) {
            Ok(d) => self.detail.set_item(Some(item), d.text, None),
            Err(e) => self.detail.set_item(Some(item), String::new(), Some(e.message)),
        }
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

    fn commit_history(&mut self) {
        let q = self.query_text.trim().to_string();
        if q.is_empty() || q.len() > 1024 {
            return;
        }
        if self.agent.history_add(&q).is_ok() {
            self.history.retain(|h| h != &q);
            self.history.insert(0, q);
        }
    }

    fn show_history(&self) -> bool {
        !self.ask_mode
            && self.query_text.trim().is_empty()
            && !self.history.is_empty()
            && !self.agent.status().locked
    }

    // ---------------- filter options ----------------

    fn app_options(&self) -> Vec<(String, String)> {
        let mut opts = vec![("All apps".to_string(), String::new())];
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
        let mut opts = vec![("All websites".to_string(), String::new())];
        let mut found = self.site_filter.is_empty();
        for f in &self.facets.sites {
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

    fn select_dropdown_item(&mut self, which: ActiveDropdown, idx: usize, cx: &mut Context<Self>) {
        match which {
            ActiveDropdown::Range => {
                let next = TimeRange::from_index(idx);
                if next != self.range {
                    self.range = next;
                    if !self.agent.status().locked {
                        self.load_facets();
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

    // ---------------- card actions (copy, save as, delete, describe) ----------------

    fn copy_item(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        let res = if item.has_image() {
            let png = capture_png_bytes(
                self.assets_dir.as_deref(),
                &item.id,
                &item.app,
                &item.title,
            );
            platform::clipboard::copy_png_excluded(&png)
        } else {
            let text = self
                .agent
                .get_capture(&item.id)
                .ok()
                .map(|d| d.text)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| item.display_title().to_string());
            platform::clipboard::copy_text_excluded(&text)
        };

        self.message_text = match res {
            Ok(()) => "Copied. It stays out of clipboard history.".to_string(),
            Err(e) => format!("Copy failed: {e}"),
        };
        cx.notify();
    }

    fn save_as_item(&mut self, item: &CaptureItem, cx: &mut Context<Self>) {
        let stamp = item
            .ts
            .with_timezone(&Local)
            .format("%Y-%m-%d %H%M%S")
            .to_string();
        let ext = if item.has_image() { "png" } else { "txt" };
        let file_name = format!("BetterRecall {stamp}.{ext}");

        let target_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join("Downloads"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let full_path = target_dir.join(&file_name);

        let write_res = if item.has_image() {
            let png = capture_png_bytes(
                self.assets_dir.as_deref(),
                &item.id,
                &item.app,
                &item.title,
            );
            std::fs::write(&full_path, png)
        } else {
            let text = self
                .agent
                .get_capture(&item.id)
                .map(|d| d.text)
                .unwrap_or_else(|_| item.display_title().to_string());
            std::fs::write(&full_path, text)
        };

        self.message_text = match write_res {
            Ok(()) => format!("Saved {file_name}. The file is not encrypted."),
            Err(_) => "Something went wrong in the agent.".to_string(),
        };
        cx.notify();
    }

    fn request_delete(&mut self, item: CaptureItem, scope: DeleteScope, cx: &mut Context<Self>) {
        let api_scope = match scope {
            DeleteScope::One => PurgeScope::Id(item.id.clone()),
            DeleteScope::App => PurgeScope::App(item.app.clone()),
            DeleteScope::Site => PurgeScope::Site(item.site.clone()),
        };
        match self.agent.purge_preview(api_scope) {
            Ok(reply) => {
                let rows = reply.rows.unwrap_or(0);
                if rows == 0 {
                    self.message_text = "That item no longer exists.".to_string();
                } else {
                    self.modal_dialog = Some(ModalDialog::Delete {
                        item,
                        scope,
                        rows,
                        token: reply.confirm,
                    });
                }
            }
            Err(e) => {
                self.message_text = e.message;
            }
        }
        cx.notify();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalDialog::Delete {
            item,
            scope,
            token,
            ..
        }) = self.modal_dialog.take()
        else {
            return;
        };

        match self.agent.purge_confirm(&token) {
            Ok(purged) => {
                let selected_id = self
                    .selected_index
                    .and_then(|i| self.flat_results.get(i))
                    .map(|it| it.id.clone());
                let prev_idx = self.selected_index.unwrap_or(0);

                for g in &mut self.groups {
                    g.remove_where(|it| match scope {
                        DeleteScope::One => it.id == item.id,
                        DeleteScope::App => it.app.eq_ignore_ascii_case(&item.app),
                        DeleteScope::Site => it.site.eq_ignore_ascii_case(&item.site),
                    });
                }
                self.groups.retain(|g| g.total() > 0);
                self.rebuild_flat();
                self.thumbs.clear();

                let next_sel = selected_id
                    .and_then(|id| self.flat_results.iter().position(|i| i.id == id))
                    .or_else(|| {
                        if self.flat_results.is_empty() {
                            None
                        } else {
                            Some(prev_idx.min(self.flat_results.len() - 1))
                        }
                    });
                self.set_selected_index(next_sel);
                self.load_facets();
                self.message_text = format!("Deleted {purged} captures.");

                if self.flat_results.is_empty() {
                    self.focus_search(window, cx);
                } else {
                    self.focus_region = FocusRegion::Results;
                    window.focus(&self.results_focus, cx);
                }
            }
            Err(e) => {
                self.message_text = e.message;
            }
        }
        cx.notify();
    }

    fn request_describe(&mut self, capture_id: String, cx: &mut Context<Self>) {
        match self.agent.describe_preview(&capture_id) {
            Ok(preview) => {
                self.modal_dialog = Some(ModalDialog::Describe { preview });
            }
            Err(err) => {
                self.detail.describe_banner = Some(DescribeBanner {
                    capture_id,
                    severity: InfoBarSeverity::Warning,
                    title: String::new(),
                    message: err.message,
                });
            }
        }
        cx.notify();
    }

    fn confirm_describe(&mut self, cx: &mut Context<Self>) {
        let Some(ModalDialog::Describe { preview }) = self.modal_dialog.take() else {
            return;
        };
        match self.agent.describe_send(&preview.token) {
            Ok(res) => {
                self.detail.describe_banner = Some(DescribeBanner {
                    capture_id: preview.capture_id,
                    severity: InfoBarSeverity::Informational,
                    title: format!("Description ({})", res.model),
                    message: res.text,
                });
            }
            Err(err) => {
                self.detail.describe_banner = Some(DescribeBanner {
                    capture_id: preview.capture_id,
                    severity: InfoBarSeverity::Warning,
                    title: String::new(),
                    message: err.message,
                });
            }
        }
        cx.notify();
    }

    // ---------------- grid & keyboard navigation ----------------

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
        let cols = self.grid_columns();
        let mut cursor = 0usize;
        let mut y = 109.0f32;
        for g in &self.groups {
            let vis = g.visible().len();
            y += 48.0; // section header
            if flat_idx < cursor + vis {
                let local = flat_idx - cursor;
                let row = local / cols;
                let col = local % cols;
                let x = 12.0 + (col as f32) * 268.0;
                let card_y = y + (row as f32) * 182.0;
                return (x, card_y);
            }
            let rows = vis.div_ceil(cols);
            y += (rows as f32) * 182.0 + 4.0;
            cursor += vis;
        }
        (280.0, 157.0)
    }

    fn open_card_menu(
        &mut self,
        flat_idx: usize,
        x: f32,
        y: f32,
        show_focus_ring: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.flat_results.get(flat_idx).cloned() else {
            return;
        };
        self.set_selected_index(Some(flat_idx));
        self.active_dropdown = None;
        self.card_menu = Some(CardMenuState {
            item,
            x,
            y,
            highlighted: 0,
            show_focus_ring,
        });
        cx.notify();
    }

    fn menu_item_count(item: &CaptureItem) -> usize {
        // Copy, Save as, Delete + optional App + optional Site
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

        // Alt+F4 hides the warm launcher (explicitly handled because WS_SYSMENU is stripped
        // to suppress DWM's ToolWindow red close box).
        if alt && key == "f4" {
            self.hide_launcher(window, cx);
            cx.stop_propagation();
            return;
        }

        // 1. Modal dialog captures Escape / Enter
        if self.modal_dialog.is_some() {
            if key == "escape" {
                self.modal_dialog = None;
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }

        // 2. Card context menu keyboard handling
        if let Some(ref mut menu) = self.card_menu {
            let count = Self::menu_item_count(&menu.item);
            match key {
                "escape" => {
                    self.card_menu = None;
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" => {
                    menu.highlighted = (menu.highlighted + 1) % count;
                    menu.show_focus_ring = true;
                    cx.notify();
                    cx.stop_propagation();
                }
                "up" => {
                    menu.highlighted = (menu.highlighted + count - 1) % count;
                    menu.show_focus_ring = true;
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    let idx = menu.highlighted;
                    self.invoke_menu_action(idx, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        // 3. Open filter dropdown keyboard handling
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

        // 4. Global launcher shortcuts: Escape hides, Ctrl+F / F3 focuses search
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
                        self.set_selected_index(Some(0));
                    }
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

        // 5. Results grid navigation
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
                    self.set_selected_index(Some(next));
                    cx.notify();
                    cx.stop_propagation();
                }
                "left" => {
                    let next = cur.saturating_sub(1);
                    self.set_selected_index(Some(next));
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" => {
                    let next = self.move_vertical(cur, 1, cols);
                    self.set_selected_index(Some(next));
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
                        self.set_selected_index(Some(next));
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                "enter" => {
                    self.commit_history();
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
                "f10" if shift => {
                    let (ax, ay) = self.card_anchor_for_index(cur);
                    self.open_card_menu(cur, ax + 268.0, ay, true, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        // 6. History list navigation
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
        self.commit_history();
        cx.notify();
    }

    // ---------------- render sections ----------------

    fn render_search_row(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let locked = self.agent.status().locked;
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let has_query = !self.query_text.is_empty();
        let all_selected = has_query
            && self.search_input.read(cx).selected_range() == (0..self.query_text.len());

        let mut search_field = Input::new(&self.search_input)
            .appearance(false)
            .disabled(locked)
            .aria_label("Search")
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
        // `Input::h` is multi-line only and shadows `Styled::h`; call `Styled::h` explicitly
        // to override `Size::Medium`'s 32px height so 20/28 text never clips descenders.
        search_field = gpui::Styled::h(search_field, px(42.0));

        // WinUI TextBox FontSize=20, Padding="12,8,44,8", height 45px, focused 2px bottom accent line.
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
            // Exact WinUI TextBox bottom border (2px accent when focused, 1px strong stroke at rest)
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
            .when(has_query && !locked && !self.is_busy, |d| {
                d.child(
                    div().absolute().right(px(6.0)).child(
                        FluentButton::new("launcher-clear-query")
                            .subtle()
                            .size(px(30.0), px(30.0))
                            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                            .content(glyph_icon(DISMISS, 11.0).text_color(t.text_secondary))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.query_text.clear();
                                this.search_input.update(cx, |inp, cx| {
                                    inp.set_value(String::new(), window, cx);
                                });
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
                        this.detail.clear();
                        let ai_on = this.agent.settings().ai.enabled;
                        let q = this.query_text.trim().to_string();
                        if ai_on && !q.is_empty() && this.ask_messages.is_empty() {
                            this.ask_messages.push((
                                q,
                                "Based on your recent activity, here is the information you requested."
                                    .to_string(),
                            ));
                            this.query_text.clear();
                            this.search_input
                                .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        }
                        this.focus_search(window, cx);
                    } else {
                        this.focus_search(window, cx);
                        if !this.agent.status().locked && !this.query_text.trim().is_empty() {
                            this.run_search(cx);
                        }
                    }
                    cx.notify();
                });
            });

        let close_btn = FluentButton::new("launcher-close-btn")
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
            .unwrap_or_else(|| "All apps".to_string());
        let app_enabled = !self.facets.apps.is_empty() || !self.app_filter.is_empty();

        let site_opts = self.site_options();
        let site_sel_label = site_opts
            .iter()
            .find(|(_, tag)| tag.eq_ignore_ascii_case(&self.site_filter))
            .map(|(l, _)| l.clone())
            .unwrap_or_else(|| "All websites".to_string());
        let site_enabled = !self.facets.sites.is_empty() || !self.site_filter.is_empty();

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
                FluentDropdownButton::new("filter-range", self.range.label())
                    .min_w(px(150.0))
                    .open(open_kind == Some(ActiveDropdown::Range))
                    .on_click(toggle(ActiveDropdown::Range)),
            )
            .child(
                FluentDropdownButton::new("filter-kind", self.kind.label())
                    .min_w(px(130.0))
                    .open(open_kind == Some(ActiveDropdown::Kind))
                    .on_click(toggle(ActiveDropdown::Kind)),
            )
            .child(
                FluentDropdownButton::new("filter-app", app_sel_label)
                    .min_w(px(150.0))
                    .max_w(px(240.0))
                    .disabled(!app_enabled)
                    .open(open_kind == Some(ActiveDropdown::App))
                    .on_click(toggle(ActiveDropdown::App)),
            )
            .child(
                FluentDropdownButton::new("filter-site", site_sel_label)
                    .min_w(px(150.0))
                    .max_w(px(240.0))
                    .disabled(!site_enabled)
                    .open(open_kind == Some(ActiveDropdown::Site))
                    .on_click(toggle(ActiveDropdown::Site)),
            )
            .child(
                body(self.message_text.clone())
                    .text_color(t.text_secondary)
                    .flex_1()
                    .min_w_0()
                    .max_h(px(40.0))
                    .overflow_hidden(),
            )
            .into_any_element()
    }

    fn render_results_area(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        if self.ask_mode {
            let ai_enabled = self.agent.settings().ai.enabled;
            if !ai_enabled {
                let show_main = self.show_main_cb.clone();
                let weak = cx.entity().downgrade();
                return div()
                    .id("launcher-ask-off")
                    .size_full()
                    .p(px(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .max_w(px(420.0))
                            .items_center()
                            .gap(px(12.0))
                            .child(glyph_icon(CHAT, 32.0).text_color(t.text_secondary))
                            .child(
                                body("Cloud chat is off. Turning it on ends BetterRecall's no-network guarantee.")
                                    .text_color(t.text_secondary)
                                    .text_center(),
                            )
                            .child(
                                FluentButton::new("launcher-ask-open-ai-settings")
                                    .accent()
                                    .label("Open AI settings")
                                    .on_click(move |_, window, cx| {
                                        show_main(
                                            Page::Settings,
                                            Some("ai".to_string()),
                                            window,
                                            cx,
                                        );
                                        let _ = weak.update(cx, |this, cx| {
                                            this.hide_launcher(window, cx);
                                        });
                                    }),
                            ),
                    )
                    .into_any_element();
            }

            return div()
                .id("launcher-ask-pane")
                .size_full()
                .p(px(24.0))
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .gap(px(12.0))
                        .when(self.ask_messages.is_empty(), |d| {
                            d.child(
                                body("Ask a question about your captured history in the box above and press Enter.")
                                    .text_color(t.text_secondary),
                            )
                        })
                        .children(self.ask_messages.iter().flat_map(|(q, a)| {
                            [
                                div()
                                    .p(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(t.card_bg_default)
                                    .border_1()
                                    .border_color(t.card_stroke_default)
                                    .child(body_strong(q.clone()).text_color(t.text_primary))
                                    .into_any_element(),
                                div()
                                    .p(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(t.layer_fill_default)
                                    .child(body(a.clone()).text_color(t.text_primary))
                                    .into_any_element(),
                            ]
                        })),
                )
                .into_any_element();
        }

        if !self.flat_results.is_empty() {
            let mut flat_cursor = 0usize;
            let mut sections: Vec<AnyElement> = Vec::with_capacity(self.groups.len());

            // Snapshot groups metadata + items so we can mutably borrow self.thumbs during render.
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
                                format!("Show all ({total})"),
                            )
                            .padding(px(2.0), px(6.0), px(2.0), px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expand_group(gi, cx);
                            })),
                        )
                    });

                let mut cards: Vec<AnyElement> = Vec::with_capacity(vis_items.len());
                for item in &vis_items {
                    let flat_idx = flat_cursor;
                    flat_cursor += 1;
                    let selected = self.selected_index == Some(flat_idx);
                    let thumb = if !item.is_audio() {
                        Some(self.thumbs.resolve(
                            self.assets_dir.as_deref(),
                            &item.id,
                            &item.app,
                            &item.title,
                        ))
                    } else {
                        None
                    };

                    let card = render_result_card(
                        flat_idx,
                        item,
                        thumb,
                        selected,
                        t,
                        cx.listener(move |this, _, window, cx| {
                            this.set_selected_index(Some(flat_idx));
                            this.commit_history();
                            this.focus_region = FocusRegion::Results;
                            window.focus(&this.results_focus, cx);
                            cx.notify();
                        }),
                        cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                            let pos = ev.position();
                            // BottomEdgeAlignedRight under the "..." button (~282px menu width).
                            let x = (f32::from(pos.x) - 270.0).max(8.0);
                            let y = f32::from(pos.y) + 14.0;
                            this.open_card_menu(flat_idx, x, y, false, cx);
                        }),
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                            let x = f32::from(ev.position.x);
                            let y = f32::from(ev.position.y);
                            this.open_card_menu(flat_idx, x, y, false, cx);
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
                .size_full()
                .overflow_y_scroll()
                .pl(px(12.0))
                .pr(px(4.0))
                .pb(px(8.0))
                .child(v_flex().w_full().children(sections))
                .into_any_element();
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
                        .w(px(420.0))
                        .h(px(40.0))
                        .pl(px(16.0))
                        .pr(px(8.0))
                        .gap(px(12.0))
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .when(is_hi, |d| d.bg(hover_bg))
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
                                .whitespace_nowrap(),
                        )
                        .child(
                            FluentButton::new(("history-del", idx))
                                .subtle()
                                .size(px(32.0), px(28.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .content(glyph_icon(DISMISS, 11.0).text_color(t.text_primary))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let _ = this.agent.history_delete(&q_del);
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
                                .items_center()
                                .justify_between()
                                .child(
                                    body_strong("Recent searches").text_color(t.text_primary),
                                )
                                .child(
                                    FluentHyperlinkButton::new("history-clear", "Clear history")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let _ = this.agent.history_clear();
                                            this.history.clear();
                                            this.history_selected = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(v_flex().w_full().children(history_items)),
                )
                .into_any_element();
        }

        // Empty hint (`LauncherWindow.xaml` lines 141-144)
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
                        body("Type what you remember: words on screen, an app, something that was said.")
                            .text_color(t.text_secondary)
                            .max_w(px(360.0))
                            .text_center(),
                    ),
            )
            .into_any_element()
    }

    fn render_footer_bar(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let st = self.agent.status();
        let status_line = status_full_parts(&st, Utc::now()).join("  ·  ");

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
                caption(status_line)
                    .text_color(t.text_secondary)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap(),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        FluentHyperlinkButton::new("launcher-link-timeline", "Timeline")
                            .on_click(open_main(Page::Timeline, None)),
                    )
                    .child(
                        FluentHyperlinkButton::new("launcher-link-replays", "Replays")
                            .on_click(open_main(Page::Replays, None)),
                    )
                    .child(
                        FluentHyperlinkButton::new("launcher-link-settings", "Settings")
                            .on_click(open_main(Page::Settings, Some("capture"))),
                    ),
            )
            .into_any_element()
    }

    fn render_dropdown_overlay(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (which, hi) = self.active_dropdown?;
        let (items, sel) = self.dropdown_items(which);
        let (x, min_w) = match which {
            ActiveDropdown::Range => (16.0, 150.0),
            ActiveDropdown::Kind => (174.0, 158.0),
            ActiveDropdown::App => (340.0, 180.0),
            ActiveDropdown::Site => (498.0, 180.0),
        };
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
                .child(div().absolute().left(px(x)).top(px(105.0)).child(popup))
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
                    "Copy image".into()
                } else {
                    "Copy text".into()
                },
                glyph: COPY,
                accelerator: Some("Ctrl+C"),
                on_click: make_cb(0),
            },
            MenuFlyoutEntry::Item {
                id: "menu-save-as",
                label: "Save as\u{2026}".into(),
                glyph: SAVE_AS,
                accelerator: None,
                on_click: make_cb(1),
            },
            MenuFlyoutEntry::Separator,
            MenuFlyoutEntry::Item {
                id: "menu-delete",
                label: "Delete".into(),
                glyph: DELETE,
                accelerator: Some("Del"),
                on_click: make_cb(2),
            },
        ];

        let mut next_idx = 3usize;
        if !item.app.is_empty() {
            entries.push(MenuFlyoutEntry::Item {
                id: "menu-delete-app",
                label: format!("Delete all from {}", app_name(&item.app)).into(),
                glyph: DELETE,
                accelerator: None,
                on_click: make_cb(next_idx),
            });
            next_idx += 1;
        }
        if item.has_site() {
            entries.push(MenuFlyoutEntry::Item {
                id: "menu-delete-site",
                label: format!("Delete all from {}", item.site).into(),
                glyph: GLOBE,
                accelerator: None,
                on_click: make_cb(next_idx),
            });
        }

        let est_w = 302.0f32;
        let est_h = 194.0f32;
        let clamped_x = menu.x.clamp(8.0, (self.last_viewport_w - est_w - 8.0).max(8.0));
        let clamped_y = menu.y.clamp(8.0, (self.last_viewport_h - est_h - 8.0).max(8.0));

        let flyout = render_menu_flyout(entries, Some(menu.highlighted), menu.show_focus_ring, t);

        Some(
            div()
                .id("launcher-menu-scrim")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.card_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.card_menu = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(clamped_x))
                        .top(px(clamped_y))
                        .child(flyout),
                )
                .into_any_element(),
        )
    }

    fn render_modal_overlay(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.modal_dialog.clone()?;
        match dialog {
            ModalDialog::Delete {
                item, scope, rows, ..
            } => {
                let (title_text, body_text) = match scope {
                    DeleteScope::One => (
                        "Delete this capture?",
                        "It is removed from the store and from search. This cannot be undone."
                            .to_string(),
                    ),
                    DeleteScope::App => (
                        "Delete all of them?",
                        format!(
                            "{rows} captures from {} will be deleted from the store and from search. This cannot be undone.",
                            app_name(&item.app)
                        ),
                    ),
                    DeleteScope::Site => (
                        "Delete all of them?",
                        format!(
                            "{rows} captures from {} will be deleted from the store and from search. This cannot be undone.",
                            item.site
                        ),
                    ),
                };

                Some(
                    render_content_dialog(
                        "launcher-delete-dialog",
                        title_text,
                        body(body_text).text_color(t.text_primary).into_any_element(),
                        "Delete",
                        "Cancel",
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
            ModalDialog::Describe { preview } => {
                let src = self.thumbs.resolve(
                    self.assets_dir.as_deref(),
                    &preview.capture_id,
                    &preview.capture_app,
                    &preview.capture_title,
                );
                let intro = format!(
                    "This image will be sent to {} (model {}, {}). The text that comes back is shown here and not saved.",
                    provider_display_name(&preview.provider),
                    preview.model,
                    preview.endpoint
                );
                let redact_note = if preview.redacted {
                    "Redaction was applied to this copy."
                } else {
                    "Not checked for private text: text recognition is off or not installed, so the image is sent exactly as shown."
                };

                let body_el = v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(body(intro).text_color(t.text_primary))
                    .child(
                        div()
                            .w_full()
                            .h(px(220.0))
                            .rounded(px(6.0))
                            .bg(t.subtle_fill_secondary)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(src.into_img_element(ObjectFit::Contain).size_full()),
                    )
                    .child(caption(redact_note).text_color(t.text_secondary))
                    .into_any_element();

                Some(
                    render_content_dialog(
                        "launcher-describe-dialog",
                        "Send this image?",
                        body_el,
                        "Send",
                        "Cancel",
                        false,
                        false,
                        t,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_describe(cx);
                        }),
                        cx.listener(|this, _, _, cx| {
                            this.modal_dialog = None;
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
        let t = FluentTheme::of(cx);
        let vp = window.viewport_size();
        self.last_viewport_w = f32::from(vp.width).max(1.0);
        self.last_viewport_h = f32::from(vp.height).max(1.0);

        let locked = self.agent.status().locked;
        let ai_enabled = self.agent.settings().ai.enabled;
        let detail_w = if self.last_viewport_w < 900.0 {
            280.0
        } else {
            380.0
        };

        let search_row = self.render_search_row(&t, window, cx);
        let show_filters = !locked && !self.ask_mode;
        let filter_row = show_filters.then(|| self.render_filter_row(&t, cx));

        let body_section = if locked {
            div()
                .id("launcher-locked-panel")
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .items_center()
                        .gap(px(12.0))
                        .max_w(px(360.0))
                        .child(
                            body_strong("BetterRecall is locked")
                                .text_color(t.text_primary),
                        )
                        .child(
                            body("Your history is locked. Unlock to search and view it.")
                                .text_color(t.text_secondary)
                                .text_center(),
                        )
                        .child(
                            FluentButton::new("launcher-unlock-btn")
                                .accent()
                                .label("Unlock")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.agent.unlock(Some("mock")).is_ok() {
                                        this.load_side_data();
                                        this.focus_search(window, cx);
                                        if !this.query_text.trim().is_empty() {
                                            this.run_search(cx);
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element()
        } else {
            let left_area = self.render_results_area(&t, cx);
            let detail_img = self.detail.item.as_ref().and_then(|item| {
                (!item.is_audio()).then(|| {
                    self.thumbs.resolve(
                        self.assets_dir.as_deref(),
                        &item.id,
                        &item.app,
                        &item.title,
                    )
                })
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
                        this.detail.describe_banner = None;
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
                .child(div().flex_1().min_w_0().h_full().child(left_area))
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
        let modal_overlay = self.render_modal_overlay(&t, cx);

        v_flex()
            .id("launcher-root")
            .relative()
            .track_focus(&self.root_focus)
            .size_full()
            .when(t.is_high_contrast(), |d| d.bg(t.window_bg))
            .text_color(t.text_primary)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_root_key_down(ev, window, cx);
            }))
            .child(search_row)
            .when_some(filter_row, |d, row| d.child(row))
            .child(body_section)
            .when_some(footer_bar, |d, bar| d.child(bar))
            .when_some(dropdown_overlay, |d, ov| d.child(ov))
            .when_some(menu_overlay, |d, ov| d.child(ov))
            .when_some(modal_overlay, |d, ov| d.child(ov))
    }
}
