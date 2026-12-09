// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `SettingsShellPage` + `SettingsPage` + `EditorControls` + `SecretCards` port:
//! - Inner NavigationView (240px left group rail at width >= 860px; 48px top tab strip +
//!   overflow "..." menu below 860px, matching `settings_narrow.png`).
//! - All 16 schema groups (appearance..ai) + ModelsPage + UpdatePage.
//! - Shared `SettingsEditor` preserving pending edits across group switches, bottom dirty
//!   Footer bar ("N unsaved changes", "Discard changes", "Save", `SaveBar` InfoBar),
//!   live validation & gating, `StringListEditor`, `NumberBox`, `ComboBox`, `Path` row,
//!   `BenchLinkCard`, `BenchCard`, `PasswordCard` + dialogs, `ApiKeyCard`, and
//!   Cloud-describe confirmation dialog.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Context, Div, ElementId, Entity,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, anchored, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentDropdownButton, FluentHyperlinkButton, FluentInfoBar, FluentToggleSwitch,
    InfoBarSeverity, MenuFlyoutEntry, fluent_card, render_content_dialog, render_content_dialog_async, render_dropdown_popup,
    render_fluent_number_box, render_fluent_text_box, render_menu_flyout,
};
use crate::fluent::breadcrumb::FluentBreadcrumb;
use crate::fluent::controls::FluentSettingsCard;
use crate::fluent::icons::{BACK, MORE, OPEN_IN_NEW, SEARCH, glyph_icon};
use crate::fluent::page::{PAGE_PAD_BOTTOM, PAGE_PAD_TOP, PAGE_PAD_X, row_width};
use crate::fluent::tokens::{FluentTheme, ThemeVariant};
use crate::fluent::typography::{body, body_strong, caption, subtitle};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrors, AiStatus, BenchResult, PasswordStatus, RecoveryStatus,
    format_int_commas, friendly_error_text, provider_display_name,
};
use crate::theme;
use crate::views::models_page::ModelsView;
use crate::views::presence::{
    HelloPresenceOutcome, PRESENCE_CANCEL_TEXT, PresenceStart, classify_hello_presence,
    decide_presence_start, render_presence_password_dialog,
};
use crate::views::settings_schema::{
    SEARCH_MAX, SETTINGS_CATEGORIES, SETTINGS_NAV_GROUPS, SearchHit, SettingDescriptor, SettingKind,
    SettingsEditor, SettingsRoute, SubTarget, adapter_choices, category_label, descriptors_in_group,
    find_descriptor, format_num, format_setting_for_input, get_bool, get_double, get_int,
    get_string, get_string_list, group_label, resolve_route, search_settings, sub_category,
    subs_for,
};
use crate::views::os_integrity_page::OsIntegrityView;
use crate::views::update_page::SettingsChangedCallback;

pub type SettingsNavigateCb = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;

const SHELL_TOP_BREAKPOINT: f32 = 860.0;

/// V7: space between a combo box and its popup.
const COMBO_POPUP_GAP: f32 = 4.0;

/// How close to the end of a group the page may be scrolled for the save footer, when it
/// appears, to keep the end in view (the footer is about 49 px tall).
const FOOTER_PIN_SLACK: f32 = 64.0;

/// Y1.6: how long a search hit's row stays outlined.
const HIGHLIGHT_FOR: std::time::Duration = std::time::Duration::from_millis(1200);

/// Main nav folded to the compact rail (48 px) plus the content border, while Settings is open.
const SETTINGS_RAIL_W: f32 = 49.0;
/// Settings sub-nav (240 px) plus the page border in the wide layout.
const SETTINGS_SUBNAV_W: f32 = 241.0;

/// Width of the page area right of the Settings sub-nav (or under the top tabs when narrow);
/// V8 / V33: every Settings page lays out in it with `page_column`.
pub fn settings_page_width(viewport_w: f32) -> f32 {
    let shell_w = (viewport_w - SETTINGS_RAIL_W).max(320.0);
    if shell_w < SHELL_TOP_BREAKPOINT {
        shell_w
    } else {
        shell_w - SETTINGS_SUBNAV_W
    }
}

/// 0.4.6 Y1.2: where Back goes in Settings. Moving within Settings pushes; Back pops; a deep
/// link from outside seeds the stack with the link's category, as Windows Settings does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackStack {
    items: Vec<SettingsRoute>,
}

impl BackStack {
    pub const CAP: usize = 32;

    /// A stack for arriving at `to` from outside Settings: empty on a category page, else the
    /// category, so Back goes up to it.
    pub fn seeded(to: SettingsRoute) -> Self {
        let mut s = Self::default();
        if to.sub().is_some() {
            s.items.push(SettingsRoute::Category(to.category().id));
        }
        s
    }

    /// Moving from `from` to `to`: remember `from` unless both show the same page.
    pub fn push(&mut self, from: SettingsRoute, to: SettingsRoute) {
        if from.page() == to.page() {
            return;
        }
        self.items.push(from.page());
        if self.items.len() > Self::CAP {
            self.items.remove(0);
        }
    }

    pub fn pop(&mut self) -> Option<SettingsRoute> {
        self.items.pop()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }
}

/// The `Page::Settings` param that opens `route` (`resolve_route` maps it back).
pub fn route_param(route: SettingsRoute) -> String {
    match route {
        SettingsRoute::Category(c) => c.to_string(),
        SettingsRoute::Sub(s) => s.to_string(),
        SettingsRoute::Setting { key, .. } => key.to_string(),
    }
}

/// What a key press in Settings does, decided before any control sees it (Y1.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsKey {
    Save,
    CloseDialog,
    CloseDropdown,
    CloseOverflow,
    CloseSearchList,
    ClearSearch,
    Back,
    FocusSearch,
    SearchDown,
    SearchUp,
    None,
}

/// State the key handling depends on.
#[derive(Debug, Clone, Copy, Default)]
pub struct SettingsKeyState {
    pub dialog: bool,
    pub dropdown: bool,
    pub overflow: bool,
    pub search_list: bool,
    pub search_text: bool,
    pub search_focused: bool,
    pub can_go_back: bool,
}

/// Y1.7: Escape closes the innermost thing first (dialog, dropdown, overflow menu, the search
/// list, then the search text); Alt+Left goes back unless a dialog or dropdown is open.
pub fn settings_key_action(key: &str, ctrl: bool, alt: bool, shift: bool, st: SettingsKeyState) -> SettingsKey {
    match key {
        "s" if ctrl && !alt && !shift => {
            if st.dialog || st.dropdown {
                SettingsKey::None
            } else {
                SettingsKey::Save
            }
        }
        "f" | "e" if ctrl && !alt && !shift => SettingsKey::FocusSearch,
        "left" if alt && !ctrl && !shift => {
            if st.dialog || st.dropdown || !st.can_go_back {
                SettingsKey::None
            } else {
                SettingsKey::Back
            }
        }
        "escape" => {
            if st.dialog {
                SettingsKey::CloseDialog
            } else if st.dropdown {
                SettingsKey::CloseDropdown
            } else if st.overflow {
                SettingsKey::CloseOverflow
            } else if st.search_list {
                SettingsKey::CloseSearchList
            } else if st.search_text && st.search_focused {
                SettingsKey::ClearSearch
            } else {
                SettingsKey::None
            }
        }
        "down" if st.search_list && st.search_focused => SettingsKey::SearchDown,
        "up" if st.search_list && st.search_focused => SettingsKey::SearchUp,
        _ => SettingsKey::None,
    }
}

fn key_id(prefix: &'static str, key: &'static str) -> ElementId {
    ElementId::NamedChild(Arc::new(ElementId::Name(prefix.into())), key.into())
}

#[derive(Debug, Clone)]
enum SettingsDialog {
    ConfirmCloudEnable { provider_label: String },
    ConfirmReembed { family: String, captures: Option<i64>, eta_s: Option<i64> },
    PasswordSet { is_change: bool, error: Option<String> },
    PasswordRemove { error: Option<String> },
    /// `SecretCards.PromptPassphraseAsync`: Save hit PassphraseNeeded; verify, then save again.
    PassphrasePrompt { error: Option<String> },
    /// Save lowered privacy protection and needs the unlock password to confirm presence.
    PresencePrompt { error: Option<String> },
    /// Hello fix 2: the TPM can no longer unwrap the key; protect the in-RAM key with a passphrase.
    PassphraseRescue { error: Option<String> },
    /// Hello fix 3: the new recovery code, shown once.
    RecoveryShow { code: String },
    /// Hello fix 3: confirm removing the recovery code.
    RecoveryRemove { error: Option<String> },
}

pub struct SettingsShellView {
    agent: Arc<dyn AgentApi>,
    /// B5: a Save / passphrase / key / password call is running off the GPUI thread.
    agent_busy: bool,
    /// The open sub-category id (`route.sub()`), "" on a category page.
    active_group: String,
    /// 0.4.6 Y1.2: where Settings is, and where Back goes.
    route: SettingsRoute,
    back: BackStack,
    /// Y1.6: "Find a setting" box, its results, whether the list shows, the selected row.
    search_input: Entity<InputState>,
    search_hits: Vec<SearchHit>,
    search_open: bool,
    search_sel: usize,
    /// Narrow layout: the search box replaces the category strip while open.
    search_narrow_open: bool,
    /// Where the search box was painted, so its result list opens under it.
    search_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Y1.7: the category list is one tab stop; Up/Down/Home/End move through it.
    nav_focus: FocusHandle,
    /// Y1.6: a search hit or a deep link with a key scrolls that row into view at the next paint,
    /// then outlines it for a moment.
    pending_scroll_key: std::cell::Cell<Option<&'static str>>,
    highlight: std::cell::Cell<Option<(&'static str, std::time::Instant)>>,
    /// Y1.7: the breadcrumb heading, focused after a route change so a screen reader reads it.
    header_focus: FocusHandle,
    protections_open: bool,
    /// Recheck W6: the category list scrolls the open category into view when it changes.
    nav_scroll: gpui::ScrollHandle,
    nav_scrolled_to: String,
    nav_scrolled_h: f32,
    /// The group page's scroll; the save footer keeps the page end in view when it appears.
    group_scroll: gpui::ScrollHandle,
    /// The save footer was shown at the last render.
    footer_shown: std::cell::Cell<bool>,
    editor: SettingsEditor,
    on_navigate: SettingsNavigateCb,
    on_settings_changed: SettingsChangedCallback,

    models_view: Entity<ModelsView>,
    os_integrity_view: Entity<OsIntegrityView>,
    /// Benchmark, Help and About views, owned by the shell (`PAGE_GROUPS`).
    page_views: Vec<(&'static str, AnyView)>,
    /// Extra views rendered under a schema group (e.g. Diagnostics under Logs).
    group_extras: Vec<(&'static str, AnyView)>,

    /// Text/Number/Path/IntList input states keyed by setting key.
    inputs: HashMap<&'static str, Entity<InputState>>,
    /// StringList "Add an entry" input states keyed by setting key.
    list_add_inputs: HashMap<&'static str, Entity<InputState>>,
    /// StringList selected row index keyed by setting key.
    list_selected: HashMap<&'static str, Option<usize>>,
    /// Currently open ComboBox dropdown (`key`).
    open_dropdown: Option<&'static str>,
    /// V7: window bounds of each settings combo box at the last paint, so its popup opens under
    /// its own box (WinUI ComboBox) instead of the middle of the page.
    combo_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    /// Narrow-mode top-strip overflow menu open.
    overflow_open: bool,
    /// Save/Discard result banner in footer.
    save_bar: Option<(InfoBarSeverity, String)>,
    /// V13: the last Save failed because the store is locked; the bar offers Unlock.
    save_locked: bool,
    /// V13: opens the unlock screen (set by the main shell).
    on_unlock: Option<SettingsChangedCallback>,

    /// Benchmark adapters (cached from last bench report).
    gpu_adapters: Vec<String>,
    bench_hints: BenchHints,
    reembed_confirmed: bool,
    /// Inline inference bench result (`BenchCard`).
    bench_result: Option<Result<BenchResult, String>>,
    /// A3: reindex start/stop request state in Settings > Capture & Search > Search and index.
    reindex_busy: bool,
    reindex_error: Option<String>,

    /// Security password status + modal inputs.
    pw_status: PasswordStatus,
    pw_current_input: Entity<InputState>,
    passphrase_input: Entity<InputState>,
    pw_new_input: Entity<InputState>,
    pw_again_input: Entity<InputState>,

    /// Recovery code state (Hello fix 3).
    recovery: RecoveryStatus,

    /// AI API key status + input.
    ai_status: AiStatus,
    ai_key_input: Entity<InputState>,
    ai_key_error: Option<String>,

    dialog: Option<SettingsDialog>,
    effective: Option<crate::mock::EffectiveSettingsReply>,
    perf_estimate: Option<crate::mock::PerformanceEstimateReply>,
    perf_error: Option<String>,
    suppressing_input_sync: bool,
    focus_handle: FocusHandle,
    /// Language the input placeholders were set in; they are set again when it changes.
    last_lang: &'static str,
    _subscriptions: Vec<Subscription>,
    /// 0.4.2 item 7.2: turn-on dialog for `ai.bypassPermissions`.
    bypass: crate::views::bypass::BypassFlow,
}

impl SettingsShellView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        initial_group: Option<String>,
        on_navigate: SettingsNavigateCb,
        on_settings_changed: SettingsChangedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = agent.settings();
        // 0.4.6 Y1.2: `settings:<category|sub|key>`; the first time, the first category page.
        let route = resolve_route(initial_group.as_deref());
        let active_group = route.sub().unwrap_or("").to_string();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find a setting")));
        let models_view = cx.new(|cx| ModelsView::new(agent.clone(), cx));
        let weak_self = cx.entity().downgrade();
        models_view.update(cx, |v, _| {
            v.set_on_open_setting(Rc::new(move |key, window, cx| {
                let _ = weak_self.update(cx, |this, cx| {
                    this.go(crate::views::settings_schema::resolve_route(Some(key)), true, window, cx)
                });
            }))
        });

        let os_integrity_view =
            cx.new(|cx| OsIntegrityView::new(agent.clone(), on_settings_changed.clone(), cx));

        // Sweep 12 Dc9: the GPU list loads off the GPUI thread (`load_gpu_adapters`), on open and
        // each time Settings is shown, so a benchmark run later fills it.
        let (gpu_adapters, bench_hints) = if agent.is_live() {
            (Vec::new(), BenchHints::default())
        } else {
            agent
                .bench_last()
                .ok()
                .flatten()
                .map(|r| (adapter_choices(&r.hardware.gpus), bench_hints(&r)))
                .unwrap_or_default()
        };
        let pw_status = agent.password_status();
        let ai_status = agent.ai_status();

        let pw_current_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Current password")));
        let pw_new_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("New password")));
        let passphrase_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Passphrase")));
        let pw_again_input = cx
            .new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("New password again")));
        let ai_key_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Paste the API key")));

        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            active_group,
            route,
            back: BackStack::seeded(route),
            search_input,
            search_hits: Vec::new(),
            search_open: false,
            search_sel: 0,
            search_narrow_open: false,
            search_bounds: Rc::new(std::cell::Cell::new(None)),
            nav_focus: cx.focus_handle().tab_stop(true),
            pending_scroll_key: std::cell::Cell::new(match route {
                SettingsRoute::Setting { key, .. } => Some(key),
                _ => None,
            }),
            highlight: std::cell::Cell::new(None),
            header_focus: cx.focus_handle(),
            protections_open: false,
            nav_scroll: gpui::ScrollHandle::new(),
            nav_scrolled_to: String::new(),
            nav_scrolled_h: 0.0,
            group_scroll: gpui::ScrollHandle::new(),
            footer_shown: std::cell::Cell::new(false),
            editor: SettingsEditor::new(settings),
            on_navigate,
            on_settings_changed,
            models_view,
            os_integrity_view,
            page_views: Vec::new(),
            group_extras: Vec::new(),
            inputs: HashMap::new(),
            list_add_inputs: HashMap::new(),
            list_selected: HashMap::new(),
            open_dropdown: None,
            combo_bounds: Rc::new(RefCell::new(HashMap::new())),
            overflow_open: false,
            save_bar: None,
            save_locked: false,
            on_unlock: None,
            gpu_adapters,
            bench_hints,
            reembed_confirmed: false,
            bench_result: None,
            reindex_busy: false,
            reindex_error: None,
            pw_status,
            pw_current_input,
            passphrase_input,
            pw_new_input,
            pw_again_input,
            recovery: agent_recovery_placeholder(),
            ai_status,
            ai_key_input,
            ai_key_error: None,
            dialog: None,
            agent_busy: false,
            effective: None,
            perf_estimate: None,
            perf_error: None,
            suppressing_input_sync: false,
            focus_handle,
            last_lang: crate::i18n::current(),
            _subscriptions: Vec::new(),
            bypass: crate::views::bypass::BypassFlow::new(window, cx),
        };
        view.load_perf_state(window, cx);
        view.ensure_group_inputs(window, cx);
        // V29: Enter in the Remove password box submits, like the button.
        let enter = cx.subscribe_in(
            &view.pw_current_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_password_remove(window, cx);
                }
            },
        );
        view._subscriptions.push(enter);
        // Y1.6: results follow the text; Enter opens the selected (or first) result.
        let search = cx.subscribe_in(
            &view.search_input,
            window,
            |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let q = state.read(cx).value().to_string();
                    this.search_hits = search_settings(&q, SEARCH_MAX);
                    this.search_open = !q.trim().is_empty();
                    this.search_sel = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.open_search_hit(None, window, cx),
                _ => {}
            },
        );
        view._subscriptions.push(search);
        view
    }

    /// Where Settings is now.
    pub fn route(&self) -> SettingsRoute {
        self.route
    }

    /// Y1.6: opens result `idx` (or the selected one) and closes the list.
    fn open_search_hit(&mut self, idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self
            .search_hits
            .get(idx.unwrap_or(self.search_sel))
            .or_else(|| self.search_hits.first())
            .cloned()
        else {
            return;
        };
        self.search_open = false;
        self.search_narrow_open = false;
        self.search_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.search_hits.clear();
        self.go(hit.route, true, window, cx);
        window.focus(&self.header_focus, cx);
    }

    /// Y1.7: Ctrl+F / Ctrl+E.
    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_narrow_open = true;
        self.search_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// Y1.7: Back button, Alt+Left, mouse back.
    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.back.pop() {
            self.go(prev, false, window, cx);
            window.focus(&self.header_focus, cx);
        }
    }

    /// 0.4.6 Y1.2: every move inside Settings (left nav, cards, breadcrumb, search, Back).
    /// Pages owned by the shell (and leaving one) go through navigation so the page's enter and
    /// leave steps run; deferred, as the shell updates this view while navigating. A main-nav
    /// page (MCP tools) leaves Settings and is not pushed.
    fn go(&mut self, to: SettingsRoute, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = to.sub().and_then(sub_category).map(|s| s.target);
        self.overflow_open = false;
        self.open_dropdown = None;
        if let Some(SubTarget::MainPage(page)) = target {
            let nav = self.on_navigate.clone();
            window.defer(cx, move |window, cx| nav(page, None, window, cx));
            return;
        }
        if push {
            self.back.push(self.route, to);
        }
        let on_shell_page = self
            .route
            .sub()
            .and_then(crate::views::settings_schema::page_of_group)
            .is_some();
        let nav_to = match target {
            Some(SubTarget::ShellPage(page)) => Some((page, None)),
            _ if on_shell_page => Some((Page::Settings, Some(route_param(to)))),
            _ => None,
        };
        match nav_to {
            Some((page, param)) => {
                self.set_route(to);
                let nav = self.on_navigate.clone();
                window.defer(cx, move |window, cx| nav(page, param, window, cx));
            }
            None => self.show_route(to, window, cx),
        }
        cx.notify();
    }

    fn set_route(&mut self, to: SettingsRoute) {
        self.route = to;
        self.active_group = to.sub().unwrap_or("").to_string();
        self.pending_scroll_key.set(match to {
            SettingsRoute::Setting { key, .. } => Some(key),
            _ => None,
        });
    }

    /// The shell opened Settings at `route`. From outside Settings, Back starts over (seeded with
    /// the route's category); from a page inside Settings the stack is kept.
    pub fn arrive(
        &mut self,
        route: SettingsRoute,
        from_outside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from_outside {
            self.back = BackStack::seeded(route);
            self.search_open = false;
        }
        self.show_route(route, window, cx);
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// The shell hands over the views shown by the `PAGE_GROUPS` groups.
    pub fn set_page_view(&mut self, group: &'static str, view: AnyView) {
        self.page_views.retain(|(g, _)| *g != group);
        self.page_views.push((group, view));
    }

    /// Extra view shown at the bottom of a schema group.
    pub fn set_group_extra(&mut self, group: &'static str, view: AnyView) {
        self.group_extras.retain(|(g, _)| *g != group);
        self.group_extras.push((group, view));
    }

    /// The shell shows a `PAGE_GROUPS` page inside Settings (`from_outside`: entered from a page
    /// outside Settings, so Back starts over).
    pub fn show_page_group(&mut self, group: &'static str, from_outside: bool, cx: &mut Context<Self>) {
        let route = SettingsRoute::Sub(group);
        if from_outside {
            self.back = BackStack::seeded(route);
        }
        // A key route on a page (Shortcuts > Panic) keeps its key.
        if self.route.sub() != Some(group) {
            self.set_route(route);
        }
        self.open_dropdown = None;
        self.overflow_open = false;
        self.search_open = false;
        cx.notify();
    }

    /// Shows `to` in this view (no navigation, no Back push).
    pub fn show_route(&mut self, to: SettingsRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.set_route(to);
        self.open_dropdown = None;
        self.overflow_open = false;
        if to.sub().is_none() {
            cx.notify();
            return;
        }
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                let recovery = cx
                    .background_spawn(async move {
                        agent.refresh_password_status();
                        agent.refresh_ai_status();
                        agent.recovery_status()
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.pw_status = this.agent.password_status();
                    this.ai_status = this.agent.ai_status();
                    this.recovery = recovery;
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.recovery = self.agent.recovery_status();
        }
        if self.active_group == "models" {
            self.models_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "osIntegrity" {
            self.os_integrity_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "performance" {
            self.rebase_on(self.agent.settings(), window, cx);
            self.load_perf_state(window, cx);
        } else if crate::views::settings_schema::page_of_group(&self.active_group).is_none() {
            self.rebase_on(self.agent.settings(), window, cx);
            self.ensure_group_inputs(window, cx);
            self.load_perf_state(window, cx);
        }
        cx.notify();
    }

    /// Opens sub-category `group` (any case, old ids too), or reopens the current route.
    pub fn show_group(&mut self, group: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let to = match group {
            Some(g) => resolve_route(Some(g)),
            None => self.route,
        };
        self.show_route(to, window, cx);
    }

    /// B1: the agent pushed new settings (`SettingsLoaded`). Rebase from the cache only;
    /// fetching again here would emit another `SettingsLoaded` and loop forever.
    pub fn on_settings_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = self.agent.settings();
        self.rebase_on(fresh, window, cx);
        self.load_perf_state(window, cx);
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        cx.notify();
    }

    fn load_gpu_adapters(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let gpus = cx
                .background_spawn(async move {
                    agent
                        .bench_last()
                        .ok()
                        .flatten()
                        .map(|r| (adapter_choices(&r.hardware.gpus), bench_hints(&r)))
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some((g, hints)) = gpus
                    && (g != this.gpu_adapters || hints != this.bench_hints)
                {
                    this.gpu_adapters = g;
                    this.bench_hints = hints;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn reload_from_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_gpu_adapters(cx);
        let fresh = self.agent.settings();
        self.rebase_on(fresh, window, cx);
        self.load_perf_state(window, cx);
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn_in(window, async move |weak, cx| {
                let res = cx
                    .background_spawn(async move {
                        let s = agent.refresh_settings();
                        agent.refresh_password_status();
                        agent.refresh_ai_status();
                        s
                    })
                    .await;
                let _ = weak.update_in(cx, |this, window, cx| {
                    if let Ok(fresh) = res {
                        this.rebase_on(fresh, window, cx);
                    }
                    this.pw_status = this.agent.password_status();
                    this.ai_status = this.agent.ai_status();
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// The UI language changed since the placeholders were set: set them again.
    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::i18n::current();
        if self.last_lang == lang {
            return;
        }
        self.last_lang = lang;
        for (inp, text) in [
            (&self.pw_current_input, "Current password"),
            (&self.pw_new_input, "New password"),
            (&self.passphrase_input, "Passphrase"),
            (&self.pw_again_input, "New password again"),
            (&self.ai_key_input, "Paste the API key"),
            (&self.search_input, "Find a setting"),
        ] {
            inp.update(cx, |inp, cx| inp.set_placeholder(tr(text), window, cx));
        }
        for (key, inp) in &self.inputs {
            if let Some(d) = find_descriptor(key) {
                let hint = input_placeholder(d);
                inp.update(cx, |inp, cx| inp.set_placeholder(hint, window, cx));
            }
        }
        for inp in self.list_add_inputs.values() {
            inp.update(cx, |inp, cx| inp.set_placeholder(tr("Add an entry"), window, cx));
        }
    }

    fn ensure_group_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.active_group.clone();
        let descs: Vec<&'static SettingDescriptor> = descriptors_in_group(&group).collect();
        for d in descs {
            match d.kind {
                SettingKind::Int
                | SettingKind::Double
                | SettingKind::Text
                | SettingKind::Path
                | SettingKind::IntList => {
                    if !self.inputs.contains_key(d.key) {
                        let initial = self
                            .editor
                            .raw_inputs
                            .get(d.key)
                            .cloned()
                            .unwrap_or_else(|| {
                                format_setting_for_input(self.displayed_settings(d.key), d)
                            });
                        let placeholder = input_placeholder(d);
                        let ent = cx.new(|cx| {
                            let mut st = InputState::new(window, cx).placeholder(placeholder);
                            if !initial.is_empty() {
                                st.set_value(initial, window, cx);
                            }
                            st
                        });
                        let key = d.key;
                        let sub = cx.subscribe_in(
                            &ent,
                            window,
                            move |this, state, ev: &InputEvent, _window, cx| {
                                if matches!(ev, InputEvent::Change) && !this.suppressing_input_sync {
                                    let val = state.read(cx).value().to_string();
                                    this.editor.set_raw_text(key, val);
                                    cx.notify();
                                }
                            },
                        );
                        self._subscriptions.push(sub);
                        self.inputs.insert(d.key, ent);
                    }
                }
                SettingKind::StringList if !self.list_add_inputs.contains_key(d.key) => {
                    let ent = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Add an entry")));
                    let key = d.key;
                    let sub = cx.subscribe_in(
                        &ent,
                        window,
                        move |this, _state, ev: &InputEvent, window, cx| {
                            if matches!(ev, InputEvent::PressEnter { .. }) {
                                this.add_string_list_entry(key, window, cx);
                            }
                        },
                    );
                    self._subscriptions.push(sub);
                    self.list_add_inputs.insert(d.key, ent);
                }
                _ => {}
            }
        }
    }

    /// `SettingsEditor.Refresh` (S8-10): original := fresh, working := fresh + pending edits. Inputs of keys
    /// without a pending edit show the fresh values; inputs the user is editing keep their text.
    fn rebase_on(&mut self, fresh: crate::mock::Settings, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .inputs
            .iter()
            .find(|(_, e)| gpui::Focusable::focus_handle(e.read(cx), cx).is_focused(window))
            .map(|(k, _)| *k);
        if self.editor.changed_keys().is_empty() {
            self.editor.load(fresh);
            self.sync_inputs_skipping(&[], focused, window, cx);
        } else {
            let pending = self.editor.refresh(fresh);
            self.sync_inputs_skipping(&pending, focused, window, cx);
        }
    }

    fn sync_inputs_from_working(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_inputs_skipping(&[], None, window, cx);
    }

    fn sync_inputs_skipping(
        &mut self,
        skip: &[&'static str],
        focused: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all: Vec<&'static str> = self.inputs.keys().copied().collect();
        let keys = crate::views::settings_schema::keys_to_sync(&all, skip, focused);
        self.suppressing_input_sync = true;
        for key in keys {
            if let Some(d) = find_descriptor(key)
                && let Some(ent) = self.inputs.get(key)
            {
                let text = format_setting_for_input(self.displayed_settings(key), d);
                ent.update(cx, |inp, cx| inp.set_value(text, window, cx));
            }
        }
        self.suppressing_input_sync = false;
    }

    fn sync_non_dirty_mode_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys: Vec<&'static str> = self
            .inputs
            .keys()
            .copied()
            .filter(|k| {
                br_contracts::performance::MODE_KEYS.contains(k)
                    && !self.editor.raw_inputs.contains_key(k)
                    && !self.editor.is_key_changed(k)
            })
            .collect();
        if keys.is_empty() {
            return;
        }
        self.suppressing_input_sync = true;
        for key in keys {
            if let Some(d) = find_descriptor(key)
                && let Some(ent) = self.inputs.get(key)
            {
                let text = format_setting_for_input(self.displayed_settings(key), d);
                ent.update(cx, |inp, cx| inp.set_value(text, window, cx));
            }
        }
        self.suppressing_input_sync = false;
    }

    fn displayed_settings(&self, key: &str) -> &crate::mock::Settings {
        if br_contracts::performance::MODE_KEYS.contains(&key)
            && !self.editor.is_key_changed(key)
            && let Some(eff) = &self.effective
            && eff.sources.get(key).is_some_and(|s| s.starts_with("mode:"))
        {
            return &eff.settings;
        }
        &self.editor.working
    }

    fn mode_source_caption(&self, key: &str) -> Option<String> {
        if !br_contracts::performance::MODE_KEYS.contains(&key) {
            return None;
        }
        if self.editor.is_key_changed(key) {
            return Some(tr("Your value").to_string());
        }
        let src = self.effective.as_ref().and_then(|e| e.sources.get(key))?;
        if let Some(mode_id) = src.strip_prefix("mode:") {
            let m = br_contracts::performance::PerfMode::parse(mode_id);
            Some(trf("Set by {0}", &[&crate::views::settings_schema::perf_mode_label(m)]))
        } else {
            Some(tr("Your value").to_string())
        }
    }

    fn load_perf_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            self.effective = self.agent.settings_effective().ok();
            self.perf_estimate = self.agent.performance_estimate().ok();
            self.sync_non_dirty_mode_inputs(window, cx);
            return;
        }
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let (eff, est) = cx
                .background_spawn(async move {
                    (agent.settings_effective().ok(), agent.performance_estimate().ok())
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.effective = eff;
                this.perf_estimate = est;
                this.sync_non_dirty_mode_inputs(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn bump_number(
        &mut self,
        d: &'static SettingDescriptor,
        direction: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = d.number_step() * direction;
        let shown = self.displayed_settings(d.key);
        let next_str = match d.kind {
            SettingKind::Int => {
                let cur = get_int(shown, d.key) as f64;
                let mut next = (cur + step).round();
                if let Some(lo) = d.min {
                    next = next.max(lo);
                }
                if let Some(hi) = d.max {
                    next = next.min(hi);
                }
                format!("{}", next as i64)
            }
            SettingKind::Double => {
                let cur = get_double(shown, d.key);
                let mut next = ((cur + step) * 100.0).round() / 100.0;
                if let Some(lo) = d.min {
                    next = next.max(lo);
                }
                if let Some(hi) = d.max {
                    next = next.min(hi);
                }
                format!("{next:.2}")
            }
            _ => return,
        };
        self.editor.set_raw_text(d.key, next_str.clone());
        if let Some(ent) = self.inputs.get(d.key) {
            ent.update(cx, |inp, cx| inp.set_value(next_str, window, cx));
        }
        cx.notify();
    }

    fn add_string_list_entry(
        &mut self,
        key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ent) = self.list_add_inputs.get(key).cloned() else {
            return;
        };
        let raw = ent.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let mut items = get_string_list(&self.editor.working, key);
        if items.iter().any(|x| x.eq_ignore_ascii_case(&raw)) {
            return;
        }
        items.push(raw);
        self.editor.set_string_list(key, items);
        ent.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn remove_string_list_selected(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(idx) = self.list_selected.get(key).copied().flatten() else {
            return;
        };
        let mut items = get_string_list(&self.editor.working, key);
        if idx >= items.len() {
            return;
        }
        items.remove(idx);
        let next_sel = if items.is_empty() {
            None
        } else {
            Some(idx.min(items.len() - 1))
        };
        self.list_selected.insert(key, next_sel);
        self.editor.set_string_list(key, items);
        cx.notify();
    }

    /// B5: run a blocking agent call on a background thread; `done` runs on the GPUI thread in a
    /// fresh update after `agent_busy` is cleared. A second call while one runs is ignored.
    /// TPM key at risk banner: Settings > Privacy & Security > Security with the passphrase dialog open.
    pub fn open_passphrase_rescue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_group(Some("security"), window, cx);
        self.pw_new_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.pw_again_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.dialog = Some(SettingsDialog::PassphraseRescue { error: None });
        // U7: typing right after the dialog opens goes into its first box.
        self.pw_new_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    fn render_recovery_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let set = self.recovery.set;
        let locked = self.agent.status().locked;
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    // V20: title-to-description gap as in every setting row.
                    .child(action_card_header("Recovery code", RECOVERY_CARD_TEXT, t))
                    .child(
                        caption(match (locked, set) {
                            (true, _) => tr(LOCKED_SECURITY_TEXT),
                            (false, true) => tr("A recovery code is set."),
                            (false, false) => tr("No recovery code is set."),
                        })
                        .text_color(t.text_secondary),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                FluentButton::new("settings-recovery-create")
                                    .label(if set { tr("Replace") } else { tr("Create a recovery code") })
                                    .disabled(self.agent_busy || locked)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_agent_call(
                                            |agent| agent.recovery_create(),
                                            |this, res, _window, _cx| match res {
                                                Ok(code) => {
                                                    this.recovery.set = true;
                                                    this.dialog =
                                                        Some(SettingsDialog::RecoveryShow { code });
                                                }
                                                Err(err) => {
                                                    this.save_bar = Some((
                                                        InfoBarSeverity::Error,
                                                        friendly_error_text(
                                                            err.kind,
                                                            Some(&err.message),
                                                        ),
                                                    ));
                                                }
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .when(set, |row| {
                                row.child(
                                    FluentButton::new("settings-recovery-remove")
                                        .label(tr("Remove"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dialog =
                                                Some(SettingsDialog::RecoveryRemove { error: None });
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn run_agent_call<T: Send + 'static>(
        &mut self,
        call: impl FnOnce(&dyn AgentApi) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy {
            return;
        }
        self.agent_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { call(agent.as_ref()) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.agent_busy = false;
                done(this, res, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// V13: what the save bar's Unlock button does (the main shell's unlock screen).
    pub fn set_on_unlock(&mut self, f: SettingsChangedCallback) {
        self.on_unlock = Some(f);
    }

    fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes_inner(true, window, cx);
    }

    fn save_changes_inner(
        &mut self,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy {
            return;
        }
        self.save_locked = false;
        if self.editor.changed_keys().is_empty() {
            return;
        }
        if !self.editor.validate_all_changed() {
            let mut other_groups: Vec<&'static str> = Vec::new();
            for key in self.editor.errors.keys() {
                if let Some(d) = find_descriptor(key)
                    && d.group != self.active_group
                {
                    let label = group_label(d.group);
                    if !other_groups.contains(&label) {
                        other_groups.push(label);
                    }
                }
            }
            let msg = if other_groups.is_empty() {
                tr("Some values are not valid. Fix the highlighted settings.").to_string()
            } else {
                trf(
                    "Some values are not valid in: {0}.",
                    &[&other_groups.join(", ")],
                )
            };
            self.save_bar = Some((InfoBarSeverity::Error, msg));
            cx.notify();
            return;
        }

        let to_family = self.editor.working.inference.embedding_model.clone();
        let family_switch = crate::views::engine_choice::switch_needs_reembed(
            &self.editor.original.inference.embedding_model,
            &to_family,
        );
        if family_switch && !self.reembed_confirmed {
            let fam = to_family.clone();
            self.run_agent_call(
                move |agent| agent.embedding_switch_estimate(&fam),
                move |this, res, _window, cx| {
                    let est = res.ok().flatten();
                    this.dialog = Some(SettingsDialog::ConfirmReembed {
                        family: to_family,
                        captures: est.as_ref().map(|e| e.captures),
                        eta_s: est.as_ref().map(|e| e.eta_s),
                    });
                    cx.notify();
                },
                window,
                cx,
            );
            return;
        }
        let theme_changed = self.editor.original.ui.theme != self.editor.working.ui.theme
            || self.editor.original.ui.catppuccin_accent != self.editor.working.ui.catppuccin_accent;
        let ocr_download_needed =
            download_target_after_save(&self.editor.original, &self.editor.working);
        let working = self.editor.working.clone();
        self.run_agent_call(
            move |agent| agent.apply_settings(working),
            move |this, res, window, cx| {
                let saved = res.is_ok();
                this.finish_save(
                    res,
                    theme_changed,
                    ocr_download_needed,
                    allow_presence_retry,
                    window,
                    cx,
                );
                if saved {
                    this.reembed_confirmed = false;
                }
                if saved && family_switch {
                    let agent = this.agent.clone();
                    cx.background_spawn(async move {
                        let _ = agent.reindex_start();
                    })
                    .detach();
                }
            },
            window,
            cx,
        );
    }

    fn finish_save(
        &mut self,
        res: Result<crate::mock::Settings, crate::mock::AgentError>,
        theme_changed: bool,
        ocr_download_needed: Option<&'static str>,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(saved) => {
                let new_theme = saved.ui.clone();
                self.editor.load(saved);
                self.sync_inputs_from_working(window, cx);
                self.load_perf_state(window, cx);
                self.ai_status = self.agent.ai_status();
                self.pw_status = self.agent.password_status();
                if theme_changed {
                    theme::apply_theme_setting(&new_theme.theme, &new_theme.catppuccin_accent, cx);
                }
                crate::i18n::apply_language_setting(&new_theme.language, cx);
                if let Some(target) = ocr_download_needed {
                    self.models_view
                        .update(cx, |v, cx| v.execute_download(target, cx));
                }
                (self.on_settings_changed)(window, cx);
                self.save_bar = Some((InfoBarSeverity::Success, tr("Settings saved.").to_string()));
            }
            Err(err) if allow_presence_retry && AgentErrors::is_presence_required(&err.message) => {
                match decide_presence_start(self.agent.as_ref()) {
                    PresenceStart::NeedsPassword => {
                        self.passphrase_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                            i.set_placeholder(tr("Unlock password"), window, cx);
                            i.focus(window, cx);
                        });
                        self.dialog = Some(SettingsDialog::PresencePrompt { error: None });
                    }
                    PresenceStart::RunHello => {
                        self.run_agent_call(
                            move |agent| agent.confirm_presence(None),
                            |this, confirm_res, window, cx| {
                                match classify_hello_presence(
                                    confirm_res,
                                    this.agent.password_status().set,
                                ) {
                                    HelloPresenceOutcome::Confirmed => {
                                        this.save_changes_inner(false, window, cx);
                                    }
                                    HelloPresenceOutcome::FallbackToPassword => {
                                        this.passphrase_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                            i.set_placeholder(tr("Unlock password"), window, cx);
                                            i.focus(window, cx);
                                        });
                                        this.dialog =
                                            Some(SettingsDialog::PresencePrompt { error: None });
                                    }
                                    HelloPresenceOutcome::Cancelled => {
                                        this.save_bar = Some((
                                            InfoBarSeverity::Warning,
                                            tr(PRESENCE_CANCEL_TEXT).to_string(),
                                        ));
                                    }
                                }
                            },
                            window,
                            cx,
                        );
                    }
                }
            }
            Err(err) if is_passphrase_needed(&err.message) => {
                // SettingsSaveFlow.SaveWithPassphraseAsync: ask, verify, then the same Save again.
                self.dialog = Some(SettingsDialog::PassphrasePrompt { error: None });
                self.passphrase_input.update(cx, |i, cx| {
                    i.set_placeholder(tr("Passphrase"), window, cx);
                    i.focus(window, cx);
                });
            }
            Err(err) => {
                self.save_locked = is_store_locked(&err);
                // SettingsEditor.SaveAsync: "Invalid key." lands on that key's field (Editor.Errors) and the bar
                // says which groups to fix (SaveOutcome.Invalid); any other error is shown in the bar.
                if let Some(bad) = self.editor.note_agent_error(&err.message) {
                    let msg = match find_descriptor(bad) {
                        Some(d) if d.group != self.active_group => {
                            trf("Some values are not valid in: {0}.", &[&group_label(d.group)])
                        }
                        _ => tr("Some values are not valid. Fix the highlighted settings.").to_string(),
                    };
                    self.save_bar = Some((InfoBarSeverity::Error, msg));
                } else {
                    self.save_bar = Some((
                        InfoBarSeverity::Error,
                        friendly_error_text(err.kind, Some(&err.message)),
                    ));
                }
            }
        }
        cx.notify();
    }

    fn discard_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.discard();
        self.save_bar = None;
        self.open_dropdown = None;
        self.sync_inputs_from_working(window, cx);
        cx.notify();
    }

    fn render_setting_card(
        &self,
        d: &'static SettingDescriptor,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 0.4.6 A4: an audio switch that is off greys while the speech models are missing.
        let audio_reason = crate::views::edition::audio_models_reason(
            d.key,
            &self.editor.working,
            d.key.starts_with("audio.") && self.agent.status().audio.models_missing,
        );
        let enabled = d.is_enabled(&self.editor.working) && audio_reason.is_none();
        // U29: on a narrow window every control but a switch goes under its text.
        let wide = d.is_wide()
            || (stack_controls(f32::from(window.viewport_size().width))
                && d.kind != SettingKind::Bool);
        let has_desc = d.description.is_some();
        let err_text = self.editor.errors.get(d.key).cloned();
        let source_caption = self.mode_source_caption(d.key);
        let gate_reason = crate::views::edition::key_reason(d.key, &self.editor.working)
            .filter(|_| crate::views::edition::group_banner(d.group, &self.editor.working).is_none())
            .or(audio_reason);

        let text_col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .justify_center()
            .child(body(tr(d.label)).text_color(if enabled {
                t.text_primary
            } else {
                t.text_disabled
            }))
            .when_some(
                setting_description(d.key, d.description, self.pw_status.hello_available).map(tr),
                |col, desc| {
                    col.child(caption(desc).text_color(if enabled {
                        t.text_secondary
                    } else {
                        t.text_disabled
                    }))
                },
            )
            .when_some(source_caption, |col, src| {
                col.child(caption(src).text_color(t.text_secondary))
            })
            .when_some(gate_reason, |col, why| {
                col.child(caption(why).text_color(t.text_secondary))
            })
            .when_some(err_text, |col, err| {
                col.child(caption(err).text_color(t.system_critical))
            });

        let control = self.render_setting_control(d, enabled, t, window, cx);

        let mut card = fluent_card(t);
        if d.key == crate::views::bypass::AI_KEY && get_bool(&self.editor.working, d.key) {
            card = card.border_color(t.system_critical);
        }
        // Y1.6: the row a search hit opened is outlined for a moment.
        if self
            .highlight
            .get()
            .is_some_and(|(k, at)| k == d.key && at.elapsed() < HIGHLIGHT_FOR)
        {
            card = card.border_2().border_color(t.accent_fill_default);
        }
        if !has_desc && !wide {
            card = card.px(px(16.0)).py(px(6.0));
        } else {
            card = card.px(px(16.0)).py(px(12.0));
        }

        if wide {
            card.child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(text_col)
                    .child(control),
            )
            .into_any_element()
        } else {
            card.child(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .items_center()
                    .child(text_col)
                    .child(control),
            )
            .into_any_element()
        }
    }

    fn render_setting_control(
        &self,
        d: &'static SettingDescriptor,
        enabled: bool,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match d.kind {
            SettingKind::ReadOnlyBool => {
                let val = get_bool(&self.editor.working, d.key);
                body(if val { tr("Yes") } else { tr("No") })
                    .text_color(t.text_primary)
                    .into_any_element()
            }
            SettingKind::Bool => {
                let checked = get_bool(self.displayed_settings(d.key), d.key);
                let weak = cx.entity().downgrade();
                let key = d.key;
                FluentToggleSwitch::new(key_id("set-bool", key), checked)
                    .accessible_name(tr(d.label))
                    .disabled(!enabled)
                    .on_off_content(tr("On"), tr("Off"))
                    .on_toggle(move |next, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if key == crate::views::bypass::AI_KEY && next {
                                this.bypass
                                    .open(crate::views::bypass::AI_KEY, this.agent.as_ref());
                                this.bypass.focus_first(window, cx);
                                crate::views::bypass::BypassFlow::refresh_after_open(
                                    this.agent.clone(),
                                    |v: &mut Self| &mut v.bypass,
                                    window,
                                    cx,
                                );
                                cx.notify();
                                return;
                            }
                            if key == "ai.enabled"
                                && next
                                && !this.editor.original.ai.enabled
                            {
                                let prov = provider_display_name(&this.editor.working.ai.provider)
                                    .to_string();
                                this.dialog = Some(SettingsDialog::ConfirmCloudEnable {
                                    provider_label: prov,
                                });
                                cx.notify();
                                return;
                            }
                            this.editor.set_bool(key, next);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
            SettingKind::Int | SettingKind::Double => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_number_box(
                        d.key,
                        ent,
                        !enabled,
                        160.0,
                        window,
                        cx,
                        cx.listener(move |this, _, window, cx| {
                            this.bump_number(d, 1.0, window, cx);
                        }),
                        cx.listener(move |this, _, window, cx| {
                            this.bump_number(d, -1.0, window, cx);
                        }),
                    )
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::Choice | SettingKind::IntChoice => {
                let (cur_label, fit_choices): (String, Vec<SharedString>) = if d.key == "ocr.engine"
                {
                    let cur_label = ocr_engine_shown_label(&self.editor.working).to_string();
                    let choices = OcrEngineChoice::ALL
                        .iter()
                        .map(|c| SharedString::new_static(c.label(&self.editor.working)))
                        .collect();
                    (cur_label, choices)
                } else {
                    let shown = self.displayed_settings(d.key);
                    let cur_val = if d.kind == SettingKind::IntChoice {
                        get_int(shown, d.key).to_string()
                    } else {
                        get_string(shown, d.key)
                    };
                    let cur_val = shown_choice(d.key, &cur_val, self.pw_status.hello_available);
                    let cur_label = d
                        .choices
                        .iter()
                        .find(|c| c.value == cur_val)
                        .map(|c| self.shown_label(d.key, c))
                        .unwrap_or_else(|| cur_val.clone());
                    let ctx = self.offer_ctx();
                    let choices = d
                        .choices
                        .iter()
                        .filter(|c| choice_offered(d.key, c.value, &cur_val, &ctx))
                        .map(|c| SharedString::from(self.shown_label(d.key, c)))
                        .collect();
                    (cur_label, choices)
                };
                let is_open = self.open_dropdown == Some(d.key);
                let key = d.key;

                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-combo", key), cur_label)
                            .min_w(px(160.0))
                            // V17: fixed to the widest choice, not the current value.
                            .fit_choices(fit_choices)
                            .disabled(!enabled)
                            .open(is_open)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown =
                                    if this.open_dropdown == Some(key) {
                                        None
                                    } else {
                                        Some(key)
                                    };
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(key))
                    .into_any_element()
            }
            SettingKind::Adapter => {
                let cur_val = get_string(&self.editor.working, d.key);
                let cur_label = if cur_val.eq_ignore_ascii_case("auto") || cur_val.is_empty() {
                    tr("Automatic").to_string()
                } else {
                    cur_val
                };
                let is_open = self.open_dropdown == Some(d.key);
                let key = d.key;
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-adapter", key), cur_label)
                            .min_w(px(260.0))
                            .fit_choices(
                                std::iter::once(SharedString::new_static(tr("Automatic")))
                                    .chain(self.gpu_adapters.iter().map(|g| g.clone().into()))
                                    .collect(),
                            )
                            .disabled(!enabled)
                            .open(is_open)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown = if this.open_dropdown == Some(key) {
                                    None
                                } else {
                                    Some(key)
                                };
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(key))
                    .into_any_element()
            }
            SettingKind::Text => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_text_box(
                        key_id("set-txt", d.key),
                        ent,
                        !enabled,
                        false,
                        Some(220.0),
                        window,
                        cx,
                    )
                    .w(px(220.0))
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::IntList => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_text_box(
                        key_id("set-intlist", d.key),
                        ent,
                        !enabled,
                        false,
                        Some(160.0),
                        window,
                        cx,
                    )
                    .w(px(160.0))
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::Path => {
                let key = d.key;
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(div().flex_1().min_w_0().when_some(
                        self.inputs.get(key),
                        |wrap, ent| {
                            wrap.child(render_fluent_text_box(
                                key_id("set-path", key),
                                ent,
                                !enabled,
                                false,
                                None,
                                window,
                                cx,
                            ))
                        },
                    ))
                    .child(
                        FluentButton::new(key_id("set-browse", key))
                            .label(tr("Browse"))
                            .disabled(!enabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.agent.is_live() {
                                    // Mock: a fixed sample path (PARITY: no folder picker in mock mode).
                                    let sample = match key {
                                        "inference.modelDir" => {
                                            r"C:\Users\you\AppData\Local\BetterRecall\models"
                                        }
                                        _ => r"C:\Users\you\Videos\BetterRecall",
                                    };
                                    this.set_path_value(key, sample.to_string(), window, cx);
                                    return;
                                }
                                // Sweep 12 Dc5: the real app picks a real folder (Cancel changes nothing).
                                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: None,
                                });
                                cx.spawn_in(window, async move |weak, cx| {
                                    let Ok(Ok(Some(paths))) = picked.await else {
                                        return;
                                    };
                                    let Some(dir) = paths.into_iter().next() else {
                                        return;
                                    };
                                    let _ = weak.update_in(cx, |this, window, cx| {
                                        this.set_path_value(key, dir.display().to_string(), window, cx);
                                    });
                                })
                                .detach();
                            })),
                    )
                    .into_any_element()
            }
            SettingKind::StringList => {
                let items = get_string_list(&self.editor.working, d.key);
                let sel_idx = self.list_selected.get(d.key).copied().flatten();
                let key = d.key;
                let hover_bg = t.subtle_fill_secondary;
                let sel_bg = t.subtle_fill_secondary;

                let list_rows: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        let is_sel = sel_idx == Some(i);
                        h_flex()
                            .id((key, i))
                            .bg(crate::motion::clear_of(hover_bg))
                            .relative()
                            .w_full()
                            .h(px(38.0))
                            .flex_shrink_0()
                            .px(px(12.0))
                            .items_center()
                            .rounded(px(4.0))
                            .when(is_sel, |r| r.bg(sel_bg))
                            .when(enabled, |r| {
                                r.cursor_pointer()
                                    .transitions(crate::motion::brushes)
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.list_selected.insert(key, Some(i));
                                        cx.notify();
                                    }))
                            })
                            .when(is_sel, |r| {
                                r.child(
                                    div()
                                        .absolute()
                                        .left(px(0.0))
                                        .top(px(10.0))
                                        .w(px(3.0))
                                        .h(px(16.0))
                                        .rounded(px(1.5))
                                        .bg(t.accent_fill_default),
                                )
                            })
                            .child(body(text.clone()).text_color(if enabled {
                                t.text_primary
                            } else {
                                t.text_disabled
                            }))
                            .into_any_element()
                    })
                    .collect();

                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .when(items.is_empty(), |col| col.pt(px(10.0)))
                    .when(!items.is_empty(), |col| {
                        col.child(
                            div()
                                .id(key_id("set-strlist", key))
                                .w_full()
                                .max_h(px(248.0))
                                .overflow_y_scroll()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(t.card_stroke_default)
                                .p(px(4.0))
                                .child(v_flex().w_full().gap(px(2.0)).children(list_rows)),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.0))
                            .items_center()
                            .child(div().flex_1().min_w_0().when_some(
                                self.list_add_inputs.get(key),
                                |wrap, ent| {
                                    wrap.child(render_fluent_text_box(
                                        key_id("set-listadd", key),
                                        ent,
                                        !enabled,
                                        false,
                                        None,
                                        window,
                                        cx,
                                    ))
                                },
                            ))
                            .child(
                                FluentButton::new(key_id("set-listadd-btn", key))
                                    .label(tr("Add"))
                                    .disabled(!enabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.add_string_list_entry(key, window, cx);
                                    })),
                            )
                            .child(
                                FluentButton::new(key_id("set-listrem-btn", key))
                                    .label(tr("Remove selected"))
                                    .disabled(!enabled || sel_idx.is_none())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_string_list_selected(key, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_bench_link_card(&self, t: &FluentTheme) -> AnyElement {
        let on_nav = self.on_navigate.clone();
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .items_center()
                    .child(
                        body(tr("Measure this PC to get recommended settings."))
                            .text_color(t.text_primary)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        FluentHyperlinkButton::new("settings-open-bench", tr("Open benchmark"))
                            .on_click(move |_, window, cx| {
                                on_nav(Page::Bench, None, window, cx);
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_reindex_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let st = self.agent.status();
        let entity_start = cx.entity().downgrade();
        let entity_stop = cx.entity().downgrade();
        crate::views::reindex::render_reindex_card(
            "settings-reindex",
            st.reindex.as_ref(),
            true,
            self.reindex_busy,
            self.reindex_error.as_deref(),
            Some(Rc::new(move |_window, cx| {
                let _ = entity_start.update(cx, |this, cx| {
                    if this.reindex_busy {
                        return;
                    }
                    this.reindex_busy = true;
                    this.reindex_error = None;
                    cx.notify();
                    let agent = this.agent.clone();
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_spawn(async move { agent.reindex_start() })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            this.reindex_busy = false;
                            this.reindex_error = res.err().map(|e| e.message);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            })),
            Rc::new(move |_window, cx| {
                let _ = entity_stop.update(cx, |this, cx| {
                    if this.reindex_busy {
                        return;
                    }
                    this.reindex_busy = true;
                    this.reindex_error = None;
                    cx.notify();
                    let agent = this.agent.clone();
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_spawn(async move { agent.reindex_stop() })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            this.reindex_busy = false;
                            this.reindex_error = res.err().map(|e| e.message);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            }),
            t,
        )
    }

    fn render_bench_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    // V20: title-to-description gap as in every setting row.
                    .child(action_card_header(
                        "Device benchmark",
                        "Times each allowed device on the real model and keeps the fastest one whose output matches the CPU. Takes up to a minute.",
                        t,
                    ))
                    .child(
                        h_flex().gap(px(8.0)).items_center().child(
                            FluentButton::new("settings-run-bench")
                                .label(tr("Run benchmark"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let agent = this.agent.clone();
                                    cx.spawn(async move |weak, cx| {
                                        let res = cx
                                            .background_spawn(async move {
                                                agent.bench_inference().map_err(|e| e.message)
                                            })
                                            .await;
                                        let _ = weak.update(cx, |this, cx| {
                                            this.bench_result = Some(res);
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                    )
                    .when_some(self.bench_result.as_ref(), |col, res| match res {
                        Ok(r) => {
                            let chosen = &r.chosen;
                            col.child(
                                v_flex()
                                    .gap(px(4.0))
                                    .child(
                                        body_strong(trf("Chosen device: {0}", &[&chosen]))
                                            .text_color(t.text_primary),
                                    )
                                    .children(r.devices.iter().map(|dev| {
                                        let name = &dev.device;
                                        let line = if dev.ok {
                                            trf(
                                                "{0} ({1}): image {2} ms, text {3} ms, match {4}",
                                                &[
                                                    &name,
                                                    &dev.ep,
                                                    &format!("{:.1}", dev.image_ms),
                                                    &format!("{:.1}", dev.text_ms),
                                                    &format!("{:.4}", dev.cosine),
                                                ],
                                            )
                                        } else {
                                            trf(
                                                "{0} ({1}): failed. {2}",
                                                &[&name, &dev.ep, &dev.error.as_deref().unwrap_or("")],
                                            )
                                        };
                                        body(line).text_color(t.text_primary)
                                    })),
                            )
                        }
                        Err(err) => col.child(body(err.clone()).text_color(t.system_critical)),
                    }),
            )
            .into_any_element()
    }

    fn render_protections_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, SHIELD};
        use crate::views::protections::{ProtectionContext, ocr_ready, protection_lines};
        let open = self.protections_open;
        let weak = cx.entity().downgrade();
        let card = FluentSettingsCard::new(
            "settings-sec-protections",
            SHIELD,
            tr("What protects your moments"),
        )
        .description(tr("What keeps your history private with the settings as they are saved."))
        .action_glyph(if open { CHEVRON_UP } else { CHEVRON_DOWN })
        .on_click(move |_, _window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.protections_open = !this.protections_open;
                cx.notify();
            });
        });
        if !open {
            return card.into_any_element();
        }
        let s = self.agent.settings();
        let ctx = ProtectionContext {
            dev_active: br_contracts::developer::active_with(
                s.developer.mode,
                br_contracts::developer::machine_flag_present(),
            ),
            ocr_ready: ocr_ready(&s, &self.agent.models_list()),
            hello_available: self.pw_status.hello_available,
        };
        let rows: Vec<AnyElement> = protection_lines(&s, ctx)
            .into_iter()
            .enumerate()
            .map(|(i, line)| {
                let to = resolve_route(Some(line.settings_key));
                let weak = cx.entity().downgrade();
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(body(line.text).text_color(t.text_primary).flex_1().min_w_0())
                    .child(
                        FluentHyperlinkButton::new(("settings-sec-protection-open", i), tr("Open"))
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.go(to, true, window, cx);
                                    window.focus(&this.header_focus, cx);
                                });
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap(px(2.0))
            .child(card)
            .child(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(v_flex().w_full().gap(px(8.0)).children(rows)),
            )
            .into_any_element()
    }

    fn render_password_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_set = self.pw_status.set;
        // Recheck W10: password and recovery code change only while the history is unlocked.
        let locked = self.agent.status().locked;
        let mut state_text =
            tr(password_state_text(is_set, self.pw_status.hello_available)).to_string();
        if locked {
            state_text = trf("{0} {1}", &[&state_text, &tr(LOCKED_SECURITY_TEXT)]);
        }
        if self.pw_status.retry_after_s > 0 {
            state_text.push_str(&trf(
                " Too many wrong tries. Try again in {0} s.",
                &[&self.pw_status.retry_after_s],
            ));
        }

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    // V20: title-to-description gap as in every setting row.
                    .child(action_card_header(
                        "Unlock password",
                        "Used when the unlock method is Password. Only a slow Argon2id hash is kept; after 5 wrong tries the wait grows up to 15 minutes.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                FluentButton::new("settings-pw-set")
                                    .label(if is_set {
                                        tr("Change password")
                                    } else {
                                        tr("Set password")
                                    })
                                    .disabled(locked)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.pw_current_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.pw_new_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.pw_again_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.dialog = Some(SettingsDialog::PasswordSet {
                                            is_change: is_set,
                                            error: None,
                                        });
                                        // U7: focus the dialog's first box.
                                        let first = if is_set {
                                            &this.pw_current_input
                                        } else {
                                            &this.pw_new_input
                                        };
                                        first.update(cx, |i, cx| i.focus(window, cx));
                                        cx.notify();
                                    })),
                            )
                            .when(is_set, |row| {
                                row.child(
                                    FluentButton::new("settings-pw-remove")
                                        .label(tr("Remove password"))
                                        .disabled(locked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pw_current_input.update(cx, |i, cx| {
                                                i.set_value(String::new(), window, cx);
                                            });
                                            this.dialog = Some(SettingsDialog::PasswordRemove {
                                                error: None,
                                            });
                                            this.pw_current_input.update(cx, |i, cx| i.focus(window, cx));
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_api_key_card(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.ai_status;
        let state_text = if st.key_set {
            trf(
                "A key is saved. Sends go to {0}, model {1}, at {2}.",
                &[&st.provider, &st.model, &st.endpoint],
            )
        } else {
            trf(
                "No key saved. Provider {0}, model {1}, endpoint {2}.",
                &[&st.provider, &st.model, &st.endpoint],
            )
        };
        let usage_text = st.usage.as_ref().map(|u| {
            let req_lim = if u.request_limit <= 0 {
                tr("no limit").to_string()
            } else {
                format_int_commas(i64::from(u.request_limit))
            };
            let tok_lim = if u.token_limit <= 0 {
                tr("no limit").to_string()
            } else {
                format_int_commas(u.token_limit)
            };
            trf(
                "Today: {0} of {1} requests, {2} of {3} tokens",
                &[
                    &format_int_commas(i64::from(u.requests)),
                    &req_lim,
                    &format_int_commas(u.tokens),
                    &tok_lim,
                ],
            )
        });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    // V20: title-to-description gap as in every setting row.
                    .child(action_card_header(
                        "API key",
                        "Stored encrypted for your Windows account in its own file, never in settings.json. It is never shown again after saving.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .when_some(usage_text, |col, u| {
                        col.child(caption(u).text_color(t.text_secondary))
                    })
                    .when_some(self.ai_key_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                render_fluent_text_box(
                                    "settings-ai-key-box",
                                    &self.ai_key_input,
                                    false,
                                    true,
                                    Some(280.0),
                                    window,
                                    cx,
                                )
                                .w(px(280.0)),
                            )
                            .child(
                                FluentButton::new("settings-ai-key-save")
                                    .label(tr("Save"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let key = this.ai_key_input.read(cx).value().to_string();
                                        if key.is_empty() {
                                            return;
                                        }
                                        if this.agent_busy {
                                            return;
                                        }
                                        this.ai_key_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.run_agent_call(
                                            move |agent| agent.ai_set_key(&key),
                                            |this, res, _, _| match res {
                                                Ok(next) => {
                                                    this.ai_status = next;
                                                    this.ai_key_error = None;
                                                }
                                                Err(err) => {
                                                    this.ai_key_error = Some(err.message);
                                                }
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .when(st.key_set, |row| {
                                row.child(
                                    FluentButton::new("settings-ai-key-remove")
                                        .label(tr("Remove key"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.run_agent_call(
                                                |agent| agent.ai_clear_key(),
                                                |this, res, _, _| match res {
                                                    Ok(next) => {
                                                        this.ai_status = next;
                                                        this.ai_key_error = None;
                                                    }
                                                    Err(err) => {
                                                        this.ai_key_error = Some(err.message);
                                                    }
                                                },
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_active_dropdown_overlay(
        &self,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.open_dropdown?;
        let d = find_descriptor(key)?;
        let (items, values, selected_idx, min_w): (Vec<SharedString>, Vec<String>, usize, f32) =
            if d.kind == SettingKind::Adapter {
                let mut vals = vec!["auto".to_string()];
                let mut labels = vec![SharedString::new_static(tr("Automatic"))];
                for gpu in &self.gpu_adapters {
                    vals.push(gpu.clone());
                    labels.push(gpu.clone().into());
                }
                let cur = get_string(&self.editor.working, key);
                let idx = vals
                    .iter()
                    .position(|v| v.eq_ignore_ascii_case(&cur))
                    .unwrap_or(0);
                (labels, vals, idx, 260.0)
            } else if key == "ocr.engine" {
                let cur = OcrEngineChoice::from_settings(&self.editor.working);
                let labels: Vec<SharedString> = OcrEngineChoice::ALL
                    .iter()
                    .map(|c| SharedString::new_static(c.label(&self.editor.working)))
                    .collect();
                let vals: Vec<String> = OcrEngineChoice::ALL
                    .iter()
                    .map(|c| c.value().to_string())
                    .collect();
                let idx = OcrEngineChoice::ALL
                    .iter()
                    .position(|c| *c == cur)
                    .unwrap_or(0);
                (labels, vals, idx, 180.0)
            } else {
                let cur = if d.kind == SettingKind::IntChoice {
                    get_int(&self.editor.working, key).to_string()
                } else {
                    get_string(&self.editor.working, key)
                };
                let ctx = self.offer_ctx();
                let offered: Vec<_> = d
                    .choices
                    .iter()
                    .filter(|c| choice_offered(key, c.value, &cur, &ctx))
                    .collect();
                let labels: Vec<SharedString> = offered
                    .iter()
                    .map(|c| self.shown_label(key, c).into())
                    .collect();
                let vals: Vec<String> = offered.iter().map(|c| c.value.to_string()).collect();
                let idx = vals.iter().position(|v| v == &cur).unwrap_or(0);
                (labels, vals, idx, 180.0)
            };

        // V7: the popup opens under its own box, at least as wide as the box.
        let anchor = self.combo_bounds.borrow().get(key).copied();
        let min_w = anchor.map_or(min_w, |b| min_w.max(f32::from(b.size.width)));
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "settings-combo-popup",
            &items,
            selected_idx,
            None,
            min_w,
            t,
            move |idx, _window, cx| {
                if let Some(val) = values.get(idx).cloned() {
                    let _ = weak.update(cx, |this, cx| {
                        if key == "ocr.engine" {
                            if let Some(pick) = OcrEngineChoice::from_value(&val) {
                                let (engine, model) =
                                    map_ocr_engine_pick(pick, &this.editor.working.ocr.model);
                                this.editor.set_ocr_engine(engine, model);
                            }
                        } else {
                            this.editor.set_choice(key, val);
                        }
                        this.open_dropdown = None;
                        cx.notify();
                    });
                }
            },
        );

        // A click outside closes it (WinUI light dismiss, no smoke).
        let backdrop = div()
            .id("settings-combo-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_dropdown = None;
                    cx.notify();
                }),
            );
        Some(match anchor {
            Some(b) => backdrop
                .child(
                    anchored()
                        .position(point(b.left(), b.bottom()))
                        .offset(point(px(0.0), px(COMBO_POPUP_GAP)))
                        .child(popup),
                )
                .into_any_element(),
            // Not painted yet (first frame): centered, as before.
            None => backdrop
                .flex()
                .items_center()
                .justify_center()
                .child(popup)
                .into_any_element(),
        })
    }

    /// V7: an invisible layer over a combo box that records its window bounds at prepaint.
    fn combo_bounds_probe(&self, key: &'static str) -> impl IntoElement {
        let map = self.combo_bounds.clone();
        gpui::canvas(
            move |bounds, _, _| {
                map.borrow_mut().insert(key, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// Hello or the password, then `ai.bypassPermissions` is saved at once (not with Save).
    fn confirm_bypass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bypass.busy {
            return;
        }
        let secret = self.bypass.secret(cx);
        self.bypass.busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::views::bypass::turn_on(
                        &agent,
                        crate::views::bypass::AI_KEY,
                        secret.as_deref(),
                    )
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(fresh) => {
                        this.bypass.close(window, cx);
                        this.rebase_on(fresh, window, cx);
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => this.bypass.failed(&e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_dialog(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            SettingsDialog::ConfirmCloudEnable { provider_label } => {
                let msg = trf(
                    "Turning this on ends the no-network guarantee: BetterRecall will be able to send images to {0} over the internet.\n\n\
                     - Nothing is sent until you press Describe on a capture and then Send.\n\
                     - Only the image shown in the preview is sent; when redaction is on, that is the redacted copy.\n\
                     - {1}'s own privacy terms apply to what you send.\n\
                     - Turn cloud describe off to restore the guarantee.",
                    &[&provider_label, &provider_label],
                );
                Some(render_content_dialog(
                    "settings-ai-confirm",
                    tr("End the no-network guarantee?"),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr("Turn on and end guarantee"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        this.editor.set_bool("ai.enabled", true);
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmReembed { family, captures, eta_s } => {
                let msg = crate::views::engine_choice::reembed_confirm_text(family, *captures, *eta_s);
                Some(render_content_dialog(
                    "settings-reembed-confirm",
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_TITLE),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_OK),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.reembed_confirmed = true;
                        this.save_changes(window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::PasswordSet { is_change, error } => {
                let is_change = *is_change;
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        // U17: no "switch back to Windows Hello" on a PC without Hello.
                        body(tr(password_dialog_text(self.agent.password_status().hello_available)))
                            .text_color(t.text_primary),
                    )
                    .when(is_change, |col| {
                        col.child(caption(tr("Current password")).text_color(t.text_secondary))
                            .child(render_fluent_text_box(
                                "pw-dlg-cur",
                                &self.pw_current_input,
                                false,
                                true,
                                None,
                                window,
                                cx,
                            ))
                    })
                    .child(caption(tr("New password")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-dlg-new",
                        &self.pw_new_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .child(caption(tr("New password again")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-dlg-again",
                        &self.pw_again_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(caption(e).text_color(t.system_critical))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-pw-set-dlg",
                    if is_change {
                        tr("Change password")
                    } else {
                        tr("Set password")
                    },
                    body_el,
                    tr("Save"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        let cur = this.pw_current_input.read(cx).value().to_string();
                        let next = this.pw_new_input.read(cx).value().to_string();
                        let again = this.pw_again_input.read(cx).value().to_string();
                        this.pw_current_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                        });
                        this.pw_new_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                        });
                        this.pw_again_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                        });
                        if next != again {
                            this.dialog = Some(SettingsDialog::PasswordSet {
                                is_change,
                                error: Some(tr("The new passwords do not match.").to_string()),
                            });
                            cx.notify();
                            return;
                        }
                        if next.len() < 6 {
                            this.dialog = Some(SettingsDialog::PasswordSet {
                                is_change,
                                error: Some(tr("The password must be 6 to 256 characters.").to_string()),
                            });
                            cx.notify();
                            return;
                        }
                        // Sweep 12 Dc9: Argon2id on the agent can take a while; not on the GPUI thread.
                        this.run_agent_call(
                            move |agent| agent.password_set(is_change.then_some(cur.as_str()), &next),
                            move |this, res, _window, _cx| match res {
                                Ok(()) => {
                                    this.dialog = None;
                                    this.pw_status = this.agent.password_status();
                                }
                                Err(err) => {
                                    this.dialog = Some(SettingsDialog::PasswordSet {
                                        is_change,
                                        error: Some(err.message),
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::PassphrasePrompt { error } => {
                let body_el = v_flex()
                    .gap(px(8.0))
                    .min_w(px(320.0))
                    .child(
                        body(tr("Your encryption key is protected by a passphrase. Enter the passphrase to change key protection."))
                            .text_color(t.text_primary),
                    )
                    .child(render_fluent_text_box(
                        "settings-passphrase-box",
                        &self.passphrase_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(caption(e).text_color(t.system_critical))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-passphrase-dlg",
                    tr("Enter data-key passphrase"),
                    body_el,
                    tr("Continue"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| {
                        let pass = this.passphrase_input.read(cx).value().to_string();
                        if pass.is_empty() || this.agent_busy {
                            return;
                        }
                        this.passphrase_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                        });
                        // Argon2id runs on the agent: off the GPUI thread (B5).
                        this.run_agent_call(
                            move |agent| agent.verify_passphrase(&pass),
                            |this, res, window, cx| match res {
                                Ok(()) => {
                                    this.dialog = None;
                                    this.save_changes(window, cx);
                                }
                                Err(err) => {
                                    this.dialog = Some(SettingsDialog::PassphrasePrompt {
                                        error: Some(friendly_error_text(
                                            err.kind,
                                            Some(&err.message),
                                        )),
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, window, cx| {
                        this.passphrase_input.update(cx, |i, cx| {
                            i.set_value(String::new(), window, cx);
                        });
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::PresencePrompt { error } => Some(render_presence_password_dialog(
                "settings-presence-dlg",
                "settings-presence-box",
                &self.passphrase_input,
                error.clone(),
                t,
                cx.listener(|this, _, window, cx| {
                    let pass = this.passphrase_input.read(cx).value().to_string();
                    if pass.is_empty() || this.agent_busy {
                        return;
                    }
                    this.passphrase_input.update(cx, |i, cx| {
                        i.set_value(String::new(), window, cx);
                    });
                    this.run_agent_call(
                        move |agent| agent.confirm_presence(Some(&pass)),
                        |this, res, window, cx| match res {
                            Ok(()) => {
                                this.dialog = None;
                                this.save_changes_inner(false, window, cx);
                            }
                            Err(err) => {
                                this.dialog = Some(SettingsDialog::PresencePrompt {
                                    error: Some(friendly_error_text(
                                        err.kind,
                                        Some(&err.message),
                                    )),
                                });
                            }
                        },
                        window,
                        cx,
                    );
                }),
                cx.listener(|this, _, window, cx| {
                    this.passphrase_input.update(cx, |i, cx| {
                        i.set_value(String::new(), window, cx);
                    });
                    this.dialog = None;
                    this.save_bar = Some((
                        InfoBarSeverity::Warning,
                        tr(PRESENCE_CANCEL_TEXT).to_string(),
                    ));
                    cx.notify();
                }),
                window,
                cx,
            )),
            SettingsDialog::PassphraseRescue { error } => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(body(tr(RESCUE_TEXT)).text_color(t.text_primary))
                    .child(caption(tr("New passphrase")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "rescue-dlg-new",
                        &self.pw_new_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .child(caption(tr("New passphrase again")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "rescue-dlg-again",
                        &self.pw_again_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(caption(e).text_color(t.system_critical))
                    })
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-rescue-dlg",
                    tr("Protect with a passphrase"),
                    body_el,
                    tr("Protect"),
                    tr("Cancel"),
                    false,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| {
                        let next = this.pw_new_input.read(cx).value().to_string();
                        let again = this.pw_again_input.read(cx).value().to_string();
                        let err = if next != again {
                            Some(tr("The passphrases do not match."))
                        } else if next.chars().count() < 8 {
                            Some(tr("A new passphrase must be 8 to 1024 characters."))
                        } else {
                            None
                        };
                        if let Some(e) = err {
                            this.dialog = Some(SettingsDialog::PassphraseRescue {
                                error: Some(e.to_string()),
                            });
                            cx.notify();
                            return;
                        }
                        this.pw_new_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.pw_again_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.run_agent_call(
                            move |agent| agent.passphrase_rescue(&next),
                            |this, res, window, cx| match res {
                                Ok(()) => {
                                    this.dialog = None;
                                    this.save_bar = Some((
                                        InfoBarSeverity::Success,
                                        tr("Your data key is now protected by the passphrase.").to_string(),
                                    ));
                                    this.reload_from_agent(window, cx);
                                }
                                Err(err) => {
                                    this.dialog = Some(SettingsDialog::PassphraseRescue {
                                        error: Some(friendly_error_text(
                                            err.kind,
                                            Some(&err.message),
                                        )),
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, window, cx| {
                        this.pw_new_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.pw_again_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::RecoveryShow { code } => {
                let copy = code.clone();
                let body_el = v_flex()
                    .min_w(px(360.0))
                    .gap(px(12.0))
                    .child(body(tr(RECOVERY_SHOW_TEXT)).text_color(t.text_primary))
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(4.0))
                            .bg(t.control_fill_secondary)
                            .child(subtitle(code.clone()).text_color(t.text_primary)),
                    )
                    .child(
                        FluentButton::new("settings-recovery-copy")
                            .label(tr("Copy"))
                            .on_click(move |_, _, _cx: &mut App| {
                                // Sweep 10 M6: never into clipboard history or the cloud clipboard.
                                let _ = crate::platform::clipboard::copy_text_excluded(&copy);
                            }),
                    )
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-recovery-show-dlg",
                    tr("Your recovery code"),
                    body_el,
                    tr("Done"),
                    tr("Close"),
                    false,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::RecoveryRemove { error } => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr("Remove the recovery code? Without it, data protected by the TPM or Windows cannot be opened after a TPM clear, a Windows reinstall or on another PC."))
                            .text_color(t.text_primary),
                    )
                    .when_some(error.clone(), |col, e| {
                        col.child(caption(e).text_color(t.system_critical))
                    })
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-recovery-remove-dlg",
                    tr("Remove recovery code"),
                    body_el,
                    tr("Remove"),
                    tr("Cancel"),
                    true,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.run_agent_call(
                            |agent| agent.recovery_remove(),
                            |this, res, _window, _cx| match res {
                                Ok(()) => {
                                    this.recovery.set = false;
                                    this.dialog = None;
                                }
                                Err(err) => {
                                    this.dialog = Some(SettingsDialog::RecoveryRemove {
                                        error: Some(friendly_error_text(
                                            err.kind,
                                            Some(&err.message),
                                        )),
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::PasswordRemove { error } => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr(remove_password_text(self.pw_status.hello_available)))
                            .text_color(t.text_primary),
                    )
                    .child(caption(tr("Current password")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-rem-cur",
                        &self.pw_current_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(caption(e).text_color(t.system_critical))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-pw-rem-dlg",
                    tr("Remove password"),
                    body_el,
                    tr("Remove password"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_password_remove(window, cx)),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
        }
    }

    /// Remove password dialog: the button, or Enter in its password box (V29).
    fn submit_password_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy || !matches!(self.dialog, Some(SettingsDialog::PasswordRemove { .. })) {
            return;
        }
        let cur = self.pw_current_input.read(cx).value().to_string();
        self.pw_current_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
        });
        let hello = self.pw_status.hello_available;
        self.run_agent_call(
            move |agent| remove_password(agent, &cur, hello),
            |this, res, window, cx| match res {
                Ok(fresh) => {
                    this.dialog = None;
                    this.pw_status = this.agent.password_status();
                    if let Some(fresh) = fresh {
                        this.rebase_on(fresh, window, cx);
                        (this.on_settings_changed)(window, cx);
                    }
                }
                Err(err) => {
                    this.dialog = Some(SettingsDialog::PasswordRemove {
                        error: Some(err.message),
                    });
                }
            },
            window,
            cx,
        );
    }

    fn apply_perf_mode(
        &mut self,
        battery: bool,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        if battery {
            next.performance.battery_mode = mode.to_string();
        } else {
            next.performance.mode = mode.to_string();
        }
        self.apply_perf_settings(next, window, cx);
    }

    fn reset_perf_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        next.performance.custom.clear();
        self.apply_perf_settings(next, window, cx);
    }

    fn apply_perf_settings(
        &mut self,
        next: crate::mock::Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_agent_call(
            move |agent| agent.apply_settings(next),
            |this, res, window, cx| {
                match res {
                    Ok(saved) => {
                        this.rebase_on(saved, window, cx);
                        this.load_perf_state(window, cx);
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => {
                        this.perf_error = Some(friendly_error_text(e.kind, Some(&e.message)));
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn render_perf_selector_bar(
        &self,
        id_prefix: &'static str,
        selected_mode: &str,
        battery: bool,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use br_contracts::performance::PerfMode;
        let selected = PerfMode::parse(selected_mode);
        let hover_bg = t.subtle_fill_secondary;
        let active_bg = t.subtle_fill_tertiary;
        let items = PerfMode::ALL.into_iter().enumerate().map(|(ix, m)| {
            let is_sel = m == selected;
            let code = m.as_str();
            let weak = cx.entity().downgrade();
            div()
                .id((id_prefix, ix))
                .flex_1()
                .min_w(px(88.0))
                .relative()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .transitions(crate::motion::brushes)
                .bg(if is_sel { active_bg } else { crate::motion::clear_of(hover_bg) })
                .when(is_sel, |d| {
                    d.border_1().border_color(t.control_stroke_default)
                })
                .when(!is_sel, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.apply_perf_mode(battery, code, window, cx);
                    });
                })
                .child(
                    h_flex()
                        .w_full()
                        .justify_center()
                        .items_center()
                        .child(if is_sel {
                            body_strong(crate::views::settings_schema::perf_mode_label(m))
                                .text_color(t.text_primary)
                        } else {
                            body(crate::views::settings_schema::perf_mode_label(m))
                                .text_color(t.text_secondary)
                        }),
                )
                .when(is_sel, |d| {
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(0.0))
                            .left(px(8.0))
                            .right(px(8.0))
                            .h(px(2.0))
                            .rounded(px(1.0))
                            .bg(t.accent_fill_default),
                    )
                })
                .into_any_element()
        });
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(2.0))
            .p(px(3.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(t.control_stroke_default)
            .bg(t.card_bg_default)
            .children(items)
            .into_any_element()
    }

    fn render_performance_page(
        &self,
        t: &FluentTheme,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use br_contracts::performance::PerfMode;
        let perf = &self.editor.working.performance;
        let has_battery = self.effective.as_ref().is_some_and(|e| e.has_battery);
        let on_battery = self.effective.as_ref().is_some_and(|e| e.on_battery);
        let active_str = self
            .effective
            .as_ref()
            .map_or(perf.mode.as_str(), |e| e.active_mode.as_str());
        let active = PerfMode::parse(active_str);

        let mut cards: Vec<AnyElement> = Vec::new();
        if let Some(err) = &self.perf_error {
            cards.push(
                FluentInfoBar::new("perf-err-bar", InfoBarSeverity::Error, "", err.clone())
                    .closable(true)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.perf_error = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }

        if has_battery {
            let ac_title = if !on_battery {
                trf("{0} (now)", &[&tr("Plugged in")])
            } else {
                tr("Plugged in").to_string()
            };
            cards.push(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(8.0))
                            .child(body(ac_title).text_color(t.text_primary))
                            .child(self.render_perf_selector_bar(
                                "perf-ac",
                                &perf.mode,
                                false,
                                t,
                                cx,
                            )),
                    )
                    .into_any_element(),
            );
            let bat_title = if on_battery {
                trf("{0} (now)", &[&tr("On battery")])
            } else {
                tr("On battery").to_string()
            };
            cards.push(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(8.0))
                            .child(body(bat_title).text_color(t.text_primary))
                            .child(self.render_perf_selector_bar(
                                "perf-bat",
                                &perf.battery_mode,
                                true,
                                t,
                                cx,
                            )),
                    )
                    .into_any_element(),
            );
        } else {
            cards.push(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(8.0))
                            .child(body(tr("Performance mode")).text_color(t.text_primary))
                            .child(
                                caption(tr("Choose how much processor, graphics, and storage BetterRecall uses"))
                                    .text_color(t.text_secondary),
                            )
                            .child(self.render_perf_selector_bar(
                                "perf-ac",
                                &perf.mode,
                                false,
                                t,
                                cx,
                            )),
                    )
                    .into_any_element(),
            );
        }

        let est_bytes = self
            .perf_estimate
            .as_ref()
            .filter(|e| e.hours >= 1.0)
            .and_then(|e| e.per_mode.get(active.as_str()).copied());
        let weak_pc = self
            .perf_estimate
            .as_ref()
            .is_some_and(|e| e.hwcheck_weak || e.bench_duty.is_some_and(|d| d > 0.20));
        let format_gb = |bytes: u64| format!("{:.1}", bytes as f64 / 1_073_741_824.0);

        let notice = match active {
            PerfMode::Throttled => Some((
                InfoBarSeverity::Informational,
                tr("Throttled: BetterRecall uses as little of this PC as it can. It captures less often and search takes longer to catch up.").to_string(),
            )),
            PerfMode::Low | PerfMode::Normal => None,
            PerfMode::High | PerfMode::Highest => {
                let mode_name = crate::views::settings_schema::perf_mode_label(active);
                let mut msg = match est_bytes {
                    Some(b) => trf(
                        "{0} uses more processor, graphics and memory than Normal. Other apps may feel slower, and captures use more disk space (about {1} GB a day here).",
                        &[&mode_name, &format_gb(b)],
                    ),
                    None => trf(
                        "{0} uses more processor, graphics and memory than Normal. Other apps may feel slower, and captures use more disk space.",
                        &[&mode_name],
                    ),
                };
                if weak_pc {
                    msg.push(' ');
                    msg.push_str(tr("This PC may not keep up; captures can be delayed."));
                }
                Some((InfoBarSeverity::Warning, msg))
            }
            PerfMode::FullSteam => {
                let mut msg = match est_bytes {
                    Some(b) => trf(
                        "Full Steam Ahead uses as much of this PC as BetterRecall can. Expect higher power use, heat and fan noise, and about {0} GB of captures a day. Privacy protection is unchanged.",
                        &[&format_gb(b)],
                    ),
                    None => tr("Full Steam Ahead uses as much of this PC as BetterRecall can. Expect higher power use, heat and fan noise. Privacy protection is unchanged.").to_string(),
                };
                if on_battery {
                    msg.push(' ');
                    msg.push_str(tr("On battery, this drains the battery fast."));
                }
                if weak_pc {
                    msg.push(' ');
                    msg.push_str(tr("This PC may not keep up; captures can be delayed."));
                }
                Some((InfoBarSeverity::Error, msg))
            }
        };

        if let Some((sev, msg)) = notice {
            cards.push(
                FluentInfoBar::new("perf-notice-bar", sev, "", msg)
                    .closable(false)
                    .into_any_element(),
            );
        }

        let storage_text = match est_bytes {
            Some(b) => trf("Estimated capture storage: about {0} GB a day", &[&format_gb(b)]),
            None => tr("Not enough captures yet to estimate.").to_string(),
        };
        cards.push(
            fluent_card(t)
                .px(px(16.0))
                .py(px(10.0))
                .child(body(storage_text).text_color(t.text_secondary))
                .into_any_element(),
        );

        if !perf.custom.is_empty() {
            let active_label = crate::views::settings_schema::perf_mode_label(active);
            cards.push(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_center()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        body(trf("{0} (custom)", &[&active_label]))
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        caption(tr("You changed settings covered by this mode. Your values take precedence."))
                                            .text_color(t.text_secondary),
                                    ),
                            )
                            .child(
                                FluentButton::new("perf-reset-custom")
                                    .label(trf("Reset to {0}", &[&active_label]))
                                    .disabled(self.agent_busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_perf_custom(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        self.render_page_scroll(cards, t, cx)
    }

    fn render_settings_group(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = self.active_group.as_str();
        let mut cards: Vec<AnyElement> = Vec::new();
        // Y1.6: index of the row a search hit or deep link asked for.
        let scroll_key = self.pending_scroll_key.get();
        let mut scroll_index: Option<usize> = None;

        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let settings_bar_w = row_width(settings_page_width(viewport_w));

        // Plan 0.4.2 item 9: a group BetterRecall Lite drops (or Windows is too old for).
        if let Some((red, head, msg)) =
            crate::views::edition::group_banner(group, &self.editor.working)
        {
            cards.push(
                FluentInfoBar::new(
                    "settings-edition-banner",
                    if red {
                        InfoBarSeverity::Error
                    } else {
                        InfoBarSeverity::Informational
                    },
                    head,
                    msg,
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

        // 0.4.6 A3/A4: audio drop warning and missing speech models.
        if group == "audio" {
            let audio = self.agent.status().audio;
            if audio.dropping {
                cards.push(
                    FluentInfoBar::new(
                        "settings-audio-dropping",
                        InfoBarSeverity::Warning,
                        tr("Most of your audio is being dropped: this PC transcribes too slowly"),
                        tr("Use the smaller speech model in Settings > Inference & Performance > Models, or turn audio transcription off."),
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
            if audio.models_missing {
                cards.push(
                    FluentInfoBar::new(
                        "settings-audio-models-missing",
                        InfoBarSeverity::Informational,
                        tr("Audio transcription needs the speech models"),
                        tr("Download Whisper and speech detection in Settings > Inference & Performance > Models, then turn audio on."),
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
        }

        if group == "ai" {
            if self.editor.original.ai.enabled {
                cards.push(
                    FluentInfoBar::new(
                        "settings-ai-guarantee-off",
                        InfoBarSeverity::Warning,
                        tr("No-network guarantee off: cloud describe is on."),
                        "",
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
            cards.push(
                FluentInfoBar::new(
                    "settings-ai-note",
                    InfoBarSeverity::Informational,
                    tr("Sends a screenshot off this PC"),
                    tr("This is the only BetterRecall feature that connects to the internet. Nothing is sent unless you press Describe on a capture and then Send in the preview. Each send is listed in the audit log. The provider's own terms and data handling apply."),
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

        // 0.4.6 A5 (F8): audio is on but Windows has no device to record from.
        if group == "audio" && self.agent.status().audio.no_device() {
            cards.push(
                FluentInfoBar::new(
                    "settings-audio-no-device",
                    InfoBarSeverity::Informational,
                    tr("No audio device."),
                    tr("Transcription starts when Windows has an output device (system audio) or a microphone."),
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

        if group == "security" {
            cards.push(
                FluentInfoBar::new(
                    "settings-sec-note",
                    InfoBarSeverity::Informational,
                    tr("What the lock protects"),
                    tr("The lock stops someone who steals your disk, and other accounts on this PC. It does not stop malware running as you while you are signed in."),
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
            // 0.4.6 S3: Developer Mode overrides the unlock password; show the effective state.
            if br_contracts::developer::active_with(
                self.agent.settings().developer.mode,
                br_contracts::developer::machine_flag_present(),
            ) {
                cards.push(
                    FluentInfoBar::new(
                        "settings-sec-devmode",
                        InfoBarSeverity::Error,
                        tr("Unlock password off while Developer Mode is on"),
                        tr("Your saved unlock settings are kept and apply again when you turn Developer Mode off."),
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
        }

        if matches!(group, "inference" | "replay") {
            cards.push(self.render_bench_link_card(t));
        }

        let head_available = self.offer_ctx().head_available;
        for d in descriptors_in_group(group) {
            let warning = if d.key == "privacy.nsfwLevel" && !head_available {
                Some(crate::views::engine_choice::NSFW_LEVEL_NO_HEAD)
            } else {
                d.warning
            };
            if let Some(warn) = setting_warning(
                d.key,
                warning,
                self.pw_status.set,
                self.pw_status.hello_available,
            ) {
                cards.push(
                    div()
                        .mt(px(6.0))
                        .child(
                            FluentInfoBar::new(
                                key_id("set-warn", d.key),
                                InfoBarSeverity::Warning,
                                "",
                                tr(warn),
                            )
                            .closable(false)
                            .available_width(settings_bar_w),
                        )
                        .into_any_element(),
                );
            }
            if scroll_key == Some(d.key) {
                scroll_index = Some(cards.len());
            }
            cards.push(self.render_setting_card(d, t, window, cx));
        }

        if group == "index" {
            cards.push(self.render_reindex_card(t, cx));
        }
        if group == "inference" {
            cards.push(self.render_bench_card(t, cx));
        }
        if group == "security" {
            cards.push(self.render_password_card(t, cx));
            cards.push(self.render_recovery_card(t, cx));
            cards.push(self.render_protections_card(t, cx));
        }
        if group == "ai" {
            cards.push(self.render_api_key_card(t, window, cx));
        }
        if let Some((_, view)) = self.group_extras.iter().find(|(g, _)| *g == group) {
            cards.push(view.clone().into_any_element());
        }

        // Y1.8: "Related settings" links under the rows, as Windows Settings shows them.
        if let Some(sc) = sub_category(group).filter(|s| !s.related.is_empty()) {
            cards.push(
                body_strong(tr("Related settings"))
                    .text_color(t.text_primary)
                    .mt(px(20.0))
                    .mb(px(4.0))
                    .into_any_element(),
            );
            for (i, &(param, label)) in sc.related.iter().enumerate() {
                cards.push(self.render_route_card(("settings-related", i), resolve_route(Some(param)), Some(label), cx));
            }
        }

        // Y1.6: scroll a search hit's row into view once, then outline it for 1.2 s.
        if let Some(i) = scroll_index {
            self.group_scroll.scroll_to_item(i);
            self.pending_scroll_key.set(None);
            self.highlight.set(scroll_key.map(|k| (k, std::time::Instant::now())));
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(HIGHLIGHT_FOR).await;
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
            .detach();
        } else if scroll_key.is_some() {
            // The key is not a row on this page (shown by a card or hidden here): nothing to do.
            self.pending_scroll_key.set(None);
        }

        self.render_page_scroll(cards, t, cx)
    }

    /// Y1.2: the page area of a category or sub-category page: the rows scroll, the save footer
    /// stays at the bottom while there are unsaved changes (on category pages too).
    fn render_page_scroll(
        &self,
        cards: Vec<AnyElement>,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let changed = self.editor.changed_keys();
        let pending_count = changed.len();
        // U19: "Settings saved." gives way to the count once a new change is pending.
        let save_bar = self
            .save_bar
            .clone()
            .filter(|(sev, _)| pending_count == 0 || *sev != InfoBarSeverity::Success);
        let show_footer = pending_count > 0 || save_bar.is_some();
        let pending_label = if pending_count >= 1 {
            trn(pending_count as i64, "1 unsaved change", "{0} unsaved changes")
        } else {
            String::new()
        };
        // The footer takes its height from the scroll area. When it appears while the page is
        // scrolled to (or near) the end, keep the end in view, so the bar never sits over the last
        // setting's description until the user scrolls.
        if show_footer && !self.footer_shown.get() {
            let max_y = self.group_scroll.max_offset().y;
            let from_end = max_y + self.group_scroll.offset().y;
            if from_end <= px(FOOTER_PIN_SLACK) {
                self.group_scroll.scroll_to_bottom();
            }
        }
        self.footer_shown.set(show_footer);

        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .id("settings-group-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .min_w_0()
                    .track_scroll(&self.group_scroll)
                    .overflow_y_scroll()
                    // The rows are the scroll's own children, so a search hit can scroll to one.
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pt(px(PAGE_PAD_TOP))
                    .px(px(PAGE_PAD_X))
                    .pb(px(PAGE_PAD_BOTTOM))
                    .children(cards.into_iter().map(|c| {
                        div().w_full().min_w_0().flex_shrink_0().child(c)
                    })),
            )
            .when(show_footer, |col| {
                col.child(
                    h_flex()
                        .id("settings-footer-bar")
                        .w_full()
                        .flex_shrink_0()
                        .px(px(24.0))
                        .py(px(8.0))
                        .gap(px(8.0))
                        .flex_wrap()
                        .items_center()
                        .bg(t.layer_fill_default)
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .child(div().flex_1().min_w_0().child(
                            if let Some((sev, msg)) = save_bar {
                                let unlock = self
                                    .on_unlock
                                    .clone()
                                    .filter(|_| self.save_locked && sev == InfoBarSeverity::Error);
                                FluentInfoBar::new("settings-save-bar", sev, "", msg)
                                    .compact(true)
                                    .closable(true)
                                    // V13: a locked store gets its way out next to the message.
                                    .when_some(unlock, |bar, f| {
                                        bar.action(
                                            tr("Unlock"),
                                            cx.listener(move |this, _, window, cx| {
                                                this.save_bar = None;
                                                this.save_locked = false;
                                                f(window, cx);
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .on_close(cx.listener(|this, _, _, cx| {
                                        this.save_bar = None;
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            } else {
                                body(pending_label)
                                    .text_color(t.text_secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .into_any_element()
                            },
                        ))
                        .child(
                            FluentButton::new("settings-discard-btn")
                                .label(tr("Discard changes"))
                                .disabled(pending_count == 0)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.discard_changes(window, cx);
                                })),
                        )
                        .child(
                            FluentButton::new("settings-save-btn")
                                .accent()
                                .label(tr("Save"))
                                .disabled(pending_count == 0 || self.agent_busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_changes(window, cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}

/// Recheck W10: shown on the password and recovery cards while the history is locked.
const LOCKED_SECURITY_TEXT: &str = "Unlock BetterRecall to change this.";

const RECOVERY_CARD_TEXT: &str = "Data protected by the TPM or by Windows cannot be opened on another PC, after a TPM clear or after Windows is reinstalled. A recovery code still opens it; keep the code somewhere safe outside this PC. Without a TPM there is no security guarantee; a passphrase is the strongest protection then.";
const RECOVERY_SHOW_TEXT: &str = "Write this code down and keep it somewhere safe outside this PC. It is shown only once. With it you can open your history if the TPM or Windows loses the key.";
const RESCUE_TEXT: &str = "The TPM can no longer unlock the key that protects your history. The key is still in memory, so protect it with a passphrase now; you will type it when BetterRecall starts. 8 to 1024 characters. A forgotten passphrase cannot be recovered.";

/// Placeholder of a Text/Number/Path/IntList setting box, in the current language.
fn input_placeholder(d: &SettingDescriptor) -> String {
    match d.kind {
        SettingKind::Path => tr("Default location").to_string(),
        SettingKind::IntList => tr("All monitors").to_string(),
        SettingKind::Int | SettingKind::Double => {
            if let (Some(lo), Some(hi)) = (d.min, d.max) {
                trf("{0} to {1}", &[&format_num(lo), &format_num(hi)])
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

fn agent_recovery_placeholder() -> RecoveryStatus {
    RecoveryStatus::default()
}

/// PassphraseNeeded from Save: the mock agent keeps the wire text, the pipe agent the friendly text.
fn is_passphrase_needed(message: &str) -> bool {
    message == AgentErrors::PASSPHRASE_NEEDED
        || message == crate::mock::friendly_server_error(Some(AgentErrors::PASSPHRASE_NEEDED))
}

impl SettingsShellView {
    /// Y1.4 / Y1.8: a card that opens a route (a sub-category card, a "Related settings" link).
    fn render_route_card(
        &self,
        id: impl Into<ElementId>,
        to: SettingsRoute,
        label: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sub = to.sub().and_then(sub_category);
        let group = to.sub().and_then(|s| SETTINGS_NAV_GROUPS.iter().find(|g| g.id == s));
        let header = match (label, group) {
            (Some(l), _) => tr(l),
            (None, Some(g)) => tr(g.label),
            (None, None) => category_label(to.category().id),
        };
        let glyph = group.map(|g| g.glyph).unwrap_or(to.category().glyph);
        // A sub that Lite (or this Windows) turns off stays clickable and says why.
        let note = to
            .sub()
            .and_then(|s| crate::views::edition::group_banner(s, &self.editor.working))
            .map(|(_, head, _)| SharedString::from(head));
        let weak = cx.entity().downgrade();
        let mut card = FluentSettingsCard::new(id, glyph, header)
            .disabled_note(note)
            .on_click(move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.go(to, true, window, cx);
                    window.focus(&this.header_focus, cx);
                });
            });
        if let Some(s) = sub {
            if label.is_none() {
                card = card.description(tr(s.description));
            }
            if matches!(s.target, SubTarget::MainPage(_)) {
                card = card.action_glyph(OPEN_IN_NEW);
            }
        }
        card.into_any_element()
    }

    /// Y1.4: a category page lists its sub-categories as cards, in table order.
    fn render_category_page(&self, cat: &'static str, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = subs_for(cat)
            .into_iter()
            .enumerate()
            .map(|(i, s)| self.render_route_card(("settings-sub-card", i), SettingsRoute::Sub(s.id), None, cx))
            .collect();
        self.render_page_scroll(cards, t, cx)
    }

    /// Y1.3: "Category > Sub" above the page; the category crumb goes up.
    fn render_breadcrumb(&self, cx: &mut Context<Self>) -> FluentBreadcrumb {
        let mut bc = FluentBreadcrumb::new("settings-breadcrumb", tr("Breadcrumb"))
            .heading_focus(self.header_focus.clone());
        for (route, label) in self.route.crumbs() {
            let weak = cx.entity().downgrade();
            let on: crate::fluent::breadcrumb::CrumbHandler = Rc::new(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.go(route, true, window, cx);
                    window.focus(&this.header_focus, cx);
                });
            });
            bc = bc.item(label, Some(on));
        }
        bc
    }

    /// Y1.7: the Back button left of the "Settings" title, only while there is somewhere to go.
    fn render_back_button(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!self.back.is_empty()).then(|| {
            FluentButton::new("settings-back")
                .accessible_name(tr("Back"))
                .subtle()
                .size(px(40.0), px(36.0))
                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                .content(glyph_icon(BACK, 16.0).text_color(t.text_primary))
                .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
                .into_any_element()
        })
    }

    /// Y1.6: the "Find a setting" box (Windows AutoSuggestBox: search glyph at the right).
    fn render_search_box(&self, window: &Window, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.search_bounds.clone();
        div()
            .relative()
            .w_full()
            .min_w_0()
            .child(
                render_fluent_text_box("settings-search", &self.search_input, false, false, None, window, cx)
                    .w_full()
                    .child(
                        div()
                            .flex_none()
                            .pr(px(10.0))
                            .child(glyph_icon(SEARCH, 14.0).text_color(t.text_secondary)),
                    ),
            )
            .child(
                gpui::canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .into_any_element()
    }

    /// Y1.6: the result list under the search box; a click outside closes it.
    fn render_search_flyout(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_open {
            return None;
        }
        let anchor = self.search_bounds.get()?;
        let surface_bg = match t.variant {
            ThemeVariant::Dark => t.solid_bg_quarternary,
            _ => t.solid_bg_tertiary,
        };
        let hover_bg = t.subtle_fill_secondary;
        let count = self.search_hits.len();
        let rows: Vec<AnyElement> = if count == 0 {
            vec![
                div()
                    .h(px(40.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .child(body(tr("No results")).text_color(t.text_secondary))
                    .into_any_element(),
            ]
        } else {
            self.search_hits
                .iter()
                .enumerate()
                .map(|(i, hit)| {
                    let sel = i == self.search_sel;
                    v_flex()
                        .id(("settings-search-hit", i))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(sel)
                        .aria_label(SharedString::from(format!("{}, {}", hit.label, hit.path)))
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(count)
                        .min_h(px(40.0))
                        .px(px(12.0))
                        .py(px(3.0))
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(if sel { hover_bg } else { crate::motion::clear_of(hover_bg) })
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_search_hit(Some(i), window, cx);
                        }))
                        .child(
                            body(hit.label.clone())
                                .text_color(t.text_primary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(
                            caption(hit.path.clone())
                                .text_color(t.text_secondary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .into_any_element()
                })
                .collect()
        };
        let width = f32::from(anchor.size.width).max(320.0);
        let list = v_flex()
            .id("settings-search-list")
            .role(gpui::Role::ListBox)
            .aria_label(tr("Find a setting"))
            .w(px(width))
            .max_h(px(8.0 * 44.0 + 8.0))
            .bg(surface_bg)
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .rounded(px(8.0))
            .shadow(crate::fluent::controls::flyout_shadows(t))
            .p(px(4.0))
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(rows)
            // The count for screen readers ("3 results").
            .child(
                div()
                    .id("settings-search-count")
                    .aria_live(gpui::accesskit::Live::Polite)
                    .aria_label(SharedString::from(trn(
                        count as i64,
                        "1 result",
                        "{0} results",
                    )))
                    .w(px(0.0))
                    .h(px(0.0))
                    .overflow_hidden(),
            );
        Some(
            div()
                .id("settings-search-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.search_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    anchored()
                        .position(point(anchor.left(), anchor.bottom()))
                        .offset(point(px(0.0), px(4.0)))
                        .child(list),
                )
                .into_any_element(),
        )
    }

    /// Y1.5: one 36 px item per category, selection bar on the left; one tab stop, Up/Down,
    /// Home and End move the selection and open the category.
    fn render_category_list(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let hover_bg = t.subtle_fill_secondary;
        let active_bg = t.subtle_fill_tertiary;
        let sel_bg = t.subtle_fill_secondary;
        let sel_cat = self.route.category().id;
        let n = SETTINGS_CATEGORIES.len();
        let sel_idx = SETTINGS_CATEGORIES.iter().position(|c| c.id == sel_cat).unwrap_or(0);
        let items: Vec<AnyElement> = SETTINGS_CATEGORIES
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let is_sel = i == sel_idx;
                let to = SettingsRoute::Category(c.id);
                h_flex()
                    .id(("settings-nav-item", i))
                    .role(gpui::Role::Tab)
                    .aria_selected(is_sel)
                    .aria_label(tr(c.label))
                    .aria_position_in_set(i + 1)
                    .aria_size_of_set(n)
                    .bg(crate::motion::clear_of(hover_bg))
                    .relative()
                    .w_full()
                    .h(px(36.0))
                    .flex_shrink_0()
                    .px(px(12.0))
                    .gap(px(14.0))
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(is_sel, |r| r.bg(sel_bg))
                    .transitions(crate::motion::brushes)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.go(to, true, window, cx);
                    }))
                    .when(is_sel, |r| {
                        r.child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(10.0))
                                .w(px(3.0))
                                .h(px(16.0))
                                .rounded(px(1.5))
                                .bg(t.accent_fill_default),
                        )
                    })
                    .child(glyph_icon(c.glyph, 16.0).text_color(t.text_primary))
                    .child(
                        body(tr(c.label))
                            .text_color(t.text_primary)
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .into_any_element()
            })
            .collect();
        // The list's height changes when a banner shows up below the page; scroll again then.
        let nav_h = f32::from(self.nav_scroll.bounds().size.height);
        if self.nav_scrolled_to != sel_cat || (nav_h - self.nav_scrolled_h).abs() > 0.5 {
            self.nav_scrolled_h = nav_h;
            self.nav_scroll.scroll_to_item(sel_idx);
            self.nav_scrolled_to = sel_cat.to_string();
        }
        let shadows = crate::fluent::controls::focus_visual_shadows_inset(t);
        div()
            .id("settings-nav-scroll")
            .role(gpui::Role::TabList)
            .aria_label(tr("Settings categories"))
            .track_focus(&self.nav_focus)
            .focus_visible(move |s| s.shadow(shadows.clone()))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                let next = match ev.keystroke.key.as_str() {
                    "down" => (sel_idx + 1).min(n - 1),
                    "up" => sel_idx.saturating_sub(1),
                    "home" => 0,
                    "end" => n - 1,
                    _ => return,
                };
                if next != sel_idx {
                    this.go(SettingsRoute::Category(SETTINGS_CATEGORIES[next].id), true, window, cx);
                }
                cx.stop_propagation();
            }))
            .flex_1()
            .min_h_0()
            .w_full()
            .track_scroll(&self.nav_scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(4.0))
            .pb(px(8.0))
            .rounded(px(4.0))
            .children(items)
            .into_any_element()
    }
}

/// Y1.5: which categories the narrow top strip shows for a strip `shell_w` wide (the rest go in
/// the "..." menu); the selected one is always shown.
pub fn narrow_strip_categories(shell_w: f32, selected: usize) -> (Vec<usize>, Vec<usize>) {
    let n = SETTINGS_CATEGORIES.len();
    let max_tabs = ((shell_w - 230.0) / 150.0).floor().clamp(1.0, n as f32) as usize;
    let mut shown: Vec<usize> = (0..max_tabs.min(n)).collect();
    if selected >= shown.len()
        && let Some(last) = shown.last_mut()
    {
        *last = selected;
    }
    let overflow = (0..n).filter(|i| !shown.contains(i)).collect();
    (shown, overflow)
}

impl Render for SettingsShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_placeholders(window, cx);
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        // Main nav pane is folded to 48px compact rail when Settings is active.
        let shell_w = (viewport_w - SETTINGS_RAIL_W).max(320.0);
        let top_mode = shell_w < SHELL_TOP_BREAKPOINT;

        let page_body: AnyElement = match self.route {
            SettingsRoute::Category(cat) => self.render_category_page(cat, &t, cx),
            _ => match self.active_group.as_str() {
                "performance" => self.render_performance_page(&t, window, cx),
                "models" => self.models_view.clone().into_any_element(),
                "osIntegrity" => self.os_integrity_view.clone().into_any_element(),
                g => match self.page_views.iter().find(|(id, _)| *id == g) {
                    Some((_, view)) => view.clone().into_any_element(),
                    None => self.render_settings_group(&t, window, cx),
                },
            },
        };
        // Y1.3: the breadcrumb is pinned above the page; the page scrolls under it.
        let active_body = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .pt(px(PAGE_PAD_TOP))
                    .px(px(PAGE_PAD_X))
                    .child(self.render_breadcrumb(cx)),
            )
            .child(div().flex_1().min_w_0().min_h_0().child(page_body))
            .into_any_element();

        let hover_bg = t.subtle_fill_secondary;
        let active_bg = t.subtle_fill_tertiary;
        let back_button = self.render_back_button(&t, cx);

        let layout = if top_mode {
            // Narrow mode (`settings_narrow.png`): 48px top strip with Back, "Settings", the
            // category tabs and "..." overflow; the search button opens the box in place.
            let sel_idx = SETTINGS_CATEGORIES
                .iter()
                .position(|c| c.id == self.route.category().id)
                .unwrap_or(0);
            let (shown, overflow_indices) = narrow_strip_categories(shell_w, sel_idx);
            let n = SETTINGS_CATEGORIES.len();

            let top_tabs: Vec<AnyElement> = shown
                .iter()
                .map(|&idx| {
                    let c = SETTINGS_CATEGORIES[idx];
                    let is_sel = idx == sel_idx;
                    let to = SettingsRoute::Category(c.id);
                    h_flex()
                        .id(("settings-top-tab", idx))
                        .role(gpui::Role::Tab)
                        .aria_selected(is_sel)
                        .aria_label(tr(c.label))
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(n)
                        .bg(crate::motion::clear_of(hover_bg))
                        .relative()
                        .h(px(44.0))
                        .min_w_0()
                        .px(px(12.0))
                        .gap(px(8.0))
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .transitions(crate::motion::brushes)
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(active_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go(to, true, window, cx);
                        }))
                        .child(glyph_icon(c.glyph, 15.0).text_color(t.text_primary))
                        .child(
                            body(tr(c.label))
                                .text_color(t.text_primary)
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .when(is_sel, |tab| {
                            tab.child(
                                div()
                                    .absolute()
                                    .bottom(px(0.0))
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .w(px(20.0))
                                            .h(px(3.0))
                                            .rounded(px(1.5))
                                            .bg(t.accent_fill_default),
                                    ),
                            )
                        })
                        .into_any_element()
                })
                .collect();

            let overflow_overlay = (self.overflow_open && !overflow_indices.is_empty()).then(|| {
                let entries: Vec<MenuFlyoutEntry> = overflow_indices
                    .iter()
                    .map(|&idx| {
                        let c = SETTINGS_CATEGORIES[idx];
                        let to = SettingsRoute::Category(c.id);
                        let weak = cx.entity().downgrade();
                        MenuFlyoutEntry::Item {
                            id: c.id,
                            label: tr(c.label).into(),
                            glyph: c.glyph,
                            accelerator: None,
                            on_click: Rc::new(move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.go(to, true, window, cx);
                                });
                            }),
                        }
                    })
                    .collect();
                div()
                    .id("settings-overflow-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.overflow_open = false;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(48.0))
                            .right(px(12.0))
                            .max_h(px(460.0))
                            .child(render_menu_flyout(entries, None, false, false, &t)),
                    )
            });

            let strip_middle: AnyElement = if self.search_narrow_open {
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(480.0))
                    .child(self.render_search_box(window, &t, cx))
                    .into_any_element()
            } else {
                h_flex()
                    .id("settings-top-tabs")
                    .role(gpui::Role::TabList)
                    .aria_label(tr("Settings categories"))
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .items_center()
                    .children(top_tabs)
                    .when(!overflow_indices.is_empty(), |row| {
                        row.child(
                            FluentButton::new("settings-top-overflow")
                                .accessible_name(tr("More options"))
                                .subtle()
                                .size(px(40.0), px(40.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .content(glyph_icon(MORE, 15.0).text_color(t.text_primary))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overflow_open = !this.overflow_open;
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element()
            };

            div()
                .relative()
                .size_full()
                .child(
                    v_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .child(
                            h_flex()
                                .w_full()
                                .h(px(49.0))
                                .flex_shrink_0()
                                .pl(px(if back_button.is_some() { 4.0 } else { 20.0 }))
                                .pr(px(8.0))
                                .gap(px(4.0))
                                .items_center()
                                .border_b_1()
                                .border_color(t.card_stroke_default)
                                .children(back_button)
                                .child(
                                    subtitle(tr("Settings"))
                                        .text_color(t.text_primary)
                                        .mr(px(8.0))
                                        .whitespace_nowrap(),
                                )
                                .child(strip_middle)
                                .when(!self.search_narrow_open, |row| {
                                    row.child(
                                        FluentButton::new("settings-top-search")
                                            .accessible_name(tr("Find a setting"))
                                            .subtle()
                                            .size(px(40.0), px(40.0))
                                            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                            .content(glyph_icon(SEARCH, 15.0).text_color(t.text_primary))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.focus_search(window, cx);
                                            })),
                                    )
                                }),
                        )
                        .child(div().flex_1().min_w_0().min_h_0().child(active_body)),
                )
                .when_some(overflow_overlay, |d, el| d.child(el))
                .into_any_element()
        } else {
            // Wide mode: 240px left pane (Back + "Settings", "Find a setting", categories) and
            // the page.
            let search_box = self.render_search_box(window, &t, cx);
            let list = self.render_category_list(&t, cx);
            h_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(
                    v_flex()
                        .id("settings-nav-pane")
                        .role(gpui::Role::Navigation)
                        .aria_label(tr("Settings"))
                        .w(px(240.0))
                        .h_full()
                        .flex_shrink_0()
                        .child(
                            h_flex()
                                .w_full()
                                .min_h(px(36.0))
                                .mt(px(6.0))
                                .mb(px(6.0))
                                .pl(px(if back_button.is_some() { 4.0 } else { 16.0 }))
                                .gap(px(4.0))
                                .items_center()
                                .children(back_button)
                                .child(subtitle(tr("Settings")).text_color(t.text_primary)),
                        )
                        .child(div().w_full().px(px(8.0)).pb(px(12.0)).child(search_box))
                        .child(list),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(t.layer_fill_default)
                        .border_l_1()
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .rounded_tl(px(8.0))
                        .overflow_hidden()
                        .child(active_body),
                )
                .into_any_element()
        };

        let search_overlay = self.render_search_flyout(&t, cx);
        let dropdown_overlay = self.render_active_dropdown_overlay(&t, cx);
        let dialog_overlay = self.render_dialog(&t, window, cx).or_else(|| {
            self.bypass.render(
                "settings-bypass-dialog",
                &t,
                window,
                cx,
                cx.listener(|this, _, window, cx| this.confirm_bypass(window, cx)),
                cx.listener(|this, _, window, cx| {
                    this.bypass.close(window, cx);
                    cx.notify();
                }),
            )
        });

        div()
            .id("settings-shell-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                if m.platform {
                    return;
                }
                let search = this.search_input.read(cx);
                let search_text = !search.value().is_empty();
                let search_focused =
                    gpui::Focusable::focus_handle(search, cx).is_focused(window);
                let st = SettingsKeyState {
                    dialog: this.dialog.is_some(),
                    dropdown: this.open_dropdown.is_some(),
                    overflow: this.overflow_open,
                    search_list: this.search_open,
                    search_text,
                    search_focused,
                    can_go_back: !this.back.is_empty(),
                };
                let key = ev.keystroke.key.as_str();
                match settings_key_action(key, m.control, m.alt, m.shift, st) {
                    // Sweep 11: Ctrl+S saves, like the Save button.
                    SettingsKey::Save => this.save_changes(window, cx),
                    SettingsKey::CloseDialog => this.dialog = None,
                    SettingsKey::CloseDropdown => this.open_dropdown = None,
                    SettingsKey::CloseOverflow => this.overflow_open = false,
                    SettingsKey::CloseSearchList => this.search_open = false,
                    SettingsKey::ClearSearch => {
                        this.search_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.search_hits.clear();
                        this.search_open = false;
                    }
                    SettingsKey::Back => this.go_back(window, cx),
                    SettingsKey::FocusSearch => this.focus_search(window, cx),
                    SettingsKey::SearchDown => {
                        this.search_sel = (this.search_sel + 1).min(this.search_hits.len().saturating_sub(1));
                    }
                    SettingsKey::SearchUp => this.search_sel = this.search_sel.saturating_sub(1),
                    SettingsKey::None if key == "escape" && this.search_narrow_open => {
                        this.search_narrow_open = false;
                    }
                    SettingsKey::None => {
                        // Ctrl+S inside a dialog or dropdown does nothing (it never reaches Save).
                        if key == "s" && m.control {
                            cx.stop_propagation();
                        }
                        return;
                    }
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    if this.dialog.is_none() && this.open_dropdown.is_none() {
                        this.go_back(window, cx);
                    }
                }),
            )
            .child(layout)
            .when_some(search_overlay, |d, el| d.child(el))
            .when_some(dropdown_overlay, |d, el| d.child(el))
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}

impl SettingsShellView {
    /// A Path setting's box and working value, from Browse.
    fn set_path_value(
        &mut self,
        key: &'static str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.set_raw_text(key, value.clone());
        if let Some(ent) = self.inputs.get(key) {
            ent.update(cx, |inp, cx| inp.set_value(value, window, cx));
        }
        cx.notify();
    }
}

/// U29: below the Compact nav breakpoint a row is too narrow for text and a long combo side by
/// side.
pub fn stack_controls(viewport_w: f32) -> bool {
    viewport_w < crate::fluent::nav_view::COMPACT_MODE_THRESHOLD
}

#[cfg(test)]
mod y1_tests {
    use super::*;

    #[test]
    fn back_stack_caps_at_32() {
        let mut b = BackStack::default();
        let subs: Vec<&'static str> = SETTINGS_NAV_GROUPS.iter().map(|g| g.id).collect();
        for i in 0..40 {
            b.push(SettingsRoute::Sub(subs[i % subs.len()]), SettingsRoute::Sub(subs[(i + 1) % subs.len()]));
        }
        assert_eq!(BackStack::CAP, b.len());
    }

    #[test]
    fn deep_link_seeds_the_category() {
        let b = BackStack::seeded(SettingsRoute::Setting { sub: "nsfw", key: "privacy.nsfwFilter" });
        assert_eq!(vec![SettingsRoute::Category("privacySecurity")], b.items);
        let b = BackStack::seeded(SettingsRoute::Sub("bench"));
        assert_eq!(vec![SettingsRoute::Category("diagnosticFeedback")], b.items);
        assert!(BackStack::seeded(SettingsRoute::Category("captureSearch")).is_empty());
    }

    #[test]
    fn moving_within_settings_pushes_and_back_pops() {
        let cat = SettingsRoute::Category("captureSearch");
        let sub = SettingsRoute::Sub("replay");
        let key = SettingsRoute::Setting { sub: "redaction", key: "privacy.redactCards" };
        let mut b = BackStack::seeded(cat);
        b.push(cat, sub);
        b.push(sub, key);
        assert_eq!(Some(sub), b.pop());
        assert_eq!(Some(cat), b.pop());
        assert_eq!(None, b.pop());
        // A key route is remembered as its page.
        b.push(key, cat);
        assert_eq!(Some(SettingsRoute::Sub("redaction")), b.pop());
    }

    #[test]
    fn same_route_is_not_pushed() {
        let mut b = BackStack::default();
        b.push(SettingsRoute::Sub("capture"), SettingsRoute::Sub("capture"));
        b.push(
            SettingsRoute::Sub("capture"),
            SettingsRoute::Setting { sub: "capture", key: "capture.monitors" },
        );
        assert!(b.is_empty());
    }

    #[test]
    fn route_params_resolve_to_the_same_route() {
        for r in [
            SettingsRoute::Category("inferencePerformance"),
            SettingsRoute::Sub("osIntegrity"),
            SettingsRoute::Setting { sub: "nsfw", key: "privacy.nsfwFilter" },
        ] {
            assert_eq!(r, resolve_route(Some(&route_param(r).to_ascii_lowercase())));
        }
    }

    #[test]
    fn alt_left_goes_back() {
        let st = SettingsKeyState { can_go_back: true, ..Default::default() };
        assert_eq!(SettingsKey::Back, settings_key_action("left", false, true, false, st));
        let none = SettingsKeyState::default();
        assert_eq!(SettingsKey::None, settings_key_action("left", false, true, false, none));
        let dialog = SettingsKeyState { dialog: true, ..st };
        assert_eq!(SettingsKey::None, settings_key_action("left", false, true, false, dialog));
        let dropdown = SettingsKeyState { dropdown: true, ..st };
        assert_eq!(SettingsKey::None, settings_key_action("left", false, true, false, dropdown));
        assert_eq!(SettingsKey::None, settings_key_action("left", false, false, false, st));
    }

    #[test]
    fn escape_closes_search_before_dialogs() {
        // Innermost first: a dialog, then a dropdown, then the search list, then the search text.
        let all = SettingsKeyState {
            dialog: true,
            dropdown: true,
            overflow: false,
            search_list: true,
            search_text: true,
            search_focused: true,
            can_go_back: true,
        };
        assert_eq!(SettingsKey::CloseDialog, settings_key_action("escape", false, false, false, all));
        let no_dialog = SettingsKeyState { dialog: false, ..all };
        assert_eq!(SettingsKey::CloseDropdown, settings_key_action("escape", false, false, false, no_dialog));
        let list = SettingsKeyState { dropdown: false, ..no_dialog };
        assert_eq!(SettingsKey::CloseSearchList, settings_key_action("escape", false, false, false, list));
        let text = SettingsKeyState { search_list: false, ..list };
        assert_eq!(SettingsKey::ClearSearch, settings_key_action("escape", false, false, false, text));
        assert_eq!(SettingsKey::SearchDown, settings_key_action("down", false, false, false, list));
        assert_eq!(SettingsKey::FocusSearch, settings_key_action("f", true, false, false, text));
        assert_eq!(SettingsKey::FocusSearch, settings_key_action("e", true, false, false, text));
        assert_eq!(SettingsKey::Save, settings_key_action("s", true, false, false, text));
        assert_eq!(SettingsKey::None, settings_key_action("s", true, false, false, all));
    }

    #[test]
    fn lite_sub_card_shows_not_in_lite() {
        // The card note on a category page is the edition banner's head (Y1.4).
        let mut s = crate::mock::Settings::default();
        s.inference.edition = "lite".to_string();
        let note = crate::views::edition::group_banner("replay", &s).map(|(_, head, _)| head);
        assert_eq!(Some(tr("Not in BetterRecall Lite").to_string()), note);
        assert!(crate::views::edition::group_banner("privacy", &s).is_none());
        assert!(subs_for("captureSearch").iter().any(|c| c.id == "replay"));
    }

    #[test]
    fn narrow_strip_lists_categories() {
        let n = SETTINGS_CATEGORIES.len();
        let (shown, overflow) = narrow_strip_categories(1200.0, 0);
        assert_eq!((0..n).collect::<Vec<_>>(), shown);
        assert!(overflow.is_empty());
        let (shown, overflow) = narrow_strip_categories(400.0, n - 1);
        assert!(shown.contains(&(n - 1)), "the selected category is always shown");
        assert_eq!(n, shown.len() + overflow.len());
        let (shown, _) = narrow_strip_categories(320.0, 0);
        assert_eq!(vec![0], shown);
    }
}

#[cfg(test)]
mod u29_tests {
    #[test]
    fn rows_stack_below_the_compact_breakpoint() {
        assert!(super::stack_controls(500.0));
        assert!(super::stack_controls(640.0));
        assert!(!super::stack_controls(641.0));
        assert!(!super::stack_controls(1200.0));
    }
}

/// V20: title and description of a card with actions (benchmark, password, recovery code, API
/// key), spaced like `render_setting_card` (2 px), so every settings row has the same rhythm.
fn action_card_header(title_text: &'static str, description: &'static str, t: &FluentTheme) -> Div {
    v_flex()
        .gap(px(2.0))
        .child(body(tr(title_text)).text_color(t.text_primary))
        .child(caption(tr(description)).text_color(t.text_secondary))
}

/// UI-level entry for Settings > Capture & Search > Text recognition > Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OcrEngineChoice {
    BetterRecall,
    PaddleOcr,
    Windows,
}

impl OcrEngineChoice {
    const ALL: [Self; 3] = [Self::BetterRecall, Self::PaddleOcr, Self::Windows];

    const fn value(self) -> &'static str {
        match self {
            Self::BetterRecall => "onnx",
            Self::PaddleOcr => "paddleocr",
            Self::Windows => "windows",
        }
    }

    fn from_value(v: &str) -> Option<Self> {
        match v {
            "onnx" => Some(Self::BetterRecall),
            "paddleocr" => Some(Self::PaddleOcr),
            "windows" => Some(Self::Windows),
            _ => None,
        }
    }

    fn from_settings(s: &crate::mock::Settings) -> Self {
        if s.ocr.engine.eq_ignore_ascii_case("windows") {
            Self::Windows
        } else if s.ocr.model == "original" {
            Self::PaddleOcr
        } else {
            Self::BetterRecall
        }
    }

    fn label(self, s: &crate::mock::Settings) -> &'static str {
        match self {
            Self::BetterRecall => betterrecall_ocr_label(s),
            Self::PaddleOcr => tr("PaddleOCR"),
            Self::Windows => tr("Windows"),
        }
    }
}

fn betterrecall_ocr_label(s: &crate::mock::Settings) -> &'static str {
    let lite = crate::views::edition::edition(s) == br_contracts::edition::Edition::Lite;
    let effective = if s.ocr.model == "original" {
        "auto"
    } else {
        s.ocr.model.as_str()
    };
    crate::views::models_page::ocr_model_name(br_contracts::ocr_models::OcrModel::resolve(
        effective, lite,
    ))
}

fn ocr_engine_shown_label(s: &crate::mock::Settings) -> &'static str {
    OcrEngineChoice::from_settings(s).label(s)
}

/// Pure mapping from a picked Engine dropdown entry to `(ocr.engine, optional ocr.model)`.
/// `None` keeps the user's current `ocr.model`.
fn map_ocr_engine_pick(
    pick: OcrEngineChoice,
    current_model: &str,
) -> (&'static str, Option<&'static str>) {
    match pick {
        OcrEngineChoice::PaddleOcr => ("onnx", Some("original")),
        OcrEngineChoice::BetterRecall => {
            if current_model == "original" {
                ("onnx", Some("auto"))
            } else {
                ("onnx", None)
            }
        }
        OcrEngineChoice::Windows => ("windows", None),
    }
}

fn download_target_after_save(
    original: &crate::mock::Settings,
    working: &crate::mock::Settings,
) -> Option<&'static str> {
    if ocr_download_needed_after_save(original, working) {
        return Some("ocr");
    }
    let changed = original.audio.whisper_model != working.audio.whisper_model
        || original.privacy.nsfw_precision != working.privacy.nsfw_precision
        || original.privacy.nsfw_level != working.privacy.nsfw_level
        || original.inference.embedding_model != working.inference.embedding_model
        || original.inference.runtime != working.inference.runtime;
    changed.then_some("needed")
}

fn ocr_download_needed_after_save(
    original: &crate::mock::Settings,
    working: &crate::mock::Settings,
) -> bool {
    working.ocr.engine.eq_ignore_ascii_case("onnx")
        && (original.ocr.model != working.ocr.model
            || (working.ocr.model == "original"
                && !original.ocr.engine.eq_ignore_ascii_case("onnx")))
}

/// A choice's label as shown. Language names stay in their own language; only "Same as
/// Windows" is translated.
fn choice_label(key: &str, c: &crate::views::settings_schema::SettingChoice) -> &'static str {
    if key == "ui.language" && c.value != "auto" {
        c.label
    } else {
        tr(c.label)
    }
}

/// V13: a Save refused because the store is locked (kind or wire text).
fn is_store_locked(err: &crate::mock::AgentError) -> bool {
    err.kind == crate::mock::AgentErrorKind::Locked || err.message == AgentErrors::STORE_LOCKED
}

/// U15: a choice the dropdown offers; Windows Hello only where it works or while it is the value.
/// Recheck W9: without Hello it is never offered, not even while it is the stored value (the
/// method goes back to Hello when the password is removed); the box then shows Password.
fn choice_offered(key: &str, value: &str, current: &str, ctx: &OfferCtx<'_>) -> bool {
    match key {
        "inference.cpuThreads" => cpu_threads_offered(value, current, logical_processors()),
        "privacy.nsfwLevel" => {
            crate::views::engine_choice::nsfw_level_offered(value, current, ctx.head_available)
        }
        "inference.runtime" => {
            crate::views::engine_choice::runtime_offered(value, current, ctx.runtime_pairs)
        }
        _ => !(key == "security.unlockMethod" && value == "hello" && !ctx.hello_available),
    }
}

struct OfferCtx<'a> {
    hello_available: bool,
    head_available: bool,
    runtime_pairs: Option<&'a [String]>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BenchHints {
    runtime_pairs: Option<Vec<String>>,
    recommended: Vec<(String, String)>,
}

fn bench_hints(r: &crate::mock::BenchReport) -> BenchHints {
    BenchHints {
        runtime_pairs: r
            .inference
            .as_ref()
            .map(|i| crate::views::engine_choice::runtime_pairs(&i.devices)),
        recommended: r
            .recommendations
            .iter()
            .map(|x| (x.key.clone(), crate::views::engine_choice::recommended_value(&x.value)))
            .collect(),
    }
}

impl SettingsShellView {
    fn offer_ctx(&self) -> OfferCtx<'_> {
        let s = &self.editor.working;
        OfferCtx {
            hello_available: self.pw_status.hello_available,
            head_available: crate::views::engine_choice::embedding_head_available(
                s.inference.edition.eq_ignore_ascii_case("lite"),
                &s.inference.embedding_model,
            ) && self.agent.status().nsfw_engine.and_then(|e| e.head).unwrap_or(true),
            runtime_pairs: self.bench_hints.runtime_pairs.as_deref(),
        }
    }

    fn shown_label(&self, key: &str, c: &crate::views::settings_schema::SettingChoice) -> String {
        let recommended = self.bench_hints.recommended.iter().any(|(k, v)| {
            k == key
                && (v == c.value
                    || (key == "inference.runtime"
                        && crate::views::engine_choice::split_runtime_pair(c.value).0 == *v))
        });
        crate::views::engine_choice::recommended_suffix(choice_label(key, c), recommended)
    }
}

/// 0.4.5: CPU thread counts up to this PC's logical processors, plus Auto and the stored value.
fn cpu_threads_offered(value: &str, current: &str, logical: usize) -> bool {
    value == current || value.parse::<usize>().is_ok_and(|n| n <= logical)
}

fn logical_processors() -> usize {
    static LOGICAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LOGICAL.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// The value the box shows: on a PC without Hello the unlock method reads Password (the only
/// method there), whatever the stored default is.
fn shown_choice(key: &str, current: &str, hello_available: bool) -> String {
    if key == "security.unlockMethod" && current == "hello" && !hello_available {
        "password".to_string()
    } else {
        current.to_string()
    }
}

/// U18: the unlock-method warning drops "Set the password below" once a password is set.
/// U17: on a PC without Windows Hello a password is the only method, so no comparison with Hello;
/// only the "set it first" hint is left while no password exists.
fn setting_warning(
    key: &str,
    warning: Option<&'static str>,
    password_set: bool,
    hello_available: bool,
) -> Option<&'static str> {
    if key != "security.unlockMethod" {
        return warning;
    }
    match (hello_available, password_set) {
        (true, true) => Some("A password is less secure than Windows Hello."),
        (true, false) => warning,
        (false, true) => None,
        (false, false) => Some("Set the password below before choosing it."),
    }
}

/// U17: the unlock-method description names Windows Hello only where Hello works.
fn setting_description(
    key: &str,
    description: Option<&'static str>,
    hello_available: bool,
) -> Option<&'static str> {
    if key == "security.unlockMethod" && !hello_available {
        return Some("How you open your history.");
    }
    description
}

/// Unlock password card state line (U17: no Hello wording where Hello is missing).
fn password_state_text(is_set: bool, hello_available: bool) -> &'static str {
    match (is_set, hello_available) {
        (true, true) => "A password is set.",
        (true, false) => "A password is set. The unlock screen asks for it.",
        (false, true) => "No password is set.",
        (false, false) => "No password is set. Set one to lock your history.",
    }
}

/// Remove password dialog text (V2: where Hello is missing, say what unlocking needs afterwards).
fn remove_password_text(hello_available: bool) -> &'static str {
    if hello_available {
        "Enter the current password to remove it."
    } else {
        "Enter the current password to remove it. The unlock screen then asks you to set a new password before it opens your history."
    }
}

/// V2: remove the unlock password. With Windows Hello the agent refuses while the unlock method is
/// Password, and the user switches to Hello first. Without Hello, Password is the only method the
/// dropdown offers, so that refusal is a dead end: switch `security.unlockMethod` to `hello` (the
/// "no unlock method" state, where the lock screen asks for a new password), clear, and put
/// Password back if the clear still fails. Returns the fresh settings when the method changed.
fn remove_password(
    agent: &dyn AgentApi,
    current: &str,
    hello_available: bool,
) -> Result<Option<crate::mock::Settings>, crate::mock::AgentError> {
    let err = match agent.password_clear(current) {
        Ok(()) => return Ok(None),
        Err(e) => e,
    };
    if hello_available
        || !crate::views::bypass::error_is_one_of(&err.message, &[AgentErrors::PASSWORD_IN_USE])
    {
        return Err(err);
    }
    agent.set_string_setting("security.unlockMethod", "hello".to_string())?;
    match agent.password_clear(current) {
        Ok(()) => Ok(Some(agent.settings())),
        Err(e) => {
            let _ = agent.set_string_setting("security.unlockMethod", "password".to_string());
            Err(e)
        }
    }
}

/// Change/Set password dialog text (U17: the Hello way out only where Hello works).
fn password_dialog_text(hello_available: bool) -> &'static str {
    if hello_available {
        "6 to 256 characters. BetterRecall cannot recover a forgotten password; switch back to Windows Hello if you lose it."
    } else {
        "6 to 256 characters. BetterRecall cannot recover a forgotten password; keep it somewhere safe."
    }
}

#[cfg(test)]
mod password_text_tests {
    use super::password_dialog_text;

    #[test]
    fn cpu_thread_counts_stop_at_the_logical_processors() {
        use super::cpu_threads_offered;
        assert!(cpu_threads_offered("0", "0", 8));
        assert!(cpu_threads_offered("8", "0", 8));
        assert!(!cpu_threads_offered("9", "0", 8));
        // A stored count above this PC's processors stays visible.
        assert!(cpu_threads_offered("12", "12", 8));
    }

    #[test]
    fn hello_choice_and_password_warning_follow_the_pc() {
        use super::{OfferCtx, choice_offered, setting_warning};
        let ctx = |hello_available| OfferCtx { hello_available, head_available: true, runtime_pairs: None };
        assert!(!choice_offered("security.unlockMethod", "hello", "password", &ctx(false)));
        assert!(!choice_offered("security.unlockMethod", "hello", "hello", &ctx(false)));
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", false), "password");
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", true), "hello");
        assert!(choice_offered("security.unlockMethod", "hello", "password", &ctx(true)));
        assert!(choice_offered("security.unlockMethod", "password", "hello", &ctx(false)));
        let no_head = OfferCtx { hello_available: true, head_available: false, runtime_pairs: None };
        assert!(!choice_offered("privacy.nsfwLevel", "fast", "balanced", &no_head));
        assert!(choice_offered("privacy.nsfwLevel", "balanced", "strongest", &no_head));
        let pairs = vec!["ort:cpu".to_string()];
        let rt = OfferCtx { hello_available: true, head_available: true, runtime_pairs: Some(&pairs) };
        assert!(choice_offered("inference.runtime", "ort:cpu", "auto", &rt));
        assert!(!choice_offered("inference.runtime", "openvino:npu", "auto", &rt));

        let w = Some("A password is less secure than Windows Hello. Set the password below before choosing it.");
        assert_eq!(setting_warning("security.unlockMethod", w, false, true), w);
        assert!(
            !setting_warning("security.unlockMethod", w, true, true)
                .unwrap()
                .contains("Set the password")
        );
        assert_eq!(setting_warning("x", None, true, true), None);
    }

    #[test]
    fn no_hello_wording_on_a_pc_without_hello_u17() {
        use super::{
            password_state_text, remove_password_text, setting_description, setting_warning,
        };
        let w = Some(
            "A password is less secure than Windows Hello. Set the password below before choosing it.",
        );
        for set in [true, false] {
            let warn = setting_warning("security.unlockMethod", w, set, false);
            assert!(!warn.unwrap_or("").contains("Hello"), "{warn:?}");
            assert!(!password_state_text(set, false).contains("Hello"));
        }
        assert_eq!(
            setting_warning("security.unlockMethod", w, true, false),
            None
        );
        let d = setting_description("security.unlockMethod", Some("x Windows Hello"), false);
        assert!(!d.unwrap().contains("Hello"));
        assert!(!remove_password_text(false).contains("Hello"));
    }

    #[test]
    fn remove_password_without_hello_is_not_a_dead_end_v2() {
        use super::remove_password;
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let agent = MockAgent::new(MockOptions {
            password_unlock: true,
            ..Default::default()
        });
        assert!(!agent.password_status().hello_available);
        agent
            .set_string_setting("security.unlockMethod", "password".into())
            .unwrap();
        // Wrong password: refused, and the method stays Password.
        assert!(remove_password(&agent, "", false).is_err());
        assert_eq!(agent.settings().security.unlock_method, "password");
        assert!(agent.password_status().set);
        // Right password: removed, method moved off Password.
        let fresh = remove_password(&agent, "secret1", false).unwrap();
        assert!(!agent.password_status().set);
        assert_eq!(fresh.unwrap().security.unlock_method, "hello");
    }

    #[test]
    fn locked_save_offers_unlock_v13() {
        use super::is_store_locked;
        use crate::mock::{AgentError, AgentErrors};
        assert!(is_store_locked(&AgentError::locked()));
        assert!(is_store_locked(&AgentError::server(AgentErrors::STORE_LOCKED)));
        assert!(!is_store_locked(&AgentError::server("Invalid capture.intervalMs.")));
    }

    #[test]
    fn group_ids_match_in_any_case() {
        use crate::views::settings_schema::{SettingsRoute, resolve_route};
        assert_eq!(resolve_route(Some("osintegrity")), SettingsRoute::Sub("osIntegrity"));
        assert_eq!(resolve_route(Some("STORAGE")), SettingsRoute::Sub("storage"));
        assert_eq!(resolve_route(Some("retention")), SettingsRoute::Sub("storage"));
        assert_eq!(resolve_route(Some("nope")), SettingsRoute::Category("appearanceBehavior"));
    }

    #[test]
    fn no_hello_way_out_without_hello() {
        assert!(password_dialog_text(true).contains("Windows Hello"));
        assert!(!password_dialog_text(false).contains("Windows Hello"));
    }

    #[test]
    fn ocr_engine_shown_label_follows_engine_model_and_edition() {
        use super::{OcrEngineChoice, ocr_engine_shown_label};
        use crate::mock::Settings;

        let mut s = Settings::default();
        s.ocr.engine = "windows".to_string();
        s.ocr.model = "auto".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "Windows");

        s.ocr.engine = "onnx".to_string();
        s.inference.edition = "full".to_string();
        s.ocr.model = "auto".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR");

        s.inference.edition = "lite".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR Lite");

        s.inference.edition = "full".to_string();
        s.ocr.model = "medium".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR");

        s.ocr.model = "lite".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR Lite");

        s.ocr.model = "original".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "PaddleOCR");
        // BetterRecall dropdown entry still resolves for the current edition while on PaddleOCR.
        assert_eq!(OcrEngineChoice::BetterRecall.label(&s), "BetterRecall OCR");
        s.inference.edition = "lite".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "PaddleOCR");
        assert_eq!(OcrEngineChoice::BetterRecall.label(&s), "BetterRecall OCR Lite");
    }

    #[test]
    fn ocr_engine_pick_maps_to_engine_and_optional_model() {
        use super::{OcrEngineChoice, map_ocr_engine_pick};

        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::PaddleOcr, "auto"),
            ("onnx", Some("original"))
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::PaddleOcr, "medium"),
            ("onnx", Some("original"))
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, "original"),
            ("onnx", Some("auto"))
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, "medium"),
            ("onnx", None)
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, "lite"),
            ("onnx", None)
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, "auto"),
            ("onnx", None)
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::Windows, "original"),
            ("windows", None)
        );
        assert_eq!(
            map_ocr_engine_pick(OcrEngineChoice::Windows, "medium"),
            ("windows", None)
        );
    }

    #[test]
    fn ocr_engine_editor_and_mock_agent_apply_both_keys_and_download() {
        use super::{OcrEngineChoice, map_ocr_engine_pick, ocr_download_needed_after_save};
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        use crate::views::settings_schema::SettingsEditor;

        let agent = MockAgent::new(MockOptions::default());
        let mut ed = SettingsEditor::new(agent.settings());
        ed.original.ocr.engine = "onnx".to_string();
        ed.original.ocr.model = "auto".to_string();
        ed.working = ed.original.clone();

        // Pick PaddleOCR: marks ocr.engine dirty even though only ocr.model changed.
        let (eng, model) = map_ocr_engine_pick(OcrEngineChoice::PaddleOcr, &ed.working.ocr.model);
        ed.set_ocr_engine(eng, model);
        assert_eq!(ed.changed_keys(), vec!["ocr.engine"]);
        assert_eq!(ed.working.ocr.engine, "onnx");
        assert_eq!(ed.working.ocr.model, "original");
        assert!(ocr_download_needed_after_save(&ed.original, &ed.working));

        // Refresh preserves pending ocr.model edit.
        let pending = ed.refresh(agent.settings());
        assert_eq!(pending, vec!["ocr.engine"]);
        assert_eq!(ed.working.ocr.model, "original");

        // Save applies both keys in one update and download marks ocr complete.
        let saved = agent.apply_settings(ed.working.clone()).unwrap();
        assert_eq!(saved.ocr.engine, "onnx");
        assert_eq!(saved.ocr.model, "original");
        let list = agent.models_download("ocr").unwrap();
        let ocr = list.components.iter().find(|c| c.id == "ocr").unwrap();
        assert_eq!(ocr.state, "complete");
        assert_eq!(ocr.title, "BetterRecall OCR");

        // Switch from PaddleOCR to BetterRecall OCR -> sets auto and needs download.
        ed.load(saved);
        let (eng, model) =
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, &ed.working.ocr.model);
        ed.set_ocr_engine(eng, model);
        assert_eq!(ed.working.ocr.engine, "onnx");
        assert_eq!(ed.working.ocr.model, "auto");
        assert!(ocr_download_needed_after_save(&ed.original, &ed.working));

        // Switch from Windows + medium to BetterRecall OCR -> keeps medium, no download trigger.
        ed.original.ocr.engine = "windows".to_string();
        ed.original.ocr.model = "medium".to_string();
        ed.working = ed.original.clone();
        let (eng, model) =
            map_ocr_engine_pick(OcrEngineChoice::BetterRecall, &ed.working.ocr.model);
        ed.set_ocr_engine(eng, model);
        assert_eq!(ed.working.ocr.engine, "onnx");
        assert_eq!(ed.working.ocr.model, "medium");
        assert!(!ocr_download_needed_after_save(&ed.original, &ed.working));
        assert_eq!(None, super::download_target_after_save(&ed.original, &ed.working));
        ed.working.audio.whisper_model = "small".to_string();
        assert_eq!(Some("needed"), super::download_target_after_save(&ed.original, &ed.working));
        ed.working = ed.original.clone();
        ed.working.inference.embedding_model = "siglip2".to_string();
        assert!(crate::views::engine_choice::switch_needs_reembed(
            &ed.original.inference.embedding_model,
            &ed.working.inference.embedding_model
        ));
        assert_eq!(Some("needed"), super::download_target_after_save(&ed.original, &ed.working));
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions::default());
        let est = agent.embedding_switch_estimate("siglip2").unwrap().unwrap();
        assert!(est.captures > 0);
        let mut next = agent.settings();
        next.inference.embedding_model = "siglip2".to_string();
        next.inference.runtime = "ort".to_string();
        next.inference.device = "cpu".to_string();
        next.privacy.nsfw_level = "balanced".to_string();
        assert!(agent.apply_settings(next.clone()).is_err());
        agent.confirm_presence(None).unwrap();
        let saved = agent.apply_settings(next).unwrap();
        assert_eq!("siglip2", saved.inference.embedding_model);
        assert_eq!("ort", saved.inference.runtime);
        assert_eq!("balanced", saved.privacy.nsfw_level);
    }

    #[test]
    fn save_retries_after_confirm_presence_and_cancel_keeps_dirty() {
        use crate::mock::{AgentApi, AgentErrors, MockAgent, MockOptions};
        use crate::views::presence::run_with_presence_retry;
        use crate::views::settings_schema::SettingsEditor;
        let agent = MockAgent::new(MockOptions::default());
        let mut ed = SettingsEditor::new(agent.settings());
        ed.working.security.exclude_own_windows = false;
        assert!(!ed.changed_keys().is_empty());

        // Cancel path: confirm fails -> returns Err(cancelled=true) and editor stays dirty.
        let cancel_res = run_with_presence_retry(
            || agent.apply_settings(ed.working.clone()),
            || Err(crate::mock::AgentError::server(AgentErrors::UNLOCK_CANCELLED)),
        );
        assert!(matches!(cancel_res, Err((_, true))));
        assert!(!ed.changed_keys().is_empty());
        assert!(agent.settings().security.exclude_own_windows);

        // Retry path: confirm_presence succeeds -> apply_settings retried once and succeeds.
        let saved = run_with_presence_retry(
            || agent.apply_settings(ed.working.clone()),
            || agent.confirm_presence(None),
        )
        .unwrap();
        assert!(!saved.security.exclude_own_windows);
        ed.load(saved);
        assert!(ed.changed_keys().is_empty());
    }
}
