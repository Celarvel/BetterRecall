// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `SettingsShellPage` + `SettingsPage` + `EditorControls` + `SecretCards` port:
//! - Inner NavigationView (240px left group rail at width >= 860px; 48px top tab strip +
//!   overflow "..." menu below 860px, matching `settings_narrow.png`).

mod ai_cards;
mod cards;
mod dialogs;
mod hardware;
mod outside;
mod pages;
mod saving;
mod search;
mod warnings;
pub use warnings::*;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui::{
    AnimationExt as _, AnyElement, AnyView, App, AppContext as _, Bounds, Context, Div, ElementId, Entity,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use br_core::Zeroizing;
use crate::fluent::controls::{
    FluentButton, FluentDropdownButton, FluentHyperlinkButton, FluentInfoBar, FluentToggleSwitch,
    InfoBarSeverity, MenuFlyoutEntry, fluent_card, keyboard_target, render_content_dialog, render_content_dialog_scroll, render_content_dialog_async, render_dropdown_popup,
    render_fluent_number_box, render_fluent_text_box, render_menu_flyout,
};
use crate::fluent::breadcrumb::FluentBreadcrumb;
use crate::fluent::controls::FluentSettingsCard;
use crate::fluent::controls::DropdownNav;
use crate::meaning::{FEEDBACK_PAGE, feedback_line, MAX_NEAR, MeaningBox, Target, search_icon};
use crate::short_search::{self, SHOWN, ShortHint};
use crate::fluent::icons::{BACK, DOCUMENT, MORE, OPEN_IN_NEW, SEARCH, glyph_icon};
use crate::fluent::page::{PAGE_PAD_BOTTOM, PAGE_PAD_TOP, PAGE_PAD_X, row_width};
use crate::fluent::tokens::{FillStyle, FluentTheme, ThemeVariant};
use crate::fluent::typography::{body, body_strong, caption, subtitle};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, AgentErrors, AiStatus, GateCallerAnswer, GateCallersReply, LocalApiState,
    PasswordStatus, format_int_commas, format_relative_time, friendly_error_text,
    gate_caller_key_label, gate_outside_result_label, provider_display_name,
};
use crate::views::shell::{gate_caller_answer_label, gate_caller_answers, gate_caller_banner_text};
use crate::theme;
use crate::views::gate_page::GateView;
use crate::views::models_page::ModelsView;
use crate::views::presence::{
    DialogEpoch, DialogTicket, HelloPresenceOutcome, PRESENCE_CANCEL_TEXT, PRESENCE_QUESTION_TEXT, PresenceCall,
    PresencePrompt, PresenceStart, classify_hello_presence, decide_presence_start, render_presence_password_dialog,
};
use crate::views::settings_schema::{
    SETTINGS_CATEGORIES, SETTINGS_NAV_GROUPS, SearchHit, SettingDescriptor, SettingKind,
    SettingsEditor, SettingsRoute, SubTarget, adapter_choices, has_amd_gpu, pc_gpus, category_label, descriptors_in_group,
    find_descriptor, format_num, format_setting_for_input, get_bool, get_double, get_int,
    dev_mode_locks, get_string, get_string_list, group_label, shown_bool, state_text, resolve_route, sub_category,
    subs_for,
};
use crate::views::backup_page::BackupView;
use crate::views::os_integrity_page::OsIntegrityView;
use crate::views::update_page::SettingsChangedCallback;

pub type SettingsNavigateCb = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;

const SHELL_TOP_BREAKPOINT: f32 = 860.0;

const COMBO_POPUP_GAP: f32 = 4.0;

const FOOTER_PIN_SLACK: f32 = 64.0;

const HIGHLIGHT_FOR: std::time::Duration = std::time::Duration::from_millis(1200);

const SETTINGS_RAIL_W: f32 = 49.0;
const SETTINGS_SUBNAV_W: f32 = 241.0;

thread_local! {
    static NAV_INSET: std::cell::Cell<f32> = const { std::cell::Cell::new(SETTINGS_RAIL_W) };
}

pub fn set_nav_inset(open_pane_w: Option<f32>) {
    NAV_INSET.with(|c| c.set(open_pane_w.map_or(SETTINGS_RAIL_W, |w| w + 1.0)));
}

pub(crate) fn nav_inset() -> f32 {
    NAV_INSET.with(|c| c.get())
}

pub fn settings_fits_open_nav(viewport_w: f32) -> bool {
    viewport_w - crate::fluent::nav_view::OPEN_PANE_LENGTH - 1.0 >= SHELL_TOP_BREAKPOINT
}

pub fn settings_page_width(viewport_w: f32) -> f32 {
    let shell_w = (viewport_w - nav_inset()).max(320.0);
    if shell_w < SHELL_TOP_BREAKPOINT {
        shell_w
    } else {
        shell_w - SETTINGS_SUBNAV_W
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackStack {
    items: Vec<SettingsRoute>,
}

impl BackStack {
    pub const CAP: usize = 32;

    pub fn seeded(to: SettingsRoute) -> Self {
        let mut s = Self::default();
        if to.sub().is_some() && to.category().only_page().is_none() {
            s.items.push(SettingsRoute::Category(to.category().id));
        }
        s
    }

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
}

pub fn route_param(route: SettingsRoute) -> String {
    match route {
        SettingsRoute::Category(c) => c.to_string(),
        SettingsRoute::Sub(s) => s.to_string(),
        SettingsRoute::Setting { key, .. } => key.to_string(),
    }
}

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

fn input_of(input: &Entity<InputState>, cx: &App) -> FocusHandle {
    gpui::Focusable::focus_handle(input.read(cx), cx)
}

fn key_id(prefix: &'static str, key: &'static str) -> ElementId {
    ElementId::NamedChild(Arc::new(ElementId::Name(prefix.into())), key.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterModel {
    Unknown,
    Ready,
    Fetch,
}

#[derive(Debug, Clone)]
enum SettingsDialog {
    ConfirmSwitch(TurnOnWarning),
    ConfirmCloudProvider { provider: String },
    ConfirmCloudModel { model: String, save: bool },
    ConfirmGateEnable,
    ConfirmShotsEnable,
    ConfirmShotsNoConfirm,
    ConfirmHttpEnable,
    ConfirmWebhooksEnable,
    ConfirmHomeAssistantEnable,
    ConfirmLocalApiEnable,
    LocalApiTokenReplace,
    LocalApiTokenShow { token: String },
    ConfirmReembed { family: String, captures: Option<i64>, eta_s: Option<i64> },
    ConfirmFilterModel { bytes: i64 },
    PasswordSet { is_change: bool, error: Option<String> },
    PasswordRemove { error: Option<String> },
    PassphrasePrompt { error: Option<String> },
    PresencePrompt { error: Option<String> },
    PassphraseRescue { for_save: bool, error: Option<String> },
    RecoveryShow { code: String },
    RecoveryRemove { error: Option<String> },
    RecoveryReplace,
}

const DONE_BEFORE_CLOSE_TEXT: &str = "The change had already been made when the dialog closed.";

const RECOVERY_QUESTION_TEXT: &str = "Changing the recovery code needs your unlock password.";
const RECOVERY_CANCEL_TEXT: &str = "Recovery code not changed: you need to confirm it is you.";
const RECOVERY_LOST_TEXT: &str = "BetterRecall locked before you saved the recovery code. Create a new one.";

pub const LOCAL_AI_ENABLE_TEXT: &str = "Local AI sends your questions and, if you allow it, capture images to an AI server on this PC. BetterRecall itself sends nothing off this PC, but its no-network guarantee stays on only for a model that it has checked and that runs on this PC. Use Check connection in Settings.\n\n\
     - The server is a separate program. Its own network use is outside BetterRecall's promise.\n\
     - A server on localhost is not always local: Ollama's cloud models and proxies such as LiteLLM listen on localhost and forward what you send to the internet. Ollama on port 11434 is the default here.\n\
     - The same redaction, previews, approvals and audit entries apply as for cloud providers.";

pub const MCP_WARNING: &str = "Turning this on lets the connected AI assistant search your history. If the assistant uses a cloud model, it sends the results it reads to its provider. BetterRecall itself does not send them anywhere, but it cannot see what the assistant does with them, so the no-network guarantee is off while this is on.";

pub const IPC_WARNING: &str = "Turning this on lets any program running as you ask BetterRecall about everything you have seen. BetterRecall asks you before a program reads your history for the first time. Malware running as you could then ask questions instead of only stealing an encrypted file. BetterRecall cannot see what a program does with what it reads, so the no-network guarantee is off while this is on. Keep it off unless you need it, and check the audit log.";

pub const HTTP_ENABLE_TEXT: &str = "Recall Gate rules will be able to send data to the hosts under \"Websites rules can call\": devices on your home network or servers on the internet.\n\n\
     - BetterRecall's no-network guarantee ends while this is on and a host is allowed.\n\
     - Whatever a rule puts in a request leaves this PC. Internet hosts need https; plain http is only allowed on your home network.\n\
     - Turn this off to stop all such requests at once.";

const HOME_ASSISTANT_SECRET: &str = "home_assistant";

pub const WEBHOOKS_ENABLE_TEXT: &str = "Recall Gate rules will be able to send webhooks: JSON messages to this PC or to the hosts under \"Websites rules can call\".\n\n\
     - BetterRecall's no-network guarantee ends while this is on and a host is allowed.\n\
     - A webhook carries the event name, the time and what the rule puts in it. Screen text, transcripts and images only leave if a rule sends them on purpose.\n\
     - Webhook secrets are kept encrypted by Windows for your account, never in rules or exports.\n\
     - Turn this off to stop all webhooks at once.";

pub const HOME_ASSISTANT_ENABLE_TEXT: &str = "Recall Gate rules will be able to call services on your Home Assistant, such as turning lights or devices on and off.\n\n\
     - BetterRecall's no-network guarantee ends while this is on and an address is set.\n\
     - The long-lived access token gives full control of your Home Assistant. It is kept encrypted by Windows for your account, never in rules or exports.\n\
     - Internet addresses need https; plain http is only allowed on your home network.\n\
     - Turn this off to stop all Home Assistant calls at once.";

pub const LOCAL_API_ENABLE_TEXT: &str = "Scripts and tools on this PC will be able to call BetterRecall over HTTP on 127.0.0.1, with an API token.\n\n\
     - Any program on this PC that has the token can check status, search your history and use Recall Gate like other outside programs (allowed programs and rules with outside = true only).\n\
     - BetterRecall asks you before a program reads your history for the first time.\n\
     - The server listens on 127.0.0.1 only and refuses web pages. BetterRecall cannot see what a program does with what it reads, so the no-network guarantee is off while this is on.\n\
     - The token is shown once when you create it. Only a hash of it is kept, encrypted by Windows for your account.\n\
     - Turn this off to close every connection at once.";

pub const GATE_ENABLE_TEXT: &str = "Recall Gate runs your rules on their own: it can run PowerShell scripts and programs, write files, call web addresses and, if you allow it, send screenshots out.\n\n\
     - BetterRecall's no-network guarantee ends while rules can reach other hosts, save to a network folder, or run programs or scripts.\n\
     - A PowerShell script or program that a rule runs can use the internet too. BetterRecall cannot see that.\n\
     - BetterRecall can no longer guarantee your security once rules run programs or scripts, or other programs can trigger rules. Protection is on by default but cannot catch everything.\n\
     - Only add rules you understand. Turn Recall Gate off to stop all rules at once.";

pub const SHOTS_OUT_ENABLE_TEXT: &str = "Recall Gate rules will be able to take screenshots and send them to a file, a local or allowed host, a pipe, or the program that ran the rule.\n\n\
     - Excluded apps, private windows and explicit images are never sent; your redaction settings decide what is hidden, and a frame that cannot be checked is refused.\n\
     - By default BetterRecall shows the exact image and asks Send or Block before every send. No answer in 60 seconds blocks it.\n\
     - BetterRecall's no-network guarantee ends while rules can reach other hosts.\n\
     - Turn this off at any time to stop screenshot sends at once.";

pub const SHOTS_NO_CONFIRM_TEXT: &str = "Rules will be able to send screenshots out of BetterRecall without showing you the image or asking first.\n\n\
     - Only turn this off if you trust every rule and every program allowed to run rules.\n\
     - Saving this change needs Windows Hello or your password.\n\
     - You can turn confirmation back on at any time without a prompt.";

// PRIVACY: `leaves_pc` comes from the server's own list when it has the model, since a name alone does not show every model that runs in the cloud.
fn local_model_ends_guarantee(
    original: &crate::mock::Settings,
    working: &crate::mock::Settings,
    picked: &str,
    leaves_pc: bool,
    accepted: Option<&str>,
) -> bool {
    leaves_pc
        && working.ai.enabled
        && br_contracts::AiDefaults::is_local(&working.ai)
        && accepted != Some(picked)
        && !(crate::mock::local_ai_in_cloud(&original.ai) && original.ai.model.trim() == picked)
}

fn password_after_hello(passphrase_for_save: Option<bool>, password_set: bool) -> bool {
    password_set && passphrase_for_save == Some(false)
}

enum RecoveryOp {
    Create(Arc<Mutex<Option<String>>>),
    Remove,
}

fn recovery_remove_text(passphrase: bool) -> &'static str {
    if passphrase {
        RECOVERY_REMOVE_PASSPHRASE_TEXT
    } else {
        RECOVERY_REMOVE_TEXT
    }
}

fn presence_texts(new_passphrase: bool) -> (&'static str, &'static str) {
    if new_passphrase {
        (NEW_PASSPHRASE_QUESTION_TEXT, NEW_PASSPHRASE_CANCEL_TEXT)
    } else {
        (PRESENCE_QUESTION_TEXT, PRESENCE_CANCEL_TEXT)
    }
}

fn new_secret_hints(passphrase: bool) -> [&'static str; 2] {
    if passphrase {
        ["New passphrase", "New passphrase again"]
    } else {
        ["New password", "New password again"]
    }
}

fn drops_on_leave(d: Option<&SettingsDialog>, passphrase_waits: bool) -> bool {
    // PRIVACY: the recovery code is shown once and is already in force, so only the user closes it.
    passphrase_waits || d.is_some_and(|d| !matches!(d, SettingsDialog::RecoveryShow { .. }))
}

fn dialog_drops_on_lock(d: &SettingsDialog) -> bool {
    matches!(
        d,
        SettingsDialog::PasswordSet { .. }
            | SettingsDialog::PasswordRemove { .. }
            | SettingsDialog::PassphrasePrompt { .. }
            | SettingsDialog::PresencePrompt { .. }
            | SettingsDialog::PassphraseRescue { .. }
            | SettingsDialog::RecoveryShow { .. }
            | SettingsDialog::RecoveryRemove { .. }
            | SettingsDialog::RecoveryReplace
            | SettingsDialog::LocalApiTokenShow { .. }
            | SettingsDialog::LocalApiTokenReplace
    )
}

type PageArrive = Rc<dyn Fn(&mut App)>;

pub struct SettingsShellView {
    agent: Arc<dyn AgentApi>,
    agent_busy: bool,
    active_group: String,
    route: SettingsRoute,
    back: BackStack,
    search_input: Entity<InputState>,
    search_hits: Vec<SearchHit>,
    search_words: usize,
    search_found: Vec<SearchHit>,
    search_all: bool,
    search_complete: bool,
    searched: SharedString,
    search_all_focus: FocusHandle,
    meaning: Entity<MeaningBox>,
    search_hint: Entity<ShortHint>,
    search_open: bool,
    search_sel: usize,
    search_scroll: gpui::ScrollHandle,
    search_guide_focus: FocusHandle,
    search_feedback_focus: FocusHandle,
    search_narrow_open: bool,
    search_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    overflow_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    nav_focus: FocusHandle,
    pending_scroll_key: std::cell::Cell<Option<&'static str>>,
    highlight: std::cell::Cell<Option<(&'static str, std::time::Instant)>>,
    header_focus: FocusHandle,
    protections_open: bool,
    nav_scroll: gpui::ScrollHandle,
    nav_scrolled_to: String,
    nav_pill: (usize, usize, Option<std::time::Instant>, u64),
    notice_snoozed_now: Option<String>,
    nav_scrolled_h: f32,
    group_scroll: gpui::ScrollHandle,
    footer_shown: std::cell::Cell<bool>,
    editor: SettingsEditor,
    sent: Option<SettingsEditor>,
    on_navigate: SettingsNavigateCb,
    on_settings_changed: SettingsChangedCallback,

    models_view: Entity<ModelsView>,
    os_integrity_view: Entity<OsIntegrityView>,
    backup_view: Entity<BackupView>,
    gate_view: Entity<GateView>,
    page_views: Vec<(&'static str, AnyView)>,
    page_arrive: Vec<(&'static str, PageArrive)>,
    group_extras: Vec<(&'static str, AnyView)>,

    inputs: HashMap<&'static str, Entity<InputState>>,
    list_add_inputs: HashMap<&'static str, Entity<InputState>>,
    list_selected: HashMap<&'static str, Option<usize>>,
    row_focus: RefCell<HashMap<(&'static str, usize), FocusHandle>>,
    open_dropdown: Option<&'static str>,
    dropdown_hi: Option<usize>,
    combo_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    overflow_open: bool,
    save_bar: Option<(InfoBarSeverity, String)>,
    save_locked: bool,
    on_unlock: Option<SettingsChangedCallback>,

    gpu_adapters: Vec<String>,
    amd_gpu: bool,
    monitors: Vec<crate::views::settings_schema::PcMonitor>,
    reembed_confirmed: Option<String>,
    filter_model: FilterModel,
    reindex_busy: bool,
    reindex_error: Option<String>,

    pw_status: PasswordStatus,
    pw_current_input: Entity<InputState>,
    passphrase_input: Entity<InputState>,
    pw_new_input: Entity<InputState>,
    pw_again_input: Entity<InputState>,

    recovery_set: Option<bool>,
    recovery_read: bool,
    security_ask: u32,

    ai_status: AiStatus,
    ai_key_input: Entity<InputState>,
    ai_key_error: Option<String>,
    local_key_input: Entity<InputState>,
    local_probe: Option<crate::mock::LocalAiProbe>,
    cloud_model_accepted: Option<String>,
    local_error: Option<String>,
    local_found: Option<Vec<crate::mock::LocalAiFound>>,
    local_sync_pending: bool,
    integration_secret_names: Vec<String>,
    ha_token_input: Entity<InputState>,
    secret_name_input: Entity<InputState>,
    secret_value_input: Entity<InputState>,
    integration_secret_error: Option<(String, String)>,
    gate_callers: GateCallersReply,
    outside_pending: Option<(String, bool, bool)>,
    outside_undo: Option<(String, bool)>,
    outside_error: Option<String>,
    outside_presence: PresencePrompt,
    recovery_op: Option<RecoveryOp>,
    new_passphrase: Option<(Zeroizing<String>, bool)>,
    visit: DialogEpoch,
    outside_editing: bool,
    outside_answering: Option<String>,
    local_api: LocalApiState,
    local_api_error: Option<String>,

    dialog: Option<SettingsDialog>,
    dialog_epoch: DialogEpoch,
    effective: Option<crate::mock::EffectiveSettingsReply>,
    perf_estimate: Option<crate::mock::PerformanceEstimateReply>,
    perf_error: Option<String>,
    perf_side: Option<bool>,
    perf_preview: Option<crate::mock::Settings>,
    hardware: hardware::HardwarePage,
    suppressing_input_sync: bool,
    focus_handle: FocusHandle,
    last_lang: &'static str,
    _subscriptions: Vec<Subscription>,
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
        let route = resolve_route(initial_group.as_deref());
        let active_group = route.sub().unwrap_or("").to_string();
        let meaning = cx.new(|_| MeaningBox::new(agent.clone()));
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find a setting")));
        let search_hint = ShortHint::new(&search_input, |text| short_search::typed(text).settings().is_none(), window, cx);
        let models_view = cx.new(|cx| ModelsView::new(agent.clone(), window, cx));
        cx.observe_in(&models_view, window, |this: &mut Self, _, window, cx| this.level_download_ended(window, cx))
            .detach();
        let weak_self = cx.entity().downgrade();
        models_view.update(cx, |v, _| {
            v.set_on_open_setting(Rc::new(move |key, window, cx| {
                let _ = weak_self.update(cx, |this, cx| {
                    this.go(crate::views::settings_schema::resolve_route(Some(key)), true, window, cx)
                });
            }))
        });

        let os_integrity_view =
            cx.new(|cx| OsIntegrityView::new(agent.clone(), on_settings_changed.clone(), window, cx));
        let backup_view = cx.new(|cx| BackupView::new(agent.clone(), window, cx));
        let gate_view = cx.new(|cx| GateView::new(agent.clone(), window, cx));

        #[cfg(any(test, mock_agent))]
        let gpus = if agent.is_live() { Vec::new() } else { crate::mock::agent::mock_gpus() };
        #[cfg(not(any(test, mock_agent)))]
        let gpus = Vec::<crate::mock::GpuInfo>::new();
        let (gpu_adapters, amd_gpu) = (adapter_choices(&gpus), has_amd_gpu(&gpus));
        #[cfg(any(test, mock_agent))]
        let monitors = if agent.is_live() { Vec::new() } else { crate::mock::agent::mock_monitors() };
        #[cfg(not(any(test, mock_agent)))]
        let monitors = Vec::new();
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
        let local_key_input = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(tr("API key, only if your server needs one"))
        });
        let ha_token_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Paste the access token")));
        let secret_name_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Secret name")));
        let secret_value_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Secret value")));

        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            active_group,
            route,
            back: BackStack::seeded(route),
            search_input,
            search_hits: Vec::new(),
            search_words: 0,
            search_found: Vec::new(),
            search_all: false,
            search_complete: false,
            searched: SharedString::default(),
            search_all_focus: cx.focus_handle().tab_stop(true),
            meaning,
            search_hint,
            search_open: false,
            search_sel: 0,
            search_scroll: gpui::ScrollHandle::new(),
            search_guide_focus: cx.focus_handle().tab_stop(true),
            search_feedback_focus: cx.focus_handle().tab_stop(true),
            search_narrow_open: false,
            search_bounds: Rc::new(std::cell::Cell::new(None)),
            overflow_bounds: Rc::default(),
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
            nav_pill: (usize::MAX, usize::MAX, None, 0),
            notice_snoozed_now: None,
            nav_scrolled_h: 0.0,
            group_scroll: gpui::ScrollHandle::new(),
            footer_shown: std::cell::Cell::new(false),
            editor: SettingsEditor::new(settings),
            sent: None,
            on_navigate,
            on_settings_changed,
            models_view,
            os_integrity_view,
            backup_view,
            gate_view,
            page_views: Vec::new(),
            page_arrive: Vec::new(),
            group_extras: Vec::new(),
            inputs: HashMap::new(),
            list_add_inputs: HashMap::new(),
            list_selected: HashMap::new(),
            row_focus: RefCell::new(HashMap::new()),
            open_dropdown: None,
            dropdown_hi: None,
            combo_bounds: Rc::new(RefCell::new(HashMap::new())),
            overflow_open: false,
            save_bar: None,
            save_locked: false,
            on_unlock: None,
            gpu_adapters,
            amd_gpu,
            monitors,
            reembed_confirmed: None,
            filter_model: FilterModel::Unknown,
            reindex_busy: false,
            reindex_error: None,
            pw_status,
            pw_current_input,
            passphrase_input,
            pw_new_input,
            pw_again_input,
            recovery_set: None,
            recovery_read: false,
            security_ask: 0,
            ai_status,
            ai_key_input,
            ai_key_error: None,
            local_key_input,
            local_probe: None,
            cloud_model_accepted: None,
            local_error: None,
            local_found: None,
            local_sync_pending: false,
            integration_secret_names: Vec::new(),
            ha_token_input,
            secret_name_input,
            secret_value_input,
            integration_secret_error: None,
            local_api: LocalApiState::default(),
            local_api_error: None,
            dialog: None,
            dialog_epoch: DialogEpoch::default(),
            agent_busy: false,
            effective: None,
            perf_estimate: None,
            perf_error: None,
            perf_side: None,
            perf_preview: None,
            hardware: hardware::HardwarePage::default(),
            suppressing_input_sync: false,
            focus_handle,
            last_lang: crate::i18n::current(),
            _subscriptions: Vec::new(),
            gate_callers: GateCallersReply::default(),
            outside_pending: None,
            outside_undo: None,
            outside_error: None,
            outside_presence: PresencePrompt::new(window, cx),
            recovery_op: None,
            new_passphrase: None,
            visit: DialogEpoch::default(),
            outside_editing: false,
            outside_answering: None,
        };
        let outside_enter = view.outside_presence.subscribe_enter(
            |v: &mut Self| &mut v.outside_presence,
            view.agent.clone(),
            Self::outside_presence_done,
            window,
            cx,
        );
        view._subscriptions.push(outside_enter);
        if let SettingsRoute::Setting { key, .. } = route {
            view.hardware.open_for(key);
        }
        let me = cx.entity().downgrade();
        let top = cx.new(|_| hardware::ModelsTop(me));
        view.models_view.update(cx, |v, _| v.set_choices(top.into()));
        view.load_perf_state(window, cx);
        view.ensure_group_inputs(window, cx);
        let enter = cx.subscribe_in(
            &view.pw_current_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    if matches!(this.dialog, Some(SettingsDialog::PasswordSet { .. })) {
                        this.pw_new_input.update(cx, |i, cx| i.focus(window, cx));
                    } else {
                        this.submit_password_remove(window, cx);
                    }
                }
            },
        );
        view._subscriptions.push(enter);
        let enter = cx.subscribe_in(
            &view.passphrase_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    match this.dialog {
                        Some(SettingsDialog::PresencePrompt { .. }) => this.submit_presence(window, cx),
                        Some(SettingsDialog::PassphrasePrompt { .. }) => this.submit_passphrase(window, cx),
                        _ => {}
                    }
                }
            },
        );
        view._subscriptions.push(enter);
        let enter = cx.subscribe_in(
            &view.pw_new_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. })
                    && matches!(
                        this.dialog,
                        Some(SettingsDialog::PassphraseRescue { .. } | SettingsDialog::PasswordSet { .. })
                    )
                {
                    this.pw_again_input.update(cx, |i, cx| i.focus(window, cx));
                }
            },
        );
        view._subscriptions.push(enter);
        let enter = cx.subscribe_in(
            &view.pw_again_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    match this.dialog {
                        Some(SettingsDialog::PassphraseRescue { .. }) => this.submit_new_passphrase(window, cx),
                        Some(SettingsDialog::PasswordSet { .. }) => this.submit_new_password(window, cx),
                        _ => {}
                    }
                }
            },
        );
        view._subscriptions.push(enter);
        let search = cx.subscribe_in(
            &view.search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.search_typed(cx),
                InputEvent::Focus => this.meaning.update(cx, |m, cx| m.check(cx)),
                InputEvent::PressEnter { .. } => this.open_search_hit(None, window, cx),
                _ => {}
            },
        );
        view._subscriptions.push(search);
        let near = cx.observe_in(&view.meaning, window, |this, _, window, cx| this.near_hits_came(window, cx));
        view._subscriptions.push(near);
        let composed = cx.observe(&view.search_input, |this, input, cx| {
            if short_search::follows_input_method() && input.read(cx).value() != this.searched {
                this.search_typed(cx);
            }
        });
        view._subscriptions.push(composed);
        let hint = cx.observe(&view.search_hint, |_, _, cx| cx.notify());
        view._subscriptions.push(hint);
        view.meaning.update(cx, |m, cx| m.check(cx));
        view
    }

    pub fn route(&self) -> SettingsRoute {
        self.route
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.back.pop() {
            self.go(prev, false, window, cx);
            window.focus(&self.header_focus, cx);
        }
    }

    fn go(&mut self, to: SettingsRoute, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let to = to.opened();
        let target = to.sub().and_then(sub_category).map(|s| s.target);
        self.overflow_open = false;
        self.open_dropdown = None;
        if let Some(SubTarget::MainPage(page)) = target {
            let nav = self.on_navigate.clone();
            window.defer(cx, move |window, cx| nav(page, None, window, cx));
            return;
        }
        if let Some(SubTarget::Guide(place)) = target {
            if push {
                self.back.push(self.route, SettingsRoute::Sub("help"));
            }
            self.mark_setting(to, cx);
            self.set_route(SettingsRoute::Sub("help"), window, cx);
            let nav = self.on_navigate.clone();
            window.defer(cx, move |window, cx| nav(Page::Help, Some(place.to_string()), window, cx));
            cx.notify();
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
                self.set_route(to, window, cx);
                let nav = self.on_navigate.clone();
                window.defer(cx, move |window, cx| nav(page, param, window, cx));
            }
            None => self.show_route(to, window, cx),
        }
        cx.notify();
    }

    pub fn mark_setting(&mut self, to: SettingsRoute, cx: &mut Context<Self>) {
        let SettingsRoute::Setting { key, .. } = to else {
            return;
        };
        self.highlight.set(Some((key, std::time::Instant::now())));
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(HIGHLIGHT_FOR).await;
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn set_route(&mut self, to: SettingsRoute, window: &mut Window, cx: &mut Context<Self>) {
        let to = to.opened();
        let changed = self.route != to;
        if self.route.sub() != to.sub() {
            self.perf_side = None;
            self.perf_preview = None;
            self.save_draft(window, cx);
            self.cancel_page_presence(window, cx);
        }
        let other_page = self.route.sub() != to.sub();
        self.route = to;
        self.active_group = to.sub().unwrap_or("").to_string();
        let scroll_key = match to {
            SettingsRoute::Setting { key, .. } => Some(key),
            _ => None,
        };
        self.pending_scroll_key.set(scroll_key);
        if other_page {
            self.hardware.advanced_open = false;
        }
        if let Some(key) = scroll_key {
            self.hardware.open_for(key);
        }
        if changed {
            self.group_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            if scroll_key.is_none() {
                self.group_scroll.scroll_to_top_of_item(0);
            }
        }
    }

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

    pub fn set_page_view(&mut self, group: &'static str, view: AnyView) {
        self.page_views.retain(|(g, _)| *g != group);
        self.page_views.push((group, view));
    }

    pub fn set_page_arrive(&mut self, group: &'static str, f: Rc<dyn Fn(&mut App)>) {
        self.page_arrive.retain(|(g, _)| *g != group);
        self.page_arrive.push((group, f));
    }

    pub fn set_group_extra(&mut self, group: &'static str, view: AnyView) {
        self.group_extras.retain(|(g, _)| *g != group);
        self.group_extras.push((group, view));
    }

    pub fn remember_page(&mut self, next: &'static str) {
        self.back.push(self.route, SettingsRoute::Sub(next));
    }

    pub fn show_page_group(
        &mut self,
        group: &'static str,
        from_outside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let route = SettingsRoute::Sub(group);
        if from_outside {
            self.back = BackStack::seeded(route);
        }
        if self.route.sub() != Some(group) {
            self.set_route(route, window, cx);
        }
        if group == "help" {
            self.rebase_on(self.agent.settings(), window, cx);
        }
        self.open_dropdown = None;
        self.overflow_open = false;
        self.search_open = false;
        cx.notify();
    }

    pub fn show_route(&mut self, to: SettingsRoute, window: &mut Window, cx: &mut Context<Self>) {
        let to = to.opened();
        self.set_route(to, window, cx);
        self.open_dropdown = None;
        self.overflow_open = false;
        if to.sub().is_none() {
            cx.notify();
            return;
        }
        if let Some((_, f)) = self.page_arrive.iter().find(|(g, _)| Some(*g) == to.sub()) {
            f(cx);
        }
        self.load_security_status(cx);
        if self.active_group == "models" {
            self.rebase_on(self.agent.settings(), window, cx);
            self.ensure_group_inputs(window, cx);
            self.load_perf_state(window, cx);
            self.models_view.update(cx, |v, cx| v.reload(cx));
            self.pending_scroll_key.set(None);
            self.mark_setting(to, cx);
        } else if self.active_group == "osIntegrity" {
            self.os_integrity_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "backup" {
            self.backup_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "performance" {
            self.rebase_on(self.agent.settings(), window, cx);
            self.ensure_group_inputs(window, cx);
            self.load_perf_state(window, cx);
        } else if crate::views::settings_schema::page_of_group(&self.active_group).is_none() {
            self.rebase_on(self.agent.settings(), window, cx);
            self.ensure_group_inputs(window, cx);
            self.load_perf_state(window, cx);
            if self.active_group == "gate" {
                self.gate_view.update(cx, |v, cx| v.reload(cx));
                self.outside_undo = None;
                self.outside_error = None;
                self.outside_editing = false;
                self.reload_gate_callers(cx);
            }
            if self.active_group == "integrations" {
                self.integration_secret_error = None;
                self.reload_integration_secrets(cx);
                self.local_api_error = None;
                self.reload_local_api(cx);
            }
        }
        cx.notify();
    }

    pub fn stop_status_retry(&mut self) {
        self.security_ask = self.security_ask.wrapping_add(1);
    }

    fn load_security_status(&mut self, cx: &mut Context<Self>) {
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        if self.agent.is_live() {
            let agent = self.agent.clone();
            self.security_ask = self.security_ask.wrapping_add(1);
            let ask = self.security_ask;
            cx.spawn(async move |weak, cx| {
                loop {
                    let agent = agent.clone();
                    let recovery = cx
                        .background_spawn(async move {
                            agent.refresh_password_status();
                            agent.refresh_ai_status();
                            agent.recovery_status_checked()
                        })
                        .await;
                    let again = weak.update(cx, |this, cx| {
                        this.pw_status = this.agent.password_status();
                        this.ai_status = this.agent.ai_status();
                        this.recovery_set = recovery.map(|r| r.set).or(this.recovery_set);
                        this.recovery_read = this.agent.connection_state() == AgentErrorKind::None;
                        cx.notify();
                        this.recovery_set.is_none() && this.recovery_read && this.security_ask == ask
                    });
                    if !again.unwrap_or(false) {
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                }
            })
            .detach();
        } else {
            self.recovery_set = Some(self.agent.recovery_status().set);
        }
    }

    fn guarantee_banner(
        &self,
        id: &'static str,
        title: &'static str,
        bar_w: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let live = self.agent.settings();
        let notice = crate::views::notices::guarantee_notice_id(&live)?;
        if self.notice_snoozed_now.as_deref() == Some(notice.as_str())
            || crate::views::notices::is_snoozed(&live.ui.notices_snoozed, &notice, self.agent.now())
        {
            return None;
        }
        let agent = self.agent.clone();
        let weak = cx.entity().downgrade();
        Some(
            FluentInfoBar::new(id, InfoBarSeverity::Warning, title, "")
                .on_close(move |_, _, cx| {
                    let value =
                        crate::views::notices::snooze(&agent.settings().ui.notices_snoozed, &notice, agent.now());
                    let _ = weak.update(cx, |this, cx| {
                        this.notice_snoozed_now = Some(notice.clone());
                        cx.notify();
                    });
                    let agent = agent.clone();
                    cx.background_spawn(async move {
                        let _ = agent.set_string_setting("ui.noticesSnoozed", value);
                    })
                    .detach();
                })
                .available_width(bar_w)
                .into_any_element(),
        )
    }

    pub fn ask_gate_turn_on(&mut self, cx: &mut Context<Self>) {
        if !self.editor.working.gate.enabled {
            self.dialog = Some(SettingsDialog::ConfirmGateEnable);
            cx.notify();
        }
    }

    pub fn gate_view(&self) -> Entity<GateView> {
        self.gate_view.clone()
    }

    pub fn on_locked_changed(&mut self, locked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if locked {
            self.gate_view.update(cx, |v, cx| v.on_lock(window, cx));
            if matches!(self.dialog, Some(SettingsDialog::RecoveryShow { .. })) {
                self.save_bar = Some((InfoBarSeverity::Warning, tr(RECOVERY_LOST_TEXT).to_string()));
            }
            self.visit.close();
            if self.dialog.as_ref().is_some_and(dialog_drops_on_lock) {
                self.dialog = None;
                self.dialog_epoch.close();
                self.reembed_confirmed = None;
                self.filter_model = FilterModel::Unknown;
            }
            cx.defer_in(window, |this, window, cx| {
                this.cancel_outside_presence(window, cx);
                this.models_view.update(cx, |v, cx| v.cancel_presence(window, cx));
                this.os_integrity_view.update(cx, |v, cx| v.drop_prompts(window, cx));
                this.backup_view.update(cx, |v, cx| {
                    v.drop_prompts(window, cx);
                    v.on_lock(cx);
                });
            });
            self.clear_secret_inputs(window, cx);
            self.clear_unsaved_keys(window, cx);
            self.integration_secret_names.clear();
            self.local_api = LocalApiState::default();
            if self.active_group == "integrations" {
                self.reload_integration_secrets(cx);
            }
            cx.notify();
        } else if self.active_group == "gate" {
            self.gate_view.update(cx, |v, cx| v.reload(cx));
        }
    }

    fn clear_secret_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_passphrase = None;
        for input in [
            &self.pw_current_input,
            &self.passphrase_input,
            &self.pw_new_input,
            &self.pw_again_input,
        ] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
    }

    // PRIVACY: a key or token that was typed but not saved must not wait in its box after a lock or after Settings is left.
    pub fn clear_unsaved_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [
            &self.ai_key_input,
            &self.local_key_input,
            &self.ha_token_input,
            &self.secret_value_input,
        ] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
    }

    // PRIVACY: Escape and Cancel both wipe typed secrets and drop the action that still waits for a check.
    fn cancel_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog_epoch.close();
        self.reembed_confirmed = None;
        self.filter_model = FilterModel::Unknown;
        if matches!(self.dialog.take(), Some(SettingsDialog::PresencePrompt { .. })) {
            self.save_bar = Some((
                InfoBarSeverity::Warning,
                tr(presence_texts(self.new_passphrase.is_some()).1).to_string(),
            ));
        }
        self.clear_secret_inputs(window, cx);
        cx.notify();
    }

    // PRIVACY: A check that is still running when Settings is left must not save or turn anything on.
    pub fn on_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visit.close();
        self.stop_status_retry();
        self.cancel_page_presence(window, cx);
        self.clear_unsaved_keys(window, cx);
    }

    // PRIVACY: a change that waits for a check on one settings page must not be applied from another page, and its dialogs stay with it.
    fn cancel_page_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if drops_on_leave(self.dialog.as_ref(), self.new_passphrase.is_some()) {
            self.cancel_dialog(window, cx);
        }
        self.cancel_outside_presence(window, cx);
        cx.defer_in(window, |this, window, cx| {
            this.models_view.update(cx, |v, cx| v.drop_prompts(window, cx));
            this.os_integrity_view.update(cx, |v, cx| v.drop_prompts(window, cx));
            this.backup_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        });
    }

    fn cancel_outside_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.outside_presence.is_waiting() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.outside_presence,
                Self::outside_presence_done,
                window,
                cx,
                self,
            );
        }
    }

    fn dialog_done(&mut self, ticket: &DialogTicket) {
        if ticket.is_open() {
            self.dialog = None;
        } else {
            self.save_bar = Some((
                InfoBarSeverity::Informational,
                tr(DONE_BEFORE_CLOSE_TEXT).to_string(),
            ));
        }
    }

    fn dialog_failed(&mut self, ticket: &DialogTicket, dialog: SettingsDialog) {
        if ticket.is_open() {
            self.dialog = Some(dialog);
        }
    }

    pub fn show_group(&mut self, group: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let to = match group {
            Some(g) => resolve_route(Some(g)),
            None => self.route,
        };
        self.show_route(to, window, cx);
    }

    pub fn reload_backup(&mut self, cx: &mut Context<Self>) {
        if self.active_group == "backup" {
            self.backup_view.update(cx, |v, cx| v.reload(cx));
        }
    }

    pub fn on_settings_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = self.agent.settings();
        self.rebase_on(fresh, window, cx);
        self.load_perf_state(window, cx);
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        if self.active_group == "integrations" {
            self.reload_local_api(cx);
        }
        cx.notify();
    }

    fn load_gpu_adapters(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            return;
        }
        cx.spawn(async move |weak, cx| {
            let (gpus, monitors) =
                cx.background_spawn(async move { (pc_gpus(), crate::views::settings_schema::pc_monitors()) }).await;
            let _ = weak.update(cx, |this, cx| {
                if monitors != this.monitors {
                    this.monitors = monitors;
                    cx.notify();
                }
                let (names, amd) = (adapter_choices(&gpus), has_amd_gpu(&gpus));
                if names != this.gpu_adapters || amd != this.amd_gpu {
                    this.gpu_adapters = names;
                    this.amd_gpu = amd;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn reload_after_unlock(&mut self, cx: &mut Context<Self>) {
        if self.active_group == "integrations" {
            self.integration_secret_error = None;
            self.local_api_error = None;
            self.reload_integration_secrets(cx);
            cx.notify();
        }
        if self.active_group == "backup" {
            self.backup_view.update(cx, |v, cx| v.reload(cx));
        }
        if self.active_group == "models" {
            self.models_view.update(cx, |v, cx| v.reload(cx));
        }
        if self.active_group == "gate" {
            self.outside_error = None;
            self.gate_view.update(cx, |v, cx| v.reload(cx));
            self.reload_gate_callers(cx);
        }
    }

    pub fn reload_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.integration_secret_error = None;
        self.local_api_error = None;
        self.outside_error = None;
        self.reload_from_agent(window, cx);
        match self.active_group.as_str() {
            "models" => self.models_view.update(cx, |v, cx| v.reload(cx)),
            "gate" => {
                self.gate_view.update(cx, |v, cx| v.reload(cx));
                self.reload_gate_callers(cx);
            }
            "integrations" => self.reload_integration_secrets(cx),
            _ => {}
        }
    }

    pub fn reload_from_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_gpu_adapters(cx);
        self.load_security_status(cx);
        let fresh = self.agent.settings();
        self.rebase_on(fresh, window, cx);
        self.load_perf_state(window, cx);
        self.pw_status = self.agent.password_status();
        self.ai_status = self.agent.ai_status();
        if self.active_group == "osIntegrity" {
            self.os_integrity_view.update(cx, |v, cx| v.reload(cx));
        }
        if self.active_group == "backup" {
            self.backup_view.update(cx, |v, cx| v.reload(cx));
        }
        if self.active_group == "integrations" {
            self.reload_local_api(cx);
        }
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

    fn set_new_secret_hints(&self, passphrase: bool, window: &mut Window, cx: &mut Context<Self>) {
        for (input, hint) in [&self.pw_new_input, &self.pw_again_input].into_iter().zip(new_secret_hints(passphrase)) {
            input.update(cx, |i, cx| i.set_placeholder(tr(hint), window, cx));
        }
    }

    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::i18n::current();
        if self.last_lang == lang {
            return;
        }
        self.last_lang = lang;
        for (inp, text) in [
            (&self.pw_current_input, "Current password"),
            (&self.passphrase_input, "Passphrase"),
            (&self.ai_key_input, "Paste the API key"),
            (&self.local_key_input, "API key, only if your server needs one"),
            (&self.ha_token_input, "Paste the access token"),
            (&self.secret_name_input, "Secret name"),
            (&self.secret_value_input, "Secret value"),
            (&self.search_input, "Find a setting"),
        ] {
            inp.update(cx, |inp, cx| inp.set_placeholder(tr(text), window, cx));
        }
        let passphrase = matches!(self.dialog, Some(SettingsDialog::PassphraseRescue { .. }));
        self.set_new_secret_hints(passphrase, window, cx);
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
        let descs: Vec<&'static SettingDescriptor> = crate::views::settings_schema::ALL_SETTINGS
            .iter()
            .filter(|d| crate::views::settings_schema::on_page(d, &group))
            .collect();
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
                            move |this, state, ev: &InputEvent, window, cx| match ev {
                                InputEvent::Change if !this.suppressing_input_sync => {
                                    let val = state.read(cx).value().to_string();
                                    this.editor.set_raw_text(key, val);
                                    cx.notify();
                                }
                                InputEvent::Blur if this.sent.is_none() && !this.editor.is_key_changed(key) => {
                                    this.sync_blurred_input(key, window, cx);
                                }
                                _ => {}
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
                            match ev {
                                InputEvent::PressEnter { .. } => this.add_string_list_entry(key, window, cx),
                                InputEvent::Change => cx.notify(),
                                _ => {}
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

    fn drop_older_level_choice(&self, fresh: &crate::mock::Settings, cx: &mut Context<Self>) {
        let choice = br_contracts::nsfw::filter_state;
        if choice(&self.editor.original.privacy) != choice(&fresh.privacy) {
            let now = choice(&fresh.privacy);
            self.models_view.update(cx, |v, _| v.drop_level_downloads(Some(now)));
        }
    }

    fn rebase_on(&mut self, fresh: crate::mock::Settings, window: &mut Window, cx: &mut Context<Self>) {
        if self.sent.is_some() {
            return;
        }
        self.drop_older_level_choice(&fresh, cx);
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

    fn level_download_ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::views::models_page::LevelResult;
        let Some(result) = self.models_view.update(cx, |v, _| v.take_level_result()) else {
            return;
        };
        self.rebase_on(self.agent.settings(), window, cx);
        self.save_bar = Some(match result {
            LevelResult::Finished => {
                (self.on_settings_changed)(window, cx);
                (InfoBarSeverity::Success, tr("Settings saved.").to_string())
            }
            LevelResult::Failed(severity, text) => {
                let stays = tr(crate::views::engine_choice::NSFW_DOWNLOAD_FAILED);
                (severity, format!("{text} {stays}"))
            }
        });
        cx.notify();
    }

    fn sync_blurred_input(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = find_descriptor(key) else { return };
        let text = format_setting_for_input(self.displayed_settings(key), d);
        if let Some(ent) = self.inputs.get(key).cloned()
            && ent.read(cx).value() != text.as_str()
        {
            self.suppressing_input_sync = true;
            ent.update(cx, |inp, cx| inp.set_value(text, window, cx));
            self.suppressing_input_sync = false;
        }
    }

    fn sync_input_keys(&mut self, keys: &[&'static str], window: &mut Window, cx: &mut Context<Self>) {
        self.suppressing_input_sync = true;
        for key in keys {
            if let Some(d) = find_descriptor(key)
                && let Some(ent) = self.inputs.get(key)
            {
                let text = format_setting_for_input(&self.editor.working, d);
                ent.update(cx, |inp, cx| inp.set_value(text, window, cx));
            }
        }
        self.suppressing_input_sync = false;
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
        self.list_selected.clear();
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

    fn dev_mode_active(&self) -> bool {
        br_contracts::developer::active_with(
            self.agent.settings().developer.mode,
            br_contracts::developer::machine_flag_present(),
        )
    }

    fn mode_settings(&self, key: &str) -> Option<&crate::mock::Settings> {
        let eff = self.effective.as_ref().filter(|_| br_contracts::performance::MODE_KEYS.contains(&key))?;
        eff.sources.get(key).is_some_and(|s| s.starts_with("mode:")).then_some(self.perf_preview.as_ref().unwrap_or(&eff.settings))
    }

    fn displayed_settings(&self, key: &str) -> &crate::mock::Settings {
        self.mode_settings(key).filter(|_| !self.editor.is_key_changed(key)).unwrap_or(&self.editor.working)
    }

    fn ocr_label_settings(&self) -> std::borrow::Cow<'_, crate::mock::Settings> {
        let mut shown = std::borrow::Cow::Borrowed(&self.editor.working);
        if matches!(shown.ocr.model.trim(), "" | "auto")
            && let Some(e) = &self.effective
            && e.sources.get("ocr.model").is_some_and(|s| s.starts_with("mode:"))
        {
            shown.to_mut().ocr.model.clone_from(&e.settings.ocr.model);
        }
        shown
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

    fn on_battery_now(&self) -> bool {
        crate::views::settings_schema::has_battery() && self.effective.as_ref().is_some_and(|e| e.on_battery)
    }

    fn shown_battery_side(&self) -> bool {
        crate::views::settings_schema::has_battery() && self.perf_side.unwrap_or_else(|| self.on_battery_now())
    }

    fn perf_state_came(&mut self) {
        if let Some(eff) = &self.effective {
            crate::views::settings_schema::note_battery(eff.has_battery);
        }
        let side = self.shown_battery_side();
        self.perf_preview = self.effective.as_ref().filter(|_| side != self.on_battery_now()).map(|_| {
            let ctx = br_contracts::performance::PerfContext { has_battery: true, on_battery: side, ..Default::default() };
            let mut shown = self.editor.original.clone();
            br_contracts::performance::apply(&mut shown, &ctx);
            shown
        });
    }

    fn load_perf_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            self.effective = self.agent.settings_effective().ok();
            self.perf_estimate = self.agent.performance_estimate().ok();
            self.perf_state_came();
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
                this.perf_state_came();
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
                crate::views::settings_schema::short_decimal(next)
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
            self.save_bar = Some((InfoBarSeverity::Informational, tr("That entry is already in the list.").to_string()));
            cx.notify();
            return;
        }
        items.push(raw);
        self.editor.set_string_list(key, items);
        ent.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn row_focus(&self, id: &'static str, row: usize, cx: &App) -> FocusHandle {
        self.row_focus
            .borrow_mut()
            .entry((id, row))
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn has_typed_entry(&self, cx: &App) -> bool {
        self.list_add_inputs.values().any(|e| !e.read(cx).value().trim().is_empty())
    }

    fn add_typed_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut typed: Vec<&'static str> = self
            .list_add_inputs
            .iter()
            .filter(|(_, e)| !e.read(cx).value().trim().is_empty())
            .map(|(k, _)| *k)
            .collect();
        typed.sort_unstable();
        let (here, elsewhere) = typed_by_page(typed, &self.active_group);
        for key in &here {
            self.add_string_list_entry(key, window, cx);
            if let Some(ent) = self.list_add_inputs.get(key) {
                ent.update(cx, |i, cx| i.set_value(String::new(), window, cx));
            }
        }
        if here.is_empty()
            && self.editor.changed_keys().is_empty()
            && let Some(d) = elsewhere.first().and_then(|k| find_descriptor(k))
        {
            self.go(SettingsRoute::Setting { sub: d.group, key: d.key }, true, window, cx);
        }
    }

    fn clear_typed_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for ent in self.list_add_inputs.values() {
            ent.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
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

    pub fn open_passphrase_rescue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_group(Some("security"), window, cx);
        self.open_new_passphrase(false, window, cx);
    }
}

const LOCKED_SECURITY_TEXT: &str = "Unlock BetterRecall to change this.";

const RECOVERY_CARD_TEXT: &str = "Data protected by the TPM or by Windows cannot be opened on another PC, after a TPM clear or after Windows is reinstalled. A recovery code still opens it; keep the code somewhere safe outside this PC. Without a TPM there is no security guarantee; a passphrase is the strongest protection then.";
const RECOVERY_SHOW_TEXT: &str = "Write this code down and keep it somewhere safe outside this PC. It is shown only once. With it you can open your history if the TPM or Windows loses the key.";
const RECOVERY_REMOVE_TEXT: &str = "Remove the recovery code? Without it, data protected by the TPM or Windows cannot be opened after a TPM clear, a Windows reinstall or on another PC.";
const RECOVERY_REMOVE_PASSPHRASE_TEXT: &str = "Remove the recovery code? Only your passphrase opens your history then. If you forget the passphrase, your history is lost.";
const NEW_PASSPHRASE_QUESTION_TEXT: &str = "Enter your unlock password to set the new passphrase.";
const NEW_PASSPHRASE_CANCEL_TEXT: &str = "Not saved: setting a new passphrase needs you to confirm it is you.";
const RESCUE_TEXT: &str = "The TPM can no longer unlock the key that protects your history. The key is still in memory, so protect it with a passphrase now; you will type it when BetterRecall starts. 8 to 1024 characters. A forgotten passphrase cannot be recovered.";
const NEW_PASSPHRASE_TEXT: &str = "Choose a passphrase for the key that protects your history. BetterRecall asks for it when it starts. It is separate from the unlock password. 8 to 1024 characters. If you forget it, only a recovery code opens your history.";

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

fn saved_text(old: &crate::mock::Settings, new: &crate::mock::Settings) -> &'static str {
    let picked = |s: &crate::mock::Settings| s.security.key_protection == "passphrase";
    if picked(new) && !picked(old) && new.security.unlock_method != "password" {
        tr("Settings saved. BetterRecall asks for the new passphrase the next time you unlock; until then the old key protection stays.")
    } else {
        tr("Settings saved.")
    }
}

// PRIVACY: Save adds only the text typed on the page that is open; a half-typed host or program elsewhere is not a permission.
fn typed_by_page(typed: Vec<&'static str>, group: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    typed.into_iter().partition(|k| find_descriptor(k).is_some_and(|d| d.group == group))
}

fn is_passphrase_missing(message: &str) -> bool {
    [AgentErrors::PASSPHRASE_FIRST, AgentErrors::PASSPHRASE_NEEDS_HELLO]
        .into_iter()
        .any(|m| message == m || message == crate::mock::friendly_server_error(Some(m)))
}

fn is_passphrase_needed(message: &str) -> bool {
    message == AgentErrors::PASSPHRASE_NEEDED
        || message == crate::mock::friendly_server_error(Some(AgentErrors::PASSPHRASE_NEEDED))
}

impl SettingsShellView {
}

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
        crate::fluent::controls::forget_page_scroll(window);
        self.refresh_placeholders(window, cx);
        if std::mem::take(&mut self.local_sync_pending) {
            self.sync_input_keys(&["ai.model", "ai.endpoint"], window, cx);
        }
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let shell_w = (viewport_w - nav_inset()).max(320.0);
        let top_mode = shell_w < SHELL_TOP_BREAKPOINT;

        let page_body: AnyElement = match self.route {
            SettingsRoute::Category(cat) => self.render_category_page(cat, &t, cx),
            _ => match self.active_group.as_str() {
                "performance" => self.render_performance_page(&t, window, cx),
                "models" => v_flex()
                    .size_full()
                    .min_h_0()
                    .child(div().flex_1().w_full().min_h_0().child(self.models_view.clone()))
                    .children(self.render_footer(&t, cx))
                    .into_any_element(),
                "osIntegrity" => self.os_integrity_view.clone().into_any_element(),
                "backup" => self.backup_view.clone().into_any_element(),
                "help" => {
                    let guide = self.page_views.iter().find(|(id, _)| *id == "help").map(|(_, view)| view.clone());
                    v_flex()
                        .size_full()
                        .min_h_0()
                        .child(div().flex_1().w_full().min_h_0().children(guide))
                        .children(self.render_footer(&t, cx))
                        .into_any_element()
                }
                g => match self.page_views.iter().find(|(id, _)| *id == g) {
                    Some((_, view)) => view.clone().into_any_element(),
                    None => self.render_settings_group(&t, window, cx),
                },
            },
        };
        let route_key: SharedString = match self.route {
            SettingsRoute::Category(cat) => format!("settings-route-cat-{cat}").into(),
            SettingsRoute::Sub(sub) | SettingsRoute::Setting { sub, .. } => {
                format!("settings-route-sub-{sub}").into()
            }
        };
        let guide_page = self.route.sub().and_then(crate::wiki::page_of_settings).filter(|_| self.active_group != "help");
        let link_w = if guide_page.is_some() {
            40.0 + crate::fluent::controls::measure_text_px(&tr("Learn more").into(), gpui::FontWeight::NORMAL, window)
        } else {
            0.0
        };
        let title_room = row_width(settings_page_width(f32::from(window.viewport_size().width).max(360.0))) - link_w;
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
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap(px(12.0))
                            .child(div().flex_1().min_w_0().child(self.render_breadcrumb(title_room, cx)))
                            .children(crate::wiki::learn_more(
                                "settings-learn-more",
                                guide_page,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(crate::motion::rise_in(
                        div().size_full().child(page_body),
                        gpui::ElementId::Name(route_key),
                        crate::motion::SUBPAGE_ENTER_DY,
                        crate::motion::NORMAL,
                        crate::motion::PAGE_ENTER_FROM_OPACITY,
                    )),
            )
            .into_any_element();

        let hover_bg = t.subtle_fill_secondary;
        let active_bg = t.subtle_fill_tertiary;
        let hover = t.fill(hover_bg, t.text_primary);
        let active = t.fill(active_bg, t.text_primary);
        let back_button = self.render_back_button(cx);

        let layout = if top_mode {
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
                        .painted(t.fill(crate::motion::clear_of(hover_bg), t.text_primary))
                        .relative()
                        .h(px(44.0))
                        .min_w_0()
                        .px(px(12.0))
                        .gap(px(8.0))
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .transitions(crate::motion::brushes)
                        .hover(move |s| s.painted(hover))
                        .active(move |s| s.painted(active))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go(to, true, window, cx);
                        }))
                        .child(glyph_icon(c.glyph, 15.0))
                        .child(
                            body(tr(c.label))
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
                crate::fluent::controls::render_popup_layer(
                    "settings-overflow-backdrop",
                    self.overflow_bounds.get(),
                    div()
                        .absolute()
                        .top(px(48.0))
                        .right(px(12.0))
                        .max_h(px(460.0))
                        .occlude()
                        .child(render_menu_flyout(entries, None, false, false, &t)),
                    cx.listener(|this, _, _, cx| {
                        this.overflow_open = false;
                        cx.notify();
                    }),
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
                            div()
                                .relative()
                                .child(
                                    FluentButton::new("settings-top-overflow")
                                        .accessible_name(tr("More options"))
                                        .subtle()
                                        .size(px(40.0), px(40.0))
                                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                        .content(glyph_icon(MORE, 15.0))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.overflow_open = !this.overflow_open;
                                            cx.notify();
                                        })),
                                )
                                .child(crate::fluent::controls::bounds_probe(&self.overflow_bounds)),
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
                                            .content(glyph_icon(SEARCH, 15.0))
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

        let search_overlay = self.render_search_flyout(&t, window, cx);
        let dropdown_overlay = self.render_active_dropdown_overlay(&t, cx);
        let dialog_overlay = self
            .render_dialog(&t, window, cx)
            .or_else(|| {
                self.outside_presence.render_asking(
                    if self.recovery_op.is_some() { RECOVERY_QUESTION_TEXT } else { PRESENCE_QUESTION_TEXT },
                    "settings-outside-presence-dlg",
                    "settings-outside-presence-box",
                    |v: &mut Self| &mut v.outside_presence,
                    self.agent.clone(),
                    Self::outside_presence_done,
                    &t,
                    window,
                    cx,
                )
            })
            .or_else(|| self.os_integrity_view.update(cx, |v, cx| v.render_prompt(&t, window, cx)))
            .or_else(|| self.backup_view.update(cx, |v, cx| v.render_prompt(&t, window, cx)))
            .or_else(|| {
                let on_gate = self.active_group == "gate";
                self.gate_view.update(cx, |v, cx| {
                    v.set_on_page(on_gate);
                    if !on_gate && !v.has_dialog() {
                        return None;
                    }
                    v.render_dialog(&t, window, cx)
                })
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
                    dialog: this.dialog.is_some()
                        || this.outside_presence.is_open()
                        || this.os_integrity_view.read(cx).prompt_open()
                        || this.backup_view.read(cx).prompt_open()
                        || this.gate_view.read(cx).has_dialog(),
                    dropdown: this.open_dropdown.is_some(),
                    overflow: this.overflow_open,
                    search_list: this.search_open,
                    search_text,
                    search_focused,
                    can_go_back: !this.back.is_empty(),
                };
                let key = ev.keystroke.key.as_str();
                match settings_key_action(key, m.control, m.alt, m.shift, st) {
                    SettingsKey::Save => this.save_changes(window, cx),
                    SettingsKey::CloseDialog => {
                        if this.dialog.is_some() {
                            this.cancel_dialog(window, cx);
                        } else if this.outside_presence.is_open() {
                            this.cancel_outside_presence(window, cx);
                        } else if this.os_integrity_view.read(cx).prompt_open() {
                            this.os_integrity_view.update(cx, |v, cx| v.drop_prompts(window, cx));
                        } else if this.backup_view.read(cx).prompt_open() {
                            this.backup_view.update(cx, |v, cx| v.drop_prompts(window, cx));
                        } else {
                            this.gate_view.update(cx, |v, cx| v.close_dialog(window, cx));
                        }
                    }
                    SettingsKey::CloseDropdown => this.open_dropdown = None,
                    SettingsKey::CloseOverflow => this.overflow_open = false,
                    SettingsKey::CloseSearchList => {
                        this.search_open = false;
                        if this.search_guide_focus.is_focused(window) || this.search_feedback_focus.is_focused(window) {
                            window.focus(&input_of(&this.search_input, cx), cx);
                        }
                    }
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
                        this.reveal_search_hit();
                    }
                    SettingsKey::SearchUp => {
                        this.search_sel = this.search_sel.saturating_sub(1);
                        this.reveal_search_hit();
                    }
                    SettingsKey::None if key == "escape" && this.search_narrow_open => {
                        this.search_narrow_open = false;
                    }
                    SettingsKey::None => {
                        let free = !st.dialog && !st.dropdown && !st.overflow && !st.search_list;
                        if (key == "s" && m.control) || (free && crate::fluent::controls::scroll_page(ev, window)) {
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

pub struct LogLevelRow(pub Entity<SettingsShellView>);

impl Render for LogLevelRow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let row = find_descriptor("log.level");
        self.0.update(cx, |v, cx| div().w_full().children(row.map(|d| v.render_setting_card(d, &t, window, cx))))
    }
}

impl SettingsShellView {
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

pub fn stack_controls(viewport_w: f32) -> bool {
    viewport_w < crate::fluent::nav_view::COMPACT_MODE_THRESHOLD
}

#[cfg(test)]
mod y1_tests {
    use super::*;

    #[test]
    fn lite_sub_card_shows_not_in_lite() {
        let _why = br_testwhy::why!("documented: inference.edition Lite disables Replay but keeps Privacy (agents.md 3.10)");
        let mut s = crate::mock::Settings::default();
        s.inference.edition = "lite".to_string();
        let note = crate::views::edition::group_banner("replay", &s).map(|(_, head, _)| head);
        assert_eq!(Some(tr("Not in BetterRecall Lite").to_string()), note);
        assert!(crate::views::edition::group_banner("privacy", &s).is_none());
        assert!(subs_for("captureSearch").iter().any(|c| c.id == "replay"));
    }
}

#[cfg(test)]
mod u29_tests {
    #[test]
    fn rows_stack_below_the_compact_breakpoint() {
        let _why = br_testwhy::why!("U29 (6f1de45): narrow windows clipped settings controls below 641 px; rows must stack at or below the Compact breakpoint");
        assert!(super::stack_controls(500.0));
        assert!(super::stack_controls(640.0));
        assert!(!super::stack_controls(641.0));
        assert!(!super::stack_controls(1200.0));
    }
}

fn local_model_mark(p: &crate::mock::LocalAiProbe, model: &str) -> String {
    if p.listed(model).is_some_and(|m| m.runs_here && !m.leaves_pc) {
        br_contracts::AiDefaults::checked_mark(model, &p.endpoint)
    } else {
        br_contracts::AiDefaults::unconfirmed_mark(model, &p.endpoint)
    }
}

const LOCAL_MODEL_KEY: &str = "ai.localModel";

pub fn local_model_label(m: &crate::mock::LocalAiModel) -> String {
    match (m.vision, m.leaves_pc) {
        (_, true) => trf("{0} (leaves this PC)", &[&m.id]),
        (true, false) => trf("{0} (reads images)", &[&m.id]),
        (false, false) => m.id.clone(),
    }
}

pub fn local_probe_summary(p: &crate::mock::LocalAiProbe) -> String {
    let server = match (p.server.trim(), p.version.trim()) {
        ("", _) => tr("A local AI server").to_string(),
        (s, "") => s.to_string(),
        (s, v) => format!("{s} {v}"),
    };
    let api = if p.api == "ollama" { tr("Ollama native API") } else { tr("OpenAI-compatible API") };
    let models = trn(p.models.len() as i64, "1 model", "{0} models");
    trf("Connected: {0}, {1}, {2}.", &[&server, &api, &models])
}

fn action_card_header(title_text: &'static str, description: &'static str, t: &FluentTheme) -> Div {
    v_flex()
        .gap(px(2.0))
        .child(body(tr(title_text)).text_color(t.text_primary))
        .child(caption(tr(description)).text_color(t.text_secondary))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OcrEngineChoice {
    BetterRecall,
    Windows,
}

impl OcrEngineChoice {
    const ALL: [Self; 2] = [Self::BetterRecall, Self::Windows];

    const fn value(self) -> &'static str {
        match self {
            Self::BetterRecall => "onnx",
            Self::Windows => "windows",
        }
    }

    fn from_value(v: &str) -> Option<Self> {
        match v {
            "onnx" => Some(Self::BetterRecall),
            "windows" => Some(Self::Windows),
            _ => None,
        }
    }

    fn from_settings(s: &crate::mock::Settings) -> Self {
        if s.ocr.engine.eq_ignore_ascii_case("windows") {
            Self::Windows
        } else {
            Self::BetterRecall
        }
    }

    fn label(self, s: &crate::mock::Settings) -> &'static str {
        match self {
            Self::BetterRecall => betterrecall_ocr_label(s),
            Self::Windows => tr("Windows"),
        }
    }
}

fn betterrecall_ocr_label(s: &crate::mock::Settings) -> &'static str {
    let [lite, _] = crate::views::models_page::auto_ocr_is_lite(s);
    crate::views::models_page::ocr_model_name(br_contracts::ocr_models::OcrModel::resolve(
        &s.ocr.model,
        lite,
    ))
}

fn ocr_engine_shown_label(s: &crate::mock::Settings) -> &'static str {
    OcrEngineChoice::from_settings(s).label(s)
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
        || original.privacy.nsfw_filter != working.privacy.nsfw_filter
        || original.inference.embedding_model != working.inference.embedding_model
        || original.inference.runtime != working.inference.runtime;
    changed.then_some("needed")
}

fn ocr_download_needed_after_save(
    original: &crate::mock::Settings,
    working: &crate::mock::Settings,
) -> bool {
    working.ocr.engine.eq_ignore_ascii_case("onnx") && original.ocr.model != working.ocr.model
}

pub(crate) fn is_store_locked(err: &crate::mock::AgentError) -> bool {
    err.kind == crate::mock::AgentErrorKind::Locked || err.message == AgentErrors::STORE_LOCKED
}

fn choice_offered(key: &str, value: &str, current: &str, ctx: &OfferCtx) -> bool {
    match key {
        "inference.cpuThreads" => cpu_threads_offered(value, current, logical_processors()),
        _ => !(key == "security.unlockMethod" && value == "hello" && !ctx.hello_available),
    }
}

struct OfferCtx {
    hello_available: bool,
}

impl SettingsShellView {
    fn offer_ctx(&self) -> OfferCtx {
        OfferCtx {
            hello_available: self.pw_status.hello_available,
        }
    }
}

fn cpu_threads_offered(value: &str, current: &str, logical: usize) -> bool {
    value == current || value.parse::<usize>().is_ok_and(|n| n <= logical)
}

fn logical_processors() -> usize {
    static LOGICAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LOGICAL.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

fn shown_choice(key: &str, current: &str, hello_available: bool) -> String {
    if key == "security.unlockMethod" && current == "hello" && !hello_available {
        "password".to_string()
    } else {
        current.to_string()
    }
}

fn setting_risky(key: &str, s: &crate::mock::Settings, changed: bool, hello_available: bool) -> bool {
    match key {
        "security.unlockMethod" => shown_choice(key, &s.security.unlock_method, hello_available) == "password",
        "security.requireUnlock" | "replay.encryptExports" => !get_bool(s, key),
        "index.dim" => changed,
        "ai.enabled" => crate::mock::ai_ends_guarantee(&s.ai) || crate::mock::local_ai_in_cloud(&s.ai),
        _ => get_bool(s, key),
    }
}

impl SettingsShellView {
    fn setting_note(&self, d: &'static SettingDescriptor) -> Option<(String, bool)> {
        let s = &self.editor.working;
        if d.key == "privacy.nsfwLevel" {
            let head = self.agent.status().nsfw_engine.and_then(|e| e.head);
            return filter_level_note(s, head).map(|text| (text, d.is_enabled(s)));
        }
        let warning = if d.key == "privacy.nsfwText" {
            explicit_text_warning(s, self.agent.status().explicit_text_missing)
        } else {
            d.warning
        };
        let hello = self.pw_status.hello_available;
        let text = tr(setting_warning(
            d.key,
            crate::views::edition::shown_warning(d.key, warning, s),
            self.pw_status.set,
            hello,
        )?);
        let risky = d.is_enabled(s) && setting_risky(d.key, s, self.editor.is_key_changed(d.key), hello);
        Some((
            if !risky && matches!(d.key, "storage.overwrite" | "integrations.localApi") {
                trf("When on: {0}", &[&text])
            } else {
                text.to_string()
            },
            risky,
        ))
    }
}

fn filter_level_note(s: &br_contracts::Settings, head: Option<bool>) -> Option<String> {
    use crate::views::engine_choice::{NSFW_LEVEL_HARMLESS, NSFW_LEVEL_NO_HEAD};
    if !s.privacy.nsfw_filter {
        return None;
    }
    let no_head = (head == Some(false)).then_some(NSFW_LEVEL_NO_HEAD);
    let harmless = (s.privacy.nsfw_level != "balanced").then_some(NSFW_LEVEL_HARMLESS);
    let parts: Vec<_> = no_head.into_iter().chain(harmless).map(tr).collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn explicit_text_warning(s: &br_contracts::Settings, missing: bool) -> Option<&'static str> {
    (missing && s.privacy.nsfw_filter && s.privacy.nsfw_text).then_some(crate::views::engine_choice::NSFW_TEXT_MISSING)
}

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

fn edition_description(
    key: &str,
    description: Option<&'static str>,
    s: &crate::mock::Settings,
) -> Option<&'static str> {
    use br_contracts::Feature;
    let on = |f| crate::views::edition::is_on(f, s);
    match key {
        "capture.enabled" if !on(Feature::InstantReplay) => {
            Some("Turn off to stop taking screen images.")
        }
        "privacy.denyProcesses" if !on(Feature::Audio) => {
            Some("Process names, such as KeePass.exe. The screen is not captured while one of these apps is in front.")
        }
        "privacy.denyPathPrefixes" if !on(Feature::Audio) => {
            Some("Full folder paths. The screen is not captured while an app started from inside them is in front.")
        }
        "privacy.denyTitlePatterns" if !on(Feature::Audio) => {
            Some("Text such as InPrivate. The screen is not captured while such a window is in front.")
        }
        "retention.days" if !on(Feature::InstantReplay) => None,
        "storage.maxGb" if !on(Feature::InstantReplay) => {
            Some("Stored captures (database and keyframes). Above this, capture pauses, or the oldest captures are deleted when overwrite is on.")
        }
        "privacy.requireTextRecognition" if !on(Feature::InstantReplay) => {
            Some("While text recognition is not installed, private text cannot be hidden, so new screens are not saved. When off, they are saved without text redaction.")
        }
        "ai.share" if !on(Feature::ImageTools) => {
            Some("What a chat may send about a capture. Sensitive details are redacted. BetterRecall Lite sends no images in a chat.")
        }
        _ => description,
    }
}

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

fn password_state_text(is_set: bool, hello_available: bool) -> &'static str {
    match (is_set, hello_available) {
        (true, true) => "A password is set.",
        (true, false) => "A password is set. The unlock screen asks for it.",
        (false, true) => "No password is set.",
        (false, false) => "No password is set. Set one to lock your history.",
    }
}

fn remove_password_text(hello_available: bool) -> &'static str {
    if hello_available {
        "Enter the current password to remove it."
    } else {
        "Enter the current password to remove it. The unlock screen then asks you to set a new password before it opens your history."
    }
}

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
    // PRIVACY: the switch of the unlock method asks for presence; the password that was just typed is the check.
    agent.confirm_presence(Some(current))?;
    agent.set_string_setting("security.unlockMethod", "hello".to_string())?;
    match agent.password_clear(current) {
        Ok(()) => Ok(Some(agent.settings())),
        Err(e) => {
            let _ = agent.set_string_setting("security.unlockMethod", "password".to_string());
            Err(e)
        }
    }
}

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
    fn reset_of_amd_graphics_also_drops_the_unsaved_packages_switch_s26_e7() {
        let _why = br_testwhy::why!("sweep 26 E7: Reset on AMD graphics left an unsaved change of its packages switch, and the next Save turned the packages on again; the reset forgets both");
        use super::*;
        use crate::views::settings_schema::{AMD_MODE_KEY, AMD_PACKAGES_KEY};
        crate::perf_page_tests::on_stage(|| {
            let agent: Arc<dyn AgentApi> = Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
            let mut s = crate::prompt_sheet_tests::Stage::on(agent.clone(), 900.0, 700.0);
            let view = s
                .cx
                .update_window(s.win, |_, w, cx| {
                    cx.new(|cx| SettingsShellView::new(agent, None, Rc::new(|_, _, _, _| {}), Rc::new(|_, _| {}), w, cx))
                })
                .expect("settings");
            s.settle(5);
            s.cx
                .update_window(s.win, |_, w, cx| {
                    view.update(cx, |v, cx| {
                        assert!(!v.agent_busy);
                        v.editor.working.inference.amd_packages = true;
                        assert!(v.editor.changed_keys().contains(&AMD_PACKAGES_KEY));
                        v.reset_to_default(find_descriptor(AMD_MODE_KEY).unwrap(), w, cx);
                        assert!(!v.editor.changed_keys().contains(&AMD_PACKAGES_KEY));
                    });
                })
                .expect("reset");
            s.settle(5);
            drop(view);
            s.settle(1);
        });
    }

    #[test]
    fn automatic_text_recognition_is_named_lite_when_throttled_s26_e10() {
        let _why = br_testwhy::why!("sweep 26 E10: with automatic text recognition and the level Throttled the settings named the full model while the Lite one was used; the label follows the level");
        let mut s = crate::mock::Settings::default();
        s.ocr.model = "auto".to_string();
        s.performance.mode = "normal".to_string();
        assert_eq!("BetterRecall OCR 2.0", super::betterrecall_ocr_label(&s));
        s.performance.mode = "throttled".to_string();
        assert_eq!("BetterRecall OCR 2.0 Lite", super::betterrecall_ocr_label(&s));
    }

    #[test]
    fn developer_mode_locks_only_the_unlock_settings() {
        let _why = br_testwhy::why!("01faf27: unlock settings stayed editable while Developer Mode was active; dev_mode_locks must disable only security.requireUnlock and security.unlockMethod");
        assert!(super::dev_mode_locks("security.requireUnlock", || true));
        assert!(super::dev_mode_locks("security.unlockMethod", || true));
        assert!(!super::dev_mode_locks("security.requireUnlock", || false));
        assert!(!super::dev_mode_locks("privacy.denyProcesses", || true));
    }

    #[test]
    fn cpu_thread_counts_stop_at_the_logical_processors() {
        let _why = br_testwhy::why!("documented: inference.cpuThreads choices cap at logical processors while keeping the stored value (agents.md 3.10)");
        use super::cpu_threads_offered;
        assert!(cpu_threads_offered("0", "0", 8));
        assert!(cpu_threads_offered("8", "0", 8));
        assert!(!cpu_threads_offered("9", "0", 8));
        assert!(cpu_threads_offered("12", "12", 8));
    }

    #[test]
    fn hello_choice_and_password_warning_follow_the_pc() {
        let _why = br_testwhy::why!("W9 (86e9aac): Settings offered Windows Hello without Hello hardware and showed stale password warning; choice_offered and shown_choice must follow PC capabilities");
        use super::{OfferCtx, choice_offered, setting_warning};
        let ctx = |hello_available| OfferCtx { hello_available };
        assert!(!choice_offered("security.unlockMethod", "hello", "password", &ctx(false)));
        assert!(!choice_offered("security.unlockMethod", "hello", "hello", &ctx(false)));
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", false), "password");
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", true), "hello");
        assert!(choice_offered("security.unlockMethod", "hello", "password", &ctx(true)));
        assert!(choice_offered("security.unlockMethod", "password", "hello", &ctx(false)));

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
        let _why = br_testwhy::why!("U17 (8f057d5): security settings copy mentioned Windows Hello on PCs without Hello; warnings, descriptions and password text must omit Hello");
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
    fn missing_text_model_is_told_in_settings() {
        let _why = br_testwhy::why!("round 2d, part F: without the explicit text model the switch said On and nothing told the user that no window is covered; the row now has a note");
        let mut s = br_contracts::Settings::default();
        assert!(super::explicit_text_warning(&s, true).is_some());
        assert!(super::explicit_text_warning(&s, false).is_none());
        s.privacy.nsfw_text = false;
        assert!(super::explicit_text_warning(&s, true).is_none(), "no note while the switch is off");
        s.privacy.nsfw_text = true;
        s.privacy.nsfw_filter = false;
        assert!(super::explicit_text_warning(&s, true).is_none(), "no note while the image filter is off");
    }

    #[test]
    fn lite_descriptions_name_no_sound_or_replay_l6() {
        let _why = br_testwhy::why!("0.7.0 Lite review L6: Settings in Lite spoke of system audio and instant replay, which Lite does not have");
        use super::edition_description;
        use crate::views::settings_schema::find_descriptor;
        let mut s = crate::mock::Settings::default();
        for key in ["capture.enabled", "privacy.denyProcesses", "privacy.denyPathPrefixes", "privacy.denyTitlePatterns", "privacy.redactPasswords"] {
            let d = find_descriptor(key).unwrap().description;
            s.inference.edition = "full".to_string();
            assert_eq!(d, edition_description(key, d, &s));
            s.inference.edition = "lite".to_string();
            let lite = edition_description(key, d, &s).unwrap().to_lowercase();
            for word in ["audio", "sound", "speech", "replay"] {
                assert!(!lite.contains(word), "{key}: {lite}");
            }
        }
    }

    #[test]
    fn remove_password_without_hello_is_not_a_dead_end_v2() {
        let _why = br_testwhy::why!("V2 (8f057d5): removing the unlock password without Windows Hello hit PASSWORD_IN_USE dead end; remove_password must switch unlockMethod and retry");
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
        assert!(remove_password(&agent, "", false).is_err());
        assert_eq!(agent.settings().security.unlock_method, "password");
        assert!(agent.password_status().set);
        let fresh = remove_password(&agent, "secret1", false).unwrap();
        assert!(!agent.password_status().set);
        assert_eq!(fresh.unwrap().security.unlock_method, "hello");
    }

    #[test]
    fn locked_save_offers_unlock_v13() {
        let _why = br_testwhy::why!("V13 (9f532a5): settings save failure with Store is locked offered no Unlock action; is_store_locked must match Locked kind and STORE_LOCKED wire error");
        use super::is_store_locked;
        use crate::mock::{AgentError, AgentErrors};
        assert!(is_store_locked(&AgentError::locked()));
        assert!(is_store_locked(&AgentError::server(AgentErrors::STORE_LOCKED)));
        assert!(!is_store_locked(&AgentError::server("Invalid capture.intervalMs.")));
    }

    #[test]
    fn group_ids_match_in_any_case() {
        let _why = br_testwhy::why!("86e9aac: --page settings:osIntegrity fell back to Appearance due to case mismatch; resolve_route must match group IDs and aliases case-insensitively");
        use crate::views::settings_schema::{SettingsRoute, resolve_route};
        assert_eq!(resolve_route(Some("osintegrity")), SettingsRoute::Sub("osIntegrity"));
        assert_eq!(resolve_route(Some("STORAGE")), SettingsRoute::Sub("storage"));
        assert_eq!(resolve_route(Some("retention")), SettingsRoute::Sub("storage"));
        assert_eq!(resolve_route(Some("nope")), SettingsRoute::Category("appearanceBehavior"));
    }

    #[test]
    fn related_links_resolve_to_their_sub() {
        let _why = br_testwhy::why!("0.7.0 s13: Related settings > Recall Gate rules opened Appearance & Behavior; resolve_route must find subs outside nav groups (gateRules -> MainPage Gate)");
        use crate::views::settings_schema::{SUB_CATEGORIES, SettingsRoute, resolve_route};
        for s in SUB_CATEGORIES {
            for &(param, label) in s.related {
                let there = resolve_route(Some(param));
                let same = matches!(there, SettingsRoute::Setting { key, .. } if key == param);
                assert!(same || there == SettingsRoute::Sub(param), "related link {label} ({param}) in {} goes elsewhere", s.id);
            }
        }
        assert_eq!(
            crate::views::settings_schema::page_of_route(resolve_route(Some("gateRules"))),
            Some((crate::args::Page::Gate, None))
        );
    }

    #[test]
    fn no_hello_way_out_without_hello() {
        let _why = br_testwhy::why!("86e9aac: password dialog told users without Windows Hello to switch back to Hello if forgotten; password_dialog_text must omit Hello when unavailable");
        assert!(password_dialog_text(true).contains("Windows Hello"));
        assert!(!password_dialog_text(false).contains("Windows Hello"));
    }

    #[test]
    fn ocr_engine_shown_label_follows_engine_model_and_edition() {
        let _why = br_testwhy::why!("ed9191a: OCR engine picker showed static PaddleOCR label instead of resolved ocr.model; shown label must follow engine, model and edition");
        use super::ocr_engine_shown_label;
        use crate::mock::Settings;

        let mut s = Settings::default();
        s.ocr.engine = "windows".to_string();
        s.ocr.model = "auto".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "Windows");

        s.ocr.engine = "onnx".to_string();
        s.inference.edition = "full".to_string();
        s.ocr.model = "auto".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR 2.0");

        s.inference.edition = "lite".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR 2.0 Lite");

        s.inference.edition = "full".to_string();
        s.ocr.model = "medium".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR 2.0");

        s.ocr.model = "lite".to_string();
        assert_eq!(ocr_engine_shown_label(&s), "BetterRecall OCR 2.0 Lite");
    }

    #[test]
    fn ocr_engine_choices_are_betterrecall_and_windows_only() {
        let _why = br_testwhy::why!("documented: ocr.engine accepts only BetterRecall (onnx) and Windows (windows) choices with PaddleOCR removed (agents.md 3.10)");
        use super::OcrEngineChoice;

        let values: Vec<&str> = OcrEngineChoice::ALL.iter().map(|c| c.value()).collect();
        assert_eq!(vec!["onnx", "windows"], values);
        assert_eq!(None, OcrEngineChoice::from_value("paddleocr"));
        let mut s = crate::mock::Settings::default();
        s.ocr.engine = "onnx".to_string();
        s.ocr.model = "original".to_string();
        assert_eq!(OcrEngineChoice::BetterRecall, OcrEngineChoice::from_settings(&s));
    }

    #[test]
    fn ocr_engine_editor_and_mock_agent_apply_both_keys_and_download() {
        let _why = br_testwhy::why!("documented: saving OCR/model changes triggers model download when needed and privacy-weakening saves require confirm_presence (agents.md 2.2, 3.10)");
        use super::{OcrEngineChoice, ocr_download_needed_after_save};
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        use crate::views::settings_schema::SettingsEditor;

        let agent = MockAgent::new(MockOptions::default());
        let mut ed = SettingsEditor::new(agent.settings());
        ed.original.ocr.engine = "onnx".to_string();
        ed.original.ocr.model = "auto".to_string();
        ed.working = ed.original.clone();

        ed.set_ocr_engine(OcrEngineChoice::Windows.value());
        assert_eq!(ed.changed_keys(), vec!["ocr.engine"]);
        assert_eq!(ed.working.ocr.engine, "windows");
        assert_eq!(ed.working.ocr.model, "auto");
        assert!(!ocr_download_needed_after_save(&ed.original, &ed.working));

        let saved = agent.apply_settings(ed.working.clone()).unwrap();
        assert_eq!(saved.ocr.engine, "windows");

        ed.load(saved);
        ed.set_ocr_engine(OcrEngineChoice::BetterRecall.value());
        assert_eq!(ed.working.ocr.engine, "onnx");
        assert_eq!(ed.working.ocr.model, "auto");
        assert!(!ocr_download_needed_after_save(&ed.original, &ed.working));
        ed.working.ocr.model = "lite".to_string();
        assert!(ocr_download_needed_after_save(&ed.original, &ed.working));

        ed.original.ocr.engine = "windows".to_string();
        ed.original.ocr.model = "medium".to_string();
        ed.working = ed.original.clone();
        ed.set_ocr_engine(OcrEngineChoice::BetterRecall.value());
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
        next.privacy.nsfw_filter = false;
        assert!(agent.apply_settings(next.clone()).is_err());
        agent.confirm_presence(None).unwrap();
        let saved = agent.apply_settings(next).unwrap();
        assert_eq!("siglip2", saved.inference.embedding_model);
        assert_eq!("ort", saved.inference.runtime);
        assert_eq!("balanced", saved.privacy.nsfw_level);
    }

    #[test]
    fn save_retries_after_confirm_presence_and_cancel_keeps_dirty() {
        let _why = br_testwhy::why!("documented: privacy-weakening settings save requires confirm-presence, keeps dirty state on cancel, and succeeds on retry (agents.md 2.2, 3.4)");
        use crate::mock::{AgentApi, AgentErrors, MockAgent, MockOptions};
        use crate::views::presence::run_with_presence_retry;
        use crate::views::settings_schema::SettingsEditor;
        let agent = MockAgent::new(MockOptions::default());
        let mut ed = SettingsEditor::new(agent.settings());
        ed.working.security.exclude_own_windows = false;
        assert!(!ed.changed_keys().is_empty());

        let cancel_res = run_with_presence_retry(
            || agent.apply_settings(ed.working.clone()),
            || Err(crate::mock::AgentError::server(AgentErrors::UNLOCK_CANCELLED)),
        );
        assert!(matches!(cancel_res, Err((_, true))));
        assert!(!ed.changed_keys().is_empty());
        assert!(agent.settings().security.exclude_own_windows);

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

#[cfg(test)]
mod s19_lock_tests {
    use super::{SettingsDialog, dialog_drops_on_lock, drops_on_leave, password_after_hello};

    #[test]
    fn leaving_settings_drops_a_waiting_passphrase_k3() {
        let _why = br_testwhy::why!("K3: leaving Settings while the Windows Hello window was open still set the new passphrase; a passphrase that waits for the check, and its dialog, are dropped on leave");
        assert!(drops_on_leave(None, true), "Hello is open: no dialog, the passphrase waits");
        assert!(drops_on_leave(Some(&SettingsDialog::PassphraseRescue { for_save: true, error: None }), false));
        assert!(drops_on_leave(Some(&SettingsDialog::PresencePrompt { error: None }), false));
        assert!(!drops_on_leave(None, false));
        assert!(!drops_on_leave(Some(&SettingsDialog::RecoveryShow { code: "x".into() }), false));
    }

    #[test]
    fn leaving_a_settings_page_closes_its_dialogs_r5_8() {
        let _why = br_testwhy::why!("0.8.0 r5 8: 'Turn on Recall Gate?' and 'Your API token' stayed open when the page changed; every settings dialog but the one with a new recovery code closes with its page");
        for d in [
            SettingsDialog::ConfirmGateEnable,
            SettingsDialog::ConfirmLocalApiEnable,
            SettingsDialog::LocalApiTokenShow { token: "x".into() },
            SettingsDialog::LocalApiTokenReplace,
            SettingsDialog::PasswordSet { is_change: true, error: None },
            SettingsDialog::PasswordRemove { error: None },
            SettingsDialog::RecoveryReplace,
        ] {
            assert!(drops_on_leave(Some(&d), false), "{d:?}");
        }
    }

    #[test]
    fn leaving_settings_drops_a_save_that_waits_for_the_old_passphrase_l3() {
        let _why = br_testwhy::why!("L3: leaving Settings while a check was still running saved the settings when its answer came; the passphrase question of a save ends on leave like the other checks");
        assert!(drops_on_leave(Some(&SettingsDialog::PassphrasePrompt { error: None }), false));
    }

    #[test]
    fn a_lost_key_offers_the_password_only_after_hello_failed_m1() {
        let _why = br_testwhy::why!("M1: with a lost TPM key the dialog asked for the unlock password although Windows Hello worked; Hello goes first, and only the lost key falls back to the password when Hello fails or is cancelled");
        assert!(password_after_hello(Some(false), true));
        assert!(!password_after_hello(Some(false), false), "no password to ask for");
        assert!(!password_after_hello(Some(true), true), "a save ends when Hello is cancelled");
        assert!(!password_after_hello(None, true));
    }

    #[test]
    fn removing_the_recovery_code_names_the_passphrase_n71() {
        let _why = br_testwhy::why!("0.7.1 hand check: with a passphrase, the dialog that removes the recovery code spoke only of the TPM and Windows; it names the passphrase and the loss now");
        let text = super::recovery_remove_text(true);
        assert!(text.contains("passphrase") && text.contains("lost") && !text.contains("TPM"), "{text}");
        assert!(super::recovery_remove_text(false).contains("TPM"));
    }

    #[test]
    fn a_new_passphrase_is_not_called_lower_protection_n71() {
        let _why = br_testwhy::why!("0.7.1 hand check: the check before a new passphrase said that lowering privacy protection needs the unlock password, and its boxes said New password; both name the passphrase now");
        let (question, cancelled) = super::presence_texts(true);
        for text in [question, cancelled].into_iter().chain(super::new_secret_hints(true)) {
            assert!(text.contains("new passphrase") || text.contains("New passphrase"), "{text}");
            assert!(!text.to_lowercase().contains("lowering"), "{text}");
        }
        assert_eq!(super::presence_texts(false), (super::PRESENCE_QUESTION_TEXT, super::PRESENCE_CANCEL_TEXT));
        assert_eq!(super::new_secret_hints(false), ["New password", "New password again"]);
    }

    #[test]
    fn password_dialogs_close_on_lock_s19_a03() {
        let _why = br_testwhy::why!("S19-A-03: Recovery code and password dialogs stayed open after lock; on_locked_changed drops them and clears password inputs");
        assert!(dialog_drops_on_lock(&SettingsDialog::RecoveryShow { code: "x".into() }));
        assert!(dialog_drops_on_lock(&SettingsDialog::PasswordSet { is_change: true, error: None }));
        assert!(dialog_drops_on_lock(&SettingsDialog::PresencePrompt { error: None }));
        assert!(dialog_drops_on_lock(&SettingsDialog::PassphrasePrompt { error: None }));
        assert!(!dialog_drops_on_lock(&SettingsDialog::ConfirmSwitch(super::TurnOnWarning::Mcp)));
    }
}

#[cfg(test)]
mod passphrase_note_tests {
    use super::{is_passphrase_missing, is_passphrase_needed, saved_text, typed_by_page};
    use crate::mock::{AgentErrors, Settings, friendly_server_error};

    #[test]
    fn save_asks_for_a_new_passphrase_instead_of_failing_g6() {
        let _why = br_testwhy::why!("G6: without Windows Hello, Save only said to unlock with Hello first; the answers that mean no passphrase is set yet open the passphrase dialog, also in the translated form the pipe client returns");
        for m in [AgentErrors::PASSPHRASE_FIRST, AgentErrors::PASSPHRASE_NEEDS_HELLO] {
            assert!(is_passphrase_missing(m) && is_passphrase_missing(&friendly_server_error(Some(m))));
            assert!(!is_passphrase_needed(m));
        }
        assert_eq!(br_core::CommandProcessor::ERR_PASSPHRASE_FIRST, AgentErrors::PASSPHRASE_FIRST);
        assert_eq!(br_core::CommandProcessor::ERR_PASSPHRASE_NEEDS_HELLO, AgentErrors::PASSPHRASE_NEEDS_HELLO);
        assert!(!is_passphrase_missing(AgentErrors::PASSPHRASE_NEEDED));
    }

    #[test]
    fn save_adds_typed_text_of_the_open_page_only_s21h_r6() {
        let _why = br_testwhy::why!("s21h review R6: saving a theme change also added half-typed text left in the program and host lists of other pages; only the open page's boxes are added");
        let typed = vec!["gate.allowHosts", "ipc.allowClients", "privacy.denyTitlePatterns"];
        assert_eq!((vec![], typed.clone()), typed_by_page(typed.clone(), "appearance"));
        assert_eq!((vec![], typed.clone()), typed_by_page(typed.clone(), ""));
        assert_eq!(
            (vec!["gate.allowHosts"], vec!["ipc.allowClients", "privacy.denyTitlePatterns"]),
            typed_by_page(typed, "integrations")
        );
    }

    #[test]
    fn picking_a_passphrase_says_when_it_starts_s21_h() {
        let _why = br_testwhy::why!("s21 H note: Key protection set to Passphrase starts at the next unlock, but the page only said Settings saved; the message says it now");
        let old = Settings::default();
        let mut new = old.clone();
        new.security.unlock_method = "hello".to_string();
        assert_eq!(saved_text(&old, &new), "Settings saved.");
        new.security.key_protection = "passphrase".to_string();
        assert!(saved_text(&old, &new).contains("next time you unlock"));
        assert_eq!(saved_text(&new, &new), "Settings saved.");
    }
}

#[cfg(test)]
mod cloud_consent_tests {
    use super::{TurnOnWarning, local_model_ends_guarantee, provider_ends_guarantee};
    use crate::mock::Settings;

    fn with_provider(id: &str) -> crate::mock::AiSettings {
        crate::mock::AiSettings { provider: id.to_string(), ..Default::default() }
    }

    #[test]
    fn cloud_warning_names_every_feature_that_sends_h1() {
        let _why = br_testwhy::why!("s21 H1: the warning promised that nothing is sent before Describe and Send, but the same switch turns on AI Ask and AI Rule Assist; it now names all three");
        let ai = Settings::default().ai;
        assert!(ai.ask_enabled && ai.rule_assist);
        let text = TurnOnWarning::for_change("ai.enabled", true, &with_provider("claude")).unwrap().message();
        for name in ["Describe", "AI Ask", "AI Rule Assist", "Bypass permissions", "Anthropic Claude"] {
            assert!(text.contains(name), "{name}: {text}");
        }
        assert!(!text.contains("Nothing is sent"), "{text}");
    }

    #[test]
    fn risky_switches_ask_with_the_right_question_m4_m7_m12() {
        let _why = br_testwhy::why!("M4, M7, M12: turning on MCP or scripts and turning off text recognition asked nothing, and Home showed the Local AI text for a model that runs in the cloud; Home, Settings and the guide take their question from one place");
        let mut ai = with_provider("local");
        let ask = |key, next, ai: &crate::mock::AiSettings| TurnOnWarning::for_change(key, next, ai);
        for (key, next, w) in [
            ("mcp.enabled", true, TurnOnWarning::Mcp),
            ("ipc.enabled", true, TurnOnWarning::Ipc),
            ("ocr.enabled", false, TurnOnWarning::TextRecognitionOff),
        ] {
            assert_eq!(Some(w.clone()), ask(key, next, &ai));
            assert_eq!(None, ask(key, !next, &ai), "{key}");
            assert!(w.key() == key && w.value() == next);
            assert!(w.message().contains("guarantee") || w.message().contains("Card numbers"));
        }
        ai.model = "qwen3:8b".to_string();
        assert_eq!(Some(TurnOnWarning::Local), ask("ai.enabled", true, &ai));
        ai.model = "gpt-oss:120b-cloud".to_string();
        assert_eq!(Some(TurnOnWarning::Cloud { provider_label: ai.model.clone() }), ask("ai.enabled", true, &ai));
        ai.model = "my-alias".to_string();
        ai.local_cloud_model = "my-alias".to_string();
        assert_eq!(Some(TurnOnWarning::Cloud { provider_label: ai.model.clone() }), ask("ai.enabled", true, &ai));
        assert_eq!(None, ask("ai.enabled", false, &ai));
    }

    #[test]
    fn moving_from_local_to_cloud_asks_h2() {
        let _why = br_testwhy::why!("s21 H2: with Local AI on, picking a cloud provider ended the no-network guarantee without the warning; provider_ends_guarantee now asks for it");
        let mut saved = Settings::default();
        saved.ai.enabled = true;
        saved.ai.provider = "local".to_string();
        for cloud in ["gemini", "claude", "openai-compatible"] {
            assert!(provider_ends_guarantee(&saved, &saved, cloud), "{cloud}");
        }
        assert!(!provider_ends_guarantee(&saved, &saved, "local"));

        let mut off = saved.clone();
        off.ai.enabled = false;
        assert!(!provider_ends_guarantee(&off, &off, "claude"));
        assert!(provider_ends_guarantee(&off, &saved, "claude"), "turned on but not saved yet");

        let mut cloud = saved.clone();
        cloud.ai.provider = "gemini".to_string();
        assert!(!provider_ends_guarantee(&cloud, &saved, "gemini"), "back to the saved provider");
    }

    #[test]
    fn another_cloud_provider_or_a_cloud_model_asks_again_r4() {
        let _why = br_testwhy::why!("s21 H review R4: the accepted warning names one provider, but moving to another cloud provider, or picking a model that runs in the cloud under Local AI, asked nothing");
        let mut saved = Settings::default();
        saved.ai.enabled = true;
        saved.ai.provider = "gemini".to_string();
        assert!(provider_ends_guarantee(&saved, &saved, "claude"));
        assert!(!provider_ends_guarantee(&saved, &saved, "gemini"));
        saved.ai.provider = "local".to_string();
        saved.ai.model = "llama3.2:3b".to_string();
        let mut typed = saved.clone();
        typed.ai.model = "my-proxy-model".to_string();
        assert!(local_model_ends_guarantee(&saved, &saved, "my-proxy-model", true, None), "the server says it runs elsewhere");
        assert!(local_model_ends_guarantee(&saved, &typed, "my-proxy-model", true, None), "typed, asked on Save");
        assert!(!local_model_ends_guarantee(&saved, &typed, "my-proxy-model", true, Some("my-proxy-model")));
        assert!(!local_model_ends_guarantee(&saved, &saved, "qwen3:8b", false, None));
        assert!(local_model_ends_guarantee(&typed, &typed, "my-proxy-model", true, None), "saved while nobody knew");
        let mut marked = typed.clone();
        marked.ai.local_cloud_model = "my-proxy-model".to_string();
        assert!(!local_model_ends_guarantee(&marked, &typed, "my-proxy-model", true, None), "accepted before");
        let mut off = saved.clone();
        off.ai.enabled = false;
        assert!(!local_model_ends_guarantee(&off, &off, "my-proxy-model", true, None));
        assert!(local_model_ends_guarantee(&off, &typed, "my-proxy-model", true, None), "turned on with it");
    }
}

#[cfg(test)]
mod risk_note_tests {
    use super::{get_bool, setting_risky};
    use crate::mock::Settings;

    #[test]
    fn a_warning_is_yellow_only_while_its_switch_is_risky() {
        let _why = br_testwhy::why!("0.8.0 F2: 'Old captures are deleted automatically' stood in yellow while Overwrite oldest was off; the warning follows the state of its own switch");
        let mut s = Settings::default();
        s.storage.overwrite = false;
        s.security.require_unlock = true;
        s.replay.encrypt_exports = true;
        s.ipc.enabled = false;
        for key in ["storage.overwrite", "security.requireUnlock", "replay.encryptExports", "ipc.enabled", "index.dim"] {
            assert!(!setting_risky(key, &s, false, true), "{key}");
        }
        s.storage.overwrite = true;
        s.security.require_unlock = false;
        s.replay.encrypt_exports = false;
        s.ipc.enabled = true;
        assert!(get_bool(&s, "ipc.enabled"));
        for key in ["storage.overwrite", "security.requireUnlock", "replay.encryptExports", "ipc.enabled"] {
            assert!(setting_risky(key, &s, false, true), "{key}");
        }
        assert!(setting_risky("index.dim", &s, true, true));
    }
}
